// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! The checkpoint quorum signs the ordered height and a rolling commitment.
//! A suffix proof needs only one small record per skipped block. The full
//! execution window still goes through the ordinary block validator.
use super::*;

pub(super) const LINK: u8 = 13;

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct Point {
    pub(crate) height: u64,
    pub(crate) digest: HashValue,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct Link {
    pub(crate) round: u64,
    pub(crate) id: HashValue,
    pub(crate) timestamp: u64,
}

impl Link {
    pub(crate) fn block(b: &Block) -> Self {
        Self {
            round: b.round(),
            id: b.id(),
            timestamp: b.timestamp_usecs(),
        }
    }

    pub(crate) fn info(self, epoch: u64, root: HashValue, version: u64) -> BlockInfo {
        BlockInfo::new(
            epoch,
            self.round,
            self.id,
            root,
            version,
            self.timestamp,
            None,
        )
    }
}

impl Point {
    pub(crate) fn extend(self, link: Link) -> Result<Self> {
        let height = self.height.checked_add(1).context("height overflow")?;
        let digest = HashValue::sha3_256_of(&bcs::to_bytes(&(
            b"APTOS::SimpleItOrderedPrefix::v1",
            self.digest,
            height,
            link,
        ))?);
        Ok(Self { height, digest })
    }
}

#[derive(Serialize, Deserialize, PartialEq)]
pub(super) struct Entry {
    pub(super) point: Point,
    pub(super) link: Link,
    pub(super) parent: (u64, HashValue),
}

impl Journal {
    pub(super) fn entry(&self, r: u64) -> Result<Entry> {
        let e = self
            .read::<Entry>(LINK, r)?
            .context("missing ordered link")?;
        ensure!(e.link.round == r && e.parent.0 < r, "broken ordered link");
        Ok(e)
    }

    pub(crate) fn point(&self, r: u64) -> Result<Point> {
        if r == 0 {
            return Ok(Point {
                height: 0,
                digest: self.genesis.certified_block().id(),
            });
        }
        Ok(self.entry(r)?.point)
    }

    pub(crate) fn save_compact<'a>(
        &self,
        height: u64,
        prefix: &[Link],
        path: impl Iterator<Item = &'a Block>,
    ) -> Result<()> {
        let mut batch = SchemaBatch::new();
        let floor = self.floor.lock();
        ensure!(height >= floor.0, "order starts below the journal floor");
        let genesis = self.genesis.certified_block();
        let mut prev = if height == 0 {
            (0, genesis.id())
        } else {
            let r = if height == floor.0 {
                floor.1
            } else {
                self.read::<u64>(HEIGHT, height)?
                    .context("missing parent height")?
            };
            (r, self.entry(r)?.link.id)
        };
        let mut point = self.point(prev.0)?;
        ensure!(point.height == height, "wrong parent height");
        let mut full = false;
        for (link, body) in prefix
            .iter()
            .copied()
            .map(|l| (l, None))
            .chain(path.map(|b| (Link::block(b), Some(b))))
        {
            ensure!(
                link.round > prev.0 && link.round > floor.1,
                "invalid ordered round"
            );
            point = point.extend(link)?;
            let h = point.height;
            if let Some(r) = self.read::<u64>(HEIGHT, h)? {
                ensure!(r == link.round, "conflicting ordered height");
            }
            let e = Entry {
                point,
                link,
                parent: prev,
            };
            if let Some(old) = self.read::<Entry>(LINK, link.round)? {
                ensure!(e == old, "conflicting durable order");
            }
            if let Some(b) = body {
                ensure!(
                    b.epoch() == genesis.epoch()
                        && (b.quorum_cert().certified_block().round(), b.parent_id()) == prev,
                    "broken block link"
                );
                batch.put::<Records>(
                    &Key(ORDER, link.round),
                    &bcs::to_bytes(&(h, b.block_data()))?,
                )?;
                full = true;
            }
            batch.put::<Records>(&Key(HEIGHT, h), &bcs::to_bytes(&link.round)?)?;
            batch.put::<Records>(&Key(LINK, link.round), &bcs::to_bytes(&e)?)?;
            prev = (link.round, link.id);
        }
        ensure!(full, "missing execution window");
        self.publish(batch, &(ORDER, height, prev, point))
    }

    // An advertisement is only a hint. Skip certificates without a local
    // execution proof and never advertise an uncommitted journal entry.
    pub(crate) fn anchor(&self, through: u64) -> Result<Option<u64>> {
        let mut rows = self.db.rev_iter::<Records>()?;
        rows.seek_for_prev(&Key(CERTIFIED, through))?;
        for row in rows.take(8) {
            let (Key(kind, r), _) = row?;
            if kind != CERTIFIED {
                break;
            }
            if self.db.get::<Records>(&Key(PROOF, r))?.is_some() {
                return Ok(Some(r));
            }
        }
        Ok(None)
    }

    pub(in crate::simple_it) fn direct(
        &self,
        after: u64,
        version: u64,
        through: u64,
        window: Option<u64>,
    ) -> Result<Option<Body>> {
        if after >= through {
            return Ok(None);
        }
        // Bound the seek before selecting a joint proof. Rounds may be
        // skipped, so counting round numbers can lose a usable checkpoint.
        // If the height is not present the local tip may be closer. The
        // span check below still applies if a concurrent prune removed it.
        let base = self.point(after)?.height;
        let last = base
            .checked_add(HISTORY as u64)
            .context("history height overflow")?;
        let bound = self
            .read::<u64>(HEIGHT, last)?
            .map_or(through, |r| r.min(through));
        let Some(r) = self.anchor(bound)?.filter(|r| *r > after) else {
            return Ok(None);
        };
        let proof = self
            .read::<LedgerInfoWithSignatures>(PROOF, r)?
            .context("missing checkpoint proof")?;
        let height = self.point(r)?.height;
        let Some(n) = height.checked_sub(base) else {
            return Ok(None);
        };
        if n > HISTORY as u64
            || !rules::use_state_sync(
                version,
                proof.ledger_info().version(),
                n as usize,
                proof.ledger_info().ends_epoch(),
                true,
            )
        {
            return Ok(None);
        }
        let start = window.map_or(r, |w| crate::util::calculate_window_start_round(r, w));
        let mut links = Vec::new();
        let mut blocks = Vec::new();
        let mut rows = self.db.iter::<Records>()?;
        rows.seek(&Key(LINK, after + 1))?;
        let mut previous = after;
        for row in rows.take(n as usize) {
            let (Key(kind, round), value) = row?;
            if kind != LINK || round > r {
                return Ok(None);
            }
            let e: Entry = bcs::from_bytes(&value)?;
            if e.parent.0 != previous || round != e.link.round {
                return Ok(None);
            }
            if round < start {
                links.push(e.link);
            } else {
                let Some((_, b)) = self.ordered(round)? else {
                    return Ok(None);
                };
                blocks.push(b.block_data().clone());
            }
            previous = round;
        }
        if previous != r || links.is_empty() || blocks.is_empty() {
            return Ok(None);
        }
        let cert = self
            .read::<checkpoint::Certificate>(CHECKPOINT, r)?
            .context("missing checkpoint")?;
        let body = Body::Direct(links, blocks, Box::new(proof), Box::new(cert));
        if bcs::serialized_size(&body)? > 30 * 1024 * 1024 {
            return Ok(None);
        }
        if bound < through {
            count("direct_segment_served");
        }
        Ok(Some(body))
    }
}

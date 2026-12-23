// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Local Simple-IT write-ahead records. SchemaDB uses synchronous WAL writes.
//! A lock must reach storage before its packet reaches the network. The
//! committed execution database, never a journal cursor, selects the root.
use super::{round::Signal, *};
use crate::persistent_liveness_storage::{LedgerRecoveryData, RecoveryData, RootMetadata};
use anyhow::{ensure, Context};
use aptos_schemadb::{
    batch::SchemaBatch,
    schema::{KeyCodec, ValueCodec},
    Options, DB, DEFAULT_COLUMN_FAMILY_NAME,
};
use aptos_storage_interface::DbReader;
use serde::de::DeserializeOwned;

const HEADER: u8 = 0;
const SEND: u8 = 1;
const ORDER: u8 = 2;
const PROOF: u8 = 3;
pub(super) const CHECKPOINT: u8 = 4;
pub(super) const SHARE: u8 = 5;

#[derive(Debug, PartialEq)]
pub(crate) struct Key(u8, u64);

aptos_schemadb::define_schema!(Records, Key, Vec<u8>, DEFAULT_COLUMN_FAMILY_NAME);

impl KeyCodec<Records> for Key {
    fn encode_key(&self) -> Result<Vec<u8>> {
        let mut key = vec![self.0];
        key.extend(self.1.to_be_bytes());
        Ok(key)
    }

    fn decode_key(bytes: &[u8]) -> Result<Self> {
        ensure!(bytes.len() == 9, "bad journal key");
        Ok(Self(bytes[0], u64::from_be_bytes(bytes[1..].try_into()?)))
    }
}

impl ValueCodec<Records> for Vec<u8> {
    fn encode_value(&self) -> Result<Vec<u8>> {
        Ok(self.clone())
    }

    fn decode_value(bytes: &[u8]) -> Result<Self> {
        Ok(bytes.to_vec())
    }
}

#[derive(Serialize, Deserialize)]
struct Sends {
    sent: Vec<Signal>,
    echoed: Option<BlockData>,
}

pub(crate) struct Journal {
    db: DB,
    pub(super) genesis: Arc<QuorumCert>,
}

impl Journal {
    pub(crate) fn open(
        dir: &Path,
        author: Author,
        epoch: &EpochState,
        interval: u64,
        ledger: &dyn DbReader,
        window: Option<u64>,
    ) -> Result<(Arc<Self>, RecoveryData)> {
        let latest = ledger.get_latest_ledger_info()?;
        let fresh = latest.ledger_info().ends_epoch();
        let previous = if fresh {
            latest.clone()
        } else {
            ensure!(
                latest.ledger_info().epoch() == epoch.epoch,
                "wrong restart epoch"
            );
            latest.verify_signatures(&epoch.verifier)?;
            ledger
                .get_epoch_ending_ledger_infos(
                    epoch.epoch.checked_sub(1).context("epoch zero")?,
                    epoch.epoch,
                )?
                .ledger_info_with_sigs
                .pop()
                .context("missing epoch boundary")?
        };
        ensure!(
            previous.ledger_info().next_epoch_state() == Some(epoch),
            "wrong validator set"
        );
        let genesis_block = Block::make_genesis_block_from_ledger_info(previous.ledger_info());
        let genesis = QuorumCert::certificate_for_genesis_from_ledger_info(
            previous.ledger_info(),
            genesis_block.id(),
        );
        let header = bcs::to_bytes(&(1u32, author, epoch, genesis_block.id(), interval))?;
        let name = format!("simple-it-{}-{}", epoch.epoch, author);
        let db = Self::open_db(dir, &name, &header, fresh)?;
        let journal = Arc::new(Self {
            db,
            genesis: Arc::new(genesis),
        });
        let mut blocks = vec![];
        let mut descriptors = vec![];
        if !fresh {
            let tip = latest.commit_info();
            let (mut height, mut block) = journal
                .ordered(tip.round())?
                .context("missing durable commit")?;
            ensure!(
                height > 0 && block.id() == tip.id() && block.epoch() == epoch.epoch,
                "journal/ledger mismatch"
            );
            let descriptor = super::descriptor(&block, epoch.verifier.len());
            ensure!(
                descriptor.certified_block().match_ordered_only(tip),
                "inconsistent commit metadata"
            );
            descriptors.push(descriptor);
            let start = window.map_or(tip.round(), |w| {
                crate::util::calculate_window_start_round(tip.round(), w)
            });
            loop {
                let parent = block.quorum_cert().certified_block().round();
                let id = block.parent_id();
                ensure!(parent < block.round(), "nondecreasing ancestor");
                blocks.push(block);
                if parent < start {
                    break;
                }
                if parent == 0 {
                    ensure!(
                        height == 1 && id == genesis_block.id(),
                        "wrong genesis link"
                    );
                    blocks.push(genesis_block);
                    break;
                }
                let (h, b) = journal
                    .ordered(parent)?
                    .context("missing execution window")?;
                ensure!(
                    h.checked_add(1) == Some(height) && b.id() == id,
                    "broken execution window"
                );
                (height, block) = (h, b);
            }
            blocks.reverse();
        }
        let metadata: RootMetadata = ledger
            .get_accumulator_summary(latest.ledger_info().version())?
            .into();
        ensure!(
            metadata.accu_hash == latest.commit_info().executed_state_id()
                && metadata.version() == latest.ledger_info().version(),
            "wrong execution accumulator"
        );
        let recovery = RecoveryData::new(
            None,
            LedgerRecoveryData::new(latest),
            blocks,
            metadata,
            descriptors,
            None,
            true,
            window,
        )?;
        Ok((journal, recovery))
    }

    fn open_db(dir: &Path, name: &str, header: &[u8], fresh: bool) -> Result<DB> {
        let marker = dir.join(format!("{name}.started"));
        let path = dir.join(format!("{name}.journal"));
        let initialize = !marker.try_exists()?;
        if initialize {
            ensure!(
                fresh && !path.try_exists()?,
                "refusing to recreate missing journal marker"
            );
            std::fs::File::create_new(&marker)?.sync_all()?;
            std::fs::File::open(dir)?.sync_all()?;
        }
        let mut options = Options::default();
        options.create_if_missing(initialize);
        options.set_paranoid_checks(true);
        let db = DB::open(path, "simple_it", vec![DEFAULT_COLUMN_FAMILY_NAME], options)?;
        if initialize {
            db.put::<Records>(&Key(HEADER, 0), &header.to_vec())?;
            std::fs::File::open(dir)?.sync_all()?;
        }
        ensure!(
            db.get::<Records>(&Key(HEADER, 0))?.as_deref() == Some(header),
            "missing or incompatible journal"
        );
        Ok(db)
    }

    pub(super) fn read<T: DeserializeOwned>(&self, kind: u8, round: u64) -> Result<Option<T>> {
        self.db
            .get::<Records>(&Key(kind, round))?
            .map(|v| Ok(bcs::from_bytes(&v)?))
            .transpose()
    }

    pub(super) fn put<T: Serialize>(&self, kind: u8, round: u64, value: &T) -> Result<()> {
        Ok(self
            .db
            .put::<Records>(&Key(kind, round), &bcs::to_bytes(value)?)?)
    }

    pub(super) fn save_send(&self, round: u64, slot: &Slot) -> Result<()> {
        let sent = slot.state.sent.clone();
        if let Some(old) = self.read::<Sends>(SEND, round)? {
            ensure!(
                sent.starts_with(&old.sent),
                "attempt to replace a durable vote"
            );
        }
        let echoed = sent
            .iter()
            .find_map(|s| match s {
                Signal::Echo(id) => Some(id),
                _ => None,
            })
            .map(|id| {
                slot.data
                    .get(id)
                    .map(|b| b.block_data().clone())
                    .context("missing echo body")
            })
            .transpose()?;
        self.put(SEND, round, &Sends { sent, echoed })
    }

    pub(super) fn restore(
        &self,
        start: u64,
        author: Author,
        epoch: u64,
        f: usize,
    ) -> Result<BTreeMap<u64, Slot>> {
        let mut iter = self.db.iter::<Records>()?;
        iter.seek(&Key(SEND, start))?;
        let mut slots = BTreeMap::new();
        for item in iter {
            let (Key(kind, r), bytes) = item?;
            if kind != SEND {
                break;
            }
            let Sends { sent, echoed } = bcs::from_bytes(&bytes)?;
            let mut slot = Slot::default();
            if let Some(data) = echoed {
                let block = Block::for_reliable_broadcast(data);
                ensure!(
                    block.epoch() == epoch
                        && block.round() == r
                        && sent.contains(&Signal::Echo(block.id())),
                    "wrong echo body"
                );
                slot.proposed = block.author() == Some(author);
                slot.data.insert(block.id(), block);
            }
            for s in sent {
                if let Signal::Echo(id) = s {
                    ensure!(slot.data.contains_key(&id), "echo body missing");
                }
                slot.state.restore(s, author, f)?;
            }
            slots.insert(r, slot);
        }
        Ok(slots)
    }

    pub(super) fn ordered(&self, r: u64) -> Result<Option<(u64, Block)>> {
        self.read::<(u64, BlockData)>(ORDER, r)?
            .map(|(h, b)| {
                ensure!(b.round() == r, "wrong stored round");
                Ok((h, Block::for_reliable_broadcast(b)))
            })
            .transpose()
    }

    pub(super) fn save_path<'a>(
        &self,
        height: u64,
        path: impl Iterator<Item = &'a Block>,
    ) -> Result<()> {
        let mut batch = SchemaBatch::new();
        for (offset, block) in path.enumerate() {
            let h = height
                .checked_add(offset as u64 + 1)
                .context("height overflow")?;
            if let Some((prior, old)) = self.ordered(block.round())? {
                ensure!(
                    prior == h && old.id() == block.id(),
                    "conflicting durable order"
                );
            }
            batch.put::<Records>(
                &Key(ORDER, block.round()),
                &bcs::to_bytes(&(h, block.block_data()))?,
            )?;
        }
        Ok(self.db.write_schemas(batch)?)
    }

    pub(super) fn proof(&self, proof: &LedgerInfoWithSignatures) -> Result<()> {
        self.put(PROOF, proof.commit_info().round(), proof)
    }

    pub(super) fn segment(&self, after: u64, through: u64, budget: usize) -> Result<Option<Body>> {
        let mut iter = self.db.iter::<Records>()?;
        iter.seek(&Key(ORDER, after.checked_add(1).context("round overflow")?))?;
        let mut bytes = 0usize;
        let mut chain = vec![];
        let mut end = None;
        let mut parent = after;
        for item in iter.take(HISTORY) {
            let (Key(kind, r), value) = item?;
            if kind != ORDER || r > through {
                break;
            }
            bytes = bytes.saturating_add(value.len());
            if bytes > budget && end.is_some() || bytes > 30 * 1024 * 1024 {
                break;
            }
            let (_, data): (u64, BlockData) = bcs::from_bytes(&value)?;
            if data.round() != r || data.quorum_cert().certified_block().round() != parent {
                break;
            }
            parent = r;
            chain.push(data);
            if let Some(proof) = self.read::<LedgerInfoWithSignatures>(PROOF, r)? {
                end = Some((chain.len(), proof));
            }
        }
        Ok(end.map(|(len, proof)| {
            chain.truncate(len);
            Body::History(chain, Box::new(proof))
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refuses_an_unjournaled_restart_or_changed_identity() {
        let dir = tempfile::tempdir().unwrap();
        let open = |header: &[u8], fresh| Journal::open_db(dir.path(), "test", header, fresh);
        assert!(open(b"alice", false).is_err());
        drop(open(b"alice", true).unwrap());
        assert!(open(b"bob", false).is_err());
        drop(open(b"alice", false).unwrap());
        std::fs::remove_dir_all(dir.path().join("test.journal")).unwrap();
        assert!(open(b"alice", true).is_err());
    }
}

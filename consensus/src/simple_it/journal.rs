// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Local Simple-IT write-ahead records. SchemaDB uses synchronous WAL writes.
//! A lock must reach storage before its packet reaches the network. The
//! committed execution database, never a journal cursor, selects the root.
mod prefix;
pub(crate) use prefix::{Link, Point};
pub(crate) mod witness;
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
const PENDING: u8 = 6;
pub(super) const LEDGER: u8 = 7;
const SYNC: u8 = 8;
const STAGED: u8 = 9;
// 10 is the independent witness cursor.
const HEIGHT: u8 = 11;
const FLOOR: u8 = 12;
// Small, atomically maintained indexes let the actor answer probes and
// range requests without decoding large certificates or echoed payloads.
const CERTIFIED: u8 = 14;
const SIGNALS: u8 = 15;
const PRUNE_STEP: u64 = 128;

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
    fence: Option<witness::Fence>,
    retain: Option<u64>,
    // Serialize the discard boundary with writers that could recreate a row.
    floor: aptos_infallible::Mutex<(u64, u64)>,
    interval: u64,
    pub(super) keys: Arc<checkpoint::Keys>,
    pub(super) auth: Option<auth::Auth>,
    pub(super) wake: tokio::sync::Notify,
    pub(super) paused: std::sync::atomic::AtomicBool,
    pub(super) genesis: Arc<QuorumCert>,
}

impl Journal {
    #[cfg(test)]
    pub(super) fn test(dir: &Path) -> Self {
        let db = Journal::open_db(dir, "test", b"key", true).unwrap();
        Journal {
            fence: None,
            retain: None,
            floor: aptos_infallible::Mutex::new(Self::read_floor(&db).unwrap()),
            db,
            genesis: Arc::new(QuorumCert::certificate_for_genesis_from_ledger_info(
                &LedgerInfo::mock_genesis(None),
                HashValue::zero(),
            )),
            auth: None,
            interval: 1,
            keys: Arc::new(
                checkpoint::Keys::load(None, Author::ONE, &EpochState::empty()).unwrap(),
            ),
            wake: tokio::sync::Notify::new(),
            paused: std::sync::atomic::AtomicBool::new(false),
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn open(
        dir: &Path,
        config: &ConsensusConfig,
        witness: Option<&Arc<Witness>>,
        required: Option<HashValue>,
        author: Author,
        epoch: &EpochState,
        interval: u64,
        ledger: &dyn DbReader,
        onchain: &OnChainConsensusConfig,
        execution: &dyn crate::pipeline::execution_client::TExecutionClient,
    ) -> Result<(Arc<Self>, RecoveryData)> {
        let window = onchain.window_size();
        let keys_dir = config.simple_it_key_dir.as_deref();
        let mut latest = ledger.get_latest_ledger_info()?;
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
        let keys = Arc::new(checkpoint::Keys::load(keys_dir, author, epoch)?);
        let auth = match (keys_dir, keys.registry.as_ref()) {
            (Some(dir), Some(registry)) => Some(auth::Auth::load(
                dir,
                author,
                epoch,
                genesis_block.id(),
                interval,
                registry,
            )?),
            (None, None) => None,
            _ => anyhow::bail!("inconsistent Simple-IT key configuration"),
        };
        ensure!(
            auth.is_some() == witness.is_some(),
            "pinned keys require a separate witness"
        );
        if let Some(expected) = required {
            ensure!(
                auth.as_ref().is_some_and(|a| a.commitment == expected),
                "unapproved Simple-IT key registry"
            );
        }
        let header = bcs::to_bytes(&(
            8u32,
            onchain,
            author,
            epoch,
            genesis_block.id(),
            interval,
            &keys.registry,
            auth.as_ref().map(|a| a.domain),
        ))?;
        let name = format!("simple-it-{}-{}", epoch.epoch, author);
        let db = Self::open_db(dir, &name, &header, fresh)?;
        let fence = witness
            .map(|w| w.bind(&db, epoch.epoch, &header, fresh))
            .transpose()?;
        let (height_floor, round_floor) = Self::read_floor(&db)?;
        ensure!(
            round_floor == 0 || (!fresh && latest.commit_info().round() > round_floor),
            "ledger behind retained history"
        );
        let journal = Arc::new(Self {
            floor: aptos_infallible::Mutex::new((height_floor, round_floor)),
            retain: config.simple_it_history_blocks.map(|n| {
                n.max(4 * HISTORY as u64)
                    .max(window.unwrap_or_default().saturating_add(1))
            }),
            fence,
            db,
            interval,
            keys,
            auth,
            wake: tokio::sync::Notify::new(),
            paused: std::sync::atomic::AtomicBool::new(false),
            genesis: Arc::new(genesis),
        });
        // A partial transfer can stop at a compact link with no executable
        // body. Finish only the original, reauthenticated transfer before
        // constructing a tree. An unrelated local tip must stop startup.
        if !fresh {
            if let Some((target, len)) = journal.read::<(LedgerInfo, u64)>(SYNC, 0)? {
                let tip = latest.ledger_info();
                if tip.round() < target.round() && !journal.has_window(tip.round(), window)? {
                    let proof = journal.verified_plan(epoch, &target)?;
                    let e = journal.entry(tip.round())?;
                    ensure!(
                        e.link.id == tip.consensus_block_id()
                            && e.link.timestamp == tip.timestamp_usecs()
                            && tip.version() < target.version()
                            && ledger.get_accumulator_root_hash(tip.version())?
                                == tip.transaction_accumulator_hash(),
                        "inconsistent partial transfer"
                    );
                    journal.check_suffix(&target, len, tip.commit_info())?;
                    execution.sync_to_target(proof).await?;
                    latest = ledger.get_latest_ledger_info()?;
                    ensure!(latest.ledger_info() == &target, "incomplete restart sync");
                    latest.verify_signatures(&epoch.verifier)?;
                }
            }
        }
        let mut blocks = vec![];
        let mut descriptors = vec![];
        if !fresh {
            let tip = latest.commit_info();
            let (mut height, mut block) = journal
                .ordered(tip.round())?
                .context("missing durable commit")?;
            ensure!(
                height > height_floor && block.id() == tip.id() && block.epoch() == epoch.epoch,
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
        journal.recover_sync(ledger, epoch, (!fresh).then_some(latest.ledger_info()))?;
        if !fresh {
            // A crash may separate AptosDB commit from outbox publication.
            // Only the exact committed proof may release staged statements.
            journal.finish_execution(&latest)?;
        }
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

    // A partially installed tip can have a body while its own window
    // still straddles the compact prefix of the saved target.
    fn has_window(&self, tip: u64, window: Option<u64>) -> Result<bool> {
        let start = window.map_or(tip, |w| crate::util::calculate_window_start_round(tip, w));
        let mut r = tip;
        while r > 0 && r >= start {
            if self.db.get::<Records>(&Key(ORDER, r))?.is_none() {
                return Ok(false);
            }
            r = self.entry(r)?.parent.0;
        }
        Ok(true)
    }

    fn read_floor(db: &DB) -> Result<(u64, u64)> {
        let Some(value) = db.get::<Records>(&Key(FLOOR, 0))? else {
            return Ok((0, 0));
        };
        let (h, r) = bcs::from_bytes(&value)?;
        ensure!(h > 0 && r >= h, "invalid journal floor");
        Ok((h, r))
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
        let floor = self.floor.lock();
        if matches!(kind, CHECKPOINT | PROOF) && round <= floor.1 {
            return Ok(());
        }
        let bytes = bcs::to_bytes(value)?;
        if kind == CHECKPOINT {
            let mut batch = SchemaBatch::new();
            batch.put::<Records>(&Key(CERTIFIED, round), &vec![])?;
            batch.put::<Records>(&Key(kind, round), &bytes)?;
            return Ok(self.db.write_schemas(batch)?);
        }
        Ok(self.db.put::<Records>(&Key(kind, round), &bytes)?)
    }

    fn publish<T: Serialize>(&self, batch: SchemaBatch, statement: &T) -> Result<()> {
        if let Some(fence) = &self.fence {
            fence.write(&self.db, batch, statement)
        } else {
            Ok(self.db.write_schemas(batch)?)
        }
    }

    pub(super) fn save_send(&self, round: u64, slot: &Slot) -> Result<()> {
        let floor = self.floor.lock();
        ensure!(round > floor.1, "cannot vote below the journal floor");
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
        let mut batch = SchemaBatch::new();
        let sends = Sends { sent, echoed };
        batch.put::<Records>(&Key(SEND, round), &bcs::to_bytes(&sends)?)?;
        batch.put::<Records>(&Key(SIGNALS, round), &bcs::to_bytes(&sends.sent)?)?;
        self.publish(batch, &(SEND, round, &sends.sent))
    }

    pub(super) fn signals(&self, r: u64) -> Result<Option<Vec<Signal>>> {
        self.read(SIGNALS, r)
    }

    pub(super) fn replay(&self, r: u64) -> Result<Option<(Vec<Signal>, Option<BlockData>)>> {
        Ok(self.read::<Sends>(SEND, r)?.map(|v| (v.sent, v.echoed)))
    }

    pub(super) fn restore(
        &self,
        start: u64,
        author: Author,
        epoch: u64,
        verifier: &aptos_types::validator_verifier::ValidatorVerifier,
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
                if let Some(reply) = slot.state.restore(s, author, verifier)? {
                    slot.restored_relays.push(reply);
                }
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
        self.save_compact(height, &[], path)
    }

    // A single serialized execution pipeline stages checkpoints until
    // the proof covering the whole prefix is visible in AptosDB. Neither
    // workers nor collectors can see STAGED as an executed statement.
    pub(crate) fn stage_execution(&self, li: &LedgerInfo, target: &LedgerInfo) -> Result<()> {
        let r = li.round();
        let (h, block) = self.ordered(r)?.context("missing executed block")?;
        ensure!(
            block.id() == li.consensus_block_id()
                && block.epoch() == li.epoch()
                && li.epoch() == target.epoch()
                && li.version() <= target.version()
                && (r < target.round() || li == target),
            "unexpected executed block or commit proof"
        );
        if !h.is_multiple_of(self.interval) && !li.ends_epoch() {
            return Ok(());
        }
        if let Some(old) = self.read::<LedgerInfo>(LEDGER, r)? {
            ensure!(old == *li, "refusing to sign a different executed ledger");
            return Ok(());
        }
        let mut jobs = self
            .read::<(LedgerInfo, Vec<LedgerInfo>)>(STAGED, 0)?
            .filter(|(tip, _)| tip == target)
            .map(|(_, jobs)| jobs)
            .unwrap_or_default();
        if let Some(prior) = jobs.iter().find(|job| job.round() == r) {
            ensure!(prior == li, "conflicting staged statement");
            return Ok(());
        }
        jobs.push(li.clone());
        self.put(STAGED, 0, &(target, jobs))
    }

    pub(crate) fn finish_execution(&self, proof: &LedgerInfoWithSignatures) -> Result<()> {
        let tip = proof.ledger_info();
        let mut batch = SchemaBatch::new();
        batch.put::<Records>(&Key(PROOF, tip.round()), &bcs::to_bytes(proof)?)?;
        let mut scheduled = 0;
        if let Some((target, jobs)) = self.read::<(LedgerInfo, Vec<LedgerInfo>)>(STAGED, 0)? {
            // On restart, an uncommitted prefix may be ahead of the real
            // ledger. Discard its speculative work. Replay will stage it again.
            if target == *tip {
                for li in jobs {
                    let r = li.round();
                    if let Some(old) = self.read::<LedgerInfo>(LEDGER, r)? {
                        ensure!(old == li, "conflicting executed checkpoint");
                        continue;
                    }
                    let bytes = bcs::to_bytes(&li)?;
                    batch.put::<Records>(&Key(LEDGER, r), &bytes)?;
                    batch.put::<Records>(&Key(PENDING, r), &bytes)?;
                    scheduled += 1;
                }
            }
            batch.delete::<Records>(&Key(STAGED, 0))?;
        }
        if scheduled > 0 {
            self.publish(batch, &(LEDGER, tip))?;
        } else {
            self.db.write_schemas(batch)?;
        }
        for _ in 0..scheduled {
            count("scheduled");
        }
        if scheduled > 0 {
            self.wake.notify_one();
        }
        self.prune(tip, PRUNE_STEP)
    }

    // The serialized commit pipeline (or verified state sync) has already
    // made this tip durable in AptosDB. Retire a prefix in a single witnessed
    // batch. A slow signer postpones pruning, never loses its outbox entry.
    fn prune(&self, tip: &LedgerInfo, step: u64) -> Result<()> {
        let Some(keep) = self.retain else {
            return Ok(());
        };
        let mut floor = self.floor.lock();
        let Some(cut) = floor.0.checked_add(step) else {
            return Ok(());
        };
        if tip.round().saturating_sub(floor.1) < keep.saturating_add(step) {
            return Ok(());
        }
        let (height, block) = self
            .ordered(tip.round())?
            .context("missing pruning anchor")?;
        ensure!(
            block.id() == tip.consensus_block_id() && block.epoch() == tip.epoch(),
            "wrong pruning anchor"
        );
        if height.saturating_sub(cut) < keep {
            return Ok(());
        }
        let through = self
            .read::<u64>(HEIGHT, cut)?
            .context("missing pruning boundary")?;
        ensure!(
            through > floor.1 && through < tip.round() && self.point(through)?.height == cut,
            "invalid pruning boundary"
        );
        if self
            .pending(1)?
            .first()
            .is_some_and(|li| li.round() <= through)
        {
            count("prune_pending");
            return Ok(());
        }
        let mut batch = SchemaBatch::new();
        for kind in [
            SEND,
            ORDER,
            PROOF,
            CHECKPOINT,
            SHARE,
            LEDGER,
            HEIGHT,
            prefix::LINK,
            CERTIFIED,
            SIGNALS,
        ] {
            let end = if kind == HEIGHT {
                cut
            } else if kind == prefix::LINK {
                through - 1
            } else {
                through
            };
            let mut rows = self.db.iter::<Records>()?;
            rows.seek(&Key(kind, 0))?;
            for row in rows {
                let (key, _) = row?;
                if key.0 != kind || key.1 > end {
                    break;
                }
                batch.delete::<Records>(&key)?;
            }
        }
        let next = (cut, through);
        batch.put::<Records>(&Key(FLOOR, 0), &bcs::to_bytes(&next)?)?;
        self.publish(batch, &(FLOOR, next, tip))?;
        *floor = next;
        count("pruned_prefix");
        Ok(())
    }

    // This record is written only after the verified SLH checkpoint and
    // its full ordered ancestry are durable, before invoking state sync.
    pub(super) fn prepare_sync(&self, target: &LedgerInfo, count: u64) -> Result<()> {
        ensure!(
            count > 0 && count <= super::rules::MAX_SYNC_BLOCKS,
            "invalid sync range"
        );
        ensure!(!target.ends_epoch(), "cannot fast sync an epoch boundary");
        ensure!(
            self.db.get::<Records>(&Key(SYNC, 0))?.is_none(),
            "outstanding sync intent"
        );
        let mut batch = SchemaBatch::new();
        batch.put::<Records>(&Key(SYNC, 0), &bcs::to_bytes(&(target, count))?)?;
        self.publish(batch, &(SYNC, target, count))
    }

    // On the live path, missing or changed intent must keep the actor in
    // recovery. Only cold startup can legitimately have no plan.
    pub(crate) fn complete_sync(&self, db: &dyn DbReader, latest: &LedgerInfo) -> Result<()> {
        let (target, len) = self
            .read::<(LedgerInfo, u64)>(SYNC, 0)?
            .context("missing live sync intent")?;
        ensure!(target == *latest, "unexpected live sync target");
        self.publish_sync_prefix(db, latest, len)
    }

    // Startup has already verified the committed ledger and accumulator.
    // Verify the original anchor again before releasing jobs for its prefix.
    fn recover_sync(
        &self,
        db: &dyn DbReader,
        epoch: &EpochState,
        latest: Option<&LedgerInfo>,
    ) -> Result<()> {
        let Some((target, len)) = self.read::<(LedgerInfo, u64)>(SYNC, 0)? else {
            return Ok(());
        };
        self.verified_plan(epoch, &target)?;
        self.reconcile_sync(db, latest, &target, len)?;
        count("state_sync_intent_reconciled");
        Ok(())
    }

    fn verified_plan(
        &self,
        epoch: &EpochState,
        target: &LedgerInfo,
    ) -> Result<LedgerInfoWithSignatures> {
        let proof = self
            .read::<LedgerInfoWithSignatures>(PROOF, target.round())?
            .context("missing saved sync proof")?;
        ensure!(
            proof.ledger_info() == target && target.epoch() == epoch.epoch,
            "wrong saved sync proof"
        );
        proof.verify_signatures(&epoch.verifier)?;
        let cert = self
            .read::<checkpoint::Certificate>(CHECKPOINT, target.round())?
            .context("missing saved sync certificate")?;
        ensure!(
            cert.point == self.point(target.round())?,
            "wrong saved commitment"
        );
        cert.verify(
            target,
            epoch,
            self.genesis.certified_block().id(),
            &self.keys,
        )?;
        Ok(proof)
    }

    fn check_suffix(
        &self,
        target: &LedgerInfo,
        len: u64,
        tip: &BlockInfo,
    ) -> Result<(u64, u64, u64)> {
        ensure!(
            !target.ends_epoch() && (1..=rules::MAX_SYNC_BLOCKS).contains(&len),
            "invalid saved sync range"
        );
        let (height, _) = self
            .ordered(target.round())?
            .context("missing saved sync tip")?;
        let base = height
            .checked_sub(len)
            .context("invalid saved sync height")?;
        let mut round = target.round();
        let mut id = target.consensus_block_id();
        let mut h = height;
        // Prove the local tip lies on the saved chain, including the case
        // where no block transferred. Rounds may have gaps.
        while round > tip.round() {
            ensure!(h > base, "committed ledger behind sync base");
            let e = self.entry(round)?;
            ensure!(
                e.point.height == h
                    && e.link.id == id
                    && self.point(e.parent.0)?.extend(e.link)? == e.point,
                "broken saved sync chain"
            );
            (round, id) = e.parent;
            h -= 1;
        }
        ensure!(
            round == tip.round() && id == tip.id(),
            "committed tip outside sync ancestry"
        );
        Ok((base, h, height))
    }

    fn reconcile_sync(
        &self,
        db: &dyn DbReader,
        latest: Option<&LedgerInfo>,
        target: &LedgerInfo,
        len: u64,
    ) -> Result<()> {
        let tip = latest.map_or(self.genesis.certified_block(), LedgerInfo::commit_info);
        let (base, h, height) = self.check_suffix(target, len, tip)?;
        let round = tip.round();
        if let Some(li) = latest {
            let (at, _) = self
                .ordered(round)?
                .context("missing committed sync ancestor")?;
            ensure!(
                at == h
                    && li.epoch() == target.epoch()
                    && (if h == height {
                        li == target
                    } else {
                        li.version() < target.version()
                    }),
                "wrong committed sync prefix"
            );
        } else {
            ensure!(h == 0, "unexpected genesis during sync");
        }
        if h == base {
            // No new commit. The ordinary repair loop can request a fresh
            // segment. Do not publish any of the speculative suffix.
            let mut batch = SchemaBatch::new();
            batch.delete::<Records>(&Key(SYNC, 0))?;
            return self.publish(batch, &(SYNC, target, 0u64));
        }
        self.publish_sync_prefix(db, latest.context("missing committed prefix")?, h - base)
    }

    fn publish_sync_prefix(&self, db: &dyn DbReader, target: &LedgerInfo, len: u64) -> Result<()> {
        ensure!(
            !target.ends_epoch() && (1..=rules::MAX_SYNC_BLOCKS).contains(&len),
            "invalid checkpoint repair range"
        );
        let (_, end, event) = db.get_block_info_by_version(target.version())?;
        ensure!(
            end == target.version()
                && event.hash()? == target.consensus_block_id()
                && db.get_accumulator_root_hash(end)? == target.transaction_accumulator_hash(),
            "state sync ledger does not match certified tip"
        );
        let mut r = target.round();
        let mut expected = target.consensus_block_id();
        let (height, _) = self.ordered(r)?.context("missing sync tip")?;
        let base = height.checked_sub(len).context("invalid sync height")?;
        let boundaries = height / self.interval - base / self.interval;
        let mut existing = 0u64;
        let mut batch = SchemaBatch::new();
        let mut scheduled = 0;
        // Derive a checkpoint only from the exact block and the committed
        // accumulator at its final version. Validate every boundary before
        // atomically publishing any newly scheduled work.
        for distance in 0..len {
            let e = self.entry(r)?;
            let h = e.point.height;
            let b = e.link;
            ensure!(
                b.id == expected && h == height - distance,
                "sync ancestry changed"
            );
            if h.is_multiple_of(self.interval) {
                let global = event
                    .height()
                    .checked_sub(distance)
                    .context("invalid block height")?;
                let (_, v, meta) = db.get_block_info_by_height(global)?;
                ensure!(
                    meta.height() == global
                        && meta.round() == r
                        && meta.epoch() == target.epoch()
                        && meta.hash()? == b.id
                        && meta.proposed_time() == b.timestamp
                        && v <= target.version(),
                    "synced checkpoint metadata mismatch"
                );
                let li = LedgerInfo::new(
                    b.info(target.epoch(), db.get_accumulator_root_hash(v)?, v),
                    HashValue::zero(),
                );
                ensure!(
                    distance != 0 || &li == target,
                    "checkpoint reconstruction mismatch"
                );
                if let Some(old) = self.read::<LedgerInfo>(LEDGER, r)? {
                    ensure!(old == li, "refusing conflicting checkpoint");
                    existing += 1;
                } else {
                    let bytes = bcs::to_bytes(&li)?;
                    batch.put::<Records>(&Key(LEDGER, r), &bytes)?;
                    batch.put::<Records>(&Key(PENDING, r), &bytes)?;
                    scheduled += 1;
                }
            }
            (r, expected) = e.parent;
        }
        ensure!(
            existing + scheduled == boundaries,
            "incomplete sync checkpoint coverage"
        );
        // Retention is at least twice MAX_SYNC_BLOCKS. Pruning cannot
        // touch this range. Do fallible maintenance before consuming the
        // intent, so a retry can still authenticate the same target.
        ensure!(
            self.retain.is_none_or(|keep| keep > len),
            "sync exceeds retention"
        );
        self.prune(target, PRUNE_STEP)?;
        batch.delete::<Records>(&Key(SYNC, 0))?;
        self.publish(batch, &(SYNC, target))?;
        for _ in 0..boundaries {
            count("state_sync_checkpoint_expected");
        }
        for _ in 0..existing {
            count("state_sync_checkpoint_existing");
        }
        for _ in 0..scheduled {
            count("scheduled");
            count("state_sync_checkpoint_restored");
        }
        self.wake.notify_one();
        Ok(())
    }

    pub(super) fn pending(&self, limit: usize) -> Result<Vec<LedgerInfo>> {
        match &self.fence {
            Some(fence) => Ok(fence
                .published(&self.db, || self.read_jobs(limit))?
                .unwrap_or_default()),
            None => self.read_jobs(limit),
        }
    }

    fn read_jobs(&self, limit: usize) -> Result<Vec<LedgerInfo>> {
        let mut iter = self.db.iter::<Records>()?;
        iter.seek(&Key(PENDING, 0))?;
        let mut jobs = vec![];
        for item in iter.take(limit) {
            let (Key(kind, r), value) = item?;
            if kind != PENDING {
                break;
            }
            let li: LedgerInfo = bcs::from_bytes(&value)?;
            ensure!(li.round() == r, "mismatched checkpoint task");
            jobs.push(li);
        }
        Ok(jobs)
    }

    // A collector can crash after persisting its own share but before
    // getting any remote votes. Seed retries even when no peer resends.
    pub(super) fn unfinished_shares(
        &self,
        limit: usize,
        collect: impl Fn(u64) -> bool,
    ) -> Result<Vec<(u64, checkpoint::Share)>> {
        let mut iter = self.db.rev_iter::<Records>()?;
        iter.seek_for_prev(&Key(SHARE, u64::MAX))?;
        let mut shares = Vec::new();
        for item in iter.take(limit) {
            let (Key(kind, r), value) = item?;
            if kind != SHARE {
                break;
            }
            if collect(r) && self.db.get::<Records>(&Key(CHECKPOINT, r))?.is_none() {
                shares.push((r, bcs::from_bytes(&value)?));
            }
        }
        Ok(shares)
    }

    pub(super) fn complete(&self, r: u64, share: &checkpoint::Share) -> Result<()> {
        let mut batch = SchemaBatch::new();
        batch.put::<Records>(&Key(SHARE, r), &bcs::to_bytes(share)?)?;
        batch.delete::<Records>(&Key(PENDING, r))?;
        Ok(self.db.write_schemas(batch)?)
    }

    pub(super) fn proof(&self, proof: &LedgerInfoWithSignatures) -> Result<()> {
        self.put(PROOF, proof.commit_info().round(), proof)
    }

    // The optional suffix is a second, independently proven ordinary history
    // message. No new wire type or cross-message trust is required.
    pub(super) fn segments(&self, after: u64, through: u64, budget: usize) -> Result<Vec<Body>> {
        let mut iter = self.db.iter::<Records>()?;
        iter.seek(&Key(ORDER, after.checked_add(1).context("round overflow")?))?;
        let mut bytes = 0usize;
        let mut chain = vec![];
        let mut end = None;
        let mut anchored = None;
        let mut replay = None;
        let mut parent = after;
        for item in iter.take(HISTORY) {
            let (Key(kind, r), value) = item?;
            if kind != ORDER || r > through {
                break;
            }
            bytes = bytes.saturating_add(value.len());
            // Only stop at the soft budget when a usable reply exists.
            // A BLS proof alone cannot terminate a pinned history segment.
            let usable = if self.keys.registry.is_some() {
                anchored.is_some()
            } else {
                end.is_some()
            };
            if bytes > budget && usable || bytes > 30 * 1024 * 1024 {
                break;
            }
            let (_, data): (u64, BlockData) = bcs::from_bytes(&value)?;
            if data.round() != r || data.quorum_cert().certified_block().round() != parent {
                break;
            }
            parent = r;
            chain.push(data);
            if let Some(proof) = self.read::<LedgerInfoWithSignatures>(PROOF, r)? {
                if let Some(cert) = self.read::<checkpoint::Certificate>(CHECKPOINT, r)? {
                    anchored = Some((chain.len(), proof.clone(), Some(Box::new(cert))));
                }
                if chain.len() <= WINDOW as usize || replay.is_none() {
                    replay = Some((chain.len(), proof.clone(), None));
                }
                end = Some((chain.len(), proof, None));
            }
        }
        let pinned = self.keys.registry.is_some();
        let selected = if pinned {
            anchored
        } else if through.saturating_sub(after) >= 64 || chain.len() > WINDOW as usize {
            anchored.or(replay)
        } else {
            end.clone()
        };
        let Some((len, proof, cert)) = selected else {
            return Ok(vec![]);
        };
        let suffix = if !pinned && cert.is_some() {
            end.filter(|(last, _, _)| *last > len && *last - len <= WINDOW as usize)
        } else {
            None
        };
        chain.truncate(suffix.as_ref().map_or(len, |(last, _, _)| *last));
        let tail = chain.split_off(len);
        let mut replies = vec![Body::History(chain, Box::new(proof), cert)];
        if let Some((_, tip, _)) = suffix {
            replies.push(Body::History(tail, Box::new(tip), None));
        }
        Ok(replies)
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

    #[test]
    fn restart_preserves_send_locks_even_before_broadcast() {
        let dir = tempfile::tempdir().unwrap();
        let id = HashValue::random();
        let (signers, verifier) =
            aptos_types::validator_verifier::random_validator_verifier(4, None, true);
        let author = signers[0].author();
        {
            let j = Journal::test(dir.path());
            let mut slot = Slot::default();
            slot.state.safe = true;
            assert!(slot.state.record(Signal::Ready(id)));
            j.save_send(12, &slot).unwrap();
            assert!(slot.state.record(Signal::Commit));
            j.save_send(12, &slot).unwrap();
        }
        let j = Journal::test(dir.path());
        let mut slots = j.restore(1, author, 1, &verifier).unwrap();
        let state = &mut slots.get_mut(&12).unwrap().state;
        assert!(!state.safe && state.delivered.is_none());
        assert!(!state.record(Signal::Timeout));
        assert!(!state.record(Signal::Ready(HashValue::random())));
        assert_eq!(state.sent, vec![Signal::Ready(id), Signal::Commit]);
        let mut conflict = Slot::default();
        assert!(conflict.state.record(Signal::Timeout));
        assert!(j.save_send(12, &conflict).is_err());
        j.put(SEND, 13, &Sends {
            sent: vec![Signal::Timeout, Signal::Commit],
            echoed: None,
        })
        .unwrap();
        assert!(j.restore(1, author, 1, &verifier).is_err());
    }

    #[test]
    fn prefix_waits_for_exact_durable_commit_and_pinned_segment_uses_soft_budget() {
        use aptos_consensus_types::common::Payload;
        let dir = tempfile::tempdir().unwrap();
        let journal = Journal::test(dir.path());
        let mut parent = (*journal.genesis).clone();
        let mut chain = vec![];
        let mut ledgers = vec![];
        for r in [2, 5, 7] {
            let b = Block::for_reliable_broadcast(BlockData::new_proposal(
                Payload::empty(false),
                Author::ONE,
                vec![],
                r,
                r,
                parent,
            ));
            parent = super::super::descriptor(&b, 4);
            ledgers.push(LedgerInfo::new(
                b.gen_block_info(HashValue::random(), 100 * r, None),
                HashValue::zero(),
            ));
            chain.push(b);
        }
        journal.save_path(0, chain.iter()).unwrap();
        let proof = |i: usize| {
            LedgerInfoWithSignatures::new(ledgers[i].clone(), AggregateSignature::empty())
        };
        journal.stage_execution(&ledgers[1], &ledgers[2]).unwrap();
        drop(journal);
        let mut journal = Journal::test(dir.path());
        // AptosDB stayed on the old tip. No prefix statement is signable.
        journal.finish_execution(&proof(0)).unwrap();
        assert!(journal.pending(3).unwrap().is_empty());
        for li in &ledgers[1..] {
            journal.stage_execution(li, &ledgers[2]).unwrap();
        }
        assert!(journal.pending(3).unwrap().is_empty());
        journal.finish_execution(&proof(2)).unwrap();
        assert_eq!(journal.pending(3).unwrap(), ledgers[1..]);
        Arc::get_mut(&mut journal.keys).unwrap().registry = Some(BTreeMap::new());
        assert!(journal.segments(0, 7, 1).unwrap().is_empty());
        // The archive selects a boundary. Certificate validation is done by
        // the receiver and independently exercised by the checkpoint tests.
        journal
            .put(
                CHECKPOINT,
                7,
                &checkpoint::Certificate::test(ledgers[2].clone()),
            )
            .unwrap();
        let Some(Body::History(blocks, tip, Some(_))) = journal.segments(0, 7, 1).unwrap().pop()
        else {
            panic!("missing pinned boundary beyond soft budget");
        };
        assert_eq!(blocks.len(), 3);
        assert_eq!(*tip, proof(2));
    }

    struct SyncDb(Vec<LedgerInfo>);

    impl DbReader for SyncDb {
        fn get_block_info_by_version(
            &self,
            v: u64,
        ) -> aptos_storage_interface::Result<(u64, u64, aptos_types::account_config::NewBlockEvent)>
        {
            let i = self.0.iter().position(|li| li.version() == v).unwrap();
            self.get_block_info_by_height(i as u64 + 41)
        }

        fn get_block_info_by_height(
            &self,
            height: u64,
        ) -> aptos_storage_interface::Result<(u64, u64, aptos_types::account_config::NewBlockEvent)>
        {
            let li = &self.0[(height - 41) as usize];
            let event = aptos_types::account_config::NewBlockEvent::new(
                Author::from_bytes(li.consensus_block_id().as_ref()).unwrap(),
                li.epoch(),
                li.round(),
                height,
                vec![],
                Author::ONE,
                vec![],
                li.timestamp_usecs(),
            );
            Ok((li.version() - 1, li.version(), event))
        }

        fn get_accumulator_root_hash(
            &self,
            version: u64,
        ) -> aptos_storage_interface::Result<HashValue> {
            Ok(self
                .0
                .iter()
                .find(|li| li.version() == version)
                .unwrap()
                .transaction_accumulator_hash())
        }
    }

    #[test]
    fn direct_segment_is_bounded_by_ordered_height_with_skipped_rounds() {
        use aptos_consensus_types::common::Payload;
        let dir = tempfile::tempdir().unwrap();
        let source = Journal::test(dir.path());
        let mut parent = (*source.genesis).clone();
        let limit = HISTORY as u64;
        let mut chain = vec![];
        for h in 1..=limit + 128 {
            let r = h * 3;
            let block = Block::for_reliable_broadcast(BlockData::new_proposal(
                Payload::empty(false),
                Author::ONE,
                vec![],
                r,
                r,
                parent,
            ));
            parent = super::super::descriptor(&block, 4);
            chain.push(block);
        }
        source.save_path(0, chain.iter()).unwrap();
        // A higher committed anchor must not force a full-history reply.
        for h in [limit, limit + 128] {
            let b = &chain[h as usize - 1];
            let li = LedgerInfo::new(
                b.gen_block_info(HashValue::random(), h * 100, None),
                HashValue::zero(),
            );
            let mut cert = checkpoint::Certificate::test(li.clone());
            cert.point = source.point(b.round()).unwrap();
            source.put(CHECKPOINT, b.round(), &cert).unwrap();
            source
                .proof(&LedgerInfoWithSignatures::new(
                    li,
                    AggregateSignature::empty(),
                ))
                .unwrap();
        }
        let tip = 3 * (limit + 128);
        let mut after = 0;
        let mut point = source.point(0).unwrap();
        for end in [limit, limit + 128] {
            let Some(Body::Direct(links, blocks, proof, cert)) = source
                .direct(after, point.height * 100, tip, Some(6))
                .unwrap()
            else {
                panic!("missing bounded direct segment");
            };
            assert_eq!(proof.commit_info().round(), 3 * end);
            assert_eq!(blocks.len(), 2);
            assert!(links.len() + blocks.len() <= HISTORY);
            for link in links {
                point = point.extend(link).unwrap();
            }
            for data in blocks {
                point = point
                    .extend(Link::block(&Block::for_reliable_broadcast(data)))
                    .unwrap();
            }
            assert_eq!(point, cert.point);
            assert_eq!(point.height, end);
            after = 3 * end;
        }
        assert!(source.direct(after, 0, tip, Some(6)).unwrap().is_none());
        assert!(source
            .direct(0, 0, 3 * limit - 1, Some(6))
            .unwrap()
            .is_none());
    }

    #[test]
    fn compact_prefix_preserves_order_window_and_checkpoint_work() {
        use aptos_consensus_types::common::Payload;
        let from = tempfile::tempdir().unwrap();
        let to = tempfile::tempdir().unwrap();
        let source = Journal::test(from.path());
        let mut receiver = Journal::test(to.path());
        receiver.interval = 2;
        let mut parent = (*source.genesis).clone();
        let mut chain = vec![];
        let mut db = SyncDb(vec![]);
        for r in [2, 5, 7, 9, 10, 13] {
            let b = Block::for_reliable_broadcast(BlockData::new_proposal(
                Payload::empty(false),
                Author::ONE,
                vec![],
                r,
                r,
                parent,
            ));
            parent = super::super::descriptor(&b, 4);
            db.0.push(LedgerInfo::new(
                b.gen_block_info(HashValue::random(), 10000 * r, None),
                HashValue::zero(),
            ));
            chain.push(b);
        }
        source.save_path(0, chain.iter()).unwrap();
        let target = &db.0[5];
        let cert = checkpoint::Certificate::test(target.clone());
        source.put(CHECKPOINT, 13, &cert).unwrap();
        assert_eq!(source.anchor(13).unwrap(), None);
        source
            .proof(&LedgerInfoWithSignatures::new(
                target.clone(),
                AggregateSignature::empty(),
            ))
            .unwrap();
        assert_eq!(source.anchor(12).unwrap(), None);
        assert_eq!(source.anchor(13).unwrap(), Some(13));
        assert!(source.direct(0, 129999, 13, Some(5)).unwrap().is_none());
        let Some(Body::Direct(links, blocks, _, _)) = source.direct(0, 0, 13, Some(5)).unwrap()
        else {
            panic!("missing direct history");
        };
        assert_eq!((links.len(), blocks.len()), (3, 3));
        let full = blocks
            .into_iter()
            .map(Block::for_reliable_broadcast)
            .collect::<Vec<_>>();
        assert!(receiver.save_compact(0, &links[..2], full.iter()).is_err());
        assert!(receiver.point(2).is_err());
        receiver.save_compact(0, &links, full.iter()).unwrap();
        for r in [2, 5, 7, 9, 10, 13] {
            assert_eq!(receiver.point(r).unwrap(), source.point(r).unwrap());
        }
        assert!(!receiver.has_window(7, Some(5)).unwrap());
        assert!(!receiver.has_window(10, Some(5)).unwrap());
        assert!(receiver.has_window(13, Some(5)).unwrap());
        let first = links[0];
        for altered in [
            Link {
                timestamp: first.timestamp + 1,
                ..first
            },
            Link {
                id: HashValue::random(),
                ..first
            },
            Link {
                round: first.round + 1,
                ..first
            },
        ] {
            let mut bad = links.clone();
            bad[0] = altered;
            assert_ne!(
                receiver.point(0).unwrap().extend(altered).unwrap(),
                source.point(2).unwrap()
            );
            assert!(receiver.save_compact(0, &bad, full.iter()).is_err());
        }
        receiver.prepare_sync(target, 6).unwrap();
        receiver
            .check_suffix(target, 6, db.0[2].commit_info())
            .unwrap();
        receiver.complete_sync(&db, target).unwrap();
        assert_eq!(receiver.pending(6).unwrap(), vec![
            db.0[1].clone(),
            db.0[3].clone(),
            db.0[5].clone()
        ]);
        source.db.delete::<Records>(&Key(prefix::LINK, 5)).unwrap();
        assert!(source.direct(0, 0, 13, Some(5)).unwrap().is_none());
    }

    #[test]
    fn interrupted_sync_only_releases_committed_prefix() {
        use aptos_consensus_types::common::Payload;
        for committed in 0..=6 {
            let dir = tempfile::tempdir().unwrap();
            let mut j = Journal::test(dir.path());
            j.interval = 2;
            let mut parent = (*j.genesis).clone();
            let mut chain = vec![];
            let mut db = SyncDb(vec![]);
            for r in [2, 5, 7, 9, 10, 13] {
                let b = Block::for_reliable_broadcast(BlockData::new_proposal(
                    Payload::empty(false),
                    Author::ONE,
                    vec![],
                    r,
                    r,
                    parent,
                ));
                parent = super::super::descriptor(&b, 4);
                db.0.push(LedgerInfo::new(
                    b.gen_block_info(HashValue::random(), 100 * r, None),
                    HashValue::zero(),
                ));
                chain.push(b);
            }
            let target = &db.0[5];
            j.save_path(0, chain.iter()).unwrap();
            assert!(j.complete_sync(&db, target).is_err());
            j.prepare_sync(target, 6).unwrap();
            assert!(j.prepare_sync(&db.0[3], 4).is_err());
            assert!(j.complete_sync(&db, &db.0[3]).is_err());
            // A normal pipeline commit can win the race with abort.
            if committed >= 2 {
                let li = &db.0[1];
                j.stage_execution(li, li).unwrap();
                j.finish_execution(&LedgerInfoWithSignatures::new(
                    li.clone(),
                    AggregateSignature::empty(),
                ))
                .unwrap();
            }
            drop(j);
            let mut j = Journal::test(dir.path());
            j.interval = 2;
            let latest = db.0[..committed].last();
            // No saved execution signature or checkpoint. Never schedule on
            // the strength of the intent alone.
            assert!(j.recover_sync(&db, &EpochState::empty(), latest).is_err());
            assert_eq!(j.pending(6).unwrap().len(), usize::from(committed >= 2));
            assert_eq!(
                j.read::<(LedgerInfo, u64)>(SYNC, 0).unwrap(),
                Some((target.clone(), 6))
            );
            // Exercise the post-verification reconciliation step separately.
            if committed > 0 {
                let wrong = LedgerInfo::new(
                    chain[committed - 1].gen_block_info(
                        HashValue::random(),
                        latest.unwrap().version(),
                        None,
                    ),
                    HashValue::zero(),
                );
                assert!(j.reconcile_sync(&db, Some(&wrong), target, 6).is_err());
            }
            j.reconcile_sync(&db, latest, target, 6).unwrap();
            let expected = db.0[..committed]
                .iter()
                .skip(1)
                .step_by(2)
                .cloned()
                .collect::<Vec<_>>();
            assert_eq!(j.pending(6).unwrap(), expected);
            assert!(j.read::<(LedgerInfo, u64)>(SYNC, 0).unwrap().is_none());
            if committed < 6 {
                j.prepare_sync(target, 6 - committed as u64).unwrap();
                j.complete_sync(&db, target).unwrap();
            }
            assert_eq!(j.pending(6).unwrap(), vec![
                db.0[1].clone(),
                db.0[3].clone(),
                db.0[5].clone()
            ]);
            assert!(j.complete_sync(&db, target).is_err());
            drop(j);
            let j = Journal::test(dir.path());
            j.recover_sync(&db, &EpochState::empty(), Some(target))
                .unwrap();
            assert_eq!(j.pending(6).unwrap().len(), 3);
        }
    }

    #[test]
    fn pruning_waits_for_pending_jobs_and_preserves_a_durable_vote_floor() {
        use aptos_consensus_types::common::Payload;
        let dir = tempfile::tempdir().unwrap();
        let mut j = Journal::test(dir.path());
        let mut parent = (*j.genesis).clone();
        let mut chain = vec![];
        for r in [2, 7, 9, 12] {
            let b = Block::for_reliable_broadcast(BlockData::new_proposal(
                Payload::empty(false),
                Author::ONE,
                vec![],
                r,
                r,
                parent,
            ));
            parent = super::super::descriptor(&b, 4);
            chain.push(b);
        }
        let ledger = |i: usize| {
            LedgerInfo::new(
                chain[i].gen_block_info(HashValue::random(), 100 * chain[i].round(), None),
                HashValue::zero(),
            )
        };
        j.save_path(0, chain.iter()).unwrap();
        let mut slot = Slot::default();
        assert!(slot.state.record(Signal::Timeout));
        for r in [1, 6, 8, 13] {
            j.save_send(r, &slot).unwrap();
        }
        let tip = ledger(3);
        let pending = ledger(1);
        j.stage_execution(&pending, &tip).unwrap();
        j.finish_execution(&LedgerInfoWithSignatures::new(
            tip.clone(),
            AggregateSignature::empty(),
        ))
        .unwrap();
        j.retain = Some(2);
        j.prune(&tip, 2).unwrap();
        assert!(j.replay(1).unwrap().is_some());
        assert_eq!(j.pending(1).unwrap(), vec![pending]);
        // Simulate completion by removing the pending row.
        j.db.delete::<Records>(&Key(PENDING, 7)).unwrap();
        j.prune(&tip, 2).unwrap();
        drop(j);
        let j = Journal::test(dir.path());
        assert_eq!(*j.floor.lock(), (2, 7));
        assert!(j.ordered(7).unwrap().is_none());
        assert!(j.ordered(9).unwrap().is_some());
        assert!(j.replay(6).unwrap().is_none());
        assert!(j.signals(6).unwrap().is_none());
        assert_eq!(j.signals(8).unwrap(), Some(j.replay(8).unwrap().unwrap().0));
        assert!(j.replay(8).unwrap().is_some());
        assert!(j.replay(13).unwrap().is_some());
        assert!(j.save_send(6, &slot).is_err());
        assert!(j.save_path(0, chain.iter()).is_err());
        j.save_path(2, chain[2..].iter()).unwrap();
        j.put(CHECKPOINT, 7, &1u64).unwrap();
        assert!(j.read::<u64>(CHECKPOINT, 7).unwrap().is_none());
    }

    #[test]
    fn restart_recovers_pending_digest_and_segments_older_than_memory() {
        use aptos_consensus_types::common::Payload;
        let dir = tempfile::tempdir().unwrap();
        let j = Journal::test(dir.path());
        let mut parent = (*j.genesis).clone();
        let mut path = vec![];
        for round in 1..=HISTORY as u64 + 10 {
            let block = Block::for_reliable_broadcast(BlockData::new_proposal(
                Payload::empty(false),
                Author::ONE,
                vec![],
                round,
                round,
                parent,
            ));
            parent = super::super::descriptor(&block, 4);
            path.push(block);
        }
        j.save_path(0, path.iter()).unwrap();
        let b = &path[HISTORY - 1];
        let ledger = LedgerInfo::new(
            b.gen_block_info(HashValue::random(), 4000, None),
            HashValue::zero(),
        );
        let proof = LedgerInfoWithSignatures::new(ledger.clone(), AggregateSignature::empty());
        j.stage_execution(&ledger, &ledger).unwrap();
        assert!(j.pending(3).unwrap().is_empty());
        drop(j);
        let j = Journal::test(dir.path());
        assert!(j.pending(3).unwrap().is_empty());
        j.finish_execution(&proof).unwrap();
        j.finish_execution(&proof).unwrap();
        drop(j);
        let j = Journal::test(dir.path());
        assert_eq!(j.pending(3).unwrap(), vec![ledger.clone()]);
        let conflict = LedgerInfo::new(
            b.gen_block_info(HashValue::random(), 4000, None),
            HashValue::zero(),
        );
        assert!(j.stage_execution(&conflict, &conflict).is_err());
        let Some(Body::History(blocks, tip, None)) = j
            .segments(0, HISTORY as u64 + 10, 16_000_000)
            .unwrap()
            .pop()
        else {
            panic!("missing archived boundary")
        };
        assert_eq!(blocks.len(), HISTORY);
        assert_eq!(blocks[0].round(), 1);
        assert_eq!(*tip, proof);
        assert!(j.segments(0, 10, 16_000_000).unwrap().is_empty());
    }

    #[test]
    fn archived_suffix_is_independent_bounded_and_never_sent_to_pinned_nodes() {
        use aptos_consensus_types::common::Payload;
        let dir = tempfile::tempdir().unwrap();
        let mut journal = Journal::test(dir.path());
        let mut parent = (*journal.genesis).clone();
        let mut chain = vec![];
        for r in 1..=100 {
            let block = Block::for_reliable_broadcast(BlockData::new_proposal(
                Payload::empty(false),
                Author::ONE,
                vec![],
                r,
                r,
                parent,
            ));
            parent = super::super::descriptor(&block, 4);
            let li = LedgerInfo::new(
                block.gen_block_info(HashValue::random(), 6000 * r, None),
                HashValue::zero(),
            );
            journal
                .proof(&LedgerInfoWithSignatures::new(
                    li,
                    AggregateSignature::empty(),
                ))
                .unwrap();
            chain.push(block);
        }
        journal.save_path(0, chain.iter()).unwrap();
        let replies = journal.segments(0, 100, usize::MAX).unwrap();
        assert!(
            matches!(&replies[..], [Body::History(path, _, None)] if path.len() == WINDOW as usize)
        );
        let li = journal
            .read::<LedgerInfoWithSignatures>(PROOF, 64)
            .unwrap()
            .unwrap();
        journal
            .put(
                CHECKPOINT,
                64,
                &checkpoint::Certificate::test(li.ledger_info().clone()),
            )
            .unwrap();
        let replies = journal.segments(0, 96, usize::MAX).unwrap();
        let [Body::History(prefix, proof, Some(_)), Body::History(tail, last, None)] = &replies[..]
        else {
            panic!("expected two proven segments")
        };
        assert_eq!(prefix.len(), 64);
        assert_eq!(proof.commit_info().id(), chain[63].id());
        assert_eq!(tail.len(), WINDOW as usize);
        assert_eq!(tail[0].parent_id(), proof.commit_info().id());
        assert_eq!(last.commit_info().id(), chain[95].id());
        assert_eq!(journal.segments(0, 97, usize::MAX).unwrap().len(), 1);
        Arc::get_mut(&mut journal.keys).unwrap().registry = Some(BTreeMap::new());
        let replies = journal.segments(0, 96, usize::MAX).unwrap();
        assert!(matches!(&replies[..], [Body::History(path, _, Some(_))] if path.len() == 64));
        assert!(journal.segments(64, 96, usize::MAX).unwrap().is_empty());
    }
}

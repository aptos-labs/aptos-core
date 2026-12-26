// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

use crate::{
    common::BufferedStateExtras,
    state_store::{
        buffered_state::SnapshotAccumulator, hot_state::LoadedHotState,
        persisted_state::PersistedState,
    },
};
use aptos_block_executor::hot_state_op_accumulator::BlockHotStateOpAccumulator;
use aptos_config::config::HotStateConfig;
use aptos_crypto::{hash::CryptoHash, HashValue};
use aptos_infallible::Mutex;
use aptos_scratchpad::test_utils::naive_smt::NaiveSmt;
use aptos_storage_interface::{
    state_store::{
        state::{LedgerState, State},
        state_summary::{LedgerStateSummary, ProvableStateSummary, StateSummary},
        state_update_refs::StateUpdateRefs,
        state_view::cached_state_view::CachedStateView,
        state_with_summary::{LedgerStateWithSummary, StateWithSummary},
        ColdStateUpdates, ColdWrite, HotStateShardUpdates, HotStateUpdates,
    },
    CheckpointStateReader, Result as DbResult,
};
use aptos_types::{
    proof::SparseMerkleProofExt,
    state_store::{
        hot_state::{HotStateValue, HotStateValueRef, LRUEntry},
        state_key::StateKey,
        state_slot::{ColdCopy, StateSlot, StateSlotKind},
        state_storage_usage::StateStorageUsage,
        state_value::{StateValue, ARB_STATE_VALUE_MAX_SIZE},
        StateViewId, StateViewResult, TStateView, NUM_STATE_SHARDS,
    },
    transaction::Version,
    write_set::{BaseStateOp, WriteOp},
};
use itertools::Itertools;
use lru::LruCache;
use proptest::{
    collection::{hash_set, vec},
    prelude::*,
    sample::Index,
};
use rayon::prelude::*;
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    fmt::{Debug, Formatter},
    ops::Deref,
    sync::{
        mpsc::{channel, Receiver, Sender},
        Arc,
    },
    thread::spawn,
};

const NUM_KEYS: usize = NUM_STATE_SHARDS * 6;
const HOT_STATE_MAX_ITEMS_PER_SHARD: usize = NUM_KEYS / NUM_STATE_SHARDS / 2;
// Small enough that the byte limit regularly kicks in before the item limit, and a single large
// value can exceed it on its own. Vacant entries take only the key hash, so the item limit still
// kicks in at times.
const HOT_STATE_MAX_BYTES_PER_SHARD: usize = HashValue::LENGTH + ARB_STATE_VALUE_MAX_SIZE * 4 / 5;

// Small enough that a block leaves many keys read but not written, so they are eligible for
// promotion.
const MAX_WRITE_SET_SIZE: usize = NUM_KEYS / 8;
// Small enough that blocks regularly hit the cap: 16 keys of 5 bytes each.
const MAX_PROMOTION_BYTES_PER_BLOCK: usize = 80;
// Short enough that promotions mix refreshes with skips of recently hot keys.
const REFRESH_INTERVAL_VERSIONS: Version = 20;

const TEST_CONFIG: HotStateConfig = HotStateConfig {
    max_items_per_shard: HOT_STATE_MAX_ITEMS_PER_SHARD,
    max_bytes_per_shard: HOT_STATE_MAX_BYTES_PER_SHARD,
    refresh_interval_versions: REFRESH_INTERVAL_VERSIONS,
    delete_on_restart: false,
    defer_cold_writes_to_eviction: false,
};

#[derive(Clone, Debug)]
struct UserTxn {
    reads: BTreeSet<StateKey>,
    writes: BTreeMap<StateKey, Option<StateValue>>,
}

#[derive(Debug)]
struct Txn {
    reads: BTreeSet<StateKey>,
    write_set: BTreeMap<StateKey, BaseStateOp>,
    is_checkpoint: bool,
}

#[ouroboros::self_referencing]
struct Chunk {
    txns: Vec<Txn>,
    #[borrows(txns)]
    #[covariant]
    update_refs: StateUpdateRefs<'this>,
}

impl Chunk {
    fn from_txns(txns: Vec<Txn>, first_version: Version) -> Self {
        ChunkBuilder {
            txns,
            update_refs_builder: |txn_outs| {
                StateUpdateRefs::index(
                    first_version,
                    txn_outs.iter().map(|t| t.write_set.iter()),
                    txn_outs.len(),
                    txn_outs.iter().positions(|t| t.is_checkpoint).collect(),
                )
            },
        }
        .build()
    }

    fn all_reads(&self) -> impl Iterator<Item = &StateKey> {
        self.borrow_txns().iter().flat_map(|t| &t.reads)
    }

    fn update_refs(&self) -> &StateUpdateRefs<'_> {
        self.borrow_update_refs()
    }

    fn checkpoint_versions(&self) -> Vec<Version> {
        let first_version = self.update_refs().per_version.first_version;
        self.borrow_txns()
            .iter()
            .positions(|t| t.is_checkpoint)
            .map(|idx| first_version + idx as Version)
            .collect()
    }
}

impl Debug for Chunk {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        write!(f, "Block")
    }
}

prop_compose! {
    fn arb_keys(num_keys: usize)(
        raw_keys in hash_set("[a-z0-9]{5}", num_keys),
    ) -> Vec<StateKey> {
        raw_keys.iter().map(|raw| StateKey::raw(raw.as_bytes())).collect_vec()
    }
}

prop_compose! {
    fn arb_user_txn(
        keys: Vec<StateKey>,
        max_read_only_set_size: usize,
        max_write_set_size: usize,
    )(
        reads in vec(any::<Index>(), 0..=max_read_only_set_size),
        writes in vec(any::<(Index, Option<StateValue>)>(), 1..=max_write_set_size),
    ) -> UserTxn {
        let write_set: BTreeMap<_, _> = writes
            .into_iter()
            .map(|(idx, value)| (idx.get(&keys).clone(), value))
            .collect();

        // The read set is a super set of the write set.
        let read_set: BTreeSet<_> = write_set
            .keys()
            .cloned()
            .chain(reads.iter().map(|idx| idx.get(&keys)).cloned())
            .collect();

        UserTxn {
            reads: read_set,
            writes: write_set,
        }
    }
}

prop_compose! {
    fn arb_user_block(
        keys: Vec<StateKey>,
        max_read_only_set_size: usize,
        max_write_set_size: usize,
        max_block_size: usize,
    )(
        txns in vec(
            arb_user_txn(keys, max_read_only_set_size, max_write_set_size),
            1..=max_block_size,
        ),
    ) -> Vec<UserTxn> {
        txns
    }
}

#[derive(Clone)]
struct VersionState {
    usage: StateStorageUsage,
    hot_state: [LruCache<StateKey, StateSlot>; NUM_STATE_SHARDS],
    state: HashMap<StateKey, (Version, StateValue)>,
    hot_summary: NaiveSmt,
    summary: NaiveSmt,
    next_version: Version,
}

impl VersionState {
    fn new_empty() -> Self {
        Self {
            usage: StateStorageUsage::zero(),
            hot_state: [(); NUM_STATE_SHARDS].map(|_| LruCache::unbounded()),
            state: HashMap::new(),
            hot_summary: NaiveSmt::default(),
            summary: NaiveSmt::default(),
            next_version: 0,
        }
    }

    fn update<'a>(
        &self,
        version: Version,
        writes: impl IntoIterator<Item = (&'a StateKey, Option<&'a StateValue>)>,
        promotions: impl IntoIterator<Item = &'a StateKey>,
        is_checkpoint: bool,
    ) -> Self {
        enum Op<'a> {
            Write(Option<&'a StateValue>),
            Promote,
        }

        assert_eq!(version, self.next_version);

        let mut hot_state = self.hot_state.clone();
        let mut state = self.state.clone();
        let mut hot_smt_updates = vec![];
        let mut smt_updates = vec![];

        // Sort writes and promotions together by key hash to match `State::update`'s per-shard
        // `(version, key_hash)` ordering.
        let mut all_ops: Vec<(&StateKey, Op<'a>)> = writes
            .into_iter()
            .map(|(k, v)| (k, Op::Write(v)))
            .chain(promotions.into_iter().map(|k| (k, Op::Promote)))
            .collect();
        all_ops.sort_by_key(|(k, _)| *k.crypto_hash_ref());

        for (k, op) in all_ops {
            let shard_id = k.get_shard_id();
            match op {
                Op::Write(None) => {
                    let slot = StateSlot::new(k.clone(), StateSlotKind::HotVacant {
                        hot_since_version: version,
                        cold_copy: ColdCopy::InSync,
                        lru_info: LRUEntry::uninitialized(),
                    });
                    hot_smt_updates
                        .push((k.hash(), Some(HotStateValueRef::from_slot(&slot).hash())));
                    hot_state[shard_id].put(k.clone(), slot);
                    smt_updates.push((k.hash(), None));
                    state.remove(k);
                },
                Op::Write(Some(v)) => {
                    let slot = StateSlot::new(k.clone(), StateSlotKind::HotOccupied {
                        value_version: version,
                        value: v.clone(),
                        hot_since_version: version,
                        cold_copy: ColdCopy::InSync,
                        lru_info: LRUEntry::uninitialized(),
                    });
                    hot_smt_updates
                        .push((k.hash(), Some(HotStateValueRef::from_slot(&slot).hash())));
                    hot_state[shard_id].put(k.clone(), slot);
                    smt_updates.push((k.hash(), Some(v.hash())));
                    state.insert(k.clone(), (version, v.clone()));
                },
                Op::Promote => {
                    assert!(is_checkpoint, "No promotions unless in checkpoints");

                    let hot_value_hash;
                    if let Some(slot) = hot_state[shard_id].peek_mut(k) {
                        if slot.expect_hot_since_version() + REFRESH_INTERVAL_VERSIONS <= version {
                            slot.refresh(version);
                            hot_value_hash = Some(HotStateValueRef::from_slot(slot).hash());
                        } else {
                            hot_value_hash = None;
                        }
                    } else {
                        let slot = match state.get(k) {
                            Some((value_version, value)) => {
                                StateSlot::new(k.clone(), StateSlotKind::HotOccupied {
                                    value_version: *value_version,
                                    value: value.clone(),
                                    hot_since_version: version,
                                    cold_copy: ColdCopy::InSync,
                                    lru_info: LRUEntry::uninitialized(),
                                })
                            },
                            None => StateSlot::new(k.clone(), StateSlotKind::HotVacant {
                                hot_since_version: version,
                                cold_copy: ColdCopy::InSync,
                                lru_info: LRUEntry::uninitialized(),
                            }),
                        };
                        hot_value_hash = Some(HotStateValueRef::from_slot(&slot).hash());
                        hot_state[shard_id].put(k.clone(), slot);
                    }
                    if hot_value_hash.is_some() {
                        assert!(hot_state[shard_id].promote(k));
                        hot_smt_updates.push((k.hash(), hot_value_hash));
                    }
                },
            }
        }

        if is_checkpoint {
            for shard in hot_state.iter_mut() {
                let mut value_bytes: usize = shard.iter().map(|(_, slot)| slot.size()).sum();
                while shard.len() > HOT_STATE_MAX_ITEMS_PER_SHARD
                    || shard.len() * HashValue::LENGTH + value_bytes > HOT_STATE_MAX_BYTES_PER_SHARD
                {
                    let (k, slot) = shard.pop_lru().unwrap();
                    value_bytes -= slot.size();
                    hot_smt_updates.push((k.hash(), None));
                }
            }
        }

        let hot_summary = self.hot_summary.clone().update(&hot_smt_updates);
        let summary = self.summary.clone().update(&smt_updates);

        let items = state.len();
        let bytes = state.iter().map(|(k, v)| k.size() + v.1.size()).sum();
        let usage = StateStorageUsage::new(items, bytes);

        assert_eq!(
            hot_state.iter().map(|x| x.len()).sum::<usize>(),
            hot_summary.leaves.len()
        );

        Self {
            usage,
            hot_state,
            state,
            hot_summary,
            summary,
            next_version: version + 1,
        }
    }
}

impl TStateView for VersionState {
    type Key = StateKey;

    fn get_state_slot(&self, key: &Self::Key) -> StateViewResult<StateSlot> {
        let from_cold = StateSlot::from_db_get(key.clone(), self.state.get(key).cloned());
        let shard_id = key.get_shard_id();
        let slot = match self.hot_state[shard_id].peek(key) {
            Some(slot) => {
                assert_eq!(slot.as_state_value_opt(), from_cold.as_state_value_opt());
                slot.clone()
            },
            None => from_cold,
        };
        Ok(slot)
    }

    fn get_usage(&self) -> StateViewResult<StateStorageUsage> {
        Ok(self.usage)
    }

    fn next_version(&self) -> Version {
        self.next_version
    }
}

struct StateByVersion {
    state_by_next_version: Vec<Arc<VersionState>>,
}

impl StateByVersion {
    fn get_state(&self, version: Option<Version>) -> &VersionState {
        let next_version = version.map_or(0, |ver| ver + 1);
        &self.state_by_next_version[next_version as usize]
    }

    fn new_empty() -> Self {
        Self {
            state_by_next_version: vec![Arc::new(VersionState::new_empty())],
        }
    }

    fn append_version<'a>(
        &mut self,
        writes: impl IntoIterator<Item = (&'a StateKey, Option<&'a StateValue>)>,
        promotions: impl IntoIterator<Item = &'a StateKey>,
        is_checkpoint: bool,
    ) {
        self.state_by_next_version.push(Arc::new(
            self.state_by_next_version.last().unwrap().update(
                self.next_version(),
                writes,
                promotions,
                is_checkpoint,
            ),
        ));
    }

    fn next_version(&self) -> Version {
        self.state_by_next_version.len() as Version - 1
    }

    fn assert_state_slot(slot1: &StateSlot, slot2: &StateSlot) {
        match (slot1.kind(), slot2.kind()) {
            (
                StateSlotKind::HotVacant {
                    hot_since_version: v1,
                    cold_copy: c1,
                    ..
                },
                StateSlotKind::HotVacant {
                    hot_since_version: v2,
                    cold_copy: c2,
                    ..
                },
            ) => {
                assert_eq!(v1, v2);
                assert_eq!(c1, c2);
            },
            (
                StateSlotKind::HotOccupied {
                    value_version: vv1,
                    value: v1,
                    hot_since_version: h1,
                    cold_copy: c1,
                    ..
                },
                StateSlotKind::HotOccupied {
                    value_version: vv2,
                    value: v2,
                    hot_since_version: h2,
                    cold_copy: c2,
                    ..
                },
            ) => {
                assert_eq!(vv1, vv2);
                assert_eq!(v1, v2);
                assert_eq!(h1, h2);
                assert_eq!(c1, c2);
            },
            (k1, k2) => assert_eq!(k1, k2),
        }
    }

    fn assert_state(&self, state: &State) {
        assert_eq!(state.usage(), self.get_state(state.version()).usage);
    }

    fn assert_ledger_state(&self, ledger_state: &LedgerState) {
        self.assert_state(ledger_state.last_checkpoint());
    }

    fn assert_state_summary(&self, state_summary: &StateSummary) {
        assert_eq!(
            state_summary.hot_root_hash().unwrap(),
            self.get_state(state_summary.version())
                .hot_summary
                .get_root_hash()
        );
        assert_eq!(
            state_summary.root_hash(),
            self.get_state(state_summary.version())
                .summary
                .get_root_hash()
        );
    }

    fn assert_ledger_state_summary(&self, ledger_state_summary: &LedgerStateSummary) {
        self.assert_state_summary(ledger_state_summary.last_checkpoint());
    }

    /// `cold_writes` are the last cold write to each key since `last_snapshot`.
    fn assert_jmt_updates(
        &self,
        last_snapshot: &StateWithSummary,
        snapshot: &StateWithSummary,
        cold_writes: &[HashMap<HashValue, ColdWrite>; NUM_STATE_SHARDS],
    ) {
        let base_state = self.get_state(last_snapshot.version()).clone();
        let result_state = self.get_state(snapshot.version()).clone();
        assert_eq!(
            result_state.summary.get_root_hash(),
            snapshot.summary().root_hash()
        );

        let jmt_updates = cold_writes
            .iter()
            .flatten()
            .map(|(key_hash, write)| (*key_hash, write.value.as_ref().map(|v| v.hash())))
            .collect_vec();

        let base_kv_hashes: HashSet<_> = base_state.summary.leaves.iter().collect();
        let result_kv_hashes: HashSet<_> = result_state.summary.leaves.iter().collect();
        let base_keys: HashSet<_> = base_kv_hashes.iter().map(|(k, _v)| k).collect();
        let result_keys: HashSet<_> = result_kv_hashes.iter().map(|(k, _v)| k).collect();

        let updated_keys: HashSet<_> = jmt_updates
            .iter()
            .filter_map(|(key, value_opt)| {
                value_opt.and_then(|val| (!base_kv_hashes.contains(&(*key, val))).then_some(key))
            })
            .collect();
        let deleted_keys: HashSet<_> = jmt_updates
            .iter()
            .filter_map(|(key, value_opt)| value_opt.is_none().then_some(key))
            .filter(|k| base_keys.contains(*k))
            .collect();

        let expected_updated_keys: HashSet<_> = result_kv_hashes
            .difference(&base_kv_hashes)
            .map(|(k, _v)| k)
            .collect();
        let expected_deleted_keys: HashSet<_> =
            base_keys.difference(&result_keys).cloned().collect();

        if updated_keys != expected_updated_keys {
            let excess = updated_keys
                .difference(&expected_updated_keys)
                .collect_vec();
            let missing = expected_updated_keys
                .difference(&updated_keys)
                .collect_vec();
            eprintln!(
                "bad updated keys: excess: {:?}, missing: {:?}",
                excess, missing
            );
        } else {
            // eprintln!("updated keys good");
        }

        if deleted_keys != expected_deleted_keys {
            let excess = deleted_keys
                .difference(&expected_deleted_keys)
                .collect_vec();
            let missing = expected_deleted_keys
                .difference(&deleted_keys)
                .collect_vec();
            eprintln!(
                "bad deleted keys: excess: {:?}, missing: {:?}",
                excess, missing
            );
        } else {
            // eprintln!("deleted keys good")
        }

        let new_summary = self
            .get_state(last_snapshot.version())
            .summary
            .clone()
            .update(&jmt_updates);

        assert_eq!(new_summary.get_root_hash(), snapshot.summary().root_hash());
    }
}

impl CheckpointStateReader for StateByVersion {
    fn get_state_value_with_version_at_checkpoint(
        &self,
        state_key: &StateKey,
        version: Version,
    ) -> DbResult<Option<(Version, StateValue)>> {
        Ok(self.get_state(Some(version)).state.get(state_key).cloned())
    }

    fn get_state_proof_by_version_ext(
        &self,
        key_hash: &HashValue,
        version: Version,
        _root_depth: usize,
        _use_hot_state: bool,
    ) -> DbResult<SparseMerkleProofExt> {
        Ok(self.get_state(Some(version)).summary.get_proof(key_hash))
    }

    fn get_state_value_with_proof_by_version_ext(
        &self,
        key_hash: HashValue,
        version: Version,
        _root_depth: usize,
    ) -> DbResult<(Option<StateValue>, SparseMerkleProofExt)> {
        let state = self.get_state(Some(version));
        let value = state
            .state
            .iter()
            .find(|(k, _)| *k.crypto_hash_ref() == key_hash)
            .map(|(_k, (_ver, val))| val.clone());
        Ok((value, state.summary.get_proof(&key_hash)))
    }

    fn get_hot_state_value_with_proof_by_version_ext(
        &self,
        key_hash: HashValue,
        version: Version,
        _root_depth: usize,
    ) -> DbResult<(Option<HotStateValue>, SparseMerkleProofExt)> {
        let state = self.get_state(Some(version));
        let value = state.hot_state[usize::from(key_hash.nibble(0))]
            .iter()
            .find(|(k, _)| *k.crypto_hash_ref() == key_hash)
            .map(|(_k, slot)| HotStateValue::clone_from_slot(slot));
        Ok((value, state.hot_summary.get_proof(&key_hash)))
    }
}

/// Verifies `HotInsertionOp` / `HotEvictionOp` fields of each block against the naive model.
///
/// Checks per block and shard:
///  - Insertions and evictions have disjoint key sets.
///  - Insertion / eviction key sets exactly match the naive model's diff between the previous
///    block end and this one.
///  - `superseded_version` bijects with the hot state at the previous block end:
///    - key hot there with `hot_since == v`  ⟹  `superseded_version == Some(v)`
///    - key cold there                       ⟹  `superseded_version == None`
///  - `value_version` and `cold_copy` match the naive model's hot state slot at the block end.
///  - `value_version.is_some() == value.value_opt().is_some()`.
///  - `eviction_version` is the block end, and the key is absent from the naive hot state there.
fn assert_hot_state_ops(
    state_by_version: &StateByVersion,
    hot_state_updates: &HotStateUpdates,
    base_version: Option<Version>,
    checkpoint_versions: &[Version],
) {
    for blocks in &hot_state_updates.shards {
        assert_eq!(blocks.len(), checkpoint_versions.len());
    }
    let mut base = state_by_version.get_state(base_version);
    for (block_idx, checkpoint_version) in checkpoint_versions.iter().enumerate() {
        let result = state_by_version.get_state(Some(*checkpoint_version));
        let shards = hot_state_updates
            .shards
            .each_ref()
            .map(|blocks| &blocks[block_idx]);
        assert_hot_state_shard_ops(
            state_by_version,
            &base.hot_state,
            &result.hot_state,
            *checkpoint_version,
            shards,
        );
        base = result;
    }
}

fn assert_hot_state_shard_ops(
    state_by_version: &StateByVersion,
    naive_base_hot: &[LruCache<StateKey, StateSlot>; NUM_STATE_SHARDS],
    naive_result_hot: &[LruCache<StateKey, StateSlot>; NUM_STATE_SHARDS],
    checkpoint_version: Version,
    shards: [&HotStateShardUpdates; NUM_STATE_SHARDS],
) {
    for (shard_id, shard) in shards.into_iter().enumerate() {
        // Insertions and evictions must be disjoint — a key is either still hot (insertion) or
        // removed (eviction), never both.
        for key_hash in shard.insertions.keys() {
            assert!(!shard.evictions.contains_key(key_hash));
        }
        for key_hash in shard.evictions.keys() {
            assert!(!shard.insertions.contains_key(key_hash));
        }

        // Build lookup from the naive model's base-version hot state.
        let base_hot: HashMap<HashValue, Version> = naive_base_hot[shard_id]
            .iter()
            .map(|(k, s)| (*k.crypto_hash_ref(), s.expect_hot_since_version()))
            .collect();

        // Build lookup from the naive model's result-version hot state.
        let result_hot: HashMap<HashValue, &StateSlot> = naive_result_hot[shard_id]
            .iter()
            .map(|(k, s)| (*k.crypto_hash_ref(), s))
            .collect();

        // Completeness for insertions: keys in the result hot state whose hot_since_version
        // differs from base must appear in insertions, and vice versa.
        let expected_insertions: HashSet<HashValue> = result_hot
            .iter()
            .filter(|(kh, slot)| base_hot.get(kh).copied() != Some(slot.expect_hot_since_version()))
            .map(|(kh, _)| *kh)
            .collect();
        let actual_insertions: HashSet<HashValue> = shard.insertions.keys().copied().collect();
        assert_eq!(actual_insertions, expected_insertions);

        // Completeness for evictions: every key in the base but absent from the result must
        // be evicted.  The actual set may also contain "transient" evictions — keys that were
        // inserted and evicted within the same block (never in the base, never in the result).
        let expected_evictions: HashSet<HashValue> = base_hot
            .keys()
            .filter(|kh| !result_hot.contains_key(kh))
            .copied()
            .collect();
        for kh in &expected_evictions {
            assert!(shard.evictions.contains_key(kh));
        }
        // Every evicted key must truly be absent from the result hot state.
        for kh in shard.evictions.keys() {
            assert!(!result_hot.contains_key(kh));
        }

        for (key_hash, op) in &shard.insertions {
            // superseded_version must biject with the base hot state.
            assert_eq!(op.superseded_version, base_hot.get(key_hash).copied());
            // value_version must be present iff value is occupied.
            assert_eq!(op.value_version.is_some(), op.value.value_opt().is_some());
            // value_version must match the naive model's result hot state — an inserted key
            // must be present in the result.
            let result_slot = result_hot.get(key_hash).unwrap();
            assert_eq!(op.value_version, result_slot.value_version_opt());
            assert_eq!(op.cold_copy, result_slot.expect_cold_copy());
        }
        for (key_hash, op) in &shard.evictions {
            assert_eq!(op.eviction_version, checkpoint_version);
            assert_eq!(op.superseded_version, base_hot.get(key_hash).copied());
            // Verify eviction_version against the naive model: the key must be absent
            // from the naive hot state at eviction_version (i.e. it has been evicted at
            // or before that checkpoint).
            let hot_at_eviction = &state_by_version
                .get_state(Some(op.eviction_version))
                .hot_state[shard_id];
            assert!(
                !hot_at_eviction
                    .iter()
                    .any(|(k, _)| *k.crypto_hash_ref() == *key_hash),
                "Evicted key {key_hash} should be absent from naive hot state at eviction_version {}",
                op.eviction_version,
            );
        }
    }
}

/// Verifies the cold writes of each block against the write sets and the naive model: every value
/// write in `(version, key_hash)` order, superseding the key's value in the model right before it.
fn assert_cold_writes(
    state_by_version: &StateByVersion,
    cold_state_updates: &ColdStateUpdates,
    update_refs: &StateUpdateRefs,
    checkpoint_versions: &[Version],
) {
    for (blocks, updates) in cold_state_updates
        .shards
        .iter()
        .zip_eq(&update_refs.per_version.shards)
    {
        let actual = blocks
            .iter()
            .map(|writes| {
                writes
                    .iter()
                    .map(|w| {
                        (
                            w.version,
                            w.state_key.clone().unwrap(),
                            w.value.clone(),
                            w.superseded_version,
                        )
                    })
                    .collect_vec()
            })
            .collect_vec();

        let mut expected = vec![vec![]; checkpoint_versions.len()];
        for (key, update) in updates {
            let Some(value) = update.state_op.as_state_value_opt() else {
                continue;
            };
            let block_idx = checkpoint_versions.partition_point(|v| *v < update.version);
            let superseded_version = state_by_version
                .get_state(update.version.checked_sub(1))
                .state
                .get(*key)
                .map(|(version, _value)| *version);
            expected[block_idx].push((
                update.version,
                (*key).clone(),
                value.cloned(),
                superseded_version,
            ));
        }
        assert_eq!(actual, expected);
    }
}

fn update_state(
    blocks: Vec<Chunk>,
    state_by_version: Arc<StateByVersion>,
    empty: LedgerStateWithSummary,
    persisted_state: PersistedState,
    to_summary_update: Sender<(Chunk, LedgerState, HotStateUpdates, ColdStateUpdates)>,
) {
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(4)
        .build()
        .unwrap();
    let mut parent_state = empty.ledger_state();

    for block in blocks {
        let (hot_state, persisted_state) = persisted_state.get_state();
        let state_view = CachedStateView::new_with_config(
            StateViewId::Miscellaneous,
            state_by_version.clone(),
            hot_state.clone(),
            persisted_state.clone(),
            parent_state.deref().clone(),
        );
        let read_keys = block.all_reads().collect_vec();
        pool.install(|| {
            read_keys.par_iter().for_each(|k| {
                let value = state_view.get_state_value(k).unwrap();
                let expected_value = parent_state.version().and_then(|version| {
                    state_by_version
                        .get_state(Some(version))
                        .state
                        .get(k)
                        .map(|(_ver, val)| val.clone())
                });
                assert_eq!(value, expected_value)
            });
        });
        let memorized_reads = state_view.into_memorized_reads();

        let (next_state, hot_state_updates, cold_state_updates) = parent_state
            .update_with_memorized_reads(
                hot_state.clone(),
                &persisted_state,
                block.update_refs(),
                &memorized_reads,
            )
            .unwrap();

        state_by_version.assert_ledger_state(&next_state);

        assert_hot_state_ops(
            &state_by_version,
            &hot_state_updates,
            parent_state.last_checkpoint().version(),
            &block.checkpoint_versions(),
        );
        assert_cold_writes(
            &state_by_version,
            &cold_state_updates,
            block.update_refs(),
            &block.checkpoint_versions(),
        );

        parent_state = next_state.clone();

        to_summary_update
            .send((block, next_state, hot_state_updates, cold_state_updates))
            .expect("send() failed.");
    }

    // inform downstream to quit
    drop(to_summary_update)
}

fn update_state_summary(
    state_by_version: Arc<StateByVersion>,
    empty: LedgerStateWithSummary,
    persisted_state: PersistedState,
    from_state_update: Receiver<(Chunk, LedgerState, HotStateUpdates, ColdStateUpdates)>,
    to_db_commit: Sender<(LedgerStateWithSummary, HotStateUpdates, ColdStateUpdates)>,
) {
    let mut parent_summary = empty.ledger_state_summary();

    while let Ok((block, ledger_state, hot_state_updates, cold_state_updates)) =
        from_state_update.recv()
    {
        let persisted_summary = persisted_state.get_state_summary();

        let next_summary = parent_summary
            .update(
                &ProvableStateSummary::new(persisted_summary, state_by_version.as_ref())
                    .with_full_proof_one_in(2),
                &hot_state_updates,
                &cold_state_updates,
                block.update_refs(),
            )
            .unwrap();

        state_by_version.assert_ledger_state_summary(&next_summary);
        parent_summary = next_summary.clone();

        let ledger_state_with_summary =
            LedgerStateWithSummary::from_state_and_summary(ledger_state, next_summary);

        to_db_commit
            .send((
                ledger_state_with_summary,
                hot_state_updates,
                cold_state_updates,
            ))
            .unwrap();
    }

    // inform downstream to quit
    drop(to_db_commit);
}

fn send_to_state_buffer(
    empty: LedgerStateWithSummary,
    state_by_version: Arc<StateByVersion>,
    from_summary_update: Receiver<(LedgerStateWithSummary, HotStateUpdates, ColdStateUpdates)>,
    to_buffered_state_commit: Sender<StateWithSummary>,
    current_state: Arc<Mutex<LedgerStateWithSummary>>,
) {
    let mut last_snapshot = empty.last_checkpoint().clone();
    let mut accumulator = SnapshotAccumulator::new();

    while let Ok((ledger_state_with_summary, hot_state_updates, cold_state_updates)) =
        from_summary_update.recv()
    {
        *current_state.lock() = ledger_state_with_summary.clone();
        accumulator.absorb_chunk((hot_state_updates, cold_state_updates));
        let snapshot = ledger_state_with_summary.last_checkpoint();
        if let Some(checkpoint_version) = snapshot.version() {
            if checkpoint_version % 7 == 0 && Some(checkpoint_version) != last_snapshot.version() {
                let payload = accumulator.build_payload(snapshot.clone());
                state_by_version.assert_jmt_updates(&last_snapshot, snapshot, &payload.cold_writes);

                last_snapshot = snapshot.clone();
                to_buffered_state_commit.send(snapshot.clone()).unwrap();
            }
        }
    }

    // Make sure the final checkpoint is committed.
    let final_state_with_summary: LedgerStateWithSummary = current_state.lock().clone();
    let final_version = final_state_with_summary.version().unwrap();
    if last_snapshot.version() != Some(final_version) {
        let snapshot = final_state_with_summary.last_checkpoint();
        let payload = accumulator.build_payload(snapshot.clone());
        state_by_version.assert_jmt_updates(&last_snapshot, snapshot, &payload.cold_writes);
        to_buffered_state_commit.send(snapshot.clone()).unwrap();
    }

    // inform downstream to quit
    drop(to_buffered_state_commit);
}

fn commit_state_buffer(
    state_by_version: Arc<StateByVersion>,
    from_buffered_state_commit: Receiver<StateWithSummary>,
    persisted_state: PersistedState,
) {
    while let Ok(snapshot) = from_buffered_state_commit.recv() {
        let next_version = snapshot.next_version();
        persisted_state.set(snapshot);

        let hot_state = persisted_state.get_hot_state();
        hot_state.wait_for_merge(next_version);

        (0..NUM_STATE_SHARDS).into_par_iter().for_each(|shard_id| {
            let all_entries = hot_state.get_all_entries(shard_id);
            let naive_hot_state =
                &state_by_version.get_state(Some(next_version - 1)).hot_state[shard_id];
            assert_eq!(all_entries.len(), naive_hot_state.len());

            for (key, slot) in naive_hot_state.iter() {
                let slot2 = all_entries.get(key.crypto_hash_ref()).unwrap();
                assert!(slot2.state_key().is_none());
                StateByVersion::assert_state_slot(slot, slot2);
            }
        });
    }
}

fn naive_run_blocks(blocks: Vec<(Vec<UserTxn>, Option<UserTxn>)>) -> (Vec<Txn>, StateByVersion) {
    let mut all_txns = vec![];
    let mut state_by_version = StateByVersion::new_empty();
    for (block_txns, epilogue) in blocks {
        let mut op_accu =
            BlockHotStateOpAccumulator::<StateKey>::new_with_config(MAX_PROMOTION_BYTES_PER_BLOCK);
        let num_txns = block_txns.len();
        for (idx, txn) in block_txns.into_iter().enumerate() {
            // No promotions except for block epilogue. Also note that in case of reconfig, there's
            // no epilogue, but we still have a checkpoint and will run eviction on hot state.
            let is_checkpoint = epilogue.is_none() && idx + 1 == num_txns;
            state_by_version.append_version(
                txn.writes.iter().map(|(k, v)| (k, v.as_ref())),
                vec![],
                is_checkpoint,
            );
            op_accu.add_transaction(txn.writes.keys(), txn.reads.iter());
            all_txns.push(Txn {
                reads: txn.reads,
                write_set: txn
                    .writes
                    .into_iter()
                    .map(|(k, v_opt)| match v_opt {
                        None => (k, WriteOp::legacy_deletion().into_base_op()),
                        Some(v) => (k, WriteOp::modification_to_value(v).into_base_op()),
                    })
                    .collect(),
                is_checkpoint,
            });
        }
        if let Some(epi_txn) = epilogue {
            let to_make_hot = op_accu
                .get_keys_to_make_hot(|k| Ok(k.clone()), StateKey::size)
                .expect("Identity conversion to storage key cannot fail");

            state_by_version.append_version(
                epi_txn.writes.iter().map(|(k, v)| (k, v.as_ref())),
                to_make_hot
                    .iter()
                    .filter(|k| !epi_txn.writes.contains_key(*k)),
                /* is_checkpoint */ true,
            );

            let mut reads = to_make_hot.clone();
            reads.extend(epi_txn.reads.iter().cloned());
            // On key collision between value writes and `to_make_hot`, the value op wins.
            // So we insert value ops after.
            let mut write_set: BTreeMap<StateKey, BaseStateOp> = to_make_hot
                .iter()
                .map(|k| (k.clone(), BaseStateOp::MakeHot))
                .collect();
            for (k, v_opt) in epi_txn.writes {
                let op = match v_opt {
                    None => WriteOp::legacy_deletion().into_base_op(),
                    Some(v) => WriteOp::modification_to_value(v).into_base_op(),
                };
                write_set.insert(k, op);
            }
            all_txns.push(Txn {
                reads,
                write_set,
                is_checkpoint: true,
            });
        }
    }

    (all_txns, state_by_version)
}

fn replay_chunks_pipelined(chunks: Vec<Chunk>, state_by_version: Arc<StateByVersion>) {
    let empty = LedgerStateWithSummary::new_empty(TEST_CONFIG);
    let current_state = Arc::new(Mutex::new(empty.clone()));

    let persisted_state = PersistedState::new(
        LoadedHotState::empty(empty.state().clone()),
        empty.summary().clone(),
    );

    let (to_summary_update, from_state_update) = channel();
    let (to_db_commit, from_summary_update) = channel();
    let (to_buffered_state_commit, from_buffered_state_commit) = channel();

    let mut threads = vec![];

    {
        let empty = empty.clone();
        let state_by_version = state_by_version.clone();
        let persisted_state = persisted_state.clone();
        threads.push(spawn(move || {
            update_state(
                chunks,
                state_by_version,
                empty,
                persisted_state,
                to_summary_update,
            );
        }));
    }

    {
        let empty = empty.clone();
        let state_by_version = state_by_version.clone();
        let persisted_state = persisted_state.clone();
        threads.push(spawn(move || {
            update_state_summary(
                state_by_version,
                empty.clone(),
                persisted_state,
                from_state_update,
                to_db_commit,
            );
        }));
    }

    {
        let empty = empty.clone();
        let state_by_version = state_by_version.clone();
        let current_state = current_state.clone();
        threads.push(spawn(move || {
            send_to_state_buffer(
                empty,
                state_by_version,
                from_summary_update,
                to_buffered_state_commit,
                current_state,
            );
        }));
    }

    {
        let state_by_version = state_by_version.clone();
        let persisted_state = persisted_state.clone();
        threads.push(spawn(move || {
            commit_state_buffer(
                state_by_version,
                from_buffered_state_commit,
                persisted_state,
            );
        }));
    }

    threads
        .into_iter()
        .for_each(|t| t.join().expect("join() failed."))
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(50))]

    #[test]
    fn test_speculative_state_workflow(
        (mut blocks, last_block, last_epilogue) in arb_keys(NUM_KEYS)
            .prop_flat_map(move |keys| {
                (
                    vec(
                        (
                            arb_user_block(keys.clone(), NUM_KEYS, MAX_WRITE_SET_SIZE, NUM_KEYS),
                            prop_oneof![
                                1 => Just(None),
                                9 => arb_user_txn(keys.clone(), NUM_KEYS, MAX_WRITE_SET_SIZE)
                                    .prop_map(Some),
                            ],
                        ),
                        1..100
                    ),
                    arb_user_block(keys.clone(), NUM_KEYS, MAX_WRITE_SET_SIZE, NUM_KEYS),
                    arb_user_txn(keys, NUM_KEYS, MAX_WRITE_SET_SIZE),
                )
            })
    ) {
        blocks.push((last_block, Some(last_epilogue)));

        let (all_txns, state_by_version) = naive_run_blocks(blocks);

        // Chunks of whole blocks, each extended from `NUM_KEYS / 2` txns to the next block end.
        let mut chunks = vec![];
        let mut next_version = 0;
        let mut chunk = vec![];
        for txn in all_txns {
            let is_checkpoint = txn.is_checkpoint;
            chunk.push(txn);
            if is_checkpoint && chunk.len() >= NUM_KEYS / 2 {
                let first_version = next_version;
                next_version += chunk.len() as Version;
                chunks.push(Chunk::from_txns(std::mem::take(&mut chunk), first_version));
            }
        }
        if !chunk.is_empty() {
            chunks.push(Chunk::from_txns(chunk, next_version));
        }

        replay_chunks_pipelined(chunks, Arc::new(state_by_version));
    }
}

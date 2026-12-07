// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

use crate::{
    metrics::TIMER,
    state_store::{
        hot_state::HotStateLRU,
        hot_state_config::{ConfigCursor, EffectiveHotStateConfig, ON_CHAIN_CONFIG_KEY},
        state_delta::StateDelta,
        state_update_refs::{BatchedStateUpdateRefs, PerVersionStateUpdateRefs, StateUpdateRefs},
        state_view::{
            cached_state_view::{
                CachedStateView, PrimingPolicy, ShardedStateCache, StateCacheShard,
            },
            hot_state_view::HotStateView,
        },
        versioned_state_value::StateUpdateRef,
        ColdStateUpdates, ColdWrite, HotEvictionOp, HotInsertionOp, HotStateShardUpdates,
        HotStateUpdates,
    },
    CheckpointStateReader,
};
use anyhow::{bail, Result};
use aptos_config::config::HotStateConfig;
use aptos_crypto::HashValue;
use aptos_experimental_layered_map::{LayeredMap, MapLayer};
use aptos_logger::{info, warn};
use aptos_metrics_core::TimerHelper;
use aptos_types::{
    state_store::{
        hot_state::HotStateValue,
        state_key::StateKey,
        state_slot::{ColdCopy, StateSlot},
        state_storage_usage::StateStorageUsage,
        StateViewId, NUM_STATE_SHARDS,
    },
    transaction::Version,
};
use arr_macro::arr;
use dashmap::mapref::one::Ref;
use derive_more::Deref;
use itertools::Itertools;
use rayon::prelude::*;
use std::{collections::HashMap, sync::Arc};

#[derive(Clone, Debug, Default)]
pub struct HotStateMetadata {
    latest: Option<HashValue>,
    oldest: Option<HashValue>,
    num_items: usize,
    total_value_bytes: usize,
}

impl HotStateMetadata {
    pub fn new(
        latest: Option<HashValue>,
        oldest: Option<HashValue>,
        num_items: usize,
        total_value_bytes: usize,
    ) -> Self {
        Self {
            latest,
            oldest,
            num_items,
            total_value_bytes,
        }
    }
}

/// Represents the blockchain state at a given version.
/// n.b. the state can be either persisted or speculative.
#[derive(Clone, Debug)]
pub struct State {
    /// The next version. If this is 0, the state is the "pre-genesis" empty state.
    next_version: Version,
    /// The updates made to the state at the current version.
    ///  N.b. this is not directly iterable, one needs to make a `StateDelta`
    ///       between this and a `base_version` to list the updates or create a
    ///       new `State` at a descendant version.
    shards: Arc<[MapLayer<HashValue, StateSlot>; NUM_STATE_SHARDS]>,
    hot_state_metadata: [HotStateMetadata; NUM_STATE_SHARDS],
    /// The total usage of the state at the current version.
    usage: StateStorageUsage,
    hot_state_config: EffectiveHotStateConfig,
}

impl State {
    pub fn new_with_updates(
        version: Option<Version>,
        shards: Arc<[MapLayer<HashValue, StateSlot>; NUM_STATE_SHARDS]>,
        hot_state_metadata: [HotStateMetadata; NUM_STATE_SHARDS],
        usage: StateStorageUsage,
        hot_state_config: EffectiveHotStateConfig,
    ) -> Self {
        Self {
            next_version: version.map_or(0, |v| v + 1),
            shards,
            hot_state_metadata,
            usage,
            hot_state_config,
        }
    }

    pub fn new_at_version(
        version: Option<Version>,
        usage: StateStorageUsage,
        hot_state_config: EffectiveHotStateConfig,
    ) -> Self {
        Self::new_at_version_with_hot_state_metadata(
            version,
            usage,
            hot_state_config,
            arr![HotStateMetadata::default(); 16],
        )
    }

    pub fn new_at_version_with_hot_state_metadata(
        version: Option<Version>,
        usage: StateStorageUsage,
        hot_state_config: EffectiveHotStateConfig,
        hot_state_metadata: [HotStateMetadata; NUM_STATE_SHARDS],
    ) -> Self {
        Self::new_with_updates(
            version,
            Arc::new(arr![MapLayer::new_family("state"); 16]),
            hot_state_metadata,
            usage,
            hot_state_config,
        )
    }

    /// Takes only the local config, since there can't be an on-chain config before genesis.
    pub fn new_empty(hot_state_config: HotStateConfig) -> Self {
        Self::new_at_version(
            None,
            StateStorageUsage::zero(),
            EffectiveHotStateConfig::from_local(hot_state_config),
        )
    }

    pub fn next_version(&self) -> Version {
        self.next_version
    }

    pub fn version(&self) -> Option<Version> {
        self.next_version.checked_sub(1)
    }

    pub fn usage(&self) -> StateStorageUsage {
        self.usage
    }

    pub fn shards(&self) -> &[MapLayer<HashValue, StateSlot>; NUM_STATE_SHARDS] {
        &self.shards
    }

    pub fn make_delta(&self, base: &State) -> StateDelta {
        let _timer = TIMER.timer_with(&["state__make_delta"]);
        self.clone().into_delta(base.clone())
    }

    pub fn into_delta(self, base: State) -> StateDelta {
        StateDelta::new(base, self)
    }

    pub fn is_the_same(&self, rhs: &Self) -> bool {
        Arc::ptr_eq(&self.shards, &rhs.shards)
    }

    pub fn is_descendant_of(&self, rhs: &State) -> bool {
        self.shards[0].is_descendant_of(&rhs.shards[0])
    }

    /// Returns true if `self` can serve as the base (older) side of a `StateDelta`
    /// with `current` as the newer side.
    pub fn can_be_delta_base_of(&self, current: &State) -> bool {
        self.shards
            .iter()
            .zip(current.shards.iter())
            .all(|(base_shard, top_shard)| top_shard.can_view_after(base_shard))
    }

    pub fn latest_hot_key(&self, shard_id: usize) -> Option<HashValue> {
        self.hot_state_metadata[shard_id].latest
    }

    pub fn oldest_hot_key(&self, shard_id: usize) -> Option<HashValue> {
        self.hot_state_metadata[shard_id].oldest
    }

    pub fn num_hot_items(&self, shard_id: usize) -> usize {
        self.hot_state_metadata[shard_id].num_items
    }

    pub fn hot_value_bytes(&self, shard_id: usize) -> usize {
        self.hot_state_metadata[shard_id].total_value_bytes
    }

    fn update(
        &self,
        persisted_hot_state: Arc<dyn HotStateView>,
        persisted: &State,
        batched_updates: &BatchedStateUpdateRefs,
        per_version_updates: &PerVersionStateUpdateRefs,
        all_checkpoint_versions: &[Version],
        state_cache: &ShardedStateCache,
    ) -> Result<(Self, HotStateUpdates, ColdStateUpdates)> {
        let _timer = TIMER.timer_with(&["state__update"]);

        // 1. The update batch must begin at self.next_version().
        assert_eq!(self.next_version(), batched_updates.first_version);
        assert_eq!(self.next_version(), per_version_updates.first_version);
        // 2. The cache must be at a version equal or newer than `persisted`, otherwise
        //    updates between the cached version and the persisted version are potentially
        //    missed during the usage calculation.
        if persisted.next_version() > state_cache.next_version() {
            let msg = format!(
                "Persisted version ({}) is ahead of cache version ({}), possibly due to a fork.",
                persisted.next_version(),
                state_cache.next_version(),
            );
            warn!("{}", msg);
            bail!("{}", msg);
        }
        // 3. `self` must be at a version equal or newer than the cache, because we assume
        //    it is overlaid on top of the cache.
        assert!(self.next_version() >= state_cache.next_version());

        let overlay = self.make_delta(persisted);
        let config_changes = self.hot_state_config_changes(batched_updates, per_version_updates);
        let (
            (((shards, new_metadata), usage_delta_per_shard), hot_state_updates),
            cold_state_updates,
        ): ((((Vec<_>, Vec<_>), Vec<_>), Vec<_>), Vec<_>) = (
            state_cache.shards.as_slice(),
            overlay.shards.as_slice(),
            self.hot_state_metadata.as_slice(),
            batched_updates.shards.as_slice(),
            per_version_updates.shards.as_slice(),
        )
            .into_par_iter()
            .enumerate()
            .map(
                |(shard_id, (cache, overlay, hot_metadata, batched_updates, per_version))| {
                    let mut cursor = ConfigCursor::new(self.hot_state_config, &config_changes);
                    let mut lru = HotStateLRU::new(
                        cursor.current().max_items(shard_id),
                        cursor.current().max_bytes(shard_id),
                        Arc::clone(&persisted_hot_state),
                        overlay,
                        hot_metadata.latest,
                        hot_metadata.oldest,
                        hot_metadata.num_items,
                        hot_metadata.total_value_bytes,
                    );
                    let mut all_updates = per_version.iter();
                    let mut updates_per_block = Vec::with_capacity(all_checkpoint_versions.len());
                    let mut cold_writes_per_block =
                        Vec::with_capacity(all_checkpoint_versions.len());
                    for ckpt_version in all_checkpoint_versions {
                        let mut shard_updates = HotStateShardUpdates::default();
                        let mut cold_writes = Vec::new();
                        for (key, update) in
                            all_updates.take_while_ref(|(_k, u)| u.version <= *ckpt_version)
                        {
                            let key_hash = *key.crypto_hash_ref();
                            if let Some(op) = Self::apply_one_update(
                                &mut lru,
                                overlay,
                                cache,
                                key,
                                update,
                                cursor
                                    .for_update(update.version)
                                    .refresh_interval_versions(),
                                &mut cold_writes,
                            ) {
                                shard_updates.insert(key_hash, op);
                            }
                        }
                        // Only evict at the checkpoints.
                        let eviction_config = cursor.for_eviction(*ckpt_version);
                        lru.set_limits(
                            eviction_config.max_items(shard_id),
                            eviction_config.max_bytes(shard_id),
                        );
                        for (key_hash, slot) in lru.maybe_evict(*ckpt_version) {
                            assert!(slot.is_hot());
                            // Cold has an in-sync slot's value already.
                            if let ColdCopy::Behind { version } = slot.expect_cold_copy() {
                                cold_writes.push(ColdWrite {
                                    version: *ckpt_version,
                                    key_hash,
                                    state_key: slot.state_key().cloned(),
                                    value: slot.as_state_value_opt().cloned(),
                                    superseded_version: version,
                                });
                            }
                            shard_updates
                                .evict(key_hash, HotEvictionOp {
                                    eviction_version: *ckpt_version,
                                    superseded_version: Some(slot.expect_hot_since_version()),
                                })
                                .expect("LRU eviction must succeed.");
                        }
                        updates_per_block.push(shard_updates);
                        cold_writes_per_block.push(cold_writes);
                    }
                    assert!(
                        all_updates.next().is_none(),
                        "The last version must be a checkpoint."
                    );

                    let (new_items, new_head, new_tail, new_num_items, new_total_value_bytes) =
                        lru.into_updates();
                    let new_items = new_items.into_iter().collect_vec();

                    // TODO(aldenhu): change interface to take iter of ref
                    let new_layer = overlay.new_layer(&new_items);
                    let new_metadata = HotStateMetadata {
                        latest: new_head,
                        oldest: new_tail,
                        num_items: new_num_items,
                        total_value_bytes: new_total_value_bytes,
                    };
                    let new_usage = Self::usage_delta_for_shard(cache, overlay, batched_updates);
                    (
                        (((new_layer, new_metadata), new_usage), updates_per_block),
                        cold_writes_per_block,
                    )
                },
            )
            .unzip();
        let shards = Arc::new(shards.try_into().expect("Known to be 16 shards."));
        let new_metadata = new_metadata.try_into().expect("Known to be 16 shards.");
        let usage = self.update_usage(usage_delta_per_shard);
        let hot_state_updates = HotStateUpdates {
            shards: hot_state_updates
                .try_into()
                .expect("Known to be 16 shards."),
        };
        let cold_state_updates = ColdStateUpdates {
            shards: cold_state_updates
                .try_into()
                .expect("Known to be 16 shards."),
        };

        let new_config = config_changes
            .last()
            .map_or(self.hot_state_config, |(_version, config)| *config);
        Ok((
            State::new_with_updates(
                batched_updates.last_version(),
                shards,
                new_metadata,
                usage,
                new_config,
            ),
            hot_state_updates,
            cold_state_updates,
        ))
    }

    /// Changes to the on-chain hot state config in the updates, in version order.
    fn hot_state_config_changes(
        &self,
        batched_updates: &BatchedStateUpdateRefs,
        per_version_updates: &PerVersionStateUpdateRefs,
    ) -> Vec<(Version, EffectiveHotStateConfig)> {
        let key = &*ON_CHAIN_CONFIG_KEY;
        let shard_id = key.get_shard_id();
        // Avoid scanning the shard for the rare case.
        if !batched_updates.shards[shard_id].contains_key(&key) {
            return Vec::new();
        }
        per_version_updates.shards[shard_id]
            .iter()
            .filter(|(k, _update)| *k == key)
            .filter_map(|(_k, update)| {
                // Hotness ops don't change the value.
                let value_opt = update.state_op.as_state_value_opt()?;
                let config = self
                    .hot_state_config
                    .with_on_chain(value_opt.map(|value| value.bytes().as_ref()));
                info!(
                    version = update.version,
                    exists_on_chain = value_opt.is_some(),
                    effective_hot_state_config = ?config,
                    "On-chain hot state config updated."
                );
                Some((update.version, config))
            })
            .collect()
    }

    /// Applies one update to the LRU, and appends the cold write it makes, if any, to
    /// `cold_writes`. Returns `None` if the op is `MakeHot` and refresh is not necessary.
    fn apply_one_update(
        lru: &mut HotStateLRU,
        overlay: &LayeredMap<HashValue, StateSlot>,
        read_cache: &StateCacheShard,
        key: &StateKey,
        update: &StateUpdateRef,
        refresh_interval: Version,
        cold_writes: &mut Vec<ColdWrite>,
    ) -> Option<HotInsertionOp> {
        let key_hash = *key.crypto_hash_ref();
        if let Some(state_value_opt) = update.state_op.as_state_value_opt() {
            let old_slot = lru.get_slot(&key_hash);
            // TODO(HotState): skip when `defer_cold_writes_to_eviction` is on.
            cold_writes.push(ColdWrite {
                version: update.version,
                key_hash,
                state_key: Some(key.clone()),
                value: state_value_opt.cloned(),
                superseded_version: match &old_slot {
                    Some(slot) => slot.cold_value_version_opt(),
                    // `get_slot` has covered the overlay, so only the read cache is left.
                    None => Self::expect_cached_slot(read_cache, key).cold_value_version_opt(),
                },
            });

            let slot = update.to_result_slot((*key).clone()).unwrap();
            let cold_copy = slot.expect_cold_copy();
            let superseded_version = lru.insert_with_old_slot(key, slot, old_slot);
            return Some(HotInsertionOp {
                state_key: (*key).clone(),
                value: HotStateValue::new(state_value_opt.cloned(), update.version),
                value_version: state_value_opt.map(|_| update.version),
                cold_copy,
                superseded_version,
            });
        }

        if let Some(mut slot) = lru.get_slot(&key_hash) {
            let mut refreshed = true;
            let slot_to_insert = if slot.is_hot() {
                if slot
                    .expect_hot_since_version()
                    .saturating_add(refresh_interval)
                    <= update.version
                {
                    slot.refresh(update.version);
                } else {
                    refreshed = false;
                }
                slot
            } else {
                slot.to_hot(update.version)
            };
            if refreshed {
                let value_version = slot_to_insert.value_version_opt();
                let cold_copy = slot_to_insert.expect_cold_copy();
                let value = HotStateValue::clone_from_slot(&slot_to_insert);
                let superseded_version = lru.insert(key, slot_to_insert);
                Some(HotInsertionOp {
                    state_key: (*key).clone(),
                    value,
                    value_version,
                    cold_copy,
                    superseded_version,
                })
            } else {
                None
            }
        } else {
            let slot = Self::expect_old_slot(overlay, read_cache, key);
            assert!(slot.is_cold());
            let value_version = slot.value_version_opt();
            let slot = slot.to_hot(update.version);
            let cold_copy = slot.expect_cold_copy();
            let value = HotStateValue::clone_from_slot(&slot);
            let superseded_version = lru.insert(key, slot);
            Some(HotInsertionOp {
                state_key: (*key).clone(),
                value,
                value_version,
                cold_copy,
                superseded_version,
            })
        }
    }

    fn update_usage(&self, usage_delta_per_shard: Vec<(i64, i64)>) -> StateStorageUsage {
        assert_eq!(usage_delta_per_shard.len(), NUM_STATE_SHARDS);

        let (items_delta, bytes_delta) = usage_delta_per_shard
            .into_iter()
            .fold((0, 0), |(i1, b1), (i2, b2)| (i1 + i2, b1 + b2));
        StateStorageUsage::new(
            (self.usage().items() as i64 + items_delta) as usize,
            (self.usage().bytes() as i64 + bytes_delta) as usize,
        )
    }

    fn usage_delta_for_shard<'kv>(
        cache: &StateCacheShard,
        overlay: &LayeredMap<HashValue, StateSlot>,
        updates: &HashMap<&'kv StateKey, StateUpdateRef<'kv>>,
    ) -> (i64, i64) {
        let mut items_delta: i64 = 0;
        let mut bytes_delta: i64 = 0;
        for (k, v) in updates {
            let state_value_opt = match v.state_op.as_state_value_opt() {
                Some(value_opt) => value_opt,
                None => continue,
            };

            let key_size = k.size();
            if let Some(value) = state_value_opt {
                items_delta += 1;
                bytes_delta += (key_size + value.size()) as i64;
            }

            // n.b. all updated state items must be read and recorded in the state cache,
            // otherwise we can't calculate the correct usage.
            let old_slot = Self::expect_old_slot(overlay, cache, k);
            if old_slot.is_occupied() {
                items_delta -= 1;
                bytes_delta -= (key_size + old_slot.size()) as i64;
            }
        }
        (items_delta, bytes_delta)
    }

    fn expect_old_slot(
        overlay: &LayeredMap<HashValue, StateSlot>,
        cache: &StateCacheShard,
        key: &StateKey,
    ) -> StateSlot {
        if let Some(slot) = overlay.get(key.crypto_hash_ref()) {
            return slot;
        }

        // TODO(aldenhu): avoid cloning the state value (by not using DashMap)
        Self::expect_cached_slot(cache, key).value().clone()
    }

    fn expect_cached_slot<'a>(
        cache: &'a StateCacheShard,
        key: &StateKey,
    ) -> Ref<'a, StateKey, StateSlot> {
        cache
            .get(key)
            .unwrap_or_else(|| panic!("Key {:?} must exist in the cache.", key))
    }
}

/// The state at the last checkpoint, which is where the ledger ends, as only whole blocks are
/// committed.
#[derive(Clone, Debug, Deref)]
pub struct LedgerState {
    #[deref]
    last_checkpoint: State,
}

impl LedgerState {
    pub fn new(last_checkpoint: State) -> Self {
        Self { last_checkpoint }
    }

    pub fn new_empty(hot_state_config: HotStateConfig) -> Self {
        Self::new(State::new_empty(hot_state_config))
    }

    pub fn last_checkpoint(&self) -> &State {
        &self.last_checkpoint
    }

    /// In the execution pipeline, at the time of state update, the reads during execution
    /// have already been recorded.
    pub fn update_with_memorized_reads(
        &self,
        persisted_hot_view: Arc<dyn HotStateView>,
        persisted_snapshot: &State,
        updates: &StateUpdateRefs,
        reads: &ShardedStateCache,
    ) -> Result<(LedgerState, HotStateUpdates, ColdStateUpdates)> {
        let _timer = TIMER.timer_with(&["ledger_state__update"]);

        let (last_checkpoint, hot_state_updates, cold_state_updates) =
            if let Some(batched) = updates.for_last_checkpoint_batched() {
                self.last_checkpoint.update(
                    persisted_hot_view,
                    persisted_snapshot,
                    batched,
                    &updates.per_version,
                    updates.all_checkpoint_versions(),
                    reads,
                )?
            } else {
                (
                    self.last_checkpoint.clone(),
                    HotStateUpdates::new_empty(),
                    ColdStateUpdates::new_empty(),
                )
            };

        Ok((
            LedgerState::new(last_checkpoint),
            hot_state_updates,
            cold_state_updates,
        ))
    }

    /// Old values of the updated keys are read from `reader` at the version of the
    /// `persisted_snapshot`.
    pub fn update_with_db_reader(
        &self,
        persisted_snapshot: &State,
        hot_state: Arc<dyn HotStateView>,
        updates: &StateUpdateRefs,
        reader: Arc<dyn CheckpointStateReader>,
    ) -> Result<(LedgerState, HotStateUpdates, ColdStateUpdates)> {
        let state_view = CachedStateView::new_impl(
            StateViewId::Miscellaneous,
            reader,
            Arc::clone(&hot_state),
            persisted_snapshot.clone(),
            self.last_checkpoint.clone(),
        );
        state_view.prime_cache(updates, PrimingPolicy::All)?;

        self.update_with_memorized_reads(
            hot_state,
            persisted_snapshot,
            updates,
            state_view.memorized_reads(),
        )
    }

    pub fn is_the_same(&self, other: &Self) -> bool {
        self.last_checkpoint.is_the_same(&other.last_checkpoint)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state_store::state_view::hot_state_view::EmptyHotState;
    use aptos_types::{
        on_chain_config::{HotStateConfigV1, OnChainHotStateConfig},
        state_store::{
            hot_state::LRUEntry,
            state_slot::{ColdCopy, StateSlotKind},
            state_value::StateValue,
        },
        write_set::{BaseStateOp, WriteOp},
    };
    use std::{iter::once, num::NonZeroUsize};

    const TEST_CONFIG: HotStateConfig = HotStateConfig {
        max_items_per_shard: 100,
        max_bytes_per_shard: 10_000,
        refresh_interval_versions: 100,
        delete_on_restart: false,
    };

    /// Refresh interval used by the `apply_one_update` tests. Small so versions stay readable.
    const REFRESH: Version = 10;

    fn key(s: &str) -> StateKey {
        StateKey::raw(s.as_bytes())
    }

    fn val(s: &[u8]) -> StateValue {
        StateValue::new_legacy(s.to_vec().into())
    }

    fn khash(k: &StateKey) -> HashValue {
        *k.crypto_hash_ref()
    }

    fn upd<'a>(version: Version, state_op: &'a BaseStateOp) -> StateUpdateRef<'a> {
        StateUpdateRef { version, state_op }
    }

    /// Builds the (base, top) `MapLayer` pair for an overlay holding `entries`. The caller turns it
    /// into a `LayeredMap` with `top.view_layers_after(&base)`; splitting it this way keeps the
    /// layers owned by the test so the borrow checker is happy with the `LayeredMap` referencing
    /// them.
    fn layers(
        entries: &[(HashValue, StateSlot)],
    ) -> (
        MapLayer<HashValue, StateSlot>,
        MapLayer<HashValue, StateSlot>,
    ) {
        let base: MapLayer<HashValue, StateSlot> = MapLayer::new_family("test");
        let top = if entries.is_empty() {
            base.clone()
        } else {
            base.view_layers_after(&base).new_layer(entries)
        };
        (base, top)
    }

    fn empty_lru<'a>(overlay: &'a LayeredMap<HashValue, StateSlot>) -> HotStateLRU<'a> {
        HotStateLRU::new(
            NonZeroUsize::new(100).unwrap(),
            10_000,
            Arc::new(EmptyHotState),
            overlay,
            None,
            None,
            0,
            0,
        )
    }

    /// Caches `k` as vacant, like the read before a write to a new key.
    fn cache_vacant(cache: &StateCacheShard, k: &StateKey) {
        cache.insert(
            k.clone(),
            StateSlot::new(k.clone(), StateSlotKind::ColdVacant),
        );
    }

    /// The cold writes as `(version, value, superseded_version)`.
    fn cold_writes_summary(
        cold_writes: &[ColdWrite],
    ) -> Vec<(Version, Option<StateValue>, Option<Version>)> {
        cold_writes
            .iter()
            .map(|w| (w.version, w.value.clone(), w.superseded_version))
            .collect()
    }

    /// Makes `k` hot by applying a write at `version`. Returns nothing; just primes the LRU so a
    /// later `MakeHot` can exercise the refresh path.
    fn seed_hot(
        lru: &mut HotStateLRU<'_>,
        overlay: &LayeredMap<HashValue, StateSlot>,
        cache: &StateCacheShard,
        k: &StateKey,
        version: Version,
    ) {
        cache_vacant(cache, k);
        let op = BaseStateOp::Modification(val(b"v"));
        State::apply_one_update(
            lru,
            overlay,
            cache,
            k,
            &upd(version, &op),
            REFRESH,
            &mut vec![],
        );
    }

    /// Builds an empty `State` that is a child of `parent` at `version`, sharing the layer family
    /// rooted at `root` so delta/descendant queries remain valid.
    fn empty_descendant(root: &State, parent: &State, version: Version) -> State {
        let shards = std::array::from_fn(|i| {
            parent.shards()[i]
                .view_layers_after(&root.shards()[i])
                .new_layer(&[])
        });
        State::new_with_updates(
            Some(version),
            Arc::new(shards),
            Default::default(),
            StateStorageUsage::zero(),
            EffectiveHotStateConfig::from_local(TEST_CONFIG),
        )
    }

    // ===== apply_one_update: writes =====

    #[test]
    fn test_write_creation_inserts_hot_occupied() {
        let (base, top) = layers(&[]);
        let overlay = top.view_layers_after(&base);
        let cache = StateCacheShard::new();
        let mut lru = empty_lru(&overlay);

        let k = key("a");
        cache_vacant(&cache, &k);
        let op = BaseStateOp::Creation(val(b"v0"));
        let mut cold_writes = vec![];
        let result = State::apply_one_update(
            &mut lru,
            &overlay,
            &cache,
            &k,
            &upd(7, &op),
            REFRESH,
            &mut cold_writes,
        )
        .unwrap();

        assert_eq!(cold_writes_summary(&cold_writes), vec![(
            7,
            Some(val(b"v0")),
            None
        )]);
        assert_eq!(cold_writes[0].key_hash, khash(&k));
        assert_eq!(cold_writes[0].state_key, Some(k.clone()));
        assert_eq!(result.state_key, k);
        assert_eq!(result.value.value_opt(), Some(&val(b"v0")));
        assert_eq!(result.value.hot_since_version(), 7);
        assert_eq!(result.value_version, Some(7));
        assert_eq!(result.cold_copy, ColdCopy::InSync);
        assert_eq!(result.superseded_version, None);

        let slot = lru.get_slot(&khash(&k)).unwrap();
        assert!(slot.is_hot() && slot.is_occupied());
        assert_eq!(slot.expect_hot_since_version(), 7);
        assert_eq!(slot.expect_value_version(), 7);
    }

    #[test]
    fn test_write_deletion_inserts_hot_vacant() {
        let (base, top) = layers(&[]);
        let overlay = top.view_layers_after(&base);
        let cache = StateCacheShard::new();
        let mut lru = empty_lru(&overlay);

        // The key has a cold value at 2.
        let k = key("a");
        cache.insert(
            k.clone(),
            StateSlot::new(k.clone(), StateSlotKind::ColdOccupied {
                value_version: 2,
                value: val(b"v"),
            }),
        );
        let op = WriteOp::legacy_deletion().into_base_op();
        let mut cold_writes = vec![];
        let result = State::apply_one_update(
            &mut lru,
            &overlay,
            &cache,
            &k,
            &upd(3, &op),
            REFRESH,
            &mut cold_writes,
        )
        .unwrap();

        // The tombstone supersedes the cold row at 2.
        assert_eq!(cold_writes_summary(&cold_writes), vec![(3, None, Some(2))]);

        assert_eq!(result.value.value_opt(), None);
        assert_eq!(result.value.hot_since_version(), 3);
        assert_eq!(result.value_version, None);
        assert_eq!(result.cold_copy, ColdCopy::InSync);
        assert_eq!(result.superseded_version, None);

        let slot = lru.get_slot(&khash(&k)).unwrap();
        assert!(slot.is_hot() && !slot.is_occupied());
    }

    #[test]
    fn test_write_supersedes_existing_hot() {
        let (base, top) = layers(&[]);
        let overlay = top.view_layers_after(&base);
        let cache = StateCacheShard::new();
        let mut lru = empty_lru(&overlay);

        let k = key("a");
        cache_vacant(&cache, &k);
        let mut cold_writes = vec![];
        let op0 = BaseStateOp::Modification(val(b"v0"));
        State::apply_one_update(
            &mut lru,
            &overlay,
            &cache,
            &k,
            &upd(1, &op0),
            REFRESH,
            &mut cold_writes,
        );
        let op1 = BaseStateOp::Modification(val(b"v1"));
        let result = State::apply_one_update(
            &mut lru,
            &overlay,
            &cache,
            &k,
            &upd(5, &op1),
            REFRESH,
            &mut cold_writes,
        )
        .unwrap();

        // The second cold row supersedes the first.
        assert_eq!(cold_writes_summary(&cold_writes), vec![
            (1, Some(val(b"v0")), None),
            (5, Some(val(b"v1")), Some(1)),
        ]);

        // The second write supersedes the first, reporting the first's hot_since_version.
        assert_eq!(result.superseded_version, Some(1));
        assert_eq!(result.value.value_opt(), Some(&val(b"v1")));
        assert_eq!(result.value.hot_since_version(), 5);

        let slot = lru.get_slot(&khash(&k)).unwrap();
        assert_eq!(slot.expect_hot_since_version(), 5);
        // A write advances value_version too; a refresh (tested below) would not.
        assert_eq!(slot.expect_value_version(), 5);
    }

    // ===== apply_one_update: MakeHot promotion =====

    #[test]
    fn test_make_hot_promotes_cold_occupied_from_cache() {
        let (base, top) = layers(&[]);
        let overlay = top.view_layers_after(&base);
        let cache = StateCacheShard::new();
        let mut lru = empty_lru(&overlay);

        // The key was read cold (occupied) during execution and recorded in the cache.
        let k = key("a");
        cache.insert(
            k.clone(),
            StateSlot::new(k.clone(), StateSlotKind::ColdOccupied {
                value_version: 2,
                value: val(b"v"),
            }),
        );

        let op = BaseStateOp::MakeHot;
        let mut cold_writes = vec![];
        let result = State::apply_one_update(
            &mut lru,
            &overlay,
            &cache,
            &k,
            &upd(9, &op),
            REFRESH,
            &mut cold_writes,
        )
        .unwrap();

        // Promotion doesn't write to cold.
        assert!(cold_writes.is_empty());
        assert_eq!(result.superseded_version, None);
        // The value and its version carry over from the cold slot; only hot_since is new.
        assert_eq!(result.value_version, Some(2));
        assert_eq!(result.value.value_opt(), Some(&val(b"v")));
        assert_eq!(result.value.hot_since_version(), 9);
        assert_eq!(result.cold_copy, ColdCopy::InSync);

        let slot = lru.get_slot(&khash(&k)).unwrap();
        assert!(slot.is_hot() && slot.is_occupied());
        assert_eq!(slot.expect_hot_since_version(), 9);
        assert_eq!(slot.expect_value_version(), 2);
    }

    #[test]
    fn test_make_hot_promotes_cold_vacant_from_cache() {
        let (base, top) = layers(&[]);
        let overlay = top.view_layers_after(&base);
        let cache = StateCacheShard::new();
        let mut lru = empty_lru(&overlay);

        let k = key("a");
        cache.insert(
            k.clone(),
            StateSlot::new(k.clone(), StateSlotKind::ColdVacant),
        );

        let op = BaseStateOp::MakeHot;
        let result = State::apply_one_update(
            &mut lru,
            &overlay,
            &cache,
            &k,
            &upd(4, &op),
            REFRESH,
            &mut vec![],
        )
        .unwrap();

        assert_eq!(result.superseded_version, None);
        assert_eq!(result.value_version, None);
        assert_eq!(result.value.value_opt(), None);
        assert_eq!(result.value.hot_since_version(), 4);
        assert_eq!(result.cold_copy, ColdCopy::InSync);

        let slot = lru.get_slot(&khash(&k)).unwrap();
        assert!(slot.is_hot() && !slot.is_occupied());
    }

    #[test]
    fn test_make_hot_promotes_cold_slot_in_overlay() {
        // A key evicted to cold earlier in the speculative chain sits in the overlay, not the
        // cache. MakeHot must find it there and re-promote it.
        let k = key("a");
        let kh = khash(&k);
        let cold = StateSlot::new(k.clone(), StateSlotKind::ColdOccupied {
            value_version: 1,
            value: val(b"v"),
        });
        let (base, top) = layers(&[(kh, cold)]);
        let overlay = top.view_layers_after(&base);
        let cache = StateCacheShard::new();
        let mut lru = empty_lru(&overlay);

        let op = BaseStateOp::MakeHot;
        let result = State::apply_one_update(
            &mut lru,
            &overlay,
            &cache,
            &k,
            &upd(6, &op),
            REFRESH,
            &mut vec![],
        )
        .unwrap();

        assert_eq!(result.superseded_version, None);
        assert_eq!(result.value_version, Some(1));
        assert_eq!(result.value.hot_since_version(), 6);

        let slot = lru.get_slot(&kh).unwrap();
        assert!(slot.is_hot());
        assert_eq!(slot.expect_hot_since_version(), 6);
    }

    // ===== apply_one_update: refresh interval =====

    #[test]
    fn test_make_hot_refresh_below_interval_is_noop() {
        let (base, top) = layers(&[]);
        let overlay = top.view_layers_after(&base);
        let cache = StateCacheShard::new();
        let mut lru = empty_lru(&overlay);

        let k = key("a");
        seed_hot(&mut lru, &overlay, &cache, &k, 0); // hot since 0

        // 0 + 10 <= 9 is false: not enough versions elapsed, no refresh, no op emitted.
        let op = BaseStateOp::MakeHot;
        let result = State::apply_one_update(
            &mut lru,
            &overlay,
            &cache,
            &k,
            &upd(9, &op),
            REFRESH,
            &mut vec![],
        );

        assert!(result.is_none(), "below-interval make-hot must not refresh");
        let slot = lru.get_slot(&khash(&k)).unwrap();
        assert_eq!(
            slot.expect_hot_since_version(),
            0,
            "hot_since must be unchanged"
        );
    }

    #[test]
    fn test_make_hot_refresh_at_interval_boundary() {
        let (base, top) = layers(&[]);
        let overlay = top.view_layers_after(&base);
        let cache = StateCacheShard::new();
        let mut lru = empty_lru(&overlay);

        let k = key("a");
        seed_hot(&mut lru, &overlay, &cache, &k, 0); // hot since 0

        // 0 + 10 <= 10 is true: refresh fires exactly at the boundary.
        let op = BaseStateOp::MakeHot;
        let result = State::apply_one_update(
            &mut lru,
            &overlay,
            &cache,
            &k,
            &upd(10, &op),
            REFRESH,
            &mut vec![],
        )
        .expect("boundary make-hot must refresh");

        assert_eq!(result.superseded_version, Some(0));
        assert_eq!(result.value.hot_since_version(), 10);
        // The value is untouched by a refresh; only hot_since advances.
        assert_eq!(result.value_version, Some(0));
        assert_eq!(result.value.value_opt(), Some(&val(b"v")));

        let slot = lru.get_slot(&khash(&k)).unwrap();
        assert_eq!(slot.expect_hot_since_version(), 10);
    }

    #[test]
    fn test_make_hot_refresh_above_interval() {
        let (base, top) = layers(&[]);
        let overlay = top.view_layers_after(&base);
        let cache = StateCacheShard::new();
        let mut lru = empty_lru(&overlay);

        let k = key("a");
        seed_hot(&mut lru, &overlay, &cache, &k, 0);

        let op = BaseStateOp::MakeHot;
        let result = State::apply_one_update(
            &mut lru,
            &overlay,
            &cache,
            &k,
            &upd(11, &op),
            REFRESH,
            &mut vec![],
        )
        .expect("above-interval make-hot must refresh");

        assert_eq!(result.superseded_version, Some(0));
        assert_eq!(result.value.hot_since_version(), 11);
    }

    #[test]
    fn test_make_hot_zero_interval_refreshes() {
        let (base, top) = layers(&[]);
        let overlay = top.view_layers_after(&base);
        let cache = StateCacheShard::new();
        let mut lru = empty_lru(&overlay);

        let k = key("a");
        seed_hot(&mut lru, &overlay, &cache, &k, 0);

        // refresh_interval == 0: any later version refreshes (0 + 0 <= 1).
        let op = BaseStateOp::MakeHot;
        let result =
            State::apply_one_update(&mut lru, &overlay, &cache, &k, &upd(1, &op), 0, &mut vec![])
                .expect("zero interval always refreshes");
        assert_eq!(result.value.hot_since_version(), 1);
    }

    #[test]
    fn test_make_hot_max_interval_never_refreshes() {
        let (base, top) = layers(&[]);
        let overlay = top.view_layers_after(&base);
        let cache = StateCacheShard::new();
        let mut lru = empty_lru(&overlay);

        let k = key("a");
        seed_hot(&mut lru, &overlay, &cache, &k, 1);

        let op = BaseStateOp::MakeHot;
        let result = State::apply_one_update(
            &mut lru,
            &overlay,
            &cache,
            &k,
            &upd(100, &op),
            Version::MAX,
            &mut vec![],
        );
        assert!(result.is_none());
    }

    // ===== apply_one_update: cold copy =====

    #[test]
    fn test_cold_copy_kept_by_refresh_and_reset_by_write() {
        let (base, top) = layers(&[]);
        let overlay = top.view_layers_after(&base);
        let cache = StateCacheShard::new();
        let mut lru = empty_lru(&overlay);

        let k = key("a");
        let behind = ColdCopy::Behind { version: Some(1) };
        lru.insert(
            &k,
            StateSlot::new(k.clone(), StateSlotKind::HotOccupied {
                value_version: 2,
                value: val(b"v"),
                hot_since_version: 2,
                cold_copy: behind,
                lru_info: LRUEntry::uninitialized(),
            }),
        );

        let op = BaseStateOp::MakeHot;
        let result = State::apply_one_update(
            &mut lru,
            &overlay,
            &cache,
            &k,
            &upd(20, &op),
            REFRESH,
            &mut vec![],
        )
        .unwrap();
        assert_eq!(result.cold_copy, behind);
        assert_eq!(lru.get_slot(&khash(&k)).unwrap().expect_cold_copy(), behind);

        // The write goes to cold too, superseding the cold row at 1.
        let op = BaseStateOp::Modification(val(b"v1"));
        let mut cold_writes = vec![];
        let result = State::apply_one_update(
            &mut lru,
            &overlay,
            &cache,
            &k,
            &upd(21, &op),
            REFRESH,
            &mut cold_writes,
        )
        .unwrap();
        assert_eq!(cold_writes_summary(&cold_writes), vec![(
            21,
            Some(val(b"v1")),
            Some(1)
        )]);
        assert_eq!(result.cold_copy, ColdCopy::InSync);
        assert_eq!(
            lru.get_slot(&khash(&k)).unwrap().expect_cold_copy(),
            ColdCopy::InSync
        );
    }

    #[test]
    fn test_write_supersedes_cold_slot_in_overlay() {
        // A key evicted earlier in the speculative chain sits in the overlay as a cold slot, and
        // the read cache may not have it.
        let k = key("a");
        let cold = StateSlot::new(k.clone(), StateSlotKind::ColdOccupied {
            value_version: 1,
            value: val(b"v"),
        });
        let (base, top) = layers(&[(khash(&k), cold)]);
        let overlay = top.view_layers_after(&base);
        let cache = StateCacheShard::new();
        let mut lru = empty_lru(&overlay);

        let op = BaseStateOp::Modification(val(b"v1"));
        let mut cold_writes = vec![];
        let result = State::apply_one_update(
            &mut lru,
            &overlay,
            &cache,
            &k,
            &upd(6, &op),
            REFRESH,
            &mut cold_writes,
        )
        .unwrap();

        assert_eq!(cold_writes_summary(&cold_writes), vec![(
            6,
            Some(val(b"v1")),
            Some(1)
        )]);
        assert_eq!(result.superseded_version, None);
    }

    #[test]
    fn test_write_after_deletion_supersedes_nothing() {
        let (base, top) = layers(&[]);
        let overlay = top.view_layers_after(&base);
        let cache = StateCacheShard::new();
        let mut lru = empty_lru(&overlay);

        let k = key("a");
        cache_vacant(&cache, &k);
        let mut cold_writes = vec![];
        for (version, op) in [
            (1, BaseStateOp::Creation(val(b"v0"))),
            (2, WriteOp::legacy_deletion().into_base_op()),
            (3, BaseStateOp::Creation(val(b"v1"))),
        ] {
            State::apply_one_update(
                &mut lru,
                &overlay,
                &cache,
                &k,
                &upd(version, &op),
                REFRESH,
                &mut cold_writes,
            );
        }

        // The tombstone at 2 is stale from its own version, so the row at 3 supersedes nothing.
        assert_eq!(cold_writes_summary(&cold_writes), vec![
            (1, Some(val(b"v0")), None),
            (2, None, Some(1)),
            (3, Some(val(b"v1")), None),
        ]);
    }

    // ===== usage accounting =====

    #[test]
    fn test_update_usage_sums_deltas() {
        let state = State::new_at_version(
            Some(0),
            StateStorageUsage::new(10, 1000),
            EffectiveHotStateConfig::from_local(TEST_CONFIG),
        );
        let mut deltas = vec![(0i64, 0i64); NUM_STATE_SHARDS];
        deltas[0] = (3, 100);
        deltas[5] = (-1, -40);
        let usage = state.update_usage(deltas);
        assert_eq!(usage.items(), 12);
        assert_eq!(usage.bytes(), 1060);
    }

    #[test]
    fn test_usage_delta_new_occupied_key() {
        let (base, top) = layers(&[]);
        let overlay = top.view_layers_after(&base);
        let cache = StateCacheShard::new();

        // A newly created key was read cold-absent, so the cache holds a ColdVacant slot.
        let k = key("a");
        cache.insert(
            k.clone(),
            StateSlot::new(k.clone(), StateSlotKind::ColdVacant),
        );
        let op = BaseStateOp::Creation(val(b"hello"));
        let mut updates = HashMap::new();
        updates.insert(&k, upd(1, &op));

        let (items, bytes) = State::usage_delta_for_shard(&cache, &overlay, &updates);
        assert_eq!(items, 1);
        assert_eq!(bytes as usize, k.size() + val(b"hello").size());
    }

    #[test]
    fn test_usage_delta_overwrite_changes_bytes_only() {
        let (base, top) = layers(&[]);
        let overlay = top.view_layers_after(&base);
        let cache = StateCacheShard::new();

        let k = key("a");
        cache.insert(
            k.clone(),
            StateSlot::new(k.clone(), StateSlotKind::ColdOccupied {
                value_version: 0,
                value: val(b"x"),
            }),
        );
        let op = BaseStateOp::Modification(val(b"yyyy"));
        let mut updates = HashMap::new();
        updates.insert(&k, upd(1, &op));

        let (items, bytes) = State::usage_delta_for_shard(&cache, &overlay, &updates);
        // Item count unchanged; the key size cancels, leaving only the value-size difference.
        assert_eq!(items, 0);
        assert_eq!(bytes, val(b"yyyy").size() as i64 - val(b"x").size() as i64);
    }

    #[test]
    fn test_usage_delta_deletion_removes_item() {
        let (base, top) = layers(&[]);
        let overlay = top.view_layers_after(&base);
        let cache = StateCacheShard::new();

        let k = key("a");
        cache.insert(
            k.clone(),
            StateSlot::new(k.clone(), StateSlotKind::ColdOccupied {
                value_version: 0,
                value: val(b"x"),
            }),
        );
        let op = WriteOp::legacy_deletion().into_base_op();
        let mut updates = HashMap::new();
        updates.insert(&k, upd(1, &op));

        let (items, bytes) = State::usage_delta_for_shard(&cache, &overlay, &updates);
        assert_eq!(items, -1);
        assert_eq!(bytes, -((k.size() + val(b"x").size()) as i64));
    }

    #[test]
    fn test_usage_delta_make_hot_ignored() {
        let (base, top) = layers(&[]);
        let overlay = top.view_layers_after(&base);
        let cache = StateCacheShard::new();

        // MakeHot carries no value change, so it never touches usage (and never reads the cache).
        let k = key("a");
        let op = BaseStateOp::MakeHot;
        let mut updates = HashMap::new();
        updates.insert(&k, upd(1, &op));

        let (items, bytes) = State::usage_delta_for_shard(&cache, &overlay, &updates);
        assert_eq!((items, bytes), (0, 0));
    }

    // ===== State / LedgerState accessors and invariants =====

    #[test]
    fn test_version_accessors() {
        let empty = State::new_empty(TEST_CONFIG);
        assert_eq!(empty.next_version(), 0);
        assert_eq!(empty.version(), None);

        let at5 = State::new_at_version(
            Some(5),
            StateStorageUsage::new(1, 2),
            EffectiveHotStateConfig::from_local(TEST_CONFIG),
        );
        assert_eq!(at5.next_version(), 6);
        assert_eq!(at5.version(), Some(5));
        assert_eq!(at5.usage().items(), 1);
        assert_eq!(at5.usage().bytes(), 2);
    }

    #[test]
    fn test_is_the_same() {
        let a = State::new_empty(TEST_CONFIG);
        assert!(a.is_the_same(&a.clone()));
        let b = State::new_empty(TEST_CONFIG);
        assert!(!a.is_the_same(&b));
    }

    #[test]
    fn test_descendant_and_delta_base() {
        let s0 = State::new_empty(TEST_CONFIG);
        let s1 = empty_descendant(&s0, &s0, 0);

        assert!(s1.is_descendant_of(&s0));
        assert!(s0.can_be_delta_base_of(&s1));
        assert!(s0.can_be_delta_base_of(&s0));

        // A state from an independent layer family cannot serve as a delta base.
        let other = State::new_empty(TEST_CONFIG);
        assert!(!other.can_be_delta_base_of(&s1));
    }

    #[test]
    fn test_hot_state_metadata_accessors() {
        let mut md: [HotStateMetadata; NUM_STATE_SHARDS] = Default::default();
        let head = HashValue::new([1u8; HashValue::LENGTH]);
        let tail = HashValue::new([2u8; HashValue::LENGTH]);
        md[3] = HotStateMetadata::new(Some(head), Some(tail), 5, 999);

        let state = State::new_at_version_with_hot_state_metadata(
            Some(0),
            StateStorageUsage::zero(),
            EffectiveHotStateConfig::from_local(TEST_CONFIG),
            md,
        );

        assert_eq!(state.latest_hot_key(3), Some(head));
        assert_eq!(state.oldest_hot_key(3), Some(tail));
        assert_eq!(state.num_hot_items(3), 5);
        assert_eq!(state.hot_value_bytes(3), 999);
        // Untouched shards stay at their defaults.
        assert_eq!(state.latest_hot_key(0), None);
        assert_eq!(state.num_hot_items(0), 0);
    }

    #[test]
    fn test_ledger_state_empty() {
        let ls = LedgerState::new_empty(TEST_CONFIG);
        assert_eq!(ls.last_checkpoint().next_version(), 0);
    }

    // ===== on-chain config changes =====

    fn on_chain_config_op(
        max_items: u64,
        max_bytes: u64,
        refresh_interval_versions: Version,
    ) -> BaseStateOp {
        let config = OnChainHotStateConfig::V1(HotStateConfigV1 {
            max_items_per_shard: vec![max_items; NUM_STATE_SHARDS],
            max_bytes_per_shard: vec![max_bytes; NUM_STATE_SHARDS],
            refresh_interval_versions,
            max_promotion_bytes_per_block: 0,
            defer_cold_writes_to_eviction: false,
        });
        let bytes = bcs::to_bytes(&bcs::to_bytes(&config).unwrap()).unwrap();
        BaseStateOp::Creation(StateValue::new_legacy(bytes.into()))
    }

    fn creations(keys: &[StateKey]) -> Vec<(StateKey, BaseStateOp)> {
        keys.iter()
            .map(|k| (k.clone(), BaseStateOp::Creation(val(b"v"))))
            .collect()
    }

    /// Applies one write set per version on top of `parent`.
    fn apply_write_sets(
        persisted: &State,
        parent: &LedgerState,
        write_sets: &[Vec<(StateKey, BaseStateOp)>],
        checkpoint_indices: Vec<usize>,
    ) -> (LedgerState, HotStateUpdates, ColdStateUpdates) {
        apply_write_sets_on_hot_state(
            Arc::new(EmptyHotState),
            persisted,
            parent,
            write_sets,
            checkpoint_indices,
        )
    }

    /// Like `apply_write_sets`, with `persisted_hot_state` as the hot state at `persisted`.
    fn apply_write_sets_on_hot_state(
        persisted_hot_state: Arc<dyn HotStateView>,
        persisted: &State,
        parent: &LedgerState,
        write_sets: &[Vec<(StateKey, BaseStateOp)>],
        checkpoint_indices: Vec<usize>,
    ) -> (LedgerState, HotStateUpdates, ColdStateUpdates) {
        let updates = StateUpdateRefs::index(
            parent.next_version(),
            write_sets.iter().map(|ws| ws.iter().map(|(k, op)| (k, op))),
            write_sets.len(),
            checkpoint_indices,
        );
        // Newly created keys were read as nonexistent.
        let reads = ShardedStateCache::new_empty(persisted.version());
        for (k, op) in write_sets.iter().flatten() {
            if matches!(op, BaseStateOp::Creation(_)) {
                reads.try_insert(k, &StateSlot::new(k.clone(), StateSlotKind::ColdVacant));
            }
        }
        parent
            .update_with_memorized_reads(persisted_hot_state, persisted, &updates, &reads)
            .unwrap()
    }

    #[test]
    fn test_on_chain_config_change_evicts_at_its_checkpoint() {
        let keys = (0..64).map(|i| key(&format!("k{i}"))).collect_vec();
        let mut num_keys = [0; NUM_STATE_SHARDS];
        for k in keys.iter().chain(once(&*ON_CHAIN_CONFIG_KEY)) {
            num_keys[k.get_shard_id()] += 1;
        }
        let config_shard = ON_CHAIN_CONFIG_KEY.get_shard_id();

        // Each of `keys` takes 33 bytes (key hash and a 1-byte value), so either cap keeps the
        // newest item in each shard, except that the config alone exceeds the byte cap.
        for (max_items, max_bytes, num_hot_in_config_shard) in [(1, u64::MAX, 1), (100, 33, 0)] {
            let empty = LedgerState::new_empty(TEST_CONFIG);
            // Like a reconfig txn, v1 shrinks the hot state and is a checkpoint.
            let write_sets = [creations(&keys), vec![(
                ON_CHAIN_CONFIG_KEY.clone(),
                on_chain_config_op(max_items, max_bytes, 100),
            )]];
            let (state, updates, _) = apply_write_sets(&empty, &empty, &write_sets, vec![0, 1]);

            for shard_id in 0..NUM_STATE_SHARDS {
                let num_hot = if shard_id == config_shard {
                    num_hot_in_config_shard
                } else {
                    num_keys[shard_id].min(1)
                };
                assert_eq!(state.num_hot_items(shard_id), num_hot);
                let [before, at_change] = &updates.shards[shard_id][..] else {
                    panic!("Expected two blocks.");
                };
                // None at v0, before the change.
                assert!(before.evictions.is_empty());
                let evictions = &at_change.evictions;
                assert_eq!(evictions.len(), num_keys[shard_id] - num_hot);
                assert!(evictions.values().all(|op| op.eviction_version == 1));
            }
            let config = state.hot_state_config;
            assert_eq!(config.max_items(0).get() as u64, max_items);
            assert_eq!(config.max_bytes(0) as u64, max_bytes);
        }
    }

    #[test]
    fn test_on_chain_config_change_applies_to_later_updates() {
        let empty = LedgerState::new_empty(TEST_CONFIG);
        let k = key("a");
        let (state, ..) = apply_write_sets(
            &empty,
            &empty,
            &[creations(std::slice::from_ref(&k))],
            vec![0],
        );
        let refreshed = |updates: &HotStateUpdates| {
            updates.shards[k.get_shard_id()]
                .iter()
                .any(|block| block.insertions.contains_key(&khash(&k)))
        };

        // `k` became hot at v0. With the local refresh interval (100), a promotion at v1 doesn't
        // refresh it, while the new interval (1) would.
        let write_sets = [vec![
            (
                ON_CHAIN_CONFIG_KEY.clone(),
                on_chain_config_op(100, u64::MAX, 1),
            ),
            (k.clone(), BaseStateOp::MakeHot),
        ]];
        let (state, updates, _) = apply_write_sets(&empty, &state, &write_sets, vec![0]);
        assert!(!refreshed(&updates));

        let write_sets = [vec![(k.clone(), BaseStateOp::MakeHot)]];
        let (_state, updates, _) = apply_write_sets(&empty, &state, &write_sets, vec![0]);
        assert!(refreshed(&updates));
    }

    #[test]
    fn test_on_chain_config_change_independent_of_batching() {
        let empty = LedgerState::new_empty(TEST_CONFIG);
        let keys = (0..48).map(|i| key(&format!("k{i}"))).collect_vec();
        let write_sets = [
            creations(&keys[..32]),
            vec![
                (
                    ON_CHAIN_CONFIG_KEY.clone(),
                    on_chain_config_op(2, u64::MAX, 1),
                ),
                (keys[0].clone(), BaseStateOp::MakeHot),
            ],
            vec![(keys[1].clone(), BaseStateOp::MakeHot)],
            creations(&keys[32..]),
        ];

        // Blocks [v0], [v1, v2] and [v3]. All in one batch, like replaying write sets on restart.
        let (one_batch, ..) = apply_write_sets(&empty, &empty, &write_sets, vec![0, 2, 3]);
        let a = one_batch.last_checkpoint();
        // Split right before the change, and right after it so it carries over to the next batch.
        for (split_at, first_checkpoints, second_checkpoints) in
            [(1, vec![0], vec![1, 2]), (3, vec![0, 2], vec![0])]
        {
            let (first, ..) =
                apply_write_sets(&empty, &empty, &write_sets[..split_at], first_checkpoints);
            let (two_batches, ..) =
                apply_write_sets(&empty, &first, &write_sets[split_at..], second_checkpoints);

            let b = two_batches.last_checkpoint();
            assert_eq!(a.hot_state_config, b.hot_state_config);
            for shard_id in 0..NUM_STATE_SHARDS {
                assert_eq!(a.num_hot_items(shard_id), b.num_hot_items(shard_id));
                assert_eq!(a.latest_hot_key(shard_id), b.latest_hot_key(shard_id));
                assert_eq!(a.oldest_hot_key(shard_id), b.oldest_hot_key(shard_id));
            }
        }
        // The shrink did happen.
        assert!((0..NUM_STATE_SHARDS).all(|i| one_batch.last_checkpoint().num_hot_items(i) <= 2));
    }

    // ===== hot state updates per block =====

    #[test]
    fn test_hot_state_updates_per_block() {
        let [a, b] = (0..)
            .map(|i| key(&format!("k{i}")))
            .filter(|k| k.get_shard_id() == 0)
            .take(2)
            .collect_vec()
            .try_into()
            .unwrap();
        let empty = LedgerState::new_empty(HotStateConfig {
            max_items_per_shard: 1,
            ..TEST_CONFIG
        });
        // One block per version, and each write evicts the other key at the end of its block.
        let write_sets = [
            creations(std::slice::from_ref(&a)),
            creations(std::slice::from_ref(&b)),
            creations(std::slice::from_ref(&a)),
        ];
        let (_state, updates, _) = apply_write_sets(&empty, &empty, &write_sets, vec![0, 1, 2]);

        let blocks = &updates.shards[0];
        assert_eq!(blocks.len(), 3);
        let insertion = |block: usize, k: &StateKey| {
            let op = &blocks[block].insertions[&khash(k)];
            (op.value.hot_since_version(), op.superseded_version)
        };
        let eviction = |block: usize, k: &StateKey| {
            let op = &blocks[block].evictions[&khash(k)];
            (op.eviction_version, op.superseded_version)
        };

        assert_eq!(blocks[0].insertions.len(), 1);
        assert_eq!(insertion(0, &a), (0, None));
        assert!(blocks[0].evictions.is_empty());

        // `b` written and `a` evicted in the same block, `a` superseding its row from block 0.
        assert_eq!(blocks[1].insertions.len(), 1);
        assert_eq!(insertion(1, &b), (1, None));
        assert_eq!(blocks[1].evictions.len(), 1);
        assert_eq!(eviction(1, &a), (1, Some(0)));

        // `a` is written again. Its tombstone at v1 prunes itself, so the new row supersedes
        // nothing.
        assert_eq!(blocks[2].insertions.len(), 1);
        assert_eq!(insertion(2, &a), (2, None));
        assert_eq!(blocks[2].evictions.len(), 1);
        assert_eq!(eviction(2, &b), (2, Some(1)));
    }

    #[test]
    fn test_cold_writes_per_block() {
        let [a, b] = (0..)
            .map(|i| key(&format!("k{i}")))
            .filter(|k| k.get_shard_id() == 0)
            .take(2)
            .collect_vec()
            .try_into()
            .unwrap();
        let empty = LedgerState::new_empty(HotStateConfig {
            max_items_per_shard: 1,
            ..TEST_CONFIG
        });
        let modify = |k: &StateKey, v: &[u8]| (k.clone(), BaseStateOp::Modification(val(v)));
        // Blocks [v0, v1], [v2] and [v3, v4]. Writing `b` at v2 evicts `a`, and the promotion at v4
        // doesn't write to cold.
        let write_sets = [
            creations(std::slice::from_ref(&a)),
            vec![modify(&a, b"a1")],
            creations(std::slice::from_ref(&b)),
            vec![modify(&a, b"a3")],
            vec![(b.clone(), BaseStateOp::MakeHot)],
        ];
        let (_state, _hot, cold) = apply_write_sets(&empty, &empty, &write_sets, vec![1, 2, 4]);

        let blocks = cold.shards[0]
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
        assert_eq!(blocks, vec![
            vec![
                (0, a.clone(), Some(val(b"v")), None),
                (1, a.clone(), Some(val(b"a1")), Some(0)),
            ],
            vec![(2, b.clone(), Some(val(b"v")), None)],
            // `a` is cold after the eviction, and still supersedes its row at v1.
            vec![(3, a.clone(), Some(val(b"a3")), Some(1))],
        ]);
        for (shard_id, blocks) in cold.shards.iter().enumerate() {
            assert_eq!(blocks.len(), 3);
            if shard_id != 0 {
                assert!(blocks.iter().all(Vec::is_empty));
            }
        }
    }

    struct BaseHotState(HashMap<HashValue, StateSlot>);

    impl HotStateView for BaseHotState {
        fn get_state_slot(&self, key_hash: &HashValue) -> Option<StateSlot> {
            self.0.get(key_hash).cloned()
        }
    }

    #[test]
    fn test_cold_writes_of_evictions() {
        let [a, b, c, d, e, f, g, h, i] = (0..)
            .map(|i| key(&format!("k{i}")))
            .filter(|k| k.get_shard_id() == 0)
            .take(9)
            .collect_vec()
            .try_into()
            .unwrap();
        let config = HotStateConfig {
            max_items_per_shard: 4,
            refresh_interval_versions: 1,
            ..TEST_CONFIG
        };

        // The hot state base at v9, from newest to oldest: d, c, b, a. Cold is behind on all but c.
        // Like every slot in the base, they have no key.
        let occupied = |version, value: &[u8], cold_copy| StateSlotKind::HotOccupied {
            value_version: version,
            value: val(value),
            hot_since_version: version,
            cold_copy,
            lru_info: LRUEntry::uninitialized(),
        };
        let base = [
            (&a, occupied(5, b"a", ColdCopy::Behind { version: Some(1) })),
            (&b, StateSlotKind::HotVacant {
                hot_since_version: 6,
                cold_copy: ColdCopy::Behind { version: Some(2) },
                lru_info: LRUEntry::uninitialized(),
            }),
            (&c, occupied(7, b"c", ColdCopy::InSync)),
            (&d, occupied(8, b"d", ColdCopy::Behind { version: Some(3) })),
        ];
        let base: HashMap<_, _> = base
            .iter()
            .enumerate()
            .map(|(i, (k, kind))| {
                let lru_info = LRUEntry {
                    prev: base.get(i + 1).map(|(k, _)| khash(k)),
                    next: i.checked_sub(1).map(|i| khash(base[i].0)),
                };
                let slot = StateSlot::new_without_state_key(kind.clone().with_lru_info(lru_info));
                (khash(k), slot)
            })
            .collect();
        let mut metadata: [HotStateMetadata; NUM_STATE_SHARDS] = Default::default();
        metadata[0] = HotStateMetadata::new(
            Some(khash(&d)),
            Some(khash(&a)),
            4,
            base.values().map(StateSlot::size).sum(),
        );
        let persisted = State::new_at_version_with_hot_state_metadata(
            Some(9),
            StateStorageUsage::zero(),
            EffectiveHotStateConfig::from_local(config),
            metadata,
        );

        // Blocks [v10], [v11] and [v12]. Refreshing d at v10 gives it its key back.
        let write_sets = [
            vec![
                (e.clone(), BaseStateOp::Creation(val(b"v"))),
                (d.clone(), BaseStateOp::MakeHot),
            ],
            creations(&[f.clone(), g.clone()]),
            creations(&[h.clone(), i.clone()]),
        ];
        let (_state, _hot, cold) = apply_write_sets_on_hot_state(
            Arc::new(BaseHotState(base)),
            &persisted,
            &LedgerState::new(persisted.clone()),
            &write_sets,
            vec![0, 1, 2],
        );

        let blocks = cold.shards[0]
            .iter()
            .map(|writes| {
                writes
                    .iter()
                    .map(|w| {
                        if let Some(k) = &w.state_key {
                            assert_eq!(khash(k), w.key_hash);
                        }
                        (
                            w.version,
                            w.key_hash,
                            w.state_key.is_some(),
                            w.value.clone(),
                            w.superseded_version,
                        )
                    })
                    .collect_vec()
            })
            .collect_vec();
        let creations_at = |version, keys: &[&StateKey]| {
            keys.iter()
                .map(|k| khash(k))
                .sorted()
                .map(|key_hash| (version, key_hash, true, Some(val(b"v")), None))
                .collect_vec()
        };
        let eviction = |version, k: &StateKey, has_key, value, superseded_version| {
            vec![(version, khash(k), has_key, value, superseded_version)]
        };
        assert_eq!(blocks, vec![
            // Evictions come after the value writes.
            [
                creations_at(10, &[&e]),
                eviction(10, &a, false, Some(val(b"a")), Some(1)),
            ]
            .concat(),
            // b is written as a deletion. Cold already has c.
            [
                creations_at(11, &[&f, &g]),
                eviction(11, &b, false, None, Some(2)),
            ]
            .concat(),
            // Cold already has e.
            [
                creations_at(12, &[&h, &i]),
                eviction(12, &d, true, Some(val(b"d")), Some(3)),
            ]
            .concat(),
        ]);
    }
}

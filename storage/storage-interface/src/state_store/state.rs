// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

use crate::{
    metrics::TIMER,
    state_store::{
        hot_state::HotStateLRU,
        hot_state_config::{ConfigCursor, EffectiveHotStateConfig, ON_CHAIN_CONFIG_KEY},
        state_delta::StateDelta,
        state_update_refs::{BatchedStateUpdateRefs, StateUpdateRefs},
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

#[derive(Clone, Copy, Debug, Default)]
pub struct HotStateMetadata {
    pub(crate) latest: Option<HashValue>,
    pub(crate) oldest: Option<HashValue>,
    pub(crate) num_items: usize,
    pub(crate) total_value_bytes: usize,
    pub(crate) item_delta: isize,
}

impl HotStateMetadata {
    pub fn new(
        latest: Option<HashValue>,
        oldest: Option<HashValue>,
        num_items: usize,
        total_value_bytes: usize,
        item_delta: isize,
    ) -> Self {
        Self {
            latest,
            oldest,
            num_items,
            total_value_bytes,
            item_delta,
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

    /// The state item count, given the cold JMT leaf count. Cold lacks creations and deletions
    /// still deferred in hot state.
    pub fn item_count_with_hot_state(&self, cold_items: usize) -> usize {
        let delta = self
            .hot_state_metadata
            .iter()
            .map(|shard| shard.item_delta)
            .sum();
        cold_items
            .checked_add_signed(delta)
            .expect("Invalid state item count")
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
        updates: &StateUpdateRefs,
        state_cache: &ShardedStateCache,
    ) -> Result<(Self, HotStateUpdates, ColdStateUpdates)> {
        let Some(batched_updates) = updates.for_last_checkpoint_batched() else {
            return Ok((
                self.clone(),
                HotStateUpdates::new_empty(),
                ColdStateUpdates::new_empty(),
            ));
        };
        let _timer = TIMER.timer_with(&["state__update"]);

        // 1. The update batch must begin at self.next_version().
        assert_eq!(self.next_version(), batched_updates.first_version);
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
        let config_changes = self.hot_state_config_changes(updates);
        let updated_shards: Vec<_> = (0..NUM_STATE_SHARDS)
            .into_par_iter()
            .map(|shard_id| {
                ShardUpdater::new(
                    shard_id,
                    ConfigCursor::new(self.hot_state_config, &config_changes),
                    Arc::clone(&persisted_hot_state),
                    &overlay.shards[shard_id],
                    &state_cache.shards[shard_id],
                    self.hot_state_metadata[shard_id],
                )
                .apply(updates, batched_updates)
            })
            .collect();

        let mut shards = Vec::with_capacity(NUM_STATE_SHARDS);
        let mut new_metadata = Vec::with_capacity(NUM_STATE_SHARDS);
        let mut usage_delta_per_shard = Vec::with_capacity(NUM_STATE_SHARDS);
        let mut hot_state_updates = Vec::with_capacity(NUM_STATE_SHARDS);
        let mut cold_state_updates = Vec::with_capacity(NUM_STATE_SHARDS);
        for shard in updated_shards {
            shards.push(shard.layer);
            new_metadata.push(shard.hot_state_metadata);
            usage_delta_per_shard.push(shard.usage_delta);
            hot_state_updates.push(shard.hot_state_updates);
            cold_state_updates.push(shard.cold_writes);
        }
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
        updates: &StateUpdateRefs,
    ) -> Vec<(Version, EffectiveHotStateConfig)> {
        let key = &*ON_CHAIN_CONFIG_KEY;
        // Avoid scanning the shard for the rare case.
        if updates.latest_update(key).is_none() {
            return Vec::new();
        }
        updates.per_version.shards[key.get_shard_id()]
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
}

/// What updating one shard of a `State` results in.
struct UpdatedShard {
    layer: MapLayer<HashValue, StateSlot>,
    hot_state_metadata: HotStateMetadata,
    /// In items and bytes.
    usage_delta: (i64, i64),
    /// Per block.
    hot_state_updates: Vec<HotStateShardUpdates>,
    /// Per block.
    cold_writes: Vec<Vec<ColdWrite>>,
}

/// Applies a batch of updates to one shard of a `State`.
struct ShardUpdater<'a> {
    shard_id: usize,
    config: ConfigCursor<'a>,
    /// The hot state of the shard, with the updates applied so far.
    lru: HotStateLRU<'a>,
    /// The speculative state on top of the persisted one, before the updates.
    overlay: &'a LayeredMap<HashValue, StateSlot>,
    /// Reads memorized during execution, for the old slots of keys not in `overlay`.
    read_cache: &'a StateCacheShard,
}

impl<'a> ShardUpdater<'a> {
    fn new(
        shard_id: usize,
        config: ConfigCursor<'a>,
        persisted_hot_state: Arc<dyn HotStateView>,
        overlay: &'a LayeredMap<HashValue, StateSlot>,
        read_cache: &'a StateCacheShard,
        hot_state_metadata: HotStateMetadata,
    ) -> Self {
        let lru = HotStateLRU::new(
            config.current().max_items(shard_id),
            config.current().max_bytes(shard_id),
            persisted_hot_state,
            overlay,
            hot_state_metadata,
        );
        Self {
            shard_id,
            config,
            lru,
            overlay,
            read_cache,
        }
    }

    /// Applies the updates block by block. `batched_updates` is the same updates batched, which
    /// the usage is counted from.
    fn apply(
        mut self,
        updates: &StateUpdateRefs,
        batched_updates: &BatchedStateUpdateRefs,
    ) -> UpdatedShard {
        let (hot_state_updates, cold_writes) = updates
            .blocks(self.shard_id)
            .map(|(checkpoint_version, block)| self.apply_block(checkpoint_version, block))
            .unzip();

        let usage_delta = self.usage_delta(&batched_updates.shards[self.shard_id]);
        let (new_items, hot_state_metadata) = self.lru.into_updates();
        // TODO(aldenhu): change interface to take iter of ref
        let new_items = new_items.into_iter().collect_vec();
        UpdatedShard {
            layer: self.overlay.new_layer(&new_items),
            hot_state_metadata,
            usage_delta,
            hot_state_updates,
            cold_writes,
        }
    }

    /// Applies the updates of one block, then evicts at the checkpoint it ends at.
    fn apply_block(
        &mut self,
        checkpoint_version: Version,
        updates: &[(&StateKey, StateUpdateRef)],
    ) -> (HotStateShardUpdates, Vec<ColdWrite>) {
        let num_items_before_block = self.lru.num_items();
        let mut hot_state_updates = HotStateShardUpdates::default();
        let mut cold_writes = Vec::new();
        for (key, update) in updates {
            let refresh_interval = self
                .config
                .for_update(update.version)
                .refresh_interval_versions();
            if let Some(op) = self.apply_update(key, update, refresh_interval, &mut cold_writes) {
                hot_state_updates.insert(*key.crypto_hash_ref(), op);
            }
        }
        self.evict(
            checkpoint_version,
            num_items_before_block,
            &mut hot_state_updates,
            &mut cold_writes,
        );
        (hot_state_updates, cold_writes)
    }

    /// Returns `None` if the op is `MakeHot` and refresh is unnecessary.
    fn apply_update(
        &mut self,
        key: &StateKey,
        update: &StateUpdateRef,
        refresh_interval: Version,
        cold_writes: &mut Vec<ColdWrite>,
    ) -> Option<HotInsertionOp> {
        if update.state_op.is_value_write_op() {
            Some(self.write(key, update, cold_writes))
        } else {
            self.make_hot(key, update.version, refresh_interval)
        }
    }

    /// Makes the key hot with what `update` writes. The cold write goes to `cold_writes`, unless
    /// deferred, in which case the slot records the cold row that eviction will supersede.
    fn write(
        &mut self,
        key: &StateKey,
        update: &StateUpdateRef,
        cold_writes: &mut Vec<ColdWrite>,
    ) -> HotInsertionOp {
        let key_hash = *key.crypto_hash_ref();
        let old_slot = self.lru.get_slot(&key_hash);
        // For a slot already behind, this is the cold row it tracks, so rewrites carry it over.
        let superseded_version = match &old_slot {
            Some(old_slot) => old_slot.cold_value_version_opt(),
            // `get_slot` has covered the overlay, so only the read cache is left.
            None => self.expect_cached_slot(key).cold_value_version_opt(),
        };
        let defer = self.config.current().defer_cold_writes_to_eviction();
        let cold_copy = if defer {
            ColdCopy::Behind {
                version: superseded_version,
            }
        } else {
            ColdCopy::InSync
        };
        let slot = update
            .to_result_slot(key.clone(), cold_copy)
            .expect("Must be a value write.");
        if !defer {
            cold_writes.push(ColdWrite {
                version: update.version,
                key_hash,
                state_key: Some(key.clone()),
                value: slot.as_state_value_opt().cloned(),
                superseded_version,
            });
        }
        self.insert(key, slot, old_slot)
    }

    /// Promotes a cold key, or refreshes a hot one that has been hot for `refresh_interval`
    /// versions. Returns `None` if the key is hot and not due for a refresh.
    fn make_hot(
        &mut self,
        key: &StateKey,
        version: Version,
        refresh_interval: Version,
    ) -> Option<HotInsertionOp> {
        let old_slot = self.lru.get_slot(key.crypto_hash_ref());
        let slot = match &old_slot {
            Some(slot) if slot.is_hot() => {
                let refresh_at = slot
                    .expect_hot_since_version()
                    .saturating_add(refresh_interval);
                if version < refresh_at {
                    return None;
                }
                let mut slot = slot.clone();
                slot.refresh(version);
                slot
            },
            // Evicted since the persisted state.
            Some(slot) => slot.clone().to_hot(version),
            // `get_slot` has covered the overlay, so only the read cache is left.
            None => {
                let slot = self.expect_cached_slot(key).value().clone();
                assert!(slot.is_cold());
                slot.to_hot(version)
            },
        };
        Some(self.insert(key, slot, old_slot))
    }

    /// Makes `slot` the most recent entry in the LRU. `old_slot` must be what the LRU has for the
    /// key.
    fn insert(
        &mut self,
        key: &StateKey,
        slot: StateSlot,
        old_slot: Option<StateSlot>,
    ) -> HotInsertionOp {
        let value = HotStateValue::clone_from_slot(&slot);
        let value_version = slot.value_version_opt();
        let cold_copy = slot.expect_cold_copy();
        let superseded_version = self.lru.insert_with_old_slot(key, slot, old_slot);
        HotInsertionOp {
            state_key: key.clone(),
            value,
            value_version,
            cold_copy,
            superseded_version,
        }
    }

    fn evict(
        &mut self,
        checkpoint_version: Version,
        num_items_before_block: usize,
        hot_state_updates: &mut HotStateShardUpdates,
        cold_writes: &mut Vec<ColdWrite>,
    ) {
        const MAX_SHRINK_PER_SHARD_PER_BLOCK: usize = 128;

        let config = self.config.for_eviction(checkpoint_version);
        // Limit net shrinkage so new promotions can't stall the drain. The byte cap stays hard.
        let min_capacity = num_items_before_block.saturating_sub(MAX_SHRINK_PER_SHARD_PER_BLOCK);
        self.lru.set_limits(
            config.max_items(self.shard_id).max(min_capacity),
            config.max_bytes(self.shard_id),
        );
        let num_writes = cold_writes.len();
        for (key_hash, slot) in self.lru.maybe_evict(checkpoint_version) {
            if let ColdCopy::Behind { version } = slot.expect_cold_copy() {
                cold_writes.push(ColdWrite {
                    version: checkpoint_version,
                    key_hash,
                    state_key: slot.state_key().cloned(),
                    value: slot.as_state_value_opt().cloned(),
                    superseded_version: version,
                });
            }
            hot_state_updates
                .evict(key_hash, HotEvictionOp {
                    eviction_version: checkpoint_version,
                    superseded_version: Some(slot.expect_hot_since_version()),
                })
                .expect("LRU eviction must succeed.");
        }
        // Evictions arrive in LRU order, and `ColdStateUpdates` promises `(version, key_hash)`
        // order. The checkpoint txn's own writes share the version, so sort them together.
        if cold_writes.len() > num_writes {
            let start = cold_writes.partition_point(|write| write.version < checkpoint_version);
            cold_writes[start..].sort_unstable_by_key(|write| write.key_hash);
        }
    }

    /// The change in items and bytes, with `updates` having the latest write to each key.
    fn usage_delta(&self, updates: &HashMap<&StateKey, StateUpdateRef>) -> (i64, i64) {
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
            let old_slot = self.expect_old_slot(k);
            if old_slot.is_occupied() {
                items_delta -= 1;
                bytes_delta -= (key_size + old_slot.size()) as i64;
            }
        }
        (items_delta, bytes_delta)
    }

    /// The slot before the updates.
    fn expect_old_slot(&self, key: &StateKey) -> StateSlot {
        if let Some(slot) = self.overlay.get(key.crypto_hash_ref()) {
            return slot;
        }

        // TODO(aldenhu): avoid cloning the state value (by not using DashMap)
        self.expect_cached_slot(key).value().clone()
    }

    fn expect_cached_slot(&self, key: &StateKey) -> Ref<'a, StateKey, StateSlot> {
        self.read_cache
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

        let (last_checkpoint, hot_state_updates, cold_state_updates) = self
            .last_checkpoint
            .update(persisted_hot_view, persisted_snapshot, updates, reads)?;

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
    use std::iter::once;

    const TEST_CONFIG: HotStateConfig = HotStateConfig {
        max_items_per_shard: 100,
        max_bytes_per_shard: 10_000,
        refresh_interval_versions: 100,
        delete_on_restart: false,
        defer_cold_writes_to_eviction: false,
    };

    /// Refresh interval used by the `apply_update` tests. Small so versions stay readable.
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

    /// An updater for shard 0 with an empty hot state.
    fn empty_updater<'a>(
        overlay: &'a LayeredMap<HashValue, StateSlot>,
        cache: &'a StateCacheShard,
    ) -> ShardUpdater<'a> {
        ShardUpdater::new(
            0,
            ConfigCursor::new(EffectiveHotStateConfig::from_local(TEST_CONFIG), &[]),
            Arc::new(EmptyHotState),
            overlay,
            cache,
            HotStateMetadata::default(),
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
        updater: &mut ShardUpdater<'_>,
        cache: &StateCacheShard,
        k: &StateKey,
        version: Version,
    ) {
        cache_vacant(cache, k);
        let op = BaseStateOp::Modification(val(b"v"));
        updater.apply_update(k, &upd(version, &op), REFRESH, &mut vec![]);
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

    // ===== apply_update: writes =====

    #[test]
    fn test_write_creation_inserts_hot_occupied() {
        let (base, top) = layers(&[]);
        let overlay = top.view_layers_after(&base);
        let cache = StateCacheShard::new();
        let mut updater = empty_updater(&overlay, &cache);

        let k = key("a");
        cache_vacant(&cache, &k);
        let op = BaseStateOp::Creation(val(b"v0"));
        let mut cold_writes = vec![];
        let result = updater
            .apply_update(&k, &upd(7, &op), REFRESH, &mut cold_writes)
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

        let slot = updater.lru.get_slot(&khash(&k)).unwrap();
        assert!(slot.is_hot() && slot.is_occupied());
        assert_eq!(slot.expect_hot_since_version(), 7);
        assert_eq!(slot.expect_value_version(), 7);
    }

    #[test]
    fn test_write_deletion_inserts_hot_vacant() {
        let (base, top) = layers(&[]);
        let overlay = top.view_layers_after(&base);
        let cache = StateCacheShard::new();
        let mut updater = empty_updater(&overlay, &cache);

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
        let result = updater
            .apply_update(&k, &upd(3, &op), REFRESH, &mut cold_writes)
            .unwrap();

        // The tombstone supersedes the cold row at 2.
        assert_eq!(cold_writes_summary(&cold_writes), vec![(3, None, Some(2))]);

        assert_eq!(result.value.value_opt(), None);
        assert_eq!(result.value.hot_since_version(), 3);
        assert_eq!(result.value_version, None);
        assert_eq!(result.cold_copy, ColdCopy::InSync);
        assert_eq!(result.superseded_version, None);

        let slot = updater.lru.get_slot(&khash(&k)).unwrap();
        assert!(slot.is_hot() && !slot.is_occupied());
    }

    #[test]
    fn test_write_supersedes_existing_hot() {
        let (base, top) = layers(&[]);
        let overlay = top.view_layers_after(&base);
        let cache = StateCacheShard::new();
        let mut updater = empty_updater(&overlay, &cache);

        let k = key("a");
        cache_vacant(&cache, &k);
        let mut cold_writes = vec![];
        let op0 = BaseStateOp::Modification(val(b"v0"));
        updater.apply_update(&k, &upd(1, &op0), REFRESH, &mut cold_writes);
        let op1 = BaseStateOp::Modification(val(b"v1"));
        let result = updater
            .apply_update(&k, &upd(5, &op1), REFRESH, &mut cold_writes)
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

        let slot = updater.lru.get_slot(&khash(&k)).unwrap();
        assert_eq!(slot.expect_hot_since_version(), 5);
        // A write advances value_version too; a refresh (tested below) would not.
        assert_eq!(slot.expect_value_version(), 5);
    }

    // ===== apply_update: MakeHot promotion =====

    #[test]
    fn test_make_hot_promotes_cold_occupied_from_cache() {
        let (base, top) = layers(&[]);
        let overlay = top.view_layers_after(&base);
        let cache = StateCacheShard::new();
        let mut updater = empty_updater(&overlay, &cache);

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
        let result = updater
            .apply_update(&k, &upd(9, &op), REFRESH, &mut cold_writes)
            .unwrap();

        // Promotion doesn't write to cold.
        assert!(cold_writes.is_empty());
        assert_eq!(result.superseded_version, None);
        // The value and its version carry over from the cold slot; only hot_since is new.
        assert_eq!(result.value_version, Some(2));
        assert_eq!(result.value.value_opt(), Some(&val(b"v")));
        assert_eq!(result.value.hot_since_version(), 9);
        assert_eq!(result.cold_copy, ColdCopy::InSync);

        let slot = updater.lru.get_slot(&khash(&k)).unwrap();
        assert!(slot.is_hot() && slot.is_occupied());
        assert_eq!(slot.expect_hot_since_version(), 9);
        assert_eq!(slot.expect_value_version(), 2);
    }

    #[test]
    fn test_make_hot_promotes_cold_vacant_from_cache() {
        let (base, top) = layers(&[]);
        let overlay = top.view_layers_after(&base);
        let cache = StateCacheShard::new();
        let mut updater = empty_updater(&overlay, &cache);

        let k = key("a");
        cache.insert(
            k.clone(),
            StateSlot::new(k.clone(), StateSlotKind::ColdVacant),
        );

        let op = BaseStateOp::MakeHot;
        let result = updater
            .apply_update(&k, &upd(4, &op), REFRESH, &mut vec![])
            .unwrap();

        assert_eq!(result.superseded_version, None);
        assert_eq!(result.value_version, None);
        assert_eq!(result.value.value_opt(), None);
        assert_eq!(result.value.hot_since_version(), 4);
        assert_eq!(result.cold_copy, ColdCopy::InSync);

        let slot = updater.lru.get_slot(&khash(&k)).unwrap();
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
        let mut updater = empty_updater(&overlay, &cache);

        let op = BaseStateOp::MakeHot;
        let result = updater
            .apply_update(&k, &upd(6, &op), REFRESH, &mut vec![])
            .unwrap();

        assert_eq!(result.superseded_version, None);
        assert_eq!(result.value_version, Some(1));
        assert_eq!(result.value.hot_since_version(), 6);

        let slot = updater.lru.get_slot(&kh).unwrap();
        assert!(slot.is_hot());
        assert_eq!(slot.expect_hot_since_version(), 6);
    }

    // ===== apply_update: refresh interval =====

    #[test]
    fn test_make_hot_refresh_below_interval_is_noop() {
        let (base, top) = layers(&[]);
        let overlay = top.view_layers_after(&base);
        let cache = StateCacheShard::new();
        let mut updater = empty_updater(&overlay, &cache);

        let k = key("a");
        seed_hot(&mut updater, &cache, &k, 0); // hot since 0

        // 0 + 10 <= 9 is false: not enough versions elapsed, no refresh, no op emitted.
        let op = BaseStateOp::MakeHot;
        let result = updater.apply_update(&k, &upd(9, &op), REFRESH, &mut vec![]);

        assert!(result.is_none(), "below-interval make-hot must not refresh");
        let slot = updater.lru.get_slot(&khash(&k)).unwrap();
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
        let mut updater = empty_updater(&overlay, &cache);

        let k = key("a");
        seed_hot(&mut updater, &cache, &k, 0); // hot since 0

        // 0 + 10 <= 10 is true: refresh fires exactly at the boundary.
        let op = BaseStateOp::MakeHot;
        let result = updater
            .apply_update(&k, &upd(10, &op), REFRESH, &mut vec![])
            .expect("boundary make-hot must refresh");

        assert_eq!(result.superseded_version, Some(0));
        assert_eq!(result.value.hot_since_version(), 10);
        // The value is untouched by a refresh; only hot_since advances.
        assert_eq!(result.value_version, Some(0));
        assert_eq!(result.value.value_opt(), Some(&val(b"v")));

        let slot = updater.lru.get_slot(&khash(&k)).unwrap();
        assert_eq!(slot.expect_hot_since_version(), 10);
    }

    #[test]
    fn test_make_hot_refresh_above_interval() {
        let (base, top) = layers(&[]);
        let overlay = top.view_layers_after(&base);
        let cache = StateCacheShard::new();
        let mut updater = empty_updater(&overlay, &cache);

        let k = key("a");
        seed_hot(&mut updater, &cache, &k, 0);

        let op = BaseStateOp::MakeHot;
        let result = updater
            .apply_update(&k, &upd(11, &op), REFRESH, &mut vec![])
            .expect("above-interval make-hot must refresh");

        assert_eq!(result.superseded_version, Some(0));
        assert_eq!(result.value.hot_since_version(), 11);
    }

    #[test]
    fn test_make_hot_zero_interval_refreshes() {
        let (base, top) = layers(&[]);
        let overlay = top.view_layers_after(&base);
        let cache = StateCacheShard::new();
        let mut updater = empty_updater(&overlay, &cache);

        let k = key("a");
        seed_hot(&mut updater, &cache, &k, 0);

        // refresh_interval == 0: any later version refreshes (0 + 0 <= 1).
        let op = BaseStateOp::MakeHot;
        let result = updater
            .apply_update(&k, &upd(1, &op), 0, &mut vec![])
            .expect("zero interval always refreshes");
        assert_eq!(result.value.hot_since_version(), 1);
    }

    #[test]
    fn test_make_hot_max_interval_never_refreshes() {
        let (base, top) = layers(&[]);
        let overlay = top.view_layers_after(&base);
        let cache = StateCacheShard::new();
        let mut updater = empty_updater(&overlay, &cache);

        let k = key("a");
        seed_hot(&mut updater, &cache, &k, 1);

        let op = BaseStateOp::MakeHot;
        let result = updater.apply_update(&k, &upd(100, &op), Version::MAX, &mut vec![]);
        assert!(result.is_none());
    }

    // ===== apply_update: cold copy =====

    #[test]
    fn test_cold_copy_kept_by_refresh_and_reset_by_write() {
        let (base, top) = layers(&[]);
        let overlay = top.view_layers_after(&base);
        let cache = StateCacheShard::new();
        let mut updater = empty_updater(&overlay, &cache);

        let k = key("a");
        let behind = ColdCopy::Behind { version: Some(1) };
        updater.lru.insert(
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
        let result = updater
            .apply_update(&k, &upd(20, &op), REFRESH, &mut vec![])
            .unwrap();
        assert_eq!(result.cold_copy, behind);
        assert_eq!(
            updater.lru.get_slot(&khash(&k)).unwrap().expect_cold_copy(),
            behind
        );

        // The write goes to cold too, superseding the cold row at 1.
        let op = BaseStateOp::Modification(val(b"v1"));
        let mut cold_writes = vec![];
        let result = updater
            .apply_update(&k, &upd(21, &op), REFRESH, &mut cold_writes)
            .unwrap();
        assert_eq!(cold_writes_summary(&cold_writes), vec![(
            21,
            Some(val(b"v1")),
            Some(1)
        )]);
        assert_eq!(result.cold_copy, ColdCopy::InSync);
        assert_eq!(
            updater.lru.get_slot(&khash(&k)).unwrap().expect_cold_copy(),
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
        let mut updater = empty_updater(&overlay, &cache);

        let op = BaseStateOp::Modification(val(b"v1"));
        let mut cold_writes = vec![];
        let result = updater
            .apply_update(&k, &upd(6, &op), REFRESH, &mut cold_writes)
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
        let mut updater = empty_updater(&overlay, &cache);

        let k = key("a");
        cache_vacant(&cache, &k);
        let mut cold_writes = vec![];
        for (version, op) in [
            (1, BaseStateOp::Creation(val(b"v0"))),
            (2, WriteOp::legacy_deletion().into_base_op()),
            (3, BaseStateOp::Creation(val(b"v1"))),
        ] {
            updater.apply_update(&k, &upd(version, &op), REFRESH, &mut cold_writes);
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

        let (items, bytes) = empty_updater(&overlay, &cache).usage_delta(&updates);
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

        let (items, bytes) = empty_updater(&overlay, &cache).usage_delta(&updates);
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

        let (items, bytes) = empty_updater(&overlay, &cache).usage_delta(&updates);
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

        let (items, bytes) = empty_updater(&overlay, &cache).usage_delta(&updates);
        assert_eq!((items, bytes), (0, 0));
    }

    #[test]
    fn test_usage_delta_old_slot_in_overlay() {
        // The key was created in the speculative chain after the cached read, then evicted.
        let k = key("a");
        let cold = StateSlot::new(k.clone(), StateSlotKind::ColdOccupied {
            value_version: 1,
            value: val(b"x"),
        });
        let (base, top) = layers(&[(khash(&k), cold)]);
        let overlay = top.view_layers_after(&base);
        let cache = StateCacheShard::new();
        cache_vacant(&cache, &k);

        let op = BaseStateOp::Modification(val(b"yyyy"));
        let mut updates = HashMap::new();
        updates.insert(&k, upd(2, &op));

        // The overlay is newer than the cache, so this is an overwrite.
        let (items, bytes) = empty_updater(&overlay, &cache).usage_delta(&updates);
        assert_eq!(items, 0);
        assert_eq!(bytes, val(b"yyyy").size() as i64 - val(b"x").size() as i64);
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
        md[3] = HotStateMetadata::new(Some(head), Some(tail), 5, 999, 0);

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
        on_chain_config_op_per_shard(
            vec![max_items; NUM_STATE_SHARDS],
            vec![max_bytes; NUM_STATE_SHARDS],
            refresh_interval_versions,
        )
    }

    fn on_chain_config_op_per_shard(
        max_items_per_shard: Vec<u64>,
        max_bytes_per_shard: Vec<u64>,
        refresh_interval_versions: Version,
    ) -> BaseStateOp {
        let config = OnChainHotStateConfig::V1(HotStateConfigV1 {
            max_items_per_shard,
            max_bytes_per_shard,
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
            .update_with_memorized_reads(Arc::new(EmptyHotState), persisted, &updates, &reads)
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

        // Each of `keys` takes 33 bytes (key hash and a 1-byte value), so a cap of 1 item or 33
        // bytes keeps the newest item in each shard, except that the config alone exceeds the byte
        // cap. A cap of 0 items keeps nothing.
        for (max_items, max_bytes, max_hot, num_hot_in_config_shard) in
            [(1, u64::MAX, 1, 1), (100, 33, 1, 0), (0, u64::MAX, 0, 0)]
        {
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
                    num_keys[shard_id].min(max_hot)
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
            assert_eq!(config.max_items(0) as u64, max_items);
            assert_eq!(config.max_bytes(0) as u64, max_bytes);
        }
    }

    #[test]
    fn test_on_chain_item_limit_shrinks_per_block() {
        let shard_id = (ON_CHAIN_CONFIG_KEY.get_shard_id() + 1) % NUM_STATE_SHARDS;
        let keys = (0..)
            .map(|i| key(&format!("k{i}")))
            .filter(|k| k.get_shard_id() == shard_id)
            .take(600)
            .collect_vec();
        let empty = LedgerState::new_empty(HotStateConfig {
            max_items_per_shard: 300,
            ..TEST_CONFIG
        });
        // The first block leaves the first 300 keys cold and the last 300 hot.
        let (full, ..) = apply_write_sets(
            &empty,
            &empty,
            &[creations(&keys[..300]), creations(&keys[300..])],
            vec![1],
        );
        assert_eq!(full.num_hot_items(shard_id), 300);

        // Promote 300 keys in the reconfig block, then leave the shard idle.
        for (max_items, max_bytes, expected_evictions) in [
            (0, u64::MAX, [300 + 128, 128, 44]),
            (100, u64::MAX, [300 + 128, 72, 0]),
            // At 33 bytes per entry, the byte cap immediately cuts the shard to 100 items.
            (0, 33 * 100, [300 + 200, 100, 0]),
        ] {
            let write_sets = [
                keys[..300]
                    .iter()
                    .map(|k| (k.clone(), BaseStateOp::MakeHot))
                    .collect_vec(),
                vec![(
                    ON_CHAIN_CONFIG_KEY.clone(),
                    on_chain_config_op(max_items, max_bytes, 100),
                )],
                vec![],
                vec![],
            ];
            let (state, hot, _) = apply_write_sets(&empty, &full, &write_sets, vec![1, 2, 3]);
            let evictions = hot.shards[shard_id]
                .iter()
                .map(|block| block.evictions.len())
                .collect_vec();
            assert_eq!(evictions, expected_evictions);
            assert_eq!(state.num_hot_items(shard_id), max_items as usize);

            // Split the batch just after the reconfig checkpoint.
            let (first, ..) = apply_write_sets(&empty, &full, &write_sets[..2], vec![1]);
            assert_eq!(first.num_hot_items(shard_id), 600 - expected_evictions[0]);
            let (rest, ..) = apply_write_sets(&empty, &first, &write_sets[2..], vec![0, 1]);
            assert_eq!(rest.num_hot_items(shard_id), state.num_hot_items(shard_id));
        }
    }

    #[test]
    fn test_on_chain_config_limits_are_per_shard() {
        // 4 keys in each shard.
        let keys = (0..NUM_STATE_SHARDS)
            .flat_map(|shard_id| {
                (0..)
                    .map(|i| key(&format!("k{i}")))
                    .filter(move |k| k.get_shard_id() == shard_id)
                    .take(4)
            })
            .collect_vec();
        let config_shard = ON_CHAIN_CONFIG_KEY.get_shard_id();

        // Each of `keys` takes 33 bytes (key hash and a 1-byte value), so either cap keeps
        // `shard_id % 5` items in a shard.
        let num_kept = |shard_id: usize| shard_id % 5;
        let item_caps = (0..NUM_STATE_SHARDS)
            .map(|i| num_kept(i) as u64)
            .collect_vec();
        let byte_caps = (0..NUM_STATE_SHARDS)
            .map(|i| 33 * num_kept(i) as u64)
            .collect_vec();
        for (max_items, max_bytes, capped_by_bytes) in [
            (item_caps, vec![u64::MAX; NUM_STATE_SHARDS], false),
            (vec![100; NUM_STATE_SHARDS], byte_caps, true),
        ] {
            let empty = LedgerState::new_empty(TEST_CONFIG);
            let write_sets = [creations(&keys), vec![(
                ON_CHAIN_CONFIG_KEY.clone(),
                on_chain_config_op_per_shard(max_items, max_bytes, 100),
            )]];
            let (state, ..) = apply_write_sets(&empty, &empty, &write_sets, vec![0, 1]);

            for shard_id in 0..NUM_STATE_SHARDS {
                // The config is the newest in its shard, and alone exceeds any of the byte caps.
                let num_hot = if capped_by_bytes && shard_id == config_shard {
                    0
                } else {
                    num_kept(shard_id)
                };
                assert_eq!(state.num_hot_items(shard_id), num_hot);
            }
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

    #[test]
    fn test_on_chain_config_changes_twice_in_batch() {
        // Away from the config key's shard, so only these keys count.
        let shard_id = (ON_CHAIN_CONFIG_KEY.get_shard_id() + 1) % NUM_STATE_SHARDS;
        let keys = (0..)
            .map(|i| key(&format!("k{i}")))
            .filter(|k| k.get_shard_id() == shard_id)
            .take(4)
            .collect_vec();
        let config_change = |max_items| {
            vec![(
                ON_CHAIN_CONFIG_KEY.clone(),
                on_chain_config_op(max_items, u64::MAX, 100),
            )]
        };
        let empty = LedgerState::new_empty(TEST_CONFIG);
        // One block per version, like replaying across two reconfigs.
        let write_sets = [creations(&keys), config_change(2), config_change(1)];
        let (state, updates, _) = apply_write_sets(&empty, &empty, &write_sets, vec![0, 1, 2]);

        // Each change evicts at its own checkpoint.
        let num_evictions = updates.shards[shard_id]
            .iter()
            .map(|block| block.evictions.len())
            .collect_vec();
        assert_eq!(num_evictions, vec![0, 2, 1]);
        assert_eq!(state.num_hot_items(shard_id), 1);
        // The last one stays in effect.
        assert_eq!(state.hot_state_config.max_items(shard_id), 1);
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
    fn test_hot_state_updates_merged_within_block() {
        let [a, b, c] = (0..)
            .map(|i| key(&format!("k{i}")))
            .filter(|k| k.get_shard_id() == 0)
            .take(3)
            .collect_vec()
            .try_into()
            .unwrap();
        let empty = LedgerState::new_empty(HotStateConfig {
            max_items_per_shard: 1,
            ..TEST_CONFIG
        });
        let modify = |k: &StateKey, v: &[u8]| (k.clone(), BaseStateOp::Modification(val(v)));
        // Blocks [v0], [v1, v2] and [v3, v4].
        let write_sets = [
            creations(std::slice::from_ref(&a)),
            vec![modify(&a, b"a1")],
            vec![modify(&a, b"a2")],
            creations(std::slice::from_ref(&b)),
            creations(std::slice::from_ref(&c)),
        ];
        let (_state, updates, _) = apply_write_sets(&empty, &empty, &write_sets, vec![0, 2, 4]);

        let blocks = &updates.shards[0];
        let insertion = |block: usize, k: &StateKey| {
            let op = &blocks[block].insertions[&khash(k)];
            (op.value.hot_since_version(), op.superseded_version)
        };
        let eviction = |block: usize, k: &StateKey| {
            let op = &blocks[block].evictions[&khash(k)];
            (op.eviction_version, op.superseded_version)
        };

        // The hot KV only has the row from block 0 for the two writes to supersede.
        assert_eq!(blocks[1].insertions.len(), 1);
        assert_eq!(insertion(1, &a), (2, Some(0)));
        assert!(blocks[1].evictions.is_empty());

        // `b` is written and evicted in the same block, so it never gets a row to supersede.
        assert_eq!(blocks[2].insertions.len(), 1);
        assert_eq!(insertion(2, &c), (4, None));
        assert_eq!(blocks[2].evictions.len(), 2);
        assert_eq!(eviction(2, &a), (4, Some(2)));
        assert_eq!(eviction(2, &b), (4, None));
    }

    #[test]
    fn test_make_hot_after_eviction_in_same_batch() {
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
        // One block per version. Writing `b` evicts `a`, which v2 promotes again. The batched
        // updates only keep the write to `a`, and the read cache has it as nonexistent.
        let write_sets = [
            creations(std::slice::from_ref(&a)),
            creations(std::slice::from_ref(&b)),
            vec![(a.clone(), BaseStateOp::MakeHot)],
        ];
        let (state, hot, cold) = apply_write_sets(&empty, &empty, &write_sets, vec![0, 1, 2]);

        let blocks = &hot.shards[0];
        assert_eq!(blocks[1].evictions[&khash(&a)].eviction_version, 1);
        // Promoted with the value written at v0.
        let op = &blocks[2].insertions[&khash(&a)];
        assert_eq!(op.value, HotStateValue::new(Some(val(b"v")), 2));
        assert_eq!(op.value_version, Some(0));
        assert_eq!(blocks[2].evictions[&khash(&b)].eviction_version, 2);
        assert_eq!(state.num_hot_items(0), 1);
        assert_eq!(state.latest_hot_key(0), Some(khash(&a)));
        // The promotion doesn't write to cold.
        assert!(cold.shards[0][2].is_empty());
        // Usage is counted from the batched updates, so they must keep the write to `a`.
        assert_eq!(state.usage().items(), 2);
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

    #[test]
    fn test_defer_cold_writes_to_eviction() {
        let [a, b] = (0..)
            .map(|i| key(&format!("k{i}")))
            .filter(|k| k.get_shard_id() == 0)
            .take(2)
            .collect_vec()
            .try_into()
            .unwrap();
        let empty = LedgerState::new_empty(HotStateConfig {
            max_items_per_shard: 1,
            refresh_interval_versions: 1,
            defer_cold_writes_to_eviction: true,
            ..TEST_CONFIG
        });
        let write_sets = [
            creations(std::slice::from_ref(&a)),
            creations(std::slice::from_ref(&b)),
            vec![(a.clone(), BaseStateOp::Modification(val(b"first")))],
            vec![(a.clone(), BaseStateOp::Modification(val(b"last")))],
            vec![(a.clone(), BaseStateOp::MakeHot)],
            vec![(b.clone(), BaseStateOp::MakeHot)],
        ];
        let (state, hot, cold) = apply_write_sets(&empty, &empty, &write_sets, vec![1, 2, 3, 4, 5]);
        let blocks = &cold.shards[0];
        // A is inserted and evicted in the first block.
        assert_eq!(cold_writes_summary(&blocks[0]), vec![(
            1,
            Some(val(b"v")),
            None
        )]);
        assert_eq!(blocks[0][0].key_hash, khash(&a));
        assert_eq!(blocks[1][0].key_hash, khash(&b));
        assert!(blocks[2].is_empty() && blocks[3].is_empty());
        // Rewrites and a refresh preserve the original cold row.
        for block in &hot.shards[0][1..4] {
            assert_eq!(block.insertions[&khash(&a)].cold_copy, ColdCopy::Behind {
                version: Some(1)
            });
        }
        assert_eq!(cold_writes_summary(&blocks[4]), vec![(
            5,
            Some(val(b"last")),
            Some(1)
        )]);
        assert_eq!(state.item_count_with_hot_state(2), 2);
    }

    // ===== on top of earlier batches =====

    #[test]
    fn test_usage_with_old_values_in_overlay() {
        let empty = LedgerState::new_empty(TEST_CONFIG);
        let [a, b] = [key("a"), key("b")];
        let write_sets = [creations(&[a.clone(), b.clone()])];
        let (state, ..) = apply_write_sets(&empty, &empty, &write_sets, vec![0]);
        assert_eq!(state.usage().items(), 2);
        assert_eq!(
            state.usage().bytes(),
            a.size() + b.size() + 2 * val(b"v").size()
        );

        // Nothing is persisted or read for these writes, so only the overlay has the old values.
        let write_sets = [vec![
            (a.clone(), BaseStateOp::Modification(val(b"longer"))),
            (b.clone(), WriteOp::legacy_deletion().into_base_op()),
        ]];
        let (state, ..) = apply_write_sets(&empty, &state, &write_sets, vec![0]);
        assert_eq!(state.usage().items(), 1);
        assert_eq!(state.usage().bytes(), a.size() + val(b"longer").size());
    }

    #[test]
    fn test_evicted_key_is_cold_in_later_batches() {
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
        let write_sets = [creations(std::slice::from_ref(&a))];
        let (state, ..) = apply_write_sets(&empty, &empty, &write_sets, vec![0]);
        // Writing `b` evicts `a`.
        let write_sets = [creations(std::slice::from_ref(&b))];
        let (state, hot, _) = apply_write_sets(&empty, &state, &write_sets, vec![0]);
        assert_eq!(hot.shards[0][0].evictions[&khash(&a)].eviction_version, 1);

        // A promotion brings `a` back with the value written at v0, superseding no hot row.
        let write_sets = [vec![(a.clone(), BaseStateOp::MakeHot)]];
        let (promoted, hot, cold) = apply_write_sets(&empty, &state, &write_sets, vec![0]);
        let op = &hot.shards[0][0].insertions[&khash(&a)];
        assert_eq!(op.value, HotStateValue::new(Some(val(b"v")), 2));
        assert_eq!(op.value_version, Some(0));
        assert_eq!(op.superseded_version, None);
        assert!(cold.shards[0][0].is_empty());
        assert_eq!(promoted.latest_hot_key(0), Some(khash(&a)));

        // A write instead supersedes the cold row at v0.
        let write_sets = [vec![(a.clone(), BaseStateOp::Modification(val(b"a2")))]];
        let (_state, hot, cold) = apply_write_sets(&empty, &state, &write_sets, vec![0]);
        let op = &hot.shards[0][0].insertions[&khash(&a)];
        assert_eq!(op.superseded_version, None);
        assert_eq!(cold_writes_summary(&cold.shards[0][0]), vec![(
            2,
            Some(val(b"a2")),
            Some(0)
        )]);
    }
}

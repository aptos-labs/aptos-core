// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

use crate::{
    common::{spawn_commit_pipeline, BufferedStateCore, BufferedStateExtras},
    metrics::{LATEST_CHECKPOINT_VERSION, OTHER_TIMERS_SECONDS},
    state_store::{
        persisted_state::PersistedState,
        state_merkle_batch_committer::StateMerkleBatchCommitter,
        state_snapshot_committer::{
            merklize_main_state, SnapshotToCommit, STATE_BATCH_CHANNEL_SIZE,
        },
        StateDb,
    },
};
use aptos_crypto::HashValue;
use aptos_infallible::Mutex;
use aptos_metrics_core::TimerHelper;
use aptos_storage_interface::state_store::{
    state_with_summary::{LedgerStateWithSummary, StateWithSummary},
    ColdStateUpdates, ColdWrite, HotStateShardUpdates, HotStateUpdates,
};
use aptos_types::state_store::NUM_STATE_SHARDS;
use itertools::Itertools;
use std::{collections::HashMap, sync::Arc};

pub(crate) const ASYNC_COMMIT_CHANNEL_BUFFER_SIZE: u64 = 1;
pub(crate) const TARGET_SNAPSHOT_INTERVAL_IN_VERSION: u64 = 100_000;

pub type BufferedState = crate::common::BufferedState<
    LedgerStateWithSummary,
    StateWithSummary,
    SnapshotToCommit,
    HotStateAccumulator,
>;

/// `pending` and `cold_writes` cover `(last_snapshot, current.last_checkpoint()]` and
/// drain into the snapshot payload on every flush.
pub struct HotStateAccumulator {
    pending: [HotStateShardUpdates; NUM_STATE_SHARDS],
    /// The last cold write to each key, for the cold JMT.
    cold_writes: [HashMap<HashValue, ColdWrite>; NUM_STATE_SHARDS],
}

impl HotStateAccumulator {
    pub fn new() -> Self {
        Self {
            pending: Default::default(),
            cold_writes: Default::default(),
        }
    }
}

impl Default for HotStateAccumulator {
    fn default() -> Self {
        Self::new()
    }
}

impl BufferedStateExtras<SnapshotToCommit, StateWithSummary> for HotStateAccumulator {
    type ChunkInput = (HotStateUpdates, ColdStateUpdates);

    fn absorb_chunk(&mut self, (hot, cold): (HotStateUpdates, ColdStateUpdates)) {
        for (pending, blocks) in self.pending.iter_mut().zip_eq(hot.shards) {
            for block in blocks {
                pending.merge(block);
            }
        }
        for (cold_writes, blocks) in self.cold_writes.iter_mut().zip_eq(cold.shards) {
            for write in blocks.into_iter().flatten() {
                cold_writes.insert(*write.state_key.crypto_hash_ref(), write);
            }
        }
    }

    fn build_payload(&mut self, snapshot: StateWithSummary) -> SnapshotToCommit {
        let hot_state_updates = std::mem::take(&mut self.pending);
        let cold_writes = std::mem::take(&mut self.cold_writes);
        SnapshotToCommit {
            snapshot,
            hot_state_updates,
            cold_writes,
        }
    }
}

impl BufferedState {
    /// Starts the snapshot pipeline on top of `last_snapshot`, which `current_state` and
    /// `persisted_state` must already be at.
    pub(crate) fn new_at_snapshot(
        state_db: &Arc<StateDb>,
        last_snapshot: StateWithSummary,
        target_items: usize,
        current_state: Arc<Mutex<LedgerStateWithSummary>>,
        persisted_state: PersistedState,
    ) -> Self {
        let arc_state_db = Arc::clone(state_db);
        let merklize_state_db = Arc::clone(&arc_state_db);
        let commit_thread = spawn_commit_pipeline(
            "state-committer",
            ASYNC_COMMIT_CHANNEL_BUFFER_SIZE as usize,
            "state_batch_committer",
            STATE_BATCH_CHANNEL_SIZE,
            last_snapshot.clone(),
            move |batch_receiver| {
                StateMerkleBatchCommitter::new(arc_state_db, batch_receiver, persisted_state).run();
            },
            move |last_snapshot, input| {
                merklize_main_state(&merklize_state_db, last_snapshot, input)
            },
        );
        BufferedState::new(
            BufferedStateCore::new(
                current_state,
                last_snapshot,
                commit_thread,
                target_items,
                TARGET_SNAPSHOT_INTERVAL_IN_VERSION,
            ),
            HotStateAccumulator::new(),
        )
    }

    /// Calls `update` and reports `LATEST_CHECKPOINT_VERSION` so the metric
    /// stays in lockstep with the snapshot's checkpoint version.
    pub(crate) fn update_and_report(
        &mut self,
        new_state: LedgerStateWithSummary,
        hot_state_updates: HotStateUpdates,
        cold_state_updates: ColdStateUpdates,
        estimated_new_items: usize,
        sync_commit: bool,
    ) -> aptos_storage_interface::Result<()> {
        let _timer = OTHER_TIMERS_SECONDS.timer_with(&["buffered_state___update"]);
        let version = new_state.last_checkpoint().version();
        self.update(
            new_state,
            (hot_state_updates, cold_state_updates),
            estimated_new_items,
            sync_commit,
        )?;
        LATEST_CHECKPOINT_VERSION.set(version.map_or(-1, |v| v as i64));
        Ok(())
    }
}

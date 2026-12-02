// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

use crate::{
    common::MerkleBatch,
    metrics::OTHER_TIMERS_SECONDS,
    state_store::{state_merkle_batch_committer::StateMerkleCommit, StateDb},
    versioned_node_cache::VersionedNodeCache,
};
use aptos_crypto::{hash::CryptoHash, HashValue};
use aptos_metrics_core::TimerHelper;
use aptos_storage_interface::state_store::{
    state_with_summary::StateWithSummary, ColdWrite, HotStateShardUpdates,
};
use aptos_types::state_store::NUM_STATE_SHARDS;
use static_assertions::const_assert;
use std::collections::HashMap;

pub(crate) struct SnapshotToCommit {
    pub snapshot: StateWithSummary,
    pub hot_state_updates: [HotStateShardUpdates; NUM_STATE_SHARDS],
    /// The last cold write to each key since the last snapshot.
    pub cold_writes: [HashMap<HashValue, ColdWrite>; NUM_STATE_SHARDS],
}

/// Rendezvous channel — must stay below the JMT node cache depth.
pub(crate) const STATE_BATCH_CHANNEL_SIZE: usize = 0;
const_assert!(STATE_BATCH_CHANNEL_SIZE < VersionedNodeCache::NUM_VERSIONS_TO_CACHE);

/// Advances `*last_snapshot` on success.
pub(crate) fn merklize_main_state(
    state_db: &StateDb,
    last_snapshot: &mut StateWithSummary,
    SnapshotToCommit {
        snapshot,
        hot_state_updates,
        cold_writes,
    }: SnapshotToCommit,
) -> StateMerkleCommit {
    let version = snapshot.version().expect("Cannot be empty");
    let base_version = last_snapshot.version();
    let previous_epoch_ending_version = state_db
        .ledger_db
        .metadata_db()
        .get_previous_epoch_ending(version)
        .unwrap()
        .map(|(v, _e)| v);

    let all_updates: Vec<_> = cold_writes
        .into_iter()
        .map(|shard| {
            let _timer = OTHER_TIMERS_SECONDS.timer_with(&["hash_jmt_updates"]);
            shard
                .into_iter()
                .map(|(key_hash, write)| {
                    (key_hash, write.value.map(|v| (v.hash(), write.state_key)))
                })
                .collect::<Vec<_>>()
        })
        .collect();

    let hot_updates: Vec<_> = hot_state_updates
        .into_iter()
        .map(|shard| {
            let _timer = OTHER_TIMERS_SECONDS.timer_with(&["hash_hot_jmt_updates"]);
            shard
                .insertions
                .into_iter()
                .map(|(key_hash, op)| (key_hash, Some((op.value.hash(), op.state_key))))
                .chain(shard.evictions.into_keys().map(|key_hash| (key_hash, None)))
                .collect()
        })
        .collect();

    let snap_hot = snapshot
        .summary()
        .hot_state_summary
        .as_ref()
        .expect("main state always has a hot half");
    let last_hot = last_snapshot
        .summary()
        .hot_state_summary
        .as_ref()
        .expect("main state always has a hot half");
    assert!(
        snap_hot.is_descendant_of(last_hot),
        "Hot state summary at version {} does not descend from the last snapshot at {:?}.",
        version,
        base_version,
    );
    let (_root, _leaf_count, top_levels_batch, batches_for_shards) = state_db
        .hot_state_merkle_db
        .merklize_snapshot(
            base_version,
            version,
            last_hot,
            snap_hot,
            hot_updates.try_into().expect("Must be 16 shards."),
            previous_epoch_ending_version,
        )
        .expect("Failed to compute JMT commit batch for hot state.");
    let hot_state_merkle_batch = MerkleBatch {
        top_levels_batch,
        batches_for_shards,
    };
    let (_root, leaf_count, top_levels_batch, batches_for_shards) = state_db
        .state_merkle_db
        .merklize_snapshot(
            base_version,
            version,
            &last_snapshot.summary().global_state_summary,
            &snapshot.summary().global_state_summary,
            all_updates.try_into().expect("Must be 16 shards."),
            previous_epoch_ending_version,
        )
        .expect("Failed to compute JMT commit batch.");
    let state_merkle_batch = MerkleBatch {
        top_levels_batch,
        batches_for_shards,
    };
    let usage = snapshot.state().usage();
    if !usage.is_untracked() {
        assert_eq!(
            leaf_count,
            usage.items(),
            "Num of state items mismatch: jmt: {}, state: {}",
            leaf_count,
            usage.items(),
        );
    }

    *last_snapshot = snapshot.clone();

    StateMerkleCommit {
        snapshot,
        hot_batch: hot_state_merkle_batch,
        cold_batch: state_merkle_batch,
    }
}

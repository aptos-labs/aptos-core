// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

use crate::{
    common::MerkleBatch,
    metrics::OTHER_TIMERS_SECONDS,
    state_merkle_db::StateMerkleDb,
    state_store::{state_merkle_batch_committer::StateMerkleCommit, StateDb},
    versioned_node_cache::VersionedNodeCache,
};
use aptos_crypto::{hash::CryptoHash, HashValue};
use aptos_experimental_runtimes::thread_manager::THREAD_MANAGER;
use aptos_metrics_core::TimerHelper;
use aptos_storage_interface::state_store::{
    state_with_summary::StateWithSummary, ColdWrite, HotStateShardUpdates,
};
use aptos_types::{
    state_store::{state_key::StateKey, NUM_STATE_SHARDS},
    transaction::Version,
};
use rayon::prelude::*;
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

    let all_updates: Vec<_> = THREAD_MANAGER.get_non_exe_cpu_pool().install(|| {
        cold_writes
            .into_par_iter()
            .map(|shard| {
                let _timer = OTHER_TIMERS_SECONDS.timer_with(&["hash_jmt_updates"]);
                shard
                    .into_iter()
                    .map(|(key_hash, write)| {
                        let leaf = write.value.map(|value| {
                            let state_key = write.state_key.unwrap_or_else(|| {
                                // The item was evicted after `base_version`, so the hot JMT
                                // still has its leaf there.
                                state_key_from_hot_jmt(
                                    &state_db.hot_state_merkle_db,
                                    &key_hash,
                                    base_version,
                                )
                            });
                            (value.hash(), state_key)
                        });
                        (key_hash, leaf)
                    })
                    .collect::<Vec<_>>()
            })
            .collect()
    });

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
            snapshot.state().item_count_with_hot_state(leaf_count),
            usage.items(),
            "State item count mismatch at version {version}, cold JMT has {leaf_count} leaves",
        );
    }

    *last_snapshot = snapshot.clone();

    StateMerkleCommit {
        snapshot,
        hot_batch: hot_state_merkle_batch,
        cold_batch: state_merkle_batch,
    }
}

/// Finds the key of a cold write made for a slot without one.
///
/// Such a slot comes from the hot state base, and the key has had no insertion since, as an
/// insertion puts the key back. The base only merges persisted snapshots, so the key's leaf is in
/// the hot JMT at the last snapshot.
fn state_key_from_hot_jmt(
    hot_state_merkle_db: &StateMerkleDb,
    key_hash: &HashValue,
    last_snapshot_version: Option<Version>,
) -> StateKey {
    let version = last_snapshot_version.expect("The hot state is empty before the first snapshot.");
    // A root depth past the leaves skips collecting the proof.
    let (leaf, _proof) = hot_state_merkle_db
        .get_with_proof_ext(key_hash, version, HashValue::LENGTH_IN_BITS)
        .expect("Failed to read the hot JMT.");
    let (_value_hash, (state_key, _version)) = leaf
        .unwrap_or_else(|| panic!("Key {key_hash} is not in the hot JMT at version {version}."));
    assert_eq!(state_key.crypto_hash_ref(), key_hash);
    state_key
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::AptosDB;
    use aptos_temppath::TempPath;
    use aptos_types::state_store::state_value::StateValue;

    #[test]
    fn test_state_key_from_hot_jmt() {
        let tmp = TempPath::new();
        let db = AptosDB::new_for_test(&tmp);
        let store = &db.state_store;
        let [a, b] = ["a", "b"].map(|k| StateKey::raw(k.as_bytes()));
        let value = StateValue::from(b"v".to_vec());
        store.commit_block_for_test(0, [vec![(a.clone(), Some(value.clone()))]]);
        store.commit_block_for_test(1, [vec![(b.clone(), Some(value))]]);

        let hot_jmt = &store.hot_state_merkle_db;
        assert_eq!(
            state_key_from_hot_jmt(hot_jmt, a.crypto_hash_ref(), Some(0)),
            a
        );
        // Unchanged at 1.
        assert_eq!(
            state_key_from_hot_jmt(hot_jmt, a.crypto_hash_ref(), Some(1)),
            a
        );
        assert_eq!(
            state_key_from_hot_jmt(hot_jmt, b.crypto_hash_ref(), Some(1)),
            b
        );
    }

    #[test]
    #[should_panic(expected = "is not in the hot JMT")]
    fn test_state_key_from_hot_jmt_missing() {
        let tmp = TempPath::new();
        let db = AptosDB::new_for_test(&tmp);
        let store = &db.state_store;
        let [a, b] = ["a", "b"].map(|k| StateKey::raw(k.as_bytes()));
        store.commit_block_for_test(0, [vec![(a, Some(StateValue::from(b"v".to_vec())))]]);

        state_key_from_hot_jmt(&store.hot_state_merkle_db, b.crypto_hash_ref(), Some(0));
    }
}

// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

use crate::{
    metrics::{COUNTER, TIMER},
    state_store::versioned_state_value::StateUpdateRef,
};
use aptos_metrics_core::{IntCounterVecHelper, TimerHelper};
use aptos_types::{
    state_store::{state_key::StateKey, NUM_STATE_SHARDS},
    transaction::Version,
    write_set::{BaseStateOp, WriteSet},
};
use arr_macro::arr;
use rayon::prelude::*;
use std::collections::{hash_map::Entry, HashMap};

#[derive(Clone, Debug)]
pub struct PerVersionStateUpdateRefs<'kv> {
    pub first_version: Version,
    pub num_versions: usize,
    /// TODO(HotState): let WriteOp always carry StateSlot, so we can use &'kv StateSlot here
    pub shards: [Vec<(&'kv StateKey, StateUpdateRef<'kv>)>; NUM_STATE_SHARDS],
}

impl<'kv> PerVersionStateUpdateRefs<'kv> {
    fn new_empty(first_version: Version) -> Self {
        Self {
            first_version,
            num_versions: 0,
            shards: arr![Vec::new(); 16],
        }
    }

    fn index<
        UpdateIter: IntoIterator<Item = (&'kv StateKey, &'kv BaseStateOp)>,
        VersionIter: IntoIterator<Item = UpdateIter>,
    >(
        first_version: Version,
        updates_by_version: VersionIter,
        num_versions: usize,
    ) -> Self {
        let _timer = TIMER.timer_with(&["index_state_updates__per_version"]);

        // Over-allocate a bit to minimize re-allocation.
        let mut shards = arr![Vec::with_capacity(num_versions / 8); 16];

        let mut versions_seen = 0;
        for update_iter in updates_by_version.into_iter() {
            let version = first_version + versions_seen as Version;
            versions_seen += 1;

            for (key, write_op) in update_iter.into_iter() {
                shards[key.get_shard_id()].push((key, StateUpdateRef {
                    version,
                    state_op: write_op,
                }));
            }
        }
        assert_eq!(versions_seen, num_versions);

        Self {
            first_version,
            shards: shards.map(|mut shard| {
                // Things are already sorted by version, but we need to sort by
                // `(version, key_hash)` for having a canonical order within each
                // version too. Simply sort the whole thing here.
                shard.sort_by_key(|(k, u)| (u.version, *k.crypto_hash_ref()));
                // Release over-allocated memory during construction.
                shard.shrink_to_fit();
                shard
            }),
            num_versions,
        }
    }
}

#[derive(Clone, Debug)]
pub struct BatchedStateUpdateRefs<'kv> {
    pub first_version: Version,
    pub num_versions: usize,
    pub shards: [HashMap<&'kv StateKey, StateUpdateRef<'kv>>; NUM_STATE_SHARDS],
}

impl BatchedStateUpdateRefs<'_> {
    fn new_empty(first_version: Version, num_versions: usize) -> Self {
        Self {
            first_version,
            num_versions,
            shards: arr![HashMap::new(); 16],
        }
    }

    pub fn first_version(&self) -> Version {
        self.first_version
    }

    pub fn next_version(&self) -> Version {
        self.first_version + self.num_versions as Version
    }

    pub fn last_version(&self) -> Option<Version> {
        self.next_version().checked_sub(1)
    }

    pub fn len(&self) -> usize {
        self.shards.iter().map(|shard| shard.len()).sum()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    #[cfg(test)]
    fn get(&self, key: &str) -> Option<&StateUpdateRef<'_>> {
        let state_key = StateKey::raw(key.as_bytes());
        let shard_id = state_key.get_shard_id();
        self.shards[shard_id].get(&state_key)
    }
}

#[derive(Debug)]
pub struct StateUpdateRefs<'kv> {
    pub per_version: PerVersionStateUpdateRefs<'kv>,
    all_checkpoint_versions: Vec<Version>,
    /// Updates from the beginning of the block/chunk to the last checkpoint, which is the last
    /// version. `None` if there are no versions.
    for_last_checkpoint: Option<BatchedStateUpdateRefs<'kv>>,
}

impl<'kv> StateUpdateRefs<'kv> {
    #[cfg(test)]
    pub(crate) fn all_checkpoint_versions(&self) -> &[Version] {
        &self.all_checkpoint_versions
    }

    pub(crate) fn for_last_checkpoint_batched(&self) -> Option<&BatchedStateUpdateRefs<'_>> {
        self.for_last_checkpoint.as_ref()
    }

    pub fn index_write_sets(
        first_version: Version,
        write_sets: impl IntoIterator<Item = &'kv WriteSet>,
        num_write_sets: usize,
        all_checkpoint_indices: Vec<usize>,
    ) -> Self {
        Self::index(
            first_version,
            write_sets
                .into_iter()
                .map(|write_set| write_set.base_op_iter()),
            num_write_sets,
            all_checkpoint_indices,
        )
    }

    /// The last version, if any, must be a checkpoint, as only whole blocks are committed.
    pub fn index<
        UpdateIter: IntoIterator<Item = (&'kv StateKey, &'kv BaseStateOp)>,
        VersionIter: IntoIterator<Item = UpdateIter>,
    >(
        first_version: Version,
        updates_by_version: VersionIter,
        num_versions: usize,
        all_checkpoint_indices: Vec<usize>,
    ) -> Self {
        if num_versions == 0 {
            return Self {
                per_version: PerVersionStateUpdateRefs::new_empty(first_version),
                all_checkpoint_versions: vec![],
                for_last_checkpoint: None,
            };
        }

        assert_eq!(
            all_checkpoint_indices.last().copied(),
            Some(num_versions - 1),
            "The last version must be a checkpoint.",
        );
        let per_version =
            PerVersionStateUpdateRefs::index(first_version, updates_by_version, num_versions);
        let batched = Self::batch_updates(&per_version);

        Self {
            per_version,
            all_checkpoint_versions: all_checkpoint_indices
                .into_iter()
                .map(|index| first_version + index as Version)
                .collect(),
            for_last_checkpoint: Some(batched),
        }
    }

    /// The latest update to `key` across all versions, if any.
    pub fn latest_update(&self, key: &StateKey) -> Option<&StateUpdateRef<'kv>> {
        self.for_last_checkpoint.as_ref()?.shards[key.get_shard_id()].get(key)
    }

    pub fn last_inner_checkpoint_index(&self) -> Option<usize> {
        self.for_last_checkpoint
            .as_ref()
            .map(|_| self.per_version.num_versions - 1)
    }

    /// The updates in the shard, split into blocks, each with the checkpoint version it ends at.
    /// Covers all the updates, since the last version is a checkpoint.
    pub(crate) fn blocks(
        &self,
        shard_id: usize,
    ) -> impl Iterator<Item = (Version, &[(&'kv StateKey, StateUpdateRef<'kv>)])> {
        let mut rest = self.per_version.shards[shard_id].as_slice();
        self.all_checkpoint_versions.iter().map(move |&checkpoint| {
            // Sorted by version.
            let (block, tail) =
                rest.split_at(rest.partition_point(|(_k, u)| u.version <= checkpoint));
            rest = tail;
            (checkpoint, block)
        })
    }

    fn batch_updates(
        per_version_updates: &PerVersionStateUpdateRefs<'kv>,
    ) -> BatchedStateUpdateRefs<'kv> {
        let _timer = TIMER.timer_with(&["index_state_updates__collect_batch"]);

        let mut ret = BatchedStateUpdateRefs::new_empty(
            per_version_updates.first_version,
            per_version_updates.num_versions,
        );
        per_version_updates
            .shards
            .par_iter()
            .map(|shard| shard.iter().cloned())
            .zip_eq(ret.shards.par_iter_mut())
            .for_each(|(shard_iter, dedupped)| {
                for (k, u) in shard_iter {
                    // If it's a value write op (Creation/Modification/Deletion), just insert and
                    // overwrite the previous op.
                    if u.state_op.is_value_write_op() {
                        dedupped.insert(k, u);
                        continue;
                    }

                    // A hotness op after a value write to the same key is expected: the block
                    // epilogue promotes keys it reads, even if written earlier in the block (e.g.
                    // `CurrentTimeMicroseconds`), and a later block in the chunk can promote a key
                    // that an earlier one wrote. Keep the write, as the batch is for the latest
                    // value of each key. Hotness and evictions come from the per-version updates.
                    match dedupped.entry(k) {
                        Entry::Occupied(mut entry) => {
                            if entry.get().state_op.is_value_write_op() {
                                COUNTER.inc_with(&["make_hot_after_write_dropped"]);
                            } else {
                                entry.insert(u);
                            }
                        },
                        Entry::Vacant(entry) => {
                            entry.insert(u);
                        },
                    }
                }
            });
        ret
    }
}

#[cfg(test)]
mod tests {
    use super::{BatchedStateUpdateRefs, StateUpdateRefs};
    use aptos_types::{
        state_store::{state_key::StateKey, state_value::StateValueMetadata, NUM_STATE_SHARDS},
        transaction::Version,
        write_set::{WriteOp, WriteSet, WriteSetMut},
    };
    use bytes::Bytes;
    use itertools::Itertools;

    fn write_set(kvs: &[(&str, &str)]) -> WriteSet {
        WriteSetMut::from_iter(kvs.iter().map(|(key, value)| {
            let key = StateKey::raw(key.as_bytes());
            let value = Bytes::copy_from_slice(value.as_bytes());
            let op = WriteOp::modification(value, StateValueMetadata::none());
            (key, op)
        }))
        .freeze()
        .unwrap()
    }

    fn verify_batching(
        res: &BatchedStateUpdateRefs,
        key: &str,
        expected_version: Version,
        expected_value: &str,
    ) {
        let u = res.get(key).unwrap();
        assert_eq!(u.version, expected_version);
        assert_eq!(
            u.state_op.as_state_value_opt().unwrap().unwrap().bytes(),
            expected_value
        );
    }

    #[test]
    fn test_regular_block() {
        // A regular block, or a chunk that ends exactly at a block boundary.
        let v0 = write_set(&[("A", "A0")]);
        let v1 = write_set(&[("A", "A1"), ("B", "B1")]);
        let v2 = write_set(&[("C", "C2")]);
        let all_checkpoint_indices = vec![2];
        let ret =
            StateUpdateRefs::index_write_sets(0, vec![&v0, &v1, &v2], 3, all_checkpoint_indices);

        let for_last_checkpoint = ret.for_last_checkpoint_batched().unwrap();
        assert_eq!(for_last_checkpoint.first_version, 0);
        assert_eq!(for_last_checkpoint.num_versions, 3);
        verify_batching(for_last_checkpoint, "A", 1, "A1");
        verify_batching(for_last_checkpoint, "B", 1, "B1");
        verify_batching(for_last_checkpoint, "C", 2, "C2");
    }

    #[test]
    fn test_chunk_with_multiple_blocks() {
        let v0 = write_set(&[("A", "A0")]);
        let v1 = write_set(&[("A", "A1"), ("B", "B1")]);
        let v2 = write_set(&[("A", "A2"), ("B", "B2")]);
        let v3 = write_set(&[("B", "B3"), ("C", "C3")]);
        let all_checkpoint_indices = vec![1, 3];
        let ret = StateUpdateRefs::index_write_sets(
            10,
            vec![&v0, &v1, &v2, &v3],
            4,
            all_checkpoint_indices,
        );

        assert_eq!(ret.all_checkpoint_versions(), &[11, 13]);
        let for_last_checkpoint = ret.for_last_checkpoint_batched().unwrap();
        assert_eq!(for_last_checkpoint.first_version, 10);
        assert_eq!(for_last_checkpoint.num_versions, 4);
        verify_batching(for_last_checkpoint, "A", 12, "A2");
        verify_batching(for_last_checkpoint, "B", 13, "B3");
        verify_batching(for_last_checkpoint, "C", 13, "C3");
    }

    #[test]
    fn test_blocks() {
        let v0 = write_set(&[("A", "A0"), ("B", "B0")]);
        let v1 = write_set(&[("A", "A1")]);
        let v2 = write_set(&[]);
        let v3 = write_set(&[("B", "B3"), ("C", "C3")]);
        // At versions 10 to 13, in blocks [v0, v1], [v2] and [v3].
        let ret = StateUpdateRefs::index_write_sets(10, vec![&v0, &v1, &v2, &v3], 4, vec![1, 2, 3]);
        let expected_blocks = [vec![(10, "A"), (10, "B"), (11, "A")], vec![], vec![
            (13, "B"),
            (13, "C"),
        ]];

        for shard_id in 0..NUM_STATE_SHARDS {
            let blocks = ret
                .blocks(shard_id)
                .map(|(checkpoint, updates)| {
                    let updates = updates
                        .iter()
                        .map(|(k, u)| (u.version, *k.crypto_hash_ref()))
                        .collect_vec();
                    (checkpoint, updates)
                })
                .collect_vec();
            let expected = [11, 12, 13]
                .into_iter()
                .zip(&expected_blocks)
                .map(|(checkpoint, updates)| {
                    let updates = updates
                        .iter()
                        .map(|(v, k)| (*v, StateKey::raw(k.as_bytes())))
                        .filter(|(_v, k)| k.get_shard_id() == shard_id)
                        .map(|(v, k)| (v, *k.crypto_hash_ref()))
                        .sorted()
                        .collect_vec();
                    (checkpoint, updates)
                })
                .collect_vec();
            assert_eq!(blocks, expected);
        }
    }

    #[test]
    #[should_panic(expected = "The last version must be a checkpoint.")]
    fn test_chunk_ending_mid_block() {
        let v0 = write_set(&[("A", "A0")]);
        let v1 = write_set(&[("B", "B1")]);
        StateUpdateRefs::index_write_sets(0, vec![&v0, &v1], 2, vec![0]);
    }

    #[test]
    fn test_make_hot_after_write() {
        let v0 = write_set(&[("A", "A0")]);
        let mut v1 = write_set(&[]);
        v1.add_hotness(["A", "B"].map(|k| StateKey::raw(k.as_bytes())).into());
        let ret = StateUpdateRefs::index_write_sets(0, vec![&v0, &v1], 2, vec![1]);

        let batched = ret.for_last_checkpoint_batched().unwrap();
        // The write to "A" is kept, and only "B" is made hot.
        verify_batching(batched, "A", 0, "A0");
        let b = batched.get("B").unwrap();
        assert_eq!(b.version, 1);
        assert!(!b.state_op.is_value_write_op());
    }

    /// Each shard's per-version vec must be ordered by `(version, key_hash)`.
    /// This is the order in which `State::update` inserts keys into
    /// `HotStateLRU`, and must match `assemble_lru_chain` in
    /// `storage/aptosdb/src/state_kv_db.rs`, which rebuilds the LRU on restart
    /// by sorting loaded entries on the same tuple. Otherwise the chain
    /// produced for same-version keys at runtime would not survive a restart.
    #[test]
    fn test_per_version_shards_ordered_by_version_then_hash() {
        // Use many byte-pattern keys so every shard receives multiple entries
        // per version. `WriteSet` iterates its `BTreeMap` in `StateKey` byte
        // order, which is essentially independent of `HashValue` order within
        // a shard, so this meaningfully exercises the sort.
        let keys0: Vec<_> = (0..=255u8).map(|b| format!("k0_{b:02x}")).collect();
        let keys1: Vec<_> = (0..=255u8).map(|b| format!("k1_{b:02x}")).collect();
        let pairs0: Vec<_> = keys0.iter().map(|k| (k.as_str(), "v0")).collect();
        let pairs1: Vec<_> = keys1.iter().map(|k| (k.as_str(), "v1")).collect();
        let ws0 = write_set(&pairs0);
        let ws1 = write_set(&pairs1);
        let ret = StateUpdateRefs::index_write_sets(0, vec![&ws0, &ws1], 2, vec![1]);

        for shard in &ret.per_version.shards {
            assert!(shard.is_sorted_by_key(|(k, u)| (u.version, *k.crypto_hash_ref())));
        }
    }
}

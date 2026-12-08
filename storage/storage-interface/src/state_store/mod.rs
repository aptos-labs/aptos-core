// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

pub mod account_index;
pub mod collateral;
mod hot_state;
pub mod hot_state_config;
pub mod leaf_entry;
pub mod native_overlay;
pub mod order_books;
pub mod orders;
pub mod positions;
pub mod sharded_jmt_state;
pub mod state;
pub mod state_delta;
pub mod state_summary;
pub mod state_update_refs;
pub mod state_view;
pub mod state_with_summary;
pub mod versioned_state_value;

use crate::metrics::TIMER;
use ahash::AHashMap;
use anyhow::{bail, Result};
use aptos_crypto::HashValue;
use aptos_metrics_core::TimerHelper;
use aptos_types::{
    state_store::{
        hot_state::HotStateValue, state_key::StateKey, state_slot::ColdCopy,
        state_value::StateValue, NUM_STATE_SHARDS,
    },
    transaction::Version,
};
use rayon::prelude::*;
use std::collections::{hash_map::Entry, HashMap};

#[derive(Clone, Debug)]
pub struct HotInsertionOp {
    pub state_key: StateKey,
    pub value: HotStateValue,
    /// `Some(version)` for occupied entries and `None` for vacant.
    pub value_version: Option<Version>,
    pub cold_copy: ColdCopy,
    /// The `hot_since_version` of the DB entry being superseded.
    /// `None` means this is a first write (creation or promotion).
    pub superseded_version: Option<Version>,
}

#[derive(Clone, Debug)]
pub struct HotEvictionOp {
    pub eviction_version: Version,
    /// The `hot_since_version` of the DB entry being superseded. `None` if the key was never
    /// persisted to hot DB (e.g. promoted and evicted in the same block, unlikely though).
    pub superseded_version: Option<Version>,
}

#[derive(Clone, Debug, Default)]
pub struct HotStateShardUpdates {
    pub insertions: HashMap<HashValue, HotInsertionOp>,
    pub evictions: HashMap<HashValue, HotEvictionOp>,
}

impl HotStateShardUpdates {
    /// Inserts `op` at `key_hash`, preserving the original DB-level `superseded_version`
    /// across insert/evict/reinsert chains: if an earlier eviction or insertion for this
    /// key already exists, its `superseded_version` is inherited so the pruner still
    /// targets the original DB entry.
    pub(crate) fn insert(&mut self, key_hash: HashValue, mut op: HotInsertionOp) {
        if let Some(evicted) = self.evictions.remove(&key_hash) {
            op.superseded_version = evicted.superseded_version;
        } else if let Some(prev) = self.insertions.get(&key_hash) {
            op.superseded_version = prev.superseded_version;
        }
        self.insertions.insert(key_hash, op);
    }

    /// Records an eviction at `key_hash`. If an earlier insertion for this key exists,
    /// it is removed and its `superseded_version` is carried onto `evict`. Returns an error
    /// if the key was already evicted — the caller is expected to never evict the same key
    /// twice within one `HotStateShardUpdates`.
    pub(crate) fn evict(&mut self, key_hash: HashValue, mut evict: HotEvictionOp) -> Result<()> {
        if self.evictions.contains_key(&key_hash) {
            bail!("Key {key_hash} cannot be evicted twice.");
        }
        if let Some(prev) = self.insertions.remove(&key_hash) {
            evict.superseded_version = prev.superseded_version;
        }
        self.evictions.insert(key_hash, evict);
        Ok(())
    }

    /// Merges `other` into `self` as the logically later batch. On key collisions, the
    /// earlier `superseded_version` wins so the pruner still targets the original DB row.
    pub fn merge(&mut self, other: HotStateShardUpdates) {
        for (key_hash, op) in other.insertions {
            self.insert(key_hash, op);
        }
        for (key_hash, mut evict) in other.evictions {
            // Like `self.evict`, but tolerate an existing eviction — re-evicting across
            // batches is legitimate (key was re-hotted between them).
            if let Some(existing) = self.evictions.remove(&key_hash) {
                evict.superseded_version = existing.superseded_version;
            } else if let Some(prev) = self.insertions.remove(&key_hash) {
                evict.superseded_version = prev.superseded_version;
            }
            self.evictions.insert(key_hash, evict);
        }
    }
}

#[derive(Clone, Debug)]
pub struct HotStateUpdates {
    /// Per shard, the updates of each block in the chunk, in order. Blocks are kept apart so that
    /// the hot state KV reflects every block end, not only the last one in the chunk.
    pub shards: [Vec<HotStateShardUpdates>; NUM_STATE_SHARDS],
}

impl HotStateUpdates {
    pub fn new_empty() -> Self {
        Self {
            shards: std::array::from_fn(|_| Vec::new()),
        }
    }
}

/// A write to the cold state. There is one per value write, and one per eviction of a slot that
/// cold is behind on. There is no squashing: a key written several times in a block has several,
/// and each later one supersedes the previous write.
#[derive(Clone, Debug)]
pub struct ColdWrite {
    pub version: Version,
    pub key_hash: HashValue,
    /// `None` if the write is made for a slot without the key, like the ones in the hot state base.
    /// Only the cold JMT leaf needs it, and the snapshot committer looks it up.
    pub state_key: Option<StateKey>,
    /// `None` for a deletion.
    pub value: Option<StateValue>,
    /// Version of the cold row this one supersedes. `None` if cold has no value for the key.
    pub superseded_version: Option<Version>,
}

#[derive(Clone, Debug)]
pub struct ColdStateUpdates {
    /// Per shard, the writes of each block in the chunk, in order. Within a block, value writes are
    /// in `(version, key_hash)` order, followed by the writes of the evictions at the block end.
    pub shards: [Vec<Vec<ColdWrite>>; NUM_STATE_SHARDS],
}

/// A cold write to put in the KV, borrowed from `ColdStateUpdates`.
#[derive(Clone, Copy, Debug)]
pub struct ColdKvWrite<'a> {
    pub write: &'a ColdWrite,
    /// `write.superseded_version`, unless squashing took it from the first write to the key in the
    /// block.
    pub superseded_version: Option<Version>,
}

impl<'a> From<&'a ColdWrite> for ColdKvWrite<'a> {
    fn from(write: &'a ColdWrite) -> Self {
        Self {
            write,
            superseded_version: write.superseded_version,
        }
    }
}

pub type ColdKvWrites<'a> = [Vec<ColdKvWrite<'a>>; NUM_STATE_SHARDS];

impl ColdStateUpdates {
    pub fn new_empty() -> Self {
        Self {
            shards: std::array::from_fn(|_| Vec::new()),
        }
    }

    /// The writes to put in the cold KV, per shard, block by block in the order of `shards`.
    ///
    /// With `squash_per_block`, only the last write to each key in each block is kept. It takes
    /// over the `superseded_version` of the first write to the key in the block, since the writes
    /// in between leave no rows.
    ///
    /// Blocks must end at the versions whose transaction infos have a state checkpoint hash, since
    /// exact reads by version find blocks that way. `State::update` closes them at checkpoints.
    pub fn kv_writes(&self, squash_per_block: bool) -> ColdKvWrites<'_> {
        let _timer = TIMER.timer_with(&["cold_state_updates__kv_writes"]);

        let shards: Vec<_> = self
            .shards
            .par_iter()
            .map(|blocks| {
                if squash_per_block {
                    last_writes_per_block(blocks)
                } else {
                    blocks.iter().flatten().map(ColdKvWrite::from).collect()
                }
            })
            .collect();
        shards.try_into().expect("Known to be 16 shards.")
    }
}

fn last_writes_per_block(blocks: &[Vec<ColdWrite>]) -> Vec<ColdKvWrite<'_>> {
    let mut kv_writes = Vec::new();
    for writes in blocks {
        let block_start = kv_writes.len();
        // Index in `kv_writes` of each key's write.
        let mut kept_idx = AHashMap::new();
        for write in writes.iter().rev() {
            match kept_idx.entry(write.key_hash) {
                Entry::Vacant(entry) => {
                    entry.insert(kv_writes.len());
                    kv_writes.push(ColdKvWrite::from(write));
                },
                // An earlier write to the key. The block's first one is seen last, and its
                // `superseded_version` is the one that stays.
                Entry::Occupied(entry) => {
                    kv_writes[*entry.get()].superseded_version = write.superseded_version;
                },
            }
        }
        kv_writes[block_start..].reverse();
    }
    kv_writes
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hash(n: u8) -> HashValue {
        HashValue::new([n; HashValue::LENGTH])
    }

    fn insertion(superseded: Option<Version>, value_version: Option<Version>) -> HotInsertionOp {
        HotInsertionOp {
            state_key: StateKey::raw(b"test"),
            value: HotStateValue::new(None, value_version.unwrap_or(0)),
            value_version,
            cold_copy: ColdCopy::InSync,
            superseded_version: superseded,
        }
    }

    fn eviction(eviction_version: Version, superseded: Option<Version>) -> HotEvictionOp {
        HotEvictionOp {
            eviction_version,
            superseded_version: superseded,
        }
    }

    #[test]
    fn insert_into_empty() {
        let mut updates = HotStateShardUpdates::default();
        updates.insert(hash(1), insertion(Some(5), Some(10)));
        assert!(updates.evictions.is_empty());
        let op = updates.insertions.get(&hash(1)).unwrap();
        assert_eq!(op.superseded_version, Some(5));
        assert_eq!(op.value_version, Some(10));
    }

    #[test]
    fn reinsert_preserves_original_superseded() {
        let mut updates = HotStateShardUpdates::default();
        updates.insert(hash(1), insertion(Some(5), Some(10)));
        updates.insert(hash(1), insertion(Some(999), Some(20)));
        let op = updates.insertions.get(&hash(1)).unwrap();
        // Superseded carries over from the first insertion; value is taken from the
        // latest insertion.
        assert_eq!(op.superseded_version, Some(5));
        assert_eq!(op.value_version, Some(20));
    }

    #[test]
    fn insert_after_eviction_inherits_superseded() {
        let mut updates = HotStateShardUpdates::default();
        updates.evict(hash(1), eviction(100, Some(5))).unwrap();
        updates.insert(hash(1), insertion(Some(999), Some(20)));
        assert!(updates.evictions.is_empty());
        let op = updates.insertions.get(&hash(1)).unwrap();
        assert_eq!(op.superseded_version, Some(5));
        assert_eq!(op.value_version, Some(20));
    }

    #[test]
    fn evict_into_empty() {
        let mut updates = HotStateShardUpdates::default();
        updates.evict(hash(1), eviction(100, Some(5))).unwrap();
        assert!(updates.insertions.is_empty());
        let ev = updates.evictions.get(&hash(1)).unwrap();
        assert_eq!(ev.eviction_version, 100);
        assert_eq!(ev.superseded_version, Some(5));
    }

    #[test]
    fn evict_after_insertion_inherits_superseded() {
        let mut updates = HotStateShardUpdates::default();
        updates.insert(hash(1), insertion(Some(5), Some(10)));
        updates.evict(hash(1), eviction(100, Some(999))).unwrap();
        assert!(updates.insertions.is_empty());
        let ev = updates.evictions.get(&hash(1)).unwrap();
        assert_eq!(ev.eviction_version, 100);
        assert_eq!(ev.superseded_version, Some(5));
    }

    #[test]
    fn evict_twice_errors() {
        let mut updates = HotStateShardUpdates::default();
        updates.evict(hash(1), eviction(100, Some(5))).unwrap();
        assert!(updates.evict(hash(1), eviction(200, Some(6))).is_err());
    }

    #[test]
    fn merge_preserves_earliest_superseded_across_double_evict() {
        // `self` already evicted k with the original DB entry at version 5.
        let mut pending = HotStateShardUpdates::default();
        pending.evict(hash(1), eviction(100, Some(5))).unwrap();

        // `other` re-hot's k via an insert (with a bogus superseded, since LRU didn't
        // know about the DB entry) and evicts it again at the next checkpoint. Within
        // one `HotStateShardUpdates`, insert+evict collapses to just an eviction.
        let mut chunk = HotStateShardUpdates::default();
        chunk.insert(hash(1), insertion(None, Some(150)));
        chunk.evict(hash(1), eviction(200, Some(999))).unwrap();
        assert!(chunk.insertions.is_empty());

        pending.merge(chunk);

        // A single eviction survives at the later `eviction_version`, but the
        // original DB-level `superseded_version` (Some(5)) is preserved so the pruner
        // still targets the right entry.
        assert!(pending.insertions.is_empty());
        let ev = pending.evictions.get(&hash(1)).unwrap();
        assert_eq!(ev.eviction_version, 200);
        assert_eq!(ev.superseded_version, Some(5));
    }

    #[test]
    fn last_writes_per_block() {
        let key = |k: &str| StateKey::raw(k.as_bytes());
        let write = |version, k: &str, value: Option<&str>, superseded| ColdWrite {
            version,
            key_hash: *key(k).crypto_hash_ref(),
            state_key: Some(key(k)),
            value: value.map(|v| StateValue::new_legacy(v.as_bytes().to_vec().into())),
            superseded_version: superseded,
        };
        let summary = |writes: &[ColdKvWrite]| {
            writes
                .iter()
                .map(|w| {
                    (
                        w.write.version,
                        w.write.state_key.clone().unwrap(),
                        w.superseded_version,
                    )
                })
                .collect::<Vec<_>>()
        };

        let mut updates = ColdStateUpdates::new_empty();
        updates.shards[0] = vec![
            vec![
                write(10, "A", Some("A0"), Some(5)),
                write(10, "B", Some("B0"), None),
                write(11, "A", None, Some(10)),
                write(12, "A", Some("A2"), None),
            ],
            vec![],
            vec![
                write(13, "B", None, Some(10)),
                write(14, "C", Some("C4"), None),
            ],
        ];
        updates.shards[1] = vec![vec![write(12, "D", Some("D2"), None)], vec![], vec![]];

        // Without squashing, every write is kept as is.
        let unsquashed = updates.kv_writes(false);
        assert_eq!(summary(&unsquashed[0]), vec![
            (10, key("A"), Some(5)),
            (10, key("B"), None),
            (11, key("A"), Some(10)),
            (12, key("A"), None),
            (13, key("B"), Some(10)),
            (14, key("C"), None),
        ]);

        let squashed = updates.kv_writes(true);
        // A's last write in the first block takes over the version its first write superseded.
        // B's write in the third block is not squashed with the one in the first block.
        assert_eq!(summary(&squashed[0]), vec![
            (10, key("B"), None),
            (12, key("A"), Some(5)),
            (13, key("B"), Some(10)),
            (14, key("C"), None),
        ]);
        assert_eq!(
            squashed[0][1].write.value,
            Some(StateValue::new_legacy(b"A2".to_vec().into()))
        );
        assert_eq!(summary(&squashed[1]), vec![(12, key("D"), None)]);
        for shard in &squashed[2..] {
            assert!(shard.is_empty());
        }
    }

    #[test]
    fn unrelated_keys_are_independent() {
        let mut updates = HotStateShardUpdates::default();
        updates.insert(hash(1), insertion(Some(5), Some(10)));
        updates.evict(hash(2), eviction(100, Some(7))).unwrap();
        updates.insert(hash(3), insertion(Some(9), Some(30)));

        assert_eq!(
            updates.insertions.get(&hash(1)).unwrap().superseded_version,
            Some(5),
        );
        assert_eq!(
            updates.evictions.get(&hash(2)).unwrap().superseded_version,
            Some(7),
        );
        assert_eq!(
            updates.insertions.get(&hash(3)).unwrap().superseded_version,
            Some(9),
        );
    }
}

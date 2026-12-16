// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Chain state shared by the transactions of a contiguous run of versions, so that capture reads
//! each key from the node about once per run instead of once per transaction.
//!
//! A transaction at version `v` runs on the state after `v - 1`. Over a contiguous run
//! `[first, last]` that state is the state after `first - 1` (the *base*) with the write sets of
//! `[first, v - 1]` applied, and capture already downloads those write sets with the transactions.
//! So a read of `key` at `v` is the last write to `key` before `v` if the run has one, and
//! otherwise the base value, fetched from the node once and shared by every transaction of the run.
//! The result is exactly what reading `key` at `v - 1` from the node returns.
//!
//! Between contiguous shards the base rolls forward: the next shard's base is this one's with this
//! shard's writes applied to the keys the shard read, so a key read in several shards is fetched
//! once. A key written but never read is left out, so the base is bounded by the read set rather
//! than by everything the run writes; read later, it is fetched at that shard's base version. A run
//! that is not contiguous (scattered versions, or a version missing its write set) is not served
//! from here: its intermediate writes are unknown, so its reads go to the node as before.

use crate::import::CommittedTxn;
use anyhow::Result;
use aptos_infallible::Mutex;
use aptos_types::{
    state_store::{state_key::StateKey, state_value::StateValue},
    transaction::Version,
};
use once_cell::sync::OnceCell;
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

/// Most base keys kept across shards; past it the base is dropped and refilled from the node, so
/// a long run's memory stays bounded.
const MAX_BASE_KEYS: usize = 2_000_000;

/// A base value: fetched at most once, by the first read that needs it; a failed fetch is not
/// kept, so the next read retries it.
type BaseCell = Arc<OnceCell<Option<StateValue>>>;

/// The state of one contiguous shard `[first, last]`.
pub struct ShardState {
    first: Version,
    last: Version,
    /// Values after version `first - 1`, as far as they have been read.
    base: Mutex<HashMap<StateKey, BaseCell>>,
    /// The writes of the shard, by key, in version order (`None` deletes the key).
    writes: HashMap<StateKey, Vec<(Version, Option<StateValue>)>>,
    /// Keys read from `writes` rather than the base: read, so rolled forward with the base.
    read_from_writes: Mutex<HashSet<StateKey>>,
}

impl ShardState {
    /// Whether a transaction at `version` reads from this shard's state.
    pub fn covers(&self, version: Version) -> bool {
        (self.first..=self.last).contains(&version)
    }

    /// The value of `key` after `version - 1`, for a transaction at `version` that [`covers`]
    /// holds for: the shard's last write before `version`, or the base value, which `fetch` reads
    /// at a version (`first - 1`) the first time it is needed.
    ///
    /// [`covers`]: Self::covers
    pub fn read(
        &self,
        key: &StateKey,
        version: Version,
        fetch: impl FnOnce(&StateKey, Version) -> Result<Option<StateValue>>,
    ) -> Result<Option<StateValue>> {
        debug_assert!(self.covers(version));
        if let Some(writes) = self.writes.get(key) {
            // The writes before `version`: `partition_point` counts them.
            let before = writes.partition_point(|(written_at, _)| *written_at < version);
            if before > 0 {
                let mut read = self.read_from_writes.lock();
                if !read.contains(key) {
                    read.insert(key.clone());
                }
                return Ok(writes[before - 1].1.clone());
            }
        }
        let cell = self.base.lock().entry(key.clone()).or_default().clone();
        // The base is the state after `first - 1`; `first` is never 0, as genesis is not captured.
        let base_version = self.first - 1;
        cell.get_or_try_init(|| fetch(key, base_version)).cloned()
    }

    /// The base of the shard after this one: this shard's base with its writes applied to the keys
    /// the shard read. Keys only written are left out: they are fetched again if read later.
    fn rolled_base(self) -> HashMap<StateKey, BaseCell> {
        let mut base = self.base.into_inner();
        // Cells never filled (a failed fetch) are dropped and fetched again when read.
        base.retain(|_, cell| cell.get().is_some());
        let read_from_writes = self.read_from_writes.into_inner();
        for (key, writes) in self.writes {
            if !base.contains_key(&key) && !read_from_writes.contains(&key) {
                continue;
            }
            if let Some((_, value)) = writes.into_iter().last() {
                base.insert(key, Arc::new(OnceCell::with_value(value)));
            }
        }
        base
    }
}

/// The shared state of a capture run, one shard at a time.
#[derive(Default)]
pub struct RangeState {
    current: Option<Arc<ShardState>>,
}

impl RangeState {
    /// Starts the shard of `versions` (sorted, as capture fetches them), whose committed
    /// transactions are `committed`. Returns the shard's state if its reads can be served from
    /// it: `versions` must be contiguous, not start at genesis, and each have its write set.
    /// Otherwise its reads go to the node, and the base is dropped.
    pub fn begin_shard(
        &mut self,
        versions: &[Version],
        committed: &HashMap<Version, CommittedTxn>,
    ) -> Option<Arc<ShardState>> {
        let previous = self.current.take();
        let (&first, &last) = (versions.first()?, versions.last()?);
        let contiguous = first > 0
            && last.checked_sub(first) == Some(versions.len() as u64 - 1)
            && versions.windows(2).all(|pair| pair[1] == pair[0] + 1);
        if !contiguous {
            return None;
        }
        let mut writes: HashMap<StateKey, Vec<(Version, Option<StateValue>)>> = HashMap::new();
        for version in versions {
            let changes = committed.get(version)?.changes.as_ref()?;
            for (key, op) in changes.write_op_iter() {
                writes
                    .entry(key.clone())
                    .or_default()
                    .push((*version, op.as_state_value_opt().cloned()));
            }
        }
        // The previous shard's base rolls forward only if it ends right before this one, and no
        // transaction of its is still reading from it (the capture of a shard finishes before the
        // next begins, so the reference is the last one).
        let base = match previous.and_then(Arc::into_inner) {
            Some(previous) if previous.last + 1 == first => previous.rolled_base(),
            _ => HashMap::new(),
        };
        let base = if base.len() > MAX_BASE_KEYS {
            HashMap::new()
        } else {
            base
        };
        let shard = Arc::new(ShardState {
            first,
            last,
            base: Mutex::new(base),
            writes,
            read_from_writes: Mutex::new(HashSet::new()),
        });
        self.current = Some(shard.clone());
        Some(shard)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::corpus::OnChainInfo;
    use aptos_types::{
        transaction::{ExecutionStatus, PersistedAuxiliaryInfo, Transaction},
        write_set::{WriteOp, WriteSet, WriteSetMut},
    };
    use std::cell::RefCell;

    fn key(name: &str) -> StateKey {
        StateKey::raw(name.as_bytes())
    }

    fn value(bytes: &[u8]) -> StateValue {
        StateValue::new_legacy(bytes.to_vec().into())
    }

    /// A committed transaction at `version` writing `writes` (`None` deletes).
    fn committed(version: Version, writes: &[(&str, Option<&[u8]>)]) -> CommittedTxn {
        let mut set = WriteSetMut::default();
        for (name, bytes) in writes {
            let op = match bytes {
                Some(bytes) => WriteOp::legacy_modification(bytes.to_vec().into()),
                None => WriteOp::legacy_deletion(),
            };
            set.insert((key(name), op));
        }
        let changes: WriteSet = set.freeze().expect("valid write set");
        CommittedTxn {
            version,
            txn: Transaction::StateCheckpoint(Default::default()),
            onchain: OnChainInfo {
                status: ExecutionStatus::Success,
                gas_used: 0,
            },
            aux_info: PersistedAuxiliaryInfo::None,
            changes: Some(Arc::new(changes)),
        }
    }

    fn shard_of(state: &mut RangeState, txns: Vec<CommittedTxn>) -> Option<Arc<ShardState>> {
        let versions: Vec<Version> = txns.iter().map(|c| c.version).collect();
        let committed = txns.into_iter().map(|c| (c.version, c)).collect();
        state.begin_shard(&versions, &committed)
    }

    /// A fetch from a chain holding `chain` at every version, recording what it was asked.
    struct Chain {
        values: HashMap<StateKey, StateValue>,
        fetched: RefCell<Vec<(StateKey, Version)>>,
    }

    impl Chain {
        fn new(values: &[(&str, &[u8])]) -> Self {
            Self {
                values: values.iter().map(|(k, v)| (key(k), value(v))).collect(),
                fetched: RefCell::new(vec![]),
            }
        }

        fn read(&self, shard: &ShardState, name: &str, version: Version) -> Option<StateValue> {
            shard
                .read(&key(name), version, |key, at| {
                    self.fetched.borrow_mut().push((key.clone(), at));
                    Ok(self.values.get(key).cloned())
                })
                .expect("read")
        }
    }

    #[test]
    fn reads_see_earlier_writes_and_fetch_the_base_once() {
        let mut state = RangeState::default();
        let shard = shard_of(&mut state, vec![
            committed(10, &[]),
            committed(11, &[("a", Some(b"a11"))]),
            committed(12, &[("a", None)]),
            committed(13, &[]),
        ])
        .expect("contiguous");
        let chain = Chain::new(&[("a", b"a9"), ("b", b"b9")]);
        // Before any write: the base, after version 9.
        assert_eq!(chain.read(&shard, "a", 10), Some(value(b"a9")));
        assert_eq!(chain.read(&shard, "a", 11), Some(value(b"a9")));
        // A write is seen by later versions only, and a deletion reads as absent.
        assert_eq!(chain.read(&shard, "a", 12), Some(value(b"a11")));
        assert_eq!(chain.read(&shard, "a", 13), None);
        // Keys never written come from the base, fetched once however often read.
        for version in 10..=13 {
            assert_eq!(chain.read(&shard, "b", version), Some(value(b"b9")));
            assert_eq!(chain.read(&shard, "c", version), None);
        }
        assert_eq!(*chain.fetched.borrow(), vec![
            (key("a"), 9),
            (key("b"), 9),
            (key("c"), 9)
        ]);
    }

    #[test]
    fn the_base_rolls_forward_across_contiguous_shards_only() {
        let mut state = RangeState::default();
        let chain = Chain::new(&[("a", b"a9"), ("b", b"b9")]);
        let first = shard_of(&mut state, vec![
            committed(10, &[("a", Some(b"a10")), ("w", Some(b"w10"))]),
            committed(11, &[("b", Some(b"b11"))]),
        ])
        .expect("contiguous");
        // "a" is read only after its write, "b" before it (from the base), "w" never.
        assert_eq!(chain.read(&first, "a", 11), Some(value(b"a10")));
        assert_eq!(chain.read(&first, "b", 10), Some(value(b"b9")));
        assert_eq!(*chain.fetched.borrow(), vec![(key("b"), 9)]);
        drop(first);

        // The next shard starts at 12: "a" and "b" carry the previous shard's writes, neither
        // fetched again. "w" was only written, so it is not carried: a read fetches it at 11.
        let second =
            shard_of(&mut state, vec![committed(12, &[]), committed(13, &[])]).expect("contiguous");
        assert_eq!(chain.read(&second, "a", 12), Some(value(b"a10")));
        assert_eq!(chain.read(&second, "b", 13), Some(value(b"b11")));
        assert_eq!(chain.fetched.borrow().len(), 1);
        chain.read(&second, "w", 12);
        assert_eq!(chain.fetched.borrow().last(), Some(&(key("w"), 11)));
        drop(second);

        // A gap drops the base: "b" is fetched again, at the new shard's base version.
        let third =
            shard_of(&mut state, vec![committed(20, &[]), committed(21, &[])]).expect("contiguous");
        assert_eq!(chain.read(&third, "b", 21), Some(value(b"b9")));
        assert_eq!(chain.fetched.borrow().last(), Some(&(key("b"), 19)));
    }

    #[test]
    fn scattered_versions_or_missing_write_sets_are_not_served() {
        let mut state = RangeState::default();
        assert!(shard_of(&mut state, vec![committed(10, &[]), committed(12, &[])]).is_none());
        let mut without_changes = committed(11, &[]);
        without_changes.changes = None;
        assert!(shard_of(&mut state, vec![committed(10, &[]), without_changes]).is_none());
        assert!(shard_of(&mut state, vec![committed(0, &[]), committed(1, &[])]).is_none());
    }

    #[test]
    fn a_failed_fetch_is_retried() {
        let mut state = RangeState::default();
        let shard = shard_of(&mut state, vec![committed(10, &[])]).expect("contiguous");
        assert!(shard
            .read(&key("a"), 10, |_, _| Err(anyhow::anyhow!("429")))
            .is_err());
        let chain = Chain::new(&[("a", b"a9")]);
        assert_eq!(chain.read(&shard, "a", 10), Some(value(b"a9")));
    }
}

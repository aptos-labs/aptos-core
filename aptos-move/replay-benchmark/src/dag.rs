// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Dependency DAG for a block of transactions with known read/write sets, and scheduling bounds
//! computed from it. Used to estimate how far Block-STM is from an "oracle" scheduler that knows
//! all read/write sets in advance.
//!
//! Dependencies follow multi-version semantics with a preset order: transaction `j` depends on
//! transaction `i < j` only if `j` reads a key whose latest writer before `j` is `i`
//! (read-after-write). Write-after-write and write-after-read do not create dependencies.

use std::{
    cmp::{Ordering, Reverse},
    collections::{BinaryHeap, HashMap},
};

/// Accesses of a single transaction, interned as key indices.
pub(crate) struct TxnAccesses {
    pub(crate) reads: Vec<usize>,
    pub(crate) writes: Vec<usize>,
    /// If true, the transaction publishes modules: all later transactions depend on it.
    pub(crate) is_barrier: bool,
    /// Estimated execution time of the transaction (any unit, e.g., microseconds).
    pub(crate) weight: f64,
}

/// A read-after-write dependency of a transaction on an earlier transaction.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Dependency {
    /// Index of the earlier transaction.
    pub(crate) txn_idx: usize,
    /// One of the keys causing the dependency, or [None] if the dependency is due to a barrier.
    pub(crate) key: Option<usize>,
}

pub(crate) struct Dag {
    /// For every transaction, the list of distinct earlier transactions it depends on.
    pub(crate) deps: Vec<Vec<Dependency>>,
    /// For every key, the number of (reader, key) pairs where the key caused a dependency.
    pub(crate) key_conflicts: HashMap<usize, usize>,
    weights: Vec<f64>,
}

impl Dag {
    pub(crate) fn build(txns: &[TxnAccesses]) -> Self {
        let mut last_writer: HashMap<usize, usize> = HashMap::new();
        let mut last_barrier: Option<usize> = None;
        let mut key_conflicts: HashMap<usize, usize> = HashMap::new();
        let mut deps = Vec::with_capacity(txns.len());

        for (idx, txn) in txns.iter().enumerate() {
            let mut txn_deps: Vec<Dependency> = Vec::new();
            let mut add_dep = |dep: Dependency| {
                if !txn_deps.iter().any(|d| d.txn_idx == dep.txn_idx) {
                    txn_deps.push(dep);
                }
            };

            if let Some(barrier) = last_barrier {
                add_dep(Dependency {
                    txn_idx: barrier,
                    key: None,
                });
            }
            for key in &txn.reads {
                if let Some(writer) = last_writer.get(key) {
                    *key_conflicts.entry(*key).or_insert(0) += 1;
                    add_dep(Dependency {
                        txn_idx: *writer,
                        key: Some(*key),
                    });
                }
            }
            txn_deps.sort_by_key(|d| d.txn_idx);
            deps.push(txn_deps);

            for key in &txn.writes {
                last_writer.insert(*key, idx);
            }
            if txn.is_barrier {
                last_barrier = Some(idx);
            }
        }

        Self {
            deps,
            key_conflicts,
            weights: txns.iter().map(|t| t.weight).collect(),
        }
    }

    pub(crate) fn num_txns(&self) -> usize {
        self.deps.len()
    }

    pub(crate) fn num_edges(&self) -> usize {
        self.deps.iter().map(Vec::len).sum()
    }

    pub(crate) fn num_txns_with_deps(&self) -> usize {
        self.deps.iter().filter(|d| !d.is_empty()).count()
    }

    pub(crate) fn total_weight(&self) -> f64 {
        self.weights.iter().sum()
    }

    /// Returns the length of the longest weighted path (the critical path), which is a lower
    /// bound on the execution time with infinitely many workers.
    pub(crate) fn critical_path(&self) -> f64 {
        let mut finish = vec![0.0f64; self.num_txns()];
        for idx in 0..self.num_txns() {
            let start = self.deps[idx]
                .iter()
                .map(|d| finish[d.txn_idx])
                .fold(0.0, f64::max);
            finish[idx] = start + self.weights[idx];
        }
        finish.into_iter().fold(0.0, f64::max)
    }

    /// Returns the number of transactions on the longest dependency chain.
    pub(crate) fn longest_chain_len(&self) -> usize {
        let mut depth = vec![0usize; self.num_txns()];
        for idx in 0..self.num_txns() {
            depth[idx] = 1 + self.deps[idx]
                .iter()
                .map(|d| depth[d.txn_idx])
                .max()
                .unwrap_or(0);
        }
        depth.into_iter().max().unwrap_or(0)
    }

    /// Lower bound on the execution time with the given number of workers, without any
    /// scheduling or synchronization overheads.
    pub(crate) fn lower_bound(&self, num_workers: usize) -> f64 {
        self.critical_path()
            .max(self.total_weight() / num_workers.max(1) as f64)
    }

    /// Simulates non-preemptive list scheduling on the given number of workers, where every
    /// transaction starts only after all its dependencies finished (i.e., a scheduler with
    /// perfect knowledge of the read/write sets that never aborts).
    pub(crate) fn list_schedule(&self, num_workers: usize, policy: SchedulePolicy) -> f64 {
        let n = self.num_txns();
        if n == 0 {
            return 0.0;
        }
        let priority: Vec<f64> = match policy {
            // Lower index first, i.e., the preset order.
            SchedulePolicy::PresetOrder => (0..n).map(|i| -(i as f64)).collect(),
            SchedulePolicy::CriticalPathFirst => self.bottom_levels(),
        };

        let mut dependents: Vec<Vec<usize>> = vec![Vec::new(); n];
        let mut num_pending_deps = vec![0usize; n];
        for (idx, deps) in self.deps.iter().enumerate() {
            num_pending_deps[idx] = deps.len();
            for d in deps {
                dependents[d.txn_idx].push(idx);
            }
        }

        let mut ready = BinaryHeap::new();
        for idx in 0..n {
            if num_pending_deps[idx] == 0 {
                ready.push(ReadyTxn {
                    priority: priority[idx],
                    idx,
                });
            }
        }

        // Min-heap of (finish time, txn index) of running transactions.
        let mut running: BinaryHeap<Reverse<(OrdF64, usize)>> = BinaryHeap::new();
        let mut now = 0.0f64;
        let mut num_finished = 0;
        while num_finished < n {
            while running.len() < num_workers.max(1) {
                match ready.pop() {
                    Some(txn) => {
                        running.push(Reverse((OrdF64(now + self.weights[txn.idx]), txn.idx)))
                    },
                    None => break,
                }
            }
            let Reverse((OrdF64(finish_time), idx)) = running
                .pop()
                .expect("There must be a running transaction if not all are finished");
            now = finish_time;
            num_finished += 1;
            for dependent in &dependents[idx] {
                num_pending_deps[*dependent] -= 1;
                if num_pending_deps[*dependent] == 0 {
                    ready.push(ReadyTxn {
                        priority: priority[*dependent],
                        idx: *dependent,
                    });
                }
            }
        }
        now
    }

    /// For each transaction, the longest weighted path from it to any sink (including itself).
    fn bottom_levels(&self) -> Vec<f64> {
        let n = self.num_txns();
        let mut levels = self.weights.clone();
        for idx in (0..n).rev() {
            for d in &self.deps[idx] {
                let candidate = levels[idx] + self.weights[d.txn_idx];
                if candidate > levels[d.txn_idx] {
                    levels[d.txn_idx] = candidate;
                }
            }
        }
        levels
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum SchedulePolicy {
    PresetOrder,
    CriticalPathFirst,
}

#[derive(Clone, Copy, PartialEq, PartialOrd)]
struct OrdF64(f64);

impl Eq for OrdF64 {}

impl Ord for OrdF64 {
    fn cmp(&self, other: &Self) -> Ordering {
        self.0.total_cmp(&other.0)
    }
}

struct ReadyTxn {
    priority: f64,
    idx: usize,
}

impl PartialEq for ReadyTxn {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}

impl Eq for ReadyTxn {}

impl PartialOrd for ReadyTxn {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for ReadyTxn {
    fn cmp(&self, other: &Self) -> Ordering {
        // Higher priority first, ties broken by lower index.
        self.priority
            .total_cmp(&other.priority)
            .then_with(|| other.idx.cmp(&self.idx))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn txn(reads: &[usize], writes: &[usize], weight: f64) -> TxnAccesses {
        TxnAccesses {
            reads: reads.to_vec(),
            writes: writes.to_vec(),
            is_barrier: false,
            weight,
        }
    }

    #[test]
    fn independent_transactions() {
        let txns = vec![txn(&[0], &[0], 1.0), txn(&[1], &[1], 1.0), txn(&[2], &[2], 1.0)];
        let dag = Dag::build(&txns);
        assert_eq!(dag.num_edges(), 0);
        assert_eq!(dag.critical_path(), 1.0);
        assert_eq!(dag.longest_chain_len(), 1);
        assert_eq!(dag.lower_bound(1), 3.0);
        assert_eq!(dag.lower_bound(3), 1.0);
        assert_eq!(dag.list_schedule(2, SchedulePolicy::PresetOrder), 2.0);
        assert_eq!(dag.list_schedule(3, SchedulePolicy::PresetOrder), 1.0);
    }

    #[test]
    fn read_after_write_only() {
        // 1 reads key 0 written by 0: dependency. 2 writes key 0 without reading: no dependency.
        // 3 reads key 0: depends on the latest writer (2) only.
        let txns = vec![
            txn(&[], &[0], 1.0),
            txn(&[0], &[], 1.0),
            txn(&[], &[0], 1.0),
            txn(&[0], &[], 1.0),
        ];
        let dag = Dag::build(&txns);
        assert_eq!(dag.deps[1], vec![Dependency {
            txn_idx: 0,
            key: Some(0)
        }]);
        assert!(dag.deps[2].is_empty());
        assert_eq!(dag.deps[3], vec![Dependency {
            txn_idx: 2,
            key: Some(0)
        }]);
        assert_eq!(dag.key_conflicts[&0], 2);
        assert_eq!(dag.critical_path(), 2.0);
    }

    #[test]
    fn chain_and_barrier() {
        let mut txns = vec![
            txn(&[0], &[0], 1.0),
            txn(&[0], &[0], 2.0),
            txn(&[5], &[6], 1.0),
            txn(&[7], &[8], 1.0),
        ];
        txns[2].is_barrier = true;
        let dag = Dag::build(&txns);
        assert_eq!(dag.critical_path(), 3.0);
        assert_eq!(dag.deps[3], vec![Dependency {
            txn_idx: 2,
            key: None
        }]);
        assert_eq!(dag.longest_chain_len(), 2);
        assert_eq!(dag.num_txns_with_deps(), 2);
    }

    #[test]
    fn critical_path_first_beats_preset_order() {
        // A long chain at the end of the block: with 2 workers, preset order starts the cheap
        // independent transactions first, while critical-path-first starts the chain right away.
        let txns = vec![
            txn(&[10], &[10], 1.0),
            txn(&[11], &[11], 1.0),
            txn(&[0], &[0], 3.0),
            txn(&[0], &[0], 3.0),
        ];
        let dag = Dag::build(&txns);
        assert_eq!(dag.critical_path(), 6.0);
        assert_eq!(dag.list_schedule(2, SchedulePolicy::PresetOrder), 7.0);
        assert_eq!(dag.list_schedule(2, SchedulePolicy::CriticalPathFirst), 6.0);
        assert_eq!(dag.lower_bound(2), 6.0);
    }
}

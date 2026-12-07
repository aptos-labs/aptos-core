// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

use crate::{
    metrics::TIMER,
    state_store::{
        sharded_jmt_state::NativeStateWithSummary,
        state::LedgerState,
        state_update_refs::{BatchedStateUpdateRefs, StateUpdateRefs},
        state_with_summary::LedgerWithSummary,
        ColdStateUpdates, HotStateUpdates,
    },
    CheckpointStateReader, DbReader,
};
use anyhow::{bail, Result};
use aptos_crypto::{
    hash::{CryptoHash, CORRUPTION_SENTINEL, SPARSE_MERKLE_PLACEHOLDER_HASH},
    HashValue,
};
use aptos_logger::warn;
use aptos_metrics_core::TimerHelper;
use aptos_scratchpad::{ProofRead, SparseMerkleTree};
use aptos_types::{proof::SparseMerkleProofExt, transaction::Version};
use derive_more::Deref;
use itertools::Itertools;
use rayon::prelude::*;
use std::collections::{HashMap, HashSet};

/// The data structure through which the entire state at a given
/// version can be summarized to a concise digest (the root hash).
#[derive(Clone, Debug)]
pub struct StateSummary {
    /// The next version. If this is 0, the state is the "pre-genesis" empty state.
    next_version: Version,
    /// `None` for pipelines without a hot-state companion.
    pub hot_state_summary: Option<SparseMerkleTree>,
    pub global_state_summary: SparseMerkleTree,
}

impl StateSummary {
    pub fn new_at_version(
        version: Option<Version>,
        hot_state_summary: SparseMerkleTree,
        global_state_summary: SparseMerkleTree,
    ) -> Self {
        Self {
            next_version: version.map_or(0, |v| v + 1),
            hot_state_summary: Some(hot_state_summary),
            global_state_summary,
        }
    }

    pub fn new_empty() -> Self {
        Self {
            next_version: 0,
            hot_state_summary: Some(SparseMerkleTree::new_empty()),
            global_state_summary: SparseMerkleTree::new_empty(),
        }
    }

    pub fn new_global_only(version: Version, global_state_summary: SparseMerkleTree) -> Self {
        Self {
            next_version: version + 1,
            hot_state_summary: None,
            global_state_summary,
        }
    }

    pub fn new_empty_global_only() -> Self {
        Self {
            next_version: 0,
            hot_state_summary: None,
            global_state_summary: SparseMerkleTree::new(*SPARSE_MERKLE_PLACEHOLDER_HASH),
        }
    }

    /// Errors if this pipeline has no hot-state companion.
    pub fn hot_root_hash(&self) -> Result<HashValue> {
        self.hot_state_summary
            .as_ref()
            .map(SparseMerkleTree::root_hash)
            .ok_or_else(|| anyhow::anyhow!("hot_root_hash on a StateSummary with no hot half"))
    }

    pub fn root_hash(&self) -> HashValue {
        self.global_state_summary.root_hash()
    }

    pub fn next_version(&self) -> Version {
        self.next_version
    }

    pub fn version(&self) -> Option<Version> {
        self.next_version.checked_sub(1)
    }

    pub fn is_descendant_of(&self, other: &Self) -> bool {
        self.global_state_summary
            .is_descendant_of(&other.global_state_summary)
    }

    fn update(
        &self,
        persisted: &ProvableStateSummary,
        hot_updates: &HotStateUpdates,
        cold_updates: &ColdStateUpdates,
        updates: &BatchedStateUpdateRefs,
    ) -> Result<Self> {
        let _timer = TIMER.timer_with(&["state_summary__update"]);

        if let Some(hot) = &self.hot_state_summary {
            assert_ne!(hot.root_hash(), *CORRUPTION_SENTINEL);
        }
        assert_ne!(self.global_state_summary.root_hash(), *CORRUPTION_SENTINEL);

        // Persisted must be before or at my version.
        if persisted.next_version() > self.next_version() {
            let msg = format!(
                "Persisted version ({}) is ahead of current version ({}), possibly due to a fork.",
                persisted.next_version(),
                self.next_version(),
            );
            warn!("{}", msg);
            bail!("{}", msg);
        }
        // Updates must start at exactly my version.
        assert_eq!(
            updates.first_version(),
            self.next_version(),
            "updates first version: {}, self next version: {}",
            updates.first_version(),
            self.next_version(),
        );

        let (hot_smt_result, smt_result) = rayon::join(
            || self.update_hot_state_summary(persisted, hot_updates),
            || self.update_global_state_summary(persisted, cold_updates),
        );

        Ok(Self {
            next_version: updates.next_version(),
            hot_state_summary: Some(hot_smt_result?),
            global_state_summary: smt_result?,
        })
    }

    fn update_hot_state_summary(
        &self,
        persisted: &ProvableStateSummary,
        hot_updates: &HotStateUpdates,
    ) -> Result<SparseMerkleTree> {
        let current_hot = self.hot_state_summary.as_ref().ok_or_else(|| {
            anyhow::anyhow!("update_hot_state_summary on a StateSummary with no hot half")
        })?;
        let persisted_hot_smt = persisted
            .hot_state_summary
            .as_ref()
            .expect("hot half present on self implies same on persisted");

        let hot_smt_updates = hot_updates
            .shards
            .par_iter()
            .flat_map(|blocks| {
                // A later block overrides an earlier one, like `HotStateShardUpdates::merge`.
                let mut latest = HashMap::new();
                for block in blocks {
                    latest.extend(block.insertions.iter().map(|(k, op)| (k, Some(&op.value))));
                    latest.extend(block.evictions.keys().map(|k| (k, None)));
                }
                latest
                    .into_iter()
                    .map(|(k, value)| (k, value.map(|v| v.hash())))
                    .sorted_by_key(|(k, _)| *k)
                    .collect_vec()
            })
            .collect::<Vec<_>>();

        Ok(current_hot
            .freeze(persisted_hot_smt)
            .batch_update_sorted_uniq(&hot_smt_updates, &HotProvableStateSummary::new(persisted))?
            .unfreeze())
    }

    fn update_global_state_summary(
        &self,
        persisted: &ProvableStateSummary,
        cold_updates: &ColdStateUpdates,
    ) -> Result<SparseMerkleTree> {
        let smt_updates = cold_updates
            .shards
            .par_iter() // clone hashes and sort items in parallel
            // TODO(aldenhu): smt per shard?
            .flat_map(|blocks| {
                let mut writes = blocks
                    .iter()
                    .flatten()
                    .map(|write| (write.state_key.crypto_hash_ref(), &write.value))
                    .collect_vec();
                // Shards are ordered by the first nibble of the key hash.
                // `batch_update_sorted_uniq` can be called if within each shard items are
                // sorted by key hash. The sort is stable, so the last write to a key, the one that
                // counts, ends its run.
                writes.sort_by_key(|(key_hash, _value)| *key_hash);
                writes
                    .into_iter()
                    .coalesce(|prev, next| {
                        if prev.0 == next.0 {
                            Ok(next)
                        } else {
                            Err((prev, next))
                        }
                    })
                    .map(|(key_hash, value)| (key_hash, value.as_ref().map(|v| v.hash())))
                    .collect_vec()
            })
            .collect::<Vec<_>>();

        Ok(self
            .global_state_summary
            .freeze(&persisted.global_state_summary)
            .batch_update_sorted_uniq(&smt_updates, &ColdProvableStateSummary::new(persisted))?
            .unfreeze())
    }
}

/// The summary of the state at the last checkpoint, which is where the ledger ends, as only
/// whole blocks are committed.
#[derive(Clone, Debug, Deref)]
pub struct LedgerStateSummary {
    #[deref]
    last_checkpoint: StateSummary,
}

impl LedgerStateSummary {
    pub fn new(last_checkpoint: StateSummary) -> Self {
        Self { last_checkpoint }
    }

    pub fn new_empty() -> Self {
        Self::new(StateSummary::new_empty())
    }

    pub fn next_version(&self) -> Version {
        self.last_checkpoint.next_version()
    }

    pub fn assert_versions_match(&self, state: &LedgerState) {
        assert_eq!(self.next_version(), state.next_version());
    }

    pub fn last_checkpoint(&self) -> &StateSummary {
        &self.last_checkpoint
    }

    pub fn update(
        &self,
        persisted: &ProvableStateSummary,
        hot_state_updates: &HotStateUpdates,
        cold_state_updates: &ColdStateUpdates,
        updates: &StateUpdateRefs,
    ) -> Result<Self> {
        let _timer = TIMER.timer_with(&["ledger_state_summary__update"]);

        let last_checkpoint = if let Some(updates) = updates.for_last_checkpoint_batched() {
            debug_assert!(
                hot_updates_cover_writes(hot_state_updates, updates),
                "Hot state updates don't match the chunk.",
            );
            debug_assert!(
                cold_updates_cover_writes(cold_state_updates, updates),
                "Cold state updates don't match the chunk.",
            );
            self.last_checkpoint.update(
                persisted,
                hot_state_updates,
                cold_state_updates,
                updates,
            )?
        } else {
            self.last_checkpoint.clone()
        };

        Ok(Self::new(last_checkpoint))
    }
}

/// A key written in the chunk ends up either hot or evicted, so it must show up in the hot
/// updates from the same chunk.
fn hot_updates_cover_writes(
    hot_updates: &HotStateUpdates,
    updates: &BatchedStateUpdateRefs,
) -> bool {
    hot_updates
        .shards
        .iter()
        .zip(updates.shards.iter())
        .all(|(blocks, shard)| {
            shard
                .iter()
                .filter(|(_k, u)| u.state_op.as_state_value_opt().is_some())
                .all(|(k, _u)| {
                    let key_hash = k.crypto_hash_ref();
                    blocks.iter().any(|block| {
                        block.insertions.contains_key(key_hash)
                            || block.evictions.contains_key(key_hash)
                    })
                })
        })
}

/// Every value write in the chunk is a cold write, so it must show up in the cold updates from
/// the same chunk.
fn cold_updates_cover_writes(
    cold_updates: &ColdStateUpdates,
    updates: &BatchedStateUpdateRefs,
) -> bool {
    cold_updates
        .shards
        .iter()
        .zip(updates.shards.iter())
        .all(|(blocks, shard)| {
            let written: HashSet<_> = blocks
                .iter()
                .flatten()
                .map(|write| write.state_key.crypto_hash_ref())
                .collect();
            shard
                .iter()
                .filter(|(_k, u)| u.state_op.as_state_value_opt().is_some())
                .all(|(k, _u)| written.contains(k.crypto_hash_ref()))
        })
}

struct HotProvableStateSummary<'a, 'db> {
    inner: &'a ProvableStateSummary<'db>,
}

impl<'a, 'db> HotProvableStateSummary<'a, 'db> {
    fn new(inner: &'a ProvableStateSummary<'db>) -> Self {
        Self { inner }
    }
}

struct ColdProvableStateSummary<'a, 'db> {
    inner: &'a ProvableStateSummary<'db>,
}

impl<'a, 'db> ColdProvableStateSummary<'a, 'db> {
    fn new(inner: &'a ProvableStateSummary<'db>) -> Self {
        Self { inner }
    }
}

#[derive(Deref)]
pub struct ProvableStateSummary<'db> {
    #[deref]
    state_summary: StateSummary,
    db: &'db (dyn CheckpointStateReader + Sync),
    full_proof_one_in: usize,
}

impl<'db> ProvableStateSummary<'db> {
    pub fn new_persisted(db: &'db (dyn DbReader + Sync)) -> Result<Self> {
        Ok(Self::new(db.get_persisted_state_summary()?, db))
    }

    pub fn new(state_summary: StateSummary, db: &'db (dyn CheckpointStateReader + Sync)) -> Self {
        Self {
            state_summary,
            db,
            full_proof_one_in: 10000,
        }
    }

    /// Lets tests exercise the full proof path more often.
    pub fn with_full_proof_one_in(self, full_proof_one_in: usize) -> Self {
        Self {
            full_proof_one_in,
            ..self
        }
    }

    fn get_proof(
        &self,
        key: &HashValue,
        version: Version,
        root_depth: usize,
        use_hot_state: bool,
    ) -> Result<SparseMerkleProofExt> {
        if rand::random::<usize>().is_multiple_of(self.full_proof_one_in) {
            // Occasionally verify a full proof from the root.
            if use_hot_state {
                let (hot_value_opt, proof) =
                    self.db.get_hot_state_value_with_proof_by_version_ext(
                        *key, version, /* root_depth = */ 0,
                    )?;
                proof.verify(
                    self.state_summary.hot_root_hash()?,
                    *key,
                    hot_value_opt.as_ref(),
                )?;
                Ok(proof)
            } else {
                let (val_opt, proof) = self.db.get_state_value_with_proof_by_version_ext(
                    *key, version, /* root_depth = */ 0,
                )?;
                proof.verify(
                    self.state_summary.global_state_summary.root_hash(),
                    *key,
                    val_opt.as_ref(),
                )?;
                Ok(proof)
            }
        } else {
            Ok(self
                .db
                .get_state_proof_by_version_ext(key, version, root_depth, use_hot_state)?)
        }
    }
}

impl ProofRead for HotProvableStateSummary<'_, '_> {
    // TODO(aldenhu): return error
    fn get_proof(&self, key: &HashValue, root_depth: usize) -> Option<SparseMerkleProofExt> {
        let inner = &self.inner;
        inner.version().map(|ver| {
            let _timer = TIMER.timer_with(&["hot_provable_state_summary__get_proof"]);
            inner
                .get_proof(key, ver, root_depth, /* use_hot_state = */ true)
                .expect("Failed to get account state with proof by version.")
        })
    }
}

impl ProofRead for ColdProvableStateSummary<'_, '_> {
    // TODO(aldenhu): return error
    fn get_proof(&self, key: &HashValue, root_depth: usize) -> Option<SparseMerkleProofExt> {
        let inner = &self.inner;
        inner.version().map(|ver| {
            let _timer = TIMER.timer_with(&["provable_state_summary__get_proof"]);
            inner
                .get_proof(key, ver, root_depth, /* use_hot_state = */ false)
                .expect("Failed to get account state with proof by version.")
        })
    }
}

/// Reads a native tree's proof at a version: the tree's analog of
/// `CheckpointStateReader::get_state_proof_by_version_ext`.
type NativeProofFn = fn(
    &(dyn DbReader + Sync),
    &HashValue,
    Version,
    usize,
) -> Result<SparseMerkleProofExt, crate::AptosDbError>;

/// A native tree's merklized snapshot (freeze base + `ProofRead` for
/// `ShardedJmtState::extend`, read at `version()`), paired with its
/// pre-committed tip used to seed the in-memory parent when no block parent
/// is available. The async merkle committer can lag the tip, so the two
/// differ and must not be conflated.
pub struct ProvableNativeStateSummary<'db> {
    persisted: NativeStateWithSummary,
    pre_committed: LedgerWithSummary<NativeStateWithSummary>,
    db: &'db (dyn DbReader + Sync),
    proof: NativeProofFn,
}

/// The position tree's provable summary.
pub type ProvablePositionStateSummary<'db> = ProvableNativeStateSummary<'db>;

/// The order tree's provable summary.
pub type ProvableOrderStateSummary<'db> = ProvableNativeStateSummary<'db>;

/// The collateral tree's provable summary.
pub type ProvableCollateralStateSummary<'db> = ProvableNativeStateSummary<'db>;

impl<'db> ProvableNativeStateSummary<'db> {
    pub fn new_persisted_position(db: &'db (dyn DbReader + Sync)) -> Result<Self> {
        Ok(Self {
            persisted: db.get_persisted_position_state_summary()?,
            pre_committed: db.get_pre_committed_position_state_summary()?,
            db,
            proof: |db, key, version, root_depth| {
                db.get_position_state_proof_by_version_ext(key, version, root_depth)
            },
        })
    }

    pub fn new_persisted_order(db: &'db (dyn DbReader + Sync)) -> Result<Self> {
        Ok(Self {
            persisted: db.get_persisted_order_state_summary()?,
            pre_committed: db.get_pre_committed_order_state_summary()?,
            db,
            proof: |db, key, version, root_depth| {
                db.get_order_state_proof_by_version_ext(key, version, root_depth)
            },
        })
    }

    pub fn new_persisted_collateral(db: &'db (dyn DbReader + Sync)) -> Result<Self> {
        Ok(Self {
            persisted: db.get_persisted_collateral_state_summary()?,
            pre_committed: db.get_pre_committed_collateral_state_summary()?,
            db,
            proof: |db, key, version, root_depth| {
                db.get_collateral_state_proof_by_version_ext(key, version, root_depth)
            },
        })
    }

    pub fn summary(&self) -> &StateSummary {
        self.persisted.summary()
    }

    /// The persisted state: the floor new layers are built over.
    pub fn persisted(&self) -> &NativeStateWithSummary {
        &self.persisted
    }

    /// The pre-committed tip — seeds the in-memory parent at genesis or the
    /// first block after the feature is enabled. It includes committed writes
    /// the merklized snapshot may not yet reflect, so the computed root covers
    /// all prior writes.
    pub fn base(&self) -> &LedgerWithSummary<NativeStateWithSummary> {
        &self.pre_committed
    }

    pub fn version(&self) -> Option<Version> {
        self.persisted.version()
    }
}

impl ProofRead for ProvableNativeStateSummary<'_> {
    fn get_proof(&self, key: &HashValue, root_depth: usize) -> Option<SparseMerkleProofExt> {
        self.version().map(|version| {
            (self.proof)(self.db, key, version, root_depth)
                .expect("Failed to get native state proof by version.")
        })
    }
}

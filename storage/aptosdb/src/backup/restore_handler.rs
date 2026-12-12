// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

use crate::{
    backup::restore_utils,
    hot_state_restore::new_hot_state_snapshot_restore,
    ledger_db::LedgerDb,
    native_store::state_sync::new_native_snapshot_restore,
    schema::db_metadata::{DbMetadataKey, DbMetadataSchema},
    state_restore::{StateSnapshotRestore, StateSnapshotRestoreMode},
    state_store::StateStore,
    utils::{get_progress, truncation_helper::get_state_kv_commit_progress},
    AptosDB,
};
use aptos_crypto::HashValue;
use aptos_storage_interface::{db_ensure as ensure, AptosDbError, DbReader, Result};
use aptos_types::{
    contract_event::ContractEvent,
    ledger_info::LedgerInfoWithSignatures,
    proof::definition::LeafCount,
    state_store::{hot_state::HotStateValue, state_key::StateKey, state_value::StateValue},
    transaction::{PersistedAuxiliaryInfo, Transaction, TransactionInfo, Version},
    write_set::WriteSet,
};
use std::sync::Arc;

/// Provides functionalities for AptosDB data restore.
#[derive(Clone)]
pub struct RestoreHandler {
    pub aptosdb: Arc<AptosDB>,
    state_store: Arc<StateStore>,
    ledger_db: Arc<LedgerDb>,
}

impl RestoreHandler {
    pub(crate) fn new(aptosdb: Arc<AptosDB>, state_store: Arc<StateStore>) -> Self {
        Self {
            ledger_db: Arc::clone(&aptosdb.ledger_db),
            aptosdb,
            state_store,
        }
    }

    pub fn get_state_restore_receiver(
        &self,
        version: Version,
        expected_root_hash: HashValue,
        restore_mode: StateSnapshotRestoreMode,
    ) -> Result<StateSnapshotRestore<StateKey, StateValue>> {
        if restore_mode != StateSnapshotRestoreMode::KvOnly
            && let Some(started) = self.get_restore_tree_version()?
        {
            // Rerunning a finished restore is fine, even after replay has moved past it.
            let finished = self
                .get_state_snapshot_before(version + 1)?
                .is_some_and(|(v, _)| v == version);
            ensure!(
                finished || started == version,
                "Cannot restore snapshot at version {} into a DB restoring version {}.",
                version,
                started,
            );
        }
        StateSnapshotRestore::new(
            Arc::clone(&self.state_store.state_merkle_db),
            Arc::clone(&self.state_store),
            version,
            expected_root_hash,
            true, /* async_commit */
            restore_mode,
        )
    }

    /// A receiver for the hot state that comes with the state snapshot at `version`.
    pub fn get_hot_state_restore_receiver(
        &self,
        version: Version,
        expected_root_hash: HashValue,
    ) -> Result<StateSnapshotRestore<StateKey, HotStateValue>> {
        // `reset_state_store` discards a restored hot state when this is set, and reopening
        // the DB wipes it.
        ensure!(
            !self.state_store.hot_state_config.delete_on_restart,
            "Restoring a hot state snapshot requires hot_state_config.delete_on_restart = false."
        );
        // A tree-only restore of the state snapshot leaves the cold values at the versions
        // they were written at.
        new_hot_state_snapshot_restore(
            Arc::clone(&self.state_store.hot_state_kv_db),
            Arc::clone(&self.state_store.hot_state_merkle_db),
            Some(Arc::clone(&self.state_store.state_kv_db)),
            version,
            expected_root_hash,
        )
    }

    /// Writes an empty hot state at `version`, for a state snapshot that comes with none.
    pub fn write_empty_hot_state(&self, version: Version) -> Result<()> {
        // A resumed restore may have replayed past `version` already.
        if get_state_kv_commit_progress(&self.state_store.hot_state_kv_db)?
            .is_some_and(|progress| progress >= version)
        {
            return Ok(());
        }
        StateStore::write_empty_hot_state(
            &self.state_store.hot_state_merkle_db,
            &self.state_store.hot_state_kv_db,
            version,
        )
    }

    pub fn reset_state_store(&self) -> Result<()> {
        self.state_store.reload();
        self.aptosdb.reset_position_store_to_ledger()?;
        self.aptosdb.reset_order_store_to_ledger()?;
        self.aptosdb.reset_collateral_store_to_ledger()
    }

    /// Whether this DB keeps native-position state, i.e. whether a restore
    /// must bring positions along with the state snapshot.
    pub fn has_position_store(&self) -> bool {
        self.aptosdb.position.is_some()
    }

    pub fn get_position_restore_receiver(
        &self,
        version: Version,
        expected_root_hash: HashValue,
    ) -> Result<StateSnapshotRestore<StateKey, StateValue>> {
        let position = self.aptosdb.position.as_ref().ok_or_else(|| {
            AptosDbError::Other("native-position storage is not enabled on this DB".into())
        })?;
        new_native_snapshot_restore(
            &position.store.kv_db,
            &position.store.merkle_db,
            version,
            expected_root_hash,
        )
    }

    /// Re-seat the position store on the snapshot just restored at `version`.
    pub fn reset_position_store(
        &self,
        version: Version,
        expected_root_hash: HashValue,
    ) -> Result<()> {
        self.aptosdb
            .reset_position_after_fast_sync(version, expected_root_hash)
    }

    /// Whether this DB keeps native-order state, i.e. whether a restore must
    /// bring orders along with the state snapshot.
    pub fn has_order_store(&self) -> bool {
        self.aptosdb.order.is_some()
    }

    pub fn get_order_restore_receiver(
        &self,
        version: Version,
        expected_root_hash: HashValue,
    ) -> Result<StateSnapshotRestore<StateKey, StateValue>> {
        let order = self.aptosdb.order.as_ref().ok_or_else(|| {
            AptosDbError::Other("native-order storage is not enabled on this DB".into())
        })?;
        new_native_snapshot_restore(
            &order.store.kv_db,
            &order.store.merkle_db,
            version,
            expected_root_hash,
        )
    }

    /// Re-seat the order store on the snapshot just restored at `version`.
    pub fn reset_order_store(&self, version: Version, expected_root_hash: HashValue) -> Result<()> {
        self.aptosdb
            .reset_order_after_fast_sync(version, expected_root_hash)
    }

    /// Whether this DB keeps native-collateral state, i.e. whether a restore
    /// must bring collateral along with the state snapshot.
    pub fn has_collateral_store(&self) -> bool {
        self.aptosdb.collateral.is_some()
    }

    pub fn get_collateral_restore_receiver(
        &self,
        version: Version,
        expected_root_hash: HashValue,
    ) -> Result<StateSnapshotRestore<StateKey, StateValue>> {
        let collateral = self.aptosdb.collateral.as_ref().ok_or_else(|| {
            AptosDbError::Other("native-collateral storage is not enabled on this DB".into())
        })?;
        new_native_snapshot_restore(
            &collateral.store.kv_db,
            &collateral.store.merkle_db,
            version,
            expected_root_hash,
        )
    }

    /// Re-seat the collateral store on the snapshot just restored at `version`.
    pub fn reset_collateral_store(
        &self,
        version: Version,
        expected_root_hash: HashValue,
    ) -> Result<()> {
        self.aptosdb
            .reset_collateral_after_fast_sync(version, expected_root_hash)
    }

    pub fn save_ledger_infos(&self, ledger_infos: &[LedgerInfoWithSignatures]) -> Result<()> {
        restore_utils::save_ledger_infos(self.aptosdb.ledger_db.metadata_db(), ledger_infos, None)
    }

    pub fn confirm_or_save_frozen_subtrees(
        &self,
        num_leaves: LeafCount,
        frozen_subtrees: &[HashValue],
    ) -> Result<()> {
        restore_utils::confirm_or_save_frozen_subtrees(
            self.aptosdb.ledger_db.transaction_accumulator_db_raw(),
            num_leaves,
            frozen_subtrees,
            None,
        )
    }

    pub fn save_transactions(
        &self,
        first_version: Version,
        txns: &[Transaction],
        persisted_aux_info: &[PersistedAuxiliaryInfo],
        txn_infos: &[TransactionInfo],
        events: &[Vec<ContractEvent>],
        write_sets: Vec<WriteSet>,
    ) -> Result<()> {
        restore_utils::save_transactions(
            self.state_store.clone(),
            self.ledger_db.clone(),
            first_version,
            txns,
            persisted_aux_info,
            txn_infos,
            events,
            write_sets,
            None,
            false,
        )
    }

    pub fn save_transactions_and_replay_kv(
        &self,
        first_version: Version,
        txns: &[Transaction],
        persisted_aux_info: &[PersistedAuxiliaryInfo],
        txn_infos: &[TransactionInfo],
        events: &[Vec<ContractEvent>],
        write_sets: Vec<WriteSet>,
    ) -> Result<()> {
        restore_utils::save_transactions(
            self.state_store.clone(),
            self.ledger_db.clone(),
            first_version,
            txns,
            persisted_aux_info,
            txn_infos,
            events,
            write_sets,
            None,
            true,
        )
    }

    pub fn get_next_expected_transaction_version(&self) -> Result<Version> {
        Ok(self.aptosdb.get_synced_version()?.map_or(0, |ver| ver + 1))
    }

    pub fn get_state_snapshot_before(
        &self,
        version: Version,
    ) -> Result<Option<(Version, HashValue)>> {
        self.aptosdb.get_state_snapshot_before(version)
    }

    /// The tree snapshot to resume, including a restore interrupted before the main root
    /// was written. Only the tree phase writes hot KV rows. Switching snapshots after that
    /// point would leave rows for keys that the newer snapshot no longer contains.
    pub fn get_restore_tree_version(&self) -> Result<Option<Version>> {
        if let Some((version, _)) = self.get_state_snapshot_before(Version::MAX)? {
            return Ok(Some(version));
        }
        let hot_db = &self.state_store.hot_state_kv_db;
        if let Some(version) = get_state_kv_commit_progress(hot_db)? {
            return Ok(Some(version));
        }
        // A crash during the first chunk can leave just a subset of shards written.
        // Each shard records its version in the same batch as its rows.
        for shard_id in 0..hot_db.num_shards() {
            if let Some(version) = get_progress(
                hot_db.db_shard(shard_id),
                &DbMetadataKey::StateKvShardCommitProgress(shard_id),
            )? {
                return Ok(Some(version));
            }
        }
        Ok(None)
    }

    pub fn get_in_progress_state_kv_snapshot_version(&self) -> Result<Option<Version>> {
        let db = self.aptosdb.state_kv_db.metadata_db_arc();
        let mut iter = db.iter::<DbMetadataSchema>()?;
        iter.seek_to_first();
        while let Some((k, _v)) = iter.next().transpose()? {
            if let DbMetadataKey::StateSnapshotKvRestoreProgress(version) = k {
                return Ok(Some(version));
            }
        }
        Ok(None)
    }
}

// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

use crate::{
    db::{CollateralBundle, OrderBundle, PositionBundle},
    ledger_db::LedgerDb,
    metrics::{
        BACKUP_EPOCH_ENDING_EPOCH, BACKUP_STATE_SNAPSHOT_LEAF_IDX, BACKUP_STATE_SNAPSHOT_VERSION,
        BACKUP_TXN_VERSION,
    },
    native_store::{
        bundle::NativeStoreBundle, state_sync::NativeStoreReader, CollateralStore, NativeStoreSpec,
        OrderStore, PositionStore,
    },
    state_store::StateStore,
};
use aptos_crypto::hash::HashValue;
use aptos_schemadb::ReadOptions;
use aptos_storage_interface::{db_ensure as ensure, AptosDbError, Result};
use aptos_types::{
    contract_event::ContractEvent,
    ledger_info::LedgerInfoWithSignatures,
    proof::{SparseMerkleRangeProof, TransactionAccumulatorRangeProof, TransactionInfoWithProof},
    state_store::{hot_state::HotStateValue, state_key::StateKey, state_value::StateValue},
    transaction::{PersistedAuxiliaryInfo, Transaction, TransactionInfo, Version},
    write_set::WriteSet,
};
use serde::{Deserialize, Serialize};
use std::{fmt, sync::Arc};

/// Returns `ReadOptions` with `fill_cache(false)`, suitable for bulk scans that
/// should not pollute the RocksDB block cache.
fn no_cache_read_opts() -> ReadOptions {
    let mut opts = ReadOptions::default();
    opts.fill_cache(false);
    opts
}

/// `BackupHandler` provides functionalities for AptosDB data backup.
#[derive(Clone)]
pub struct BackupHandler {
    state_store: Arc<StateStore>,
    ledger_db: Arc<LedgerDb>,
    position: Option<Arc<PositionBundle>>,
    order: Option<Arc<OrderBundle>>,
    collateral: Option<Arc<CollateralBundle>>,
}

impl BackupHandler {
    pub(crate) fn new(
        state_store: Arc<StateStore>,
        ledger_db: Arc<LedgerDb>,
        position: Option<Arc<PositionBundle>>,
        order: Option<Arc<OrderBundle>>,
        collateral: Option<Arc<CollateralBundle>>,
    ) -> Self {
        Self {
            state_store,
            ledger_db,
            position,
            order,
            collateral,
        }
    }

    /// Gets an iterator that yields a range of transactions.
    pub fn get_transaction_iter(
        &self,
        start_version: Version,
        num_transactions: usize,
    ) -> Result<
        impl Iterator<
                Item = Result<(
                    Transaction,
                    PersistedAuxiliaryInfo,
                    TransactionInfo,
                    Vec<ContractEvent>,
                    WriteSet,
                )>,
            > + '_,
    > {
        let txn_iter = self
            .ledger_db
            .transaction_db()
            .get_transaction_iter_with_opts(
                start_version,
                num_transactions,
                no_cache_read_opts(),
            )?;
        let mut txn_info_iter = self
            .ledger_db
            .transaction_info_db()
            .get_transaction_info_iter_with_opts(
                start_version,
                num_transactions,
                no_cache_read_opts(),
            )?;
        let mut event_vec_iter = self
            .ledger_db
            .event_db()
            .get_events_by_version_iter_with_opts(
                start_version,
                num_transactions,
                no_cache_read_opts(),
            )?;
        let mut write_set_iter = self.ledger_db.write_set_db().get_write_set_iter_with_opts(
            start_version,
            num_transactions,
            no_cache_read_opts(),
        )?;
        let mut persisted_aux_info_iter = self
            .ledger_db
            .persisted_auxiliary_info_db()
            .get_persisted_auxiliary_info_iter_with_opts(
                start_version,
                num_transactions,
                no_cache_read_opts,
            )?;

        let zipped = txn_iter.enumerate().map(move |(idx, txn_res)| {
            let version = start_version + idx as u64; // overflow is impossible since it's check upon txn_iter construction.

            let txn = txn_res?;
            let txn_info = txn_info_iter.next().ok_or_else(|| {
                AptosDbError::NotFound(format!(
                    "TransactionInfo not found when Transaction exists, version {}",
                    version
                ))
            })??;
            let event_vec = event_vec_iter.next().ok_or_else(|| {
                AptosDbError::NotFound(format!(
                    "Events not found when Transaction exists., version {}",
                    version
                ))
            })??;
            let write_set = write_set_iter.next().ok_or_else(|| {
                AptosDbError::NotFound(format!(
                    "WriteSet not found when Transaction exists, version {}",
                    version
                ))
            })??;
            let persisted_aux_info = persisted_aux_info_iter.next().ok_or_else(|| {
                AptosDbError::NotFound(format!(
                    "PersistedAuxiliaryInfo not found when Transaction exists, version {}",
                    version
                ))
            })??;
            BACKUP_TXN_VERSION.set(version as i64);
            Ok((txn, persisted_aux_info, txn_info, event_vec, write_set))
        });
        Ok(zipped)
    }

    /// Gets the proof for a transaction chunk.
    /// N.B. the `LedgerInfo` returned will always be in the same epoch of the `last_version`.
    pub fn get_transaction_range_proof(
        &self,
        first_version: Version,
        last_version: Version,
    ) -> Result<(TransactionAccumulatorRangeProof, LedgerInfoWithSignatures)> {
        ensure!(
            last_version >= first_version,
            "Bad transaction range: [{}, {}]",
            first_version,
            last_version
        );
        let num_transactions = last_version - first_version + 1;
        let ledger_metadata_db = self.ledger_db.metadata_db();
        let epoch = ledger_metadata_db.get_epoch(last_version)?;
        let ledger_info = ledger_metadata_db.get_latest_ledger_info_in_epoch(epoch)?;
        let accumulator_proof = self
            .ledger_db
            .transaction_accumulator_db()
            .get_transaction_range_proof(
                Some(first_version),
                num_transactions,
                ledger_info.ledger_info().version(),
            )?;
        Ok((accumulator_proof, ledger_info))
    }

    /// Gets the number of items in a state snapshot.
    pub fn get_state_item_count(&self, version: Version) -> Result<usize> {
        self.state_store.get_value_count(version)
    }

    /// Iterate through items in a state snapshot
    pub fn get_state_item_iter(
        &self,
        version: Version,
        start_idx: usize,
        limit: usize,
    ) -> Result<impl Iterator<Item = Result<(StateKey, StateValue)>> + Send + use<>> {
        let iterator = self
            .state_store
            .get_state_key_and_value_iter(version, start_idx)?
            .take(limit)
            .enumerate()
            .map(move |(idx, res)| {
                BACKUP_STATE_SNAPSHOT_VERSION.set(version as i64);
                BACKUP_STATE_SNAPSHOT_LEAF_IDX.set((start_idx + idx) as i64);
                res
            });
        Ok(Box::new(iterator))
    }

    /// Gets the proof that proves a range of accounts.
    pub fn get_account_state_range_proof(
        &self,
        rightmost_key: HashValue,
        version: Version,
    ) -> Result<SparseMerkleRangeProof> {
        self.state_store
            .get_value_range_proof(rightmost_key, version)
    }

    /// Gets the number of hot state items in the snapshot at `version`.
    pub fn get_hot_state_item_count(&self, version: Version) -> Result<usize> {
        self.state_store.get_hot_state_item_count(version)
    }

    /// Iterate through hot state items in the snapshot at `version`.
    pub fn get_hot_state_item_iter(
        &self,
        version: Version,
        start_idx: usize,
        limit: usize,
    ) -> Result<impl Iterator<Item = Result<(StateKey, HotStateValue)>> + Send + use<>> {
        self.state_store
            .get_hot_state_value_chunk_iter(version, start_idx, limit)
    }

    /// Gets the proof that proves a range of hot state items.
    pub fn get_hot_state_range_proof(
        &self,
        rightmost_key: HashValue,
        version: Version,
    ) -> Result<SparseMerkleRangeProof> {
        self.state_store
            .hot_state_merkle_db
            .get_range_proof(rightmost_key, version)
    }

    fn position(&self) -> Result<&Arc<PositionBundle>> {
        self.position.as_ref().ok_or_else(|| {
            AptosDbError::Other("native-position storage is not enabled on this node".into())
        })
    }

    /// Native stores are read at the latest snapshot at or before the
    /// requested version, which carries the same root. No pruning check:
    /// backup only serves retained versions.
    fn native_store_reader<'a, T: NativeStoreSpec>(
        &'a self,
        store: &'a NativeStoreBundle<T>,
    ) -> NativeStoreReader<'a, T> {
        NativeStoreReader {
            kv_db: &store.kv_db,
            merkle_db: &store.merkle_db,
            pruner: None,
            ledger_metadata_db: self.ledger_db.metadata_db(),
        }
    }

    fn position_store_reader(&self) -> Result<NativeStoreReader<'_, PositionStore>> {
        Ok(self.native_store_reader(&self.position()?.store))
    }

    fn order_store_reader(&self) -> Result<NativeStoreReader<'_, OrderStore>> {
        let order = self.order.as_ref().ok_or_else(|| {
            AptosDbError::Other("native-order storage is not enabled on this node".into())
        })?;
        Ok(self.native_store_reader(&order.store))
    }

    fn collateral_store_reader(&self) -> Result<NativeStoreReader<'_, CollateralStore>> {
        let collateral = self.collateral.as_ref().ok_or_else(|| {
            AptosDbError::Other("native-collateral storage is not enabled on this node".into())
        })?;
        Ok(self.native_store_reader(&collateral.store))
    }

    /// Gets the number of positions in the snapshot at `version`.
    pub fn get_position_state_item_count(&self, version: Version) -> Result<usize> {
        self.position_store_reader()?.item_count(version)
    }

    /// Iterate through positions in the snapshot at `version`.
    pub fn get_position_state_item_iter(
        &self,
        version: Version,
        start_idx: usize,
        limit: usize,
    ) -> Result<Box<dyn Iterator<Item = Result<(StateKey, StateValue)>> + Send + Sync>> {
        self.position_store_reader()?
            .value_chunk_iter(version, start_idx, limit)
    }

    /// Gets the proof that proves a range of positions.
    pub fn get_position_state_range_proof(
        &self,
        rightmost_key: HashValue,
        version: Version,
    ) -> Result<SparseMerkleRangeProof> {
        self.position_store_reader()?
            .range_proof(rightmost_key, version)
    }

    /// Gets the number of orders in the snapshot at `version`.
    pub fn get_order_state_item_count(&self, version: Version) -> Result<usize> {
        self.order_store_reader()?.item_count(version)
    }

    /// Iterate through orders in the snapshot at `version`.
    pub fn get_order_state_item_iter(
        &self,
        version: Version,
        start_idx: usize,
        limit: usize,
    ) -> Result<Box<dyn Iterator<Item = Result<(StateKey, StateValue)>> + Send + Sync>> {
        self.order_store_reader()?
            .value_chunk_iter(version, start_idx, limit)
    }

    /// Gets the proof that proves a range of orders.
    pub fn get_order_state_range_proof(
        &self,
        rightmost_key: HashValue,
        version: Version,
    ) -> Result<SparseMerkleRangeProof> {
        self.order_store_reader()?
            .range_proof(rightmost_key, version)
    }

    /// Gets the number of collateral entries in the snapshot at `version`.
    pub fn get_collateral_state_item_count(&self, version: Version) -> Result<usize> {
        self.collateral_store_reader()?.item_count(version)
    }

    /// Iterate through collateral entries in the snapshot at `version`.
    pub fn get_collateral_state_item_iter(
        &self,
        version: Version,
        start_idx: usize,
        limit: usize,
    ) -> Result<Box<dyn Iterator<Item = Result<(StateKey, StateValue)>> + Send + Sync>> {
        self.collateral_store_reader()?
            .value_chunk_iter(version, start_idx, limit)
    }

    /// Gets the proof that proves a range of collateral entries.
    pub fn get_collateral_state_range_proof(
        &self,
        rightmost_key: HashValue,
        version: Version,
    ) -> Result<SparseMerkleRangeProof> {
        self.collateral_store_reader()?
            .range_proof(rightmost_key, version)
    }

    /// Gets the epoch, committed version, and synced version of the DB.
    pub fn get_db_state(&self) -> Result<Option<DbState>> {
        Ok(self
            .ledger_db
            .metadata_db()
            .get_latest_ledger_info_option()
            .map(|li| DbState {
                epoch: li.ledger_info().epoch(),
                committed_version: li.ledger_info().version(),
            }))
    }

    /// Gets the proof of the state root at specified version.
    /// N.B. the `LedgerInfo` returned will always be in the same epoch of the version.
    pub fn get_state_root_proof(
        &self,
        version: Version,
    ) -> Result<(TransactionInfoWithProof, LedgerInfoWithSignatures)> {
        let ledger_metadata_db = self.ledger_db.metadata_db();
        let epoch = ledger_metadata_db.get_epoch(version)?;
        let ledger_info = ledger_metadata_db.get_latest_ledger_info_in_epoch(epoch)?;
        let txn_info = self
            .ledger_db
            .transaction_info_db()
            .get_transaction_info_with_proof(
                version,
                ledger_info.ledger_info().version(),
                self.ledger_db.transaction_accumulator_db(),
            )?;

        Ok((txn_info, ledger_info))
    }

    pub fn get_epoch_ending_ledger_info_iter(
        &self,
        start_epoch: u64,
        end_epoch: u64,
    ) -> Result<impl Iterator<Item = Result<LedgerInfoWithSignatures>> + '_> {
        Ok(self
            .ledger_db
            .metadata_db()
            .get_epoch_ending_ledger_info_iter_with_opts(
                start_epoch,
                end_epoch,
                no_cache_read_opts(),
            )?
            .enumerate()
            .map(move |(idx, li)| {
                BACKUP_EPOCH_ENDING_EPOCH.set((start_epoch + idx as u64) as i64);
                li
            }))
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct DbState {
    pub epoch: u64,
    pub committed_version: Version,
}

impl fmt::Display for DbState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "epoch: {}, committed_version: {}",
            self.epoch, self.committed_version,
        )
    }
}

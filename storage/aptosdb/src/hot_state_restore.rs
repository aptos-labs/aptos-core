// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Receiver for hot state snapshots restored by fast sync and from backups, built on the generic
//! `StateSnapshotRestore` machinery.

use crate::{
    schema::{
        db_metadata::{DbMetadataKey, DbMetadataSchema, DbMetadataValue},
        hot_state_value_by_key_hash::{HotStateEntry, HotStateValueByKeyHashSchema},
    },
    state_kv_db::StateKvDb,
    state_merkle_db::StateMerkleDb,
    state_restore::{
        StateSnapshotRestore, StateSnapshotRestoreMode, StateValueBatch, StateValueWriter,
    },
    utils::truncation_helper::get_state_kv_commit_progress,
};
use aptos_crypto::HashValue;
use aptos_db_indexer_schemas::metadata::StateSnapshotProgress;
use aptos_schemadb::batch::{SchemaBatch, WriteBatch};
use aptos_storage_interface::{db_other_bail as bail, Result, StateSnapshotReceiver};
use aptos_types::{
    state_store::{
        hot_state::HotStateValue, state_key::StateKey, state_slot::ColdCopy,
        state_storage_usage::StateStorageUsage, state_value::StateValue,
    },
    transaction::Version,
};
use std::sync::Arc;

struct HotStateValueWriter {
    hot_state_kv_db: Arc<StateKvDb>,
    /// Where to look up the versions of the cold values. `None` if the cold state restore saves
    /// them all at the snapshot version.
    state_kv_db: Option<Arc<StateKvDb>>,
}

impl HotStateValueWriter {
    /// Returns the version of the cold KV row holding `value`, which `state_key` has at `version`.
    fn cold_value_version(
        &self,
        state_key: &StateKey,
        value: &StateValue,
        version: Version,
    ) -> Result<Version> {
        let Some(state_kv_db) = &self.state_kv_db else {
            return Ok(version);
        };
        match state_kv_db.get_state_value_row_by_version(state_key, version)? {
            Some((row_version, Some(cold_value))) if cold_value == *value => Ok(row_version),
            row => bail!(
                "Hot value of {:?} at version {} doesn't match the cold state, whose latest row \
                 is at version {:?}.",
                state_key,
                version,
                row.map(|(row_version, _)| row_version),
            ),
        }
    }
}

impl StateValueWriter<StateKey, HotStateValue> for HotStateValueWriter {
    fn write_kv_batch(
        &self,
        version: Version,
        kv_batch: &StateValueBatch<StateKey, Option<HotStateValue>>,
        progress: StateSnapshotProgress,
    ) -> Result<()> {
        let mut sharded_batches = self.hot_state_kv_db.new_sharded_native_batches();
        for ((state_key, _version), hot_value_opt) in kv_batch {
            let hot_value = match hot_value_opt {
                Some(value) => value,
                None => {
                    // `None` would mean an eviction, which a snapshot never carries.
                    bail!(
                        "Hot state snapshot chunk carries an evicted key: {:?}",
                        state_key
                    );
                },
            };
            let hot_since_version = hot_value.hot_since_version();
            // Cold values match the hot ones at `version` since every write goes to both, so the
            // entry is in sync with cold.
            // TODO(HotState): mark as behind once writes to hot items can skip cold.
            let entry = match hot_value.value_opt() {
                Some(value) => HotStateEntry::Occupied {
                    value: value.clone(),
                    value_version: self.cold_value_version(state_key, value, version)?,
                    cold_copy: ColdCopy::InSync,
                },
                None => HotStateEntry::Vacant {
                    cold_copy: ColdCopy::InSync,
                },
            };
            sharded_batches[state_key.get_shard_id()].put::<HotStateValueByKeyHashSchema>(
                &(*state_key.crypto_hash_ref(), hot_since_version),
                &Some(entry),
            )?;
        }

        let mut metadata_batch = SchemaBatch::new();
        metadata_batch.put::<DbMetadataSchema>(
            &DbMetadataKey::HotStateSnapshotKvRestoreProgress(version),
            &DbMetadataValue::StateSnapshotProgress(progress),
        )?;
        self.hot_state_kv_db
            .commit(version, Some(metadata_batch), sharded_batches)
    }

    fn kv_finish(&self, version: Version, _usage: StateStorageUsage) -> Result<()> {
        // A crash between writing snapshot progress and KV commit progress can leave
        // the latter missing. A retry skips already restored rows, possibly all of them.
        if get_state_kv_commit_progress(&self.hot_state_kv_db)?.is_none_or(|v| v < version)
            && self.get_progress(version)?.is_some()
        {
            self.hot_state_kv_db.write_progress(version)?;
        }
        Ok(())
    }

    fn get_progress(&self, version: Version) -> Result<Option<StateSnapshotProgress>> {
        Ok(self
            .hot_state_kv_db
            .metadata_db()
            .get::<DbMetadataSchema>(&DbMetadataKey::HotStateSnapshotKvRestoreProgress(version))?
            .map(|v| v.expect_state_snapshot_progress()))
    }
}

/// Returns a snapshot receiver that verifies each chunk's range proof against
/// `expected_root_hash` and writes the hot state JMT and KV.
pub(crate) fn get_hot_state_snapshot_receiver(
    hot_state_kv_db: Arc<StateKvDb>,
    hot_state_merkle_db: Arc<StateMerkleDb>,
    version: Version,
    expected_root_hash: HashValue,
) -> Result<Box<dyn StateSnapshotReceiver<StateKey, HotStateValue>>> {
    Ok(Box::new(new_hot_state_snapshot_restore(
        hot_state_kv_db,
        hot_state_merkle_db,
        None, /* state_kv_db */
        version,
        expected_root_hash,
    )?))
}

/// Like [`get_hot_state_snapshot_receiver`]. Pass `state_kv_db` if the cold values at `version`
/// are kept at the versions they were written at, instead of all at `version`.
pub(crate) fn new_hot_state_snapshot_restore(
    hot_state_kv_db: Arc<StateKvDb>,
    hot_state_merkle_db: Arc<StateMerkleDb>,
    state_kv_db: Option<Arc<StateKvDb>>,
    version: Version,
    expected_root_hash: HashValue,
) -> Result<StateSnapshotRestore<StateKey, HotStateValue>> {
    let value_writer = Arc::new(HotStateValueWriter {
        hot_state_kv_db,
        state_kv_db,
    });
    StateSnapshotRestore::new(
        hot_state_merkle_db,
        value_writer,
        version,
        expected_root_hash,
        false, /* async_commit */
        StateSnapshotRestoreMode::Default,
    )
}

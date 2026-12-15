// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

use crate::{
    backup_types::{
        state_snapshot::{
            backup::{StateSnapshotBackupController, StateSnapshotBackupOpt},
            manifest::{StateSnapshotBackup, StateSnapshotChunk},
            restore::{StateSnapshotRestoreController, StateSnapshotRestoreOpt},
        },
        transaction::backup::{TransactionBackupController, TransactionBackupOpt},
    },
    coordinators::restore::{RestoreCoordinator, RestoreCoordinatorOpt},
    metadata::{cache::MetadataCacheOpt, Metadata},
    storage::{local_fs::LocalFs, BackupStorage, FileHandle},
    utils::{
        backup_service_client::BackupServiceClient,
        read_record_bytes::ReadRecordBytes,
        storage_ext::BackupStorageExt,
        test_utils::{
            open_with_native_stores, start_local_backup_service, tmp_db_with_random_collateral,
            tmp_db_with_random_content, tmp_db_with_random_hot_state, tmp_db_with_random_orders,
            tmp_db_with_random_positions,
        },
        ConcurrentDownloadsOpt, GlobalBackupOpt, GlobalRestoreOpt, ReplayConcurrencyLevelOpt,
        RocksdbOpt, TrustedWaypointOpt,
    },
};
use aptos_crypto::hash::{CryptoHash, SPARSE_MERKLE_PLACEHOLDER_HASH};
use aptos_db::{
    native_state_reader::NativeStateReader, state_restore::StateSnapshotRestoreMode, AptosDB,
};
use aptos_jellyfish_merkle::{mock_tree_store::MockTreeStore, restore::JellyfishMerkleRestore};
use aptos_storage_interface::{DbReader, StateKind};
use aptos_temppath::TempPath;
use aptos_types::{
    account_address::AccountAddress,
    proof::SparseMerkleRangeProof,
    state_store::{
        hot_state::HotStateValue, state_key::StateKey, state_value::StateValue, NUM_STATE_SHARDS,
    },
    transaction::Version,
};
use std::{convert::TryInto, sync::Arc};
use tokio::time::Duration;

#[test]
fn end_to_end() {
    let (_src_db_dir, src_db, _blocks) = tmp_db_with_random_content();
    let tgt_db_dir = TempPath::new();
    tgt_db_dir.create_as_dir().unwrap();
    let backup_dir = TempPath::new();
    backup_dir.create_as_dir().unwrap();
    let store: Arc<dyn BackupStorage> = Arc::new(LocalFs::new(backup_dir.path().to_path_buf()));

    let epoch = src_db
        .get_latest_ledger_info()
        .unwrap()
        .ledger_info()
        .next_block_epoch()
        - 1;
    let latest_epoch_ending_li = src_db
        .get_epoch_ending_ledger_infos(epoch, epoch + 1)
        .unwrap()
        .ledger_info_with_sigs
        .pop()
        .unwrap();
    let version = latest_epoch_ending_li.ledger_info().version();
    let state_root_hash = src_db
        .get_transactions(version, 1, version, false)
        .unwrap()
        .consume_transaction_list_with_proof()
        .proof
        .transaction_infos
        .pop()
        .unwrap()
        .state_checkpoint_hash()
        .unwrap();

    let (rt, port) = start_local_backup_service(src_db);
    let client = Arc::new(BackupServiceClient::new(format!(
        "http://localhost:{}",
        port
    )));
    let manifest_handle = rt
        .block_on(
            StateSnapshotBackupController::new(
                StateSnapshotBackupOpt { epoch },
                GlobalBackupOpt {
                    max_chunk_size: 500,
                    concurrent_data_requests: 2,
                },
                client,
                Arc::clone(&store),
            )
            .run(),
        )
        .unwrap();

    rt.block_on(
        StateSnapshotRestoreController::new(
            StateSnapshotRestoreOpt {
                manifest_handle,
                version,
                validate_modules: false,
                restore_mode: StateSnapshotRestoreMode::Default,
            },
            GlobalRestoreOpt {
                dry_run: false,
                db_dir: Some(tgt_db_dir.path().to_path_buf()),
                target_version: None, // max
                trusted_waypoints: TrustedWaypointOpt::default(),
                rocksdb_opt: RocksdbOpt::default(),
                concurrent_downloads: ConcurrentDownloadsOpt::default(),
                replay_concurrency_level: ReplayConcurrencyLevelOpt::default(),
                enable_state_indices: false,
            }
            .try_into()
            .unwrap(),
            store,
            None, /* epoch_history */
        )
        .run(),
    )
    .unwrap();

    let tgt_db = AptosDB::new_readonly_for_test(&tgt_db_dir);
    assert_eq!(
        tgt_db
            .get_state_snapshot_before(version + 1) // We cannot use get_latest_snapshot() because it searches backward from the latest txn_info version
            .unwrap()
            .unwrap(),
        (version, state_root_hash)
    );

    rt.shutdown_timeout(Duration::from_secs(1));
}

/// Backs up the state snapshot at the latest epoch ending of `src_db` into
/// `backup_dir`, returning the manifest and the snapshot version.
fn backup(src_db: Arc<AptosDB>, backup_dir: &TempPath) -> (FileHandle, Version) {
    let epoch = src_db
        .get_latest_ledger_info()
        .unwrap()
        .ledger_info()
        .next_block_epoch()
        - 1;
    backup_at_epoch(src_db, backup_dir, epoch)
}

fn backup_at_epoch(
    src_db: Arc<AptosDB>,
    backup_dir: &TempPath,
    epoch: u64,
) -> (FileHandle, Version) {
    backup_at_epoch_with_chunk_size(src_db, backup_dir, epoch, 500)
}

fn backup_at_epoch_with_chunk_size(
    src_db: Arc<AptosDB>,
    backup_dir: &TempPath,
    epoch: u64,
    max_chunk_size: usize,
) -> (FileHandle, Version) {
    let store: Arc<dyn BackupStorage> = Arc::new(LocalFs::new(backup_dir.path().to_path_buf()));
    let version = src_db
        .get_epoch_ending_ledger_infos(epoch, epoch + 1)
        .unwrap()
        .ledger_info_with_sigs
        .pop()
        .unwrap()
        .ledger_info()
        .version();

    let (rt, port) = start_local_backup_service(src_db);
    let client = Arc::new(BackupServiceClient::new(format!(
        "http://localhost:{}",
        port
    )));
    let manifest_handle = rt
        .block_on(
            StateSnapshotBackupController::new(
                StateSnapshotBackupOpt { epoch },
                GlobalBackupOpt {
                    max_chunk_size,
                    concurrent_data_requests: 2,
                },
                client,
                store,
            )
            .run(),
        )
        .unwrap();
    rt.shutdown_timeout(Duration::from_secs(1));
    (manifest_handle, version)
}

/// Restores the snapshot into `tgt_db_dir`, or verifies it when `None`.
fn restore(
    backup_dir: &TempPath,
    manifest_handle: FileHandle,
    version: Version,
    tgt_db_dir: Option<&TempPath>,
    rocksdb_opt: RocksdbOpt,
) -> anyhow::Result<()> {
    let store: Arc<dyn BackupStorage> = Arc::new(LocalFs::new(backup_dir.path().to_path_buf()));
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(
        StateSnapshotRestoreController::new(
            StateSnapshotRestoreOpt {
                manifest_handle,
                version,
                validate_modules: false,
                restore_mode: StateSnapshotRestoreMode::Default,
            },
            GlobalRestoreOpt {
                dry_run: tgt_db_dir.is_none(),
                db_dir: tgt_db_dir.map(|dir| dir.path().to_path_buf()),
                target_version: None, // max
                trusted_waypoints: TrustedWaypointOpt::default(),
                rocksdb_opt,
                concurrent_downloads: ConcurrentDownloadsOpt::default(),
                replay_concurrency_level: ReplayConcurrencyLevelOpt::default(),
                enable_state_indices: false,
            }
            .try_into()
            .unwrap(),
            store,
            None, /* epoch_history */
        )
        .run(),
    )
}

fn backup_and_restore(
    src_db: Arc<AptosDB>,
    tgt_db_dir: Option<&TempPath>,
    rocksdb_opt: RocksdbOpt,
) -> Version {
    let backup_dir = TempPath::new();
    backup_dir.create_as_dir().unwrap();
    let (manifest_handle, version) = backup(src_db, &backup_dir);
    restore(
        &backup_dir,
        manifest_handle,
        version,
        tgt_db_dir,
        rocksdb_opt,
    )
    .unwrap();
    version
}

fn positions_at(db: &AptosDB, version: Version) -> Vec<(StateKey, StateValue)> {
    db.get_state_value_chunk_iter(version, 0, usize::MAX, StateKind::Position)
        .unwrap()
        .collect::<aptos_storage_interface::Result<_>>()
        .unwrap()
}

#[test]
fn end_to_end_with_positions() {
    let (_src_db_dir, src_db, _blocks) = tmp_db_with_random_positions();
    let tgt_db_dir = TempPath::new();
    tgt_db_dir.create_as_dir().unwrap();

    let version = backup_and_restore(
        Arc::clone(&src_db),
        Some(&tgt_db_dir),
        RocksdbOpt::default_with_trading_native(),
    );

    let expected = positions_at(&src_db, version);
    assert!(!expected.is_empty(), "generated blocks write positions");
    let committed_root = src_db
        .get_transactions(version, 1, version, false)
        .unwrap()
        .consume_transaction_list_with_proof()
        .proof
        .transaction_infos
        .pop()
        .unwrap()
        .position_state_checkpoint_hash()
        .expect("checkpoint commits a position root");
    drop(src_db);

    // Reopening as a node runs the open-time root check against the ledger.
    let tgt_db = open_with_native_stores(tgt_db_dir.path());
    assert_eq!(positions_at(&tgt_db, version), expected);
    assert_eq!(
        tgt_db
            .get_pre_committed_position_state_summary()
            .unwrap()
            .last_checkpoint()
            .root_hash(),
        committed_root
    );
    // The generated blocks write every position under exchange 0x1.
    let reader = tgt_db.native_state_reader().unwrap();
    assert_eq!(
        reader.count_positions_for_exchange(AccountAddress::ONE),
        expected.len()
    );
}

#[test]
fn verify_with_positions() {
    let (_src_db_dir, src_db, _blocks) = tmp_db_with_random_positions();
    backup_and_restore(src_db, None, RocksdbOpt::default());
}

#[test]
fn restore_without_position_storage_skips_positions() {
    let (_src_db_dir, src_db, _blocks) = tmp_db_with_random_positions();
    let tgt_db_dir = TempPath::new();
    tgt_db_dir.create_as_dir().unwrap();
    let version = backup_and_restore(src_db, Some(&tgt_db_dir), RocksdbOpt::default());
    let tgt_db = AptosDB::new_readonly_for_test(&tgt_db_dir);
    assert_eq!(
        tgt_db
            .get_state_snapshot_before(version + 1)
            .unwrap()
            .unwrap()
            .0,
        version
    );
}

/// A restore interrupted partway through the position chunks resumes from
/// where it stopped and ends with the same positions.
#[test]
fn position_restore_resumes() {
    let (_src_db_dir, src_db, _blocks) = tmp_db_with_random_positions();
    let backup_dir = TempPath::new();
    backup_dir.create_as_dir().unwrap();
    let epoch = src_db
        .get_latest_ledger_info()
        .unwrap()
        .ledger_info()
        .next_block_epoch()
        - 1;
    // Force one record per chunk so the interruption test always has a later chunk.
    let (manifest_handle, version) =
        backup_at_epoch_with_chunk_size(Arc::clone(&src_db), &backup_dir, epoch, 1);
    let expected = positions_at(&src_db, version);
    drop(src_db);

    let manifest: StateSnapshotBackup = serde_json::from_slice(
        &std::fs::read(backup_dir.path().join(manifest_handle.as_str())).unwrap(),
    )
    .unwrap();
    let position_chunks = &manifest.positions.as_ref().unwrap().chunks;
    assert!(position_chunks.len() >= 2, "need a chunk to fail on");
    let last_chunk = backup_dir
        .path()
        .join(position_chunks.last().unwrap().blobs.as_str());
    let stashed = std::fs::read(&last_chunk).unwrap();
    std::fs::remove_file(&last_chunk).unwrap();

    let tgt_db_dir = TempPath::new();
    tgt_db_dir.create_as_dir().unwrap();
    let rocksdb_opt = RocksdbOpt::default_with_trading_native;
    restore(
        &backup_dir,
        manifest_handle.clone(),
        version,
        Some(&tgt_db_dir),
        rocksdb_opt(),
    )
    .expect_err("missing position chunk");
    // The main tree is finished last, so a resumed run does not skip the
    // snapshot and leave positions half-restored.
    assert!(AptosDB::new_readonly_for_test(&tgt_db_dir)
        .get_state_snapshot_before(version + 1)
        .unwrap()
        .is_none());

    std::fs::write(&last_chunk, stashed).unwrap();
    restore(
        &backup_dir,
        manifest_handle,
        version,
        Some(&tgt_db_dir),
        rocksdb_opt(),
    )
    .unwrap();

    let tgt_db = open_with_native_stores(tgt_db_dir.path());
    assert_eq!(positions_at(&tgt_db, version), expected);
}

fn orders_at(db: &AptosDB, version: Version) -> Vec<(StateKey, StateValue)> {
    db.get_state_value_chunk_iter(version, 0, usize::MAX, StateKind::Order)
        .unwrap()
        .collect::<aptos_storage_interface::Result<_>>()
        .unwrap()
}

#[test]
fn end_to_end_with_orders() {
    let (_src_db_dir, src_db, _blocks) = tmp_db_with_random_orders();
    let tgt_db_dir = TempPath::new();
    tgt_db_dir.create_as_dir().unwrap();

    let version = backup_and_restore(
        Arc::clone(&src_db),
        Some(&tgt_db_dir),
        RocksdbOpt::default_with_trading_native(),
    );

    let expected = orders_at(&src_db, version);
    assert!(!expected.is_empty(), "generated blocks write orders");
    let committed_root = src_db
        .get_transactions(version, 1, version, false)
        .unwrap()
        .consume_transaction_list_with_proof()
        .proof
        .transaction_infos
        .pop()
        .unwrap()
        .order_state_checkpoint_hash()
        .expect("checkpoint commits an order root");
    drop(src_db);

    // Reopening as a node runs the open-time root check against the ledger.
    let tgt_db = open_with_native_stores(tgt_db_dir.path());
    assert_eq!(orders_at(&tgt_db, version), expected);
    assert_eq!(
        tgt_db
            .get_pre_committed_order_state_summary()
            .unwrap()
            .last_checkpoint()
            .root_hash(),
        committed_root
    );
}

#[test]
fn verify_with_orders() {
    let (_src_db_dir, src_db, _blocks) = tmp_db_with_random_orders();
    backup_and_restore(src_db, None, RocksdbOpt::default());
}

fn collateral_at(db: &AptosDB, version: Version) -> Vec<(StateKey, StateValue)> {
    db.get_state_value_chunk_iter(version, 0, usize::MAX, StateKind::Collateral)
        .unwrap()
        .collect::<aptos_storage_interface::Result<_>>()
        .unwrap()
}

#[test]
fn end_to_end_with_collateral() {
    let (_src_db_dir, src_db, _blocks) = tmp_db_with_random_collateral();
    let tgt_db_dir = TempPath::new();
    tgt_db_dir.create_as_dir().unwrap();

    let version = backup_and_restore(
        Arc::clone(&src_db),
        Some(&tgt_db_dir),
        RocksdbOpt::default_with_trading_native(),
    );

    let expected = collateral_at(&src_db, version);
    assert!(!expected.is_empty(), "generated blocks write collateral");
    let committed_root = src_db
        .get_transactions(version, 1, version, false)
        .unwrap()
        .consume_transaction_list_with_proof()
        .proof
        .transaction_infos
        .pop()
        .unwrap()
        .collateral_state_checkpoint_hash()
        .expect("checkpoint commits a collateral root");
    drop(src_db);

    // Reopening as a node runs the open-time root check against the ledger.
    let tgt_db = open_with_native_stores(tgt_db_dir.path());
    assert_eq!(collateral_at(&tgt_db, version), expected);
    assert_eq!(
        tgt_db
            .get_pre_committed_collateral_state_summary()
            .unwrap()
            .last_checkpoint()
            .root_hash(),
        committed_root
    );
}

#[test]
fn verify_with_collateral() {
    let (_src_db_dir, src_db, _blocks) = tmp_db_with_random_collateral();
    backup_and_restore(src_db, None, RocksdbOpt::default());
}

async fn load_manifest(store: &Arc<dyn BackupStorage>, handle: &FileHandle) -> StateSnapshotBackup {
    store.load_json_file(handle).await.unwrap()
}

async fn load_hot_state_chunk(
    store: &Arc<dyn BackupStorage>,
    chunk: &StateSnapshotChunk,
) -> (Vec<(StateKey, HotStateValue)>, SparseMerkleRangeProof) {
    let mut file = store.open_for_read(&chunk.blobs).await.unwrap();
    let mut records = vec![];
    while let Some(record_bytes) = file.read_record_bytes().await.unwrap() {
        records.push(bcs::from_bytes(&record_bytes).unwrap());
    }
    (records, store.load_bcs_file(&chunk.proof).await.unwrap())
}

#[test]
fn backup_with_hot_state() {
    let (_src_db_dir, src_db) = tmp_db_with_random_hot_state();
    let backup_dir = TempPath::new();
    backup_dir.create_as_dir().unwrap();
    let (manifest_handle, version) = backup(Arc::clone(&src_db), &backup_dir);

    let expected: Vec<_> = src_db
        .get_hot_state_value_chunk_iter(version, 0, usize::MAX)
        .unwrap()
        .collect::<aptos_storage_interface::Result<_>>()
        .unwrap();
    assert!(!expected.is_empty(), "generated blocks write hot state");
    let committed_root = src_db
        .get_transactions(version, 1, version, false)
        .unwrap()
        .consume_transaction_list_with_proof()
        .proof
        .transaction_infos
        .pop()
        .unwrap()
        .hot_state_checkpoint_hash()
        .expect("checkpoint commits a hot root");

    let store: Arc<dyn BackupStorage> = Arc::new(LocalFs::new(backup_dir.path().to_path_buf()));
    let rt = tokio::runtime::Runtime::new().unwrap();
    let hot_state = rt
        .block_on(load_manifest(&store, &manifest_handle))
        .hot_state
        .expect("backup carries hot state");
    assert_eq!(hot_state.root_hash, committed_root);

    // The chunks' range proofs add up to the committed root.
    let mut tree_restore = JellyfishMerkleRestore::new_overwrite(
        Arc::new(MockTreeStore::new(false /* allow_overwrite */)),
        version,
        committed_root,
    )
    .unwrap();
    let mut records = vec![];
    for chunk in &hot_state.chunks {
        let (chunk_records, proof) = rt.block_on(load_hot_state_chunk(&store, chunk));
        let leaves = chunk_records
            .iter()
            .map(|(key, value)| (key, value.hash()))
            .collect();
        tree_restore.add_chunk_impl(leaves, proof).unwrap();
        records.extend(chunk_records);
    }
    tree_restore.finish_impl().unwrap();
    assert_eq!(records, expected);
}

#[test]
fn backup_without_hot_root_skips_hot_state() {
    let (_src_db_dir, src_db, _blocks) = tmp_db_with_random_content();
    let backup_dir = TempPath::new();
    backup_dir.create_as_dir().unwrap();
    let (manifest_handle, _version) = backup(src_db, &backup_dir);

    let store: Arc<dyn BackupStorage> = Arc::new(LocalFs::new(backup_dir.path().to_path_buf()));
    let rt = tokio::runtime::Runtime::new().unwrap();
    let manifest = rt.block_on(load_manifest(&store, &manifest_handle));
    assert!(manifest.hot_state.is_none());
}

fn hot_state_at(db: &AptosDB, version: Version) -> Vec<(StateKey, HotStateValue)> {
    db.get_hot_state_value_chunk_iter(version, 0, usize::MAX)
        .unwrap()
        .collect::<aptos_storage_interface::Result<_>>()
        .unwrap()
}

#[test]
fn end_to_end_with_hot_state() {
    let (_src_db_dir, src_db) = tmp_db_with_random_hot_state();
    let tgt_db_dir = TempPath::new();
    tgt_db_dir.create_as_dir().unwrap();

    let version = backup_and_restore(
        Arc::clone(&src_db),
        Some(&tgt_db_dir),
        RocksdbOpt::default(),
    );

    let expected = hot_state_at(&src_db, version);
    assert!(!expected.is_empty(), "generated blocks write hot state");
    let committed_root = src_db
        .get_transactions(version, 1, version, false)
        .unwrap()
        .consume_transaction_list_with_proof()
        .proof
        .transaction_infos
        .pop()
        .unwrap()
        .hot_state_checkpoint_hash()
        .expect("checkpoint commits a hot root");
    drop(src_db);

    let tgt_db = AptosDB::new_readonly_for_test(&tgt_db_dir);
    assert_eq!(hot_state_at(&tgt_db, version), expected);
    // Opening the DB loads the restored hot state.
    assert_eq!(
        tgt_db
            .get_persisted_state_summary()
            .unwrap()
            .hot_root_hash()
            .unwrap(),
        committed_root
    );
    let (_hot_state, state) = tgt_db.get_persisted_state().unwrap();
    let num_hot_items: usize = (0..NUM_STATE_SHARDS)
        .map(|shard_id| state.num_hot_items(shard_id))
        .sum();
    assert_eq!(num_hot_items, expected.len());
}

#[test]
fn verify_with_hot_state() {
    let (_src_db_dir, src_db) = tmp_db_with_random_hot_state();
    backup_and_restore(src_db, None, RocksdbOpt::default());
}

#[test]
fn hot_state_restore_rejects_earlier_destination_before_loading_chunks() {
    let (_src_db_dir, src_db) = tmp_db_with_random_hot_state();
    let version = src_db.expect_synced_version();
    let proof = src_db
        .get_backup_handler()
        .get_state_root_proof(version)
        .unwrap();
    let txn_info = proof.0.transaction_info();
    assert_ne!(
        txn_info.hot_state_checkpoint_hash().unwrap(),
        *SPARSE_MERKLE_PLACEHOLDER_HASH
    );

    // Only the proof and manifest header should be needed to reject this destination.
    let backup_dir = TempPath::new();
    backup_dir.create_as_dir().unwrap();
    let manifest = serde_json::json!({
        "version": version,
        "epoch": proof.1.ledger_info().epoch(),
        "root_hash": txn_info.ensure_state_checkpoint_hash().unwrap(),
        "chunks": [],
        "proof": "state.proof",
    });
    std::fs::write(
        backup_dir.path().join("state.proof"),
        bcs::to_bytes(&proof).unwrap(),
    )
    .unwrap();
    std::fs::write(backup_dir.path().join("manifest"), manifest.to_string()).unwrap();
    let err = restore(
        &backup_dir,
        "manifest".into(),
        0,
        None,
        RocksdbOpt::default(),
    )
    .unwrap_err();
    assert!(err.to_string().contains("earlier version"), "{err}");
}

/// A snapshot whose transaction info commits no hot root comes with no hot
/// state, so the restored DB starts with an empty one.
#[test]
fn restore_without_hot_root_starts_with_empty_hot_state() {
    let (_src_db_dir, src_db, _blocks) = tmp_db_with_random_content();
    let tgt_db_dir = TempPath::new();
    tgt_db_dir.create_as_dir().unwrap();
    let version = backup_and_restore(src_db, Some(&tgt_db_dir), RocksdbOpt::default());

    let tgt_db = AptosDB::new_readonly_for_test(&tgt_db_dir);
    assert_eq!(tgt_db.get_hot_state_item_count(version).unwrap(), 0);
    assert_eq!(
        tgt_db
            .get_persisted_state_summary()
            .unwrap()
            .hot_root_hash()
            .unwrap(),
        *SPARSE_MERKLE_PLACEHOLDER_HASH
    );
}

/// A restore interrupted partway through the hot state chunks resumes from
/// where it stopped and ends with the same hot state.
#[test]
fn hot_state_restore_resumes() {
    let (_src_db_dir, src_db) = tmp_db_with_random_hot_state();
    let backup_dir = TempPath::new();
    backup_dir.create_as_dir().unwrap();
    let epoch = src_db
        .get_latest_ledger_info()
        .unwrap()
        .ledger_info()
        .next_block_epoch()
        - 1;
    // Force one record per chunk so the interruption test always has a later chunk.
    let (manifest_handle, version) =
        backup_at_epoch_with_chunk_size(Arc::clone(&src_db), &backup_dir, epoch, 1);
    let expected = hot_state_at(&src_db, version);
    drop(src_db);

    let manifest: StateSnapshotBackup = serde_json::from_slice(
        &std::fs::read(backup_dir.path().join(manifest_handle.as_str())).unwrap(),
    )
    .unwrap();
    let hot_state_chunks = &manifest.hot_state.as_ref().unwrap().chunks;
    assert!(hot_state_chunks.len() >= 2, "need a chunk to fail on");
    let last_chunk = backup_dir
        .path()
        .join(hot_state_chunks.last().unwrap().blobs.as_str());
    let stashed = std::fs::read(&last_chunk).unwrap();
    std::fs::remove_file(&last_chunk).unwrap();

    let tgt_db_dir = TempPath::new();
    tgt_db_dir.create_as_dir().unwrap();
    restore(
        &backup_dir,
        manifest_handle.clone(),
        version,
        Some(&tgt_db_dir),
        RocksdbOpt::default(),
    )
    .expect_err("missing hot state chunk");
    // The main tree is finished last, so a resumed run does not skip the
    // snapshot and leave the hot state half-restored.
    assert!(AptosDB::new_readonly_for_test(&tgt_db_dir)
        .get_state_snapshot_before(version + 1)
        .unwrap()
        .is_none());

    std::fs::write(&last_chunk, stashed).unwrap();
    restore(
        &backup_dir,
        manifest_handle,
        version,
        Some(&tgt_db_dir),
        RocksdbOpt::default(),
    )
    .unwrap();

    let tgt_db = AptosDB::new_readonly_for_test(&tgt_db_dir);
    assert_eq!(hot_state_at(&tgt_db, version), expected);
}

/// With several backups at the same version, a resumed restore sticks to the one
/// it started with.
#[test]
fn coordinator_resumes_from_same_backup() {
    let (_src_db_dir, src_db) = tmp_db_with_random_hot_state();
    let backup_dir = TempPath::new();
    backup_dir.create_as_dir().unwrap();
    let store: Arc<dyn BackupStorage> = Arc::new(LocalFs::new(backup_dir.path().to_path_buf()));
    let epoch = src_db
        .get_latest_ledger_info()
        .unwrap()
        .ledger_info()
        .next_block_epoch()
        - 1;
    // Force one record per chunk so there is a later chunk to fail on.
    let (manifest_handle, version) =
        backup_at_epoch_with_chunk_size(Arc::clone(&src_db), &backup_dir, epoch, 1);
    let expected = hot_state_at(&src_db, version);

    let (rt, port) = start_local_backup_service(src_db);
    rt.block_on(
        TransactionBackupController::new(
            TransactionBackupOpt {
                start_version: 0,
                num_transactions: version as usize + 1,
            },
            GlobalBackupOpt {
                max_chunk_size: 2048,
                concurrent_data_requests: 2,
            },
            Arc::new(BackupServiceClient::new(format!("http://localhost:{port}"))),
            Arc::clone(&store),
        )
        .run(),
    )
    .unwrap();

    // Another backup at the same version predates hot state backups and sorts first.
    let mut manifest = rt.block_on(load_manifest(&store, &manifest_handle));
    let hot_state_chunks = manifest.hot_state.take().unwrap().chunks;
    let old_manifest_handle = "0.manifest".to_string();
    assert!(old_manifest_handle < manifest_handle);
    std::fs::write(
        backup_dir.path().join(&old_manifest_handle),
        serde_json::to_vec(&manifest).unwrap(),
    )
    .unwrap();
    rt.block_on(
        store.save_metadata_line(
            &"old_state_snapshot.meta".parse().unwrap(),
            &Metadata::new_state_snapshot_backup(epoch, version, old_manifest_handle)
                .to_text_line()
                .unwrap(),
        ),
    )
    .unwrap();

    let tgt_db_dir = TempPath::new();
    tgt_db_dir.create_as_dir().unwrap();
    let metadata_cache_dir = TempPath::new();
    let run_coordinator = || {
        rt.block_on(
            RestoreCoordinator::new(
                RestoreCoordinatorOpt {
                    metadata_cache_opt: MetadataCacheOpt::new(Some(metadata_cache_dir.path())),
                    replay_all: false,
                    ledger_history_start_version: None,
                    skip_epoch_endings: true,
                },
                GlobalRestoreOpt {
                    dry_run: false,
                    db_dir: Some(tgt_db_dir.path().to_path_buf()),
                    target_version: None, // max
                    trusted_waypoints: TrustedWaypointOpt::default(),
                    rocksdb_opt: RocksdbOpt::default(),
                    concurrent_downloads: ConcurrentDownloadsOpt::default(),
                    replay_concurrency_level: ReplayConcurrencyLevelOpt::default(),
                    enable_state_indices: false,
                }
                .try_into()
                .unwrap(),
                Arc::clone(&store),
            )
            .run(),
        )
    };

    assert!(hot_state_chunks.len() >= 2, "need a chunk to fail on");
    let last_chunk = backup_dir
        .path()
        .join(hot_state_chunks.last().unwrap().blobs.as_str());
    let stashed = std::fs::read(&last_chunk).unwrap();
    std::fs::remove_file(&last_chunk).unwrap();
    run_coordinator().expect_err("missing hot state chunk");

    std::fs::write(&last_chunk, stashed).unwrap();
    run_coordinator().unwrap();

    let tgt_db = AptosDB::new_readonly_for_test(&tgt_db_dir);
    assert_eq!(hot_state_at(&tgt_db, version), expected);
    rt.shutdown_timeout(Duration::from_secs(1));
}

/// A backup from before hot state backups can't restore a snapshot whose
/// transaction info commits a hot root.
#[test]
fn restore_fails_without_hot_state_section() {
    let (_src_db_dir, src_db) = tmp_db_with_random_hot_state();
    let backup_dir = TempPath::new();
    backup_dir.create_as_dir().unwrap();
    let (manifest_handle, version) = backup(src_db, &backup_dir);

    let manifest_path = backup_dir.path().join(manifest_handle.as_str());
    let mut manifest: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&manifest_path).unwrap()).unwrap();
    manifest
        .as_object_mut()
        .unwrap()
        .remove("hot_state")
        .expect("backup carries hot state");
    std::fs::write(&manifest_path, serde_json::to_vec(&manifest).unwrap()).unwrap();

    for tgt_db_dir in [Some(TempPath::new()), None] {
        if let Some(dir) = &tgt_db_dir {
            dir.create_as_dir().unwrap();
        }
        let err = restore(
            &backup_dir,
            manifest_handle.clone(),
            version,
            tgt_db_dir.as_ref(),
            RocksdbOpt::default(),
        )
        .expect_err("no hot state to restore");
        assert!(err.to_string().contains("carries no hot snapshot"), "{err}");
    }
}

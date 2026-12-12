// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

use aptos_backup_service::start_backup_service;
use aptos_config::{
    config::{
        HotStateConfig, RocksdbConfigs, StorageDirPaths, BUFFERED_STATE_TARGET_ITEMS_FOR_TEST,
        DEFAULT_MAX_NUM_NODES_PER_LRU_CACHE_SHARD, NO_OP_STORAGE_PRUNER_CONFIG,
    },
    utils::get_available_port,
};
use aptos_crypto::{
    hash::{CryptoHash, ACCUMULATOR_PLACEHOLDER_HASH},
    HashValue,
};
use aptos_db::{
    db::test_helper::{
        arb_blocks_to_commit, arb_blocks_to_commit_with_collateral,
        arb_blocks_to_commit_with_orders, arb_blocks_to_commit_with_positions,
    },
    AptosDB,
};
use aptos_proptest_helpers::ValueGenerator;
use aptos_storage_interface::DbReader;
use aptos_temppath::TempPath;
use aptos_types::{
    aggregate_signature::AggregateSignature,
    block_info::BlockInfo,
    epoch_state::EpochState,
    ledger_info::{LedgerInfo, LedgerInfoWithSignatures},
    transaction::{
        BlockEndInfo, ExecutionStatus, Transaction, TransactionAuxiliaryData, TransactionInfo,
        TransactionToCommit, Version,
    },
    validator_verifier::ValidatorVerifier,
    write_set::WriteSet,
};
use std::{
    net::{IpAddr, Ipv4Addr, SocketAddr},
    path::Path,
    sync::Arc,
};
use tokio::runtime::Runtime;

pub fn tmp_db_empty() -> (TempPath, Arc<AptosDB>) {
    let tmpdir = TempPath::new();
    let db = Arc::new(AptosDB::new_for_test(&tmpdir));

    (tmpdir, db)
}

pub fn tmp_db_with_random_content() -> (
    TempPath,
    Arc<AptosDB>,
    Vec<(Vec<TransactionToCommit>, LedgerInfoWithSignatures)>,
) {
    let (tmpdir, db) = tmp_db_empty();
    let blocks = ValueGenerator::new().generate(arb_blocks_to_commit());
    commit_blocks(&db, &blocks);
    (tmpdir, db, blocks)
}

/// Like [`tmp_db_with_random_content`], on a DB with native-position storage
/// whose checkpoints commit position state roots.
pub fn tmp_db_with_random_positions() -> (
    TempPath,
    Arc<AptosDB>,
    Vec<(Vec<TransactionToCommit>, LedgerInfoWithSignatures)>,
) {
    let tmpdir = TempPath::new();
    let db = Arc::new(open_with_native_stores(tmpdir.path()));
    let blocks = ValueGenerator::new().generate(arb_blocks_to_commit_with_positions());
    commit_blocks(&db, &blocks);
    (tmpdir, db, blocks)
}

/// Like [`tmp_db_with_random_content`], on a DB with native storage whose
/// checkpoints commit order state roots.
pub fn tmp_db_with_random_orders() -> (
    TempPath,
    Arc<AptosDB>,
    Vec<(Vec<TransactionToCommit>, LedgerInfoWithSignatures)>,
) {
    let tmpdir = TempPath::new();
    let db = Arc::new(open_with_native_stores(tmpdir.path()));
    let blocks = ValueGenerator::new().generate(arb_blocks_to_commit_with_orders());
    commit_blocks(&db, &blocks);
    (tmpdir, db, blocks)
}

/// Like [`tmp_db_with_random_content`], on a DB with native storage whose
/// checkpoints commit collateral state roots.
pub fn tmp_db_with_random_collateral() -> (
    TempPath,
    Arc<AptosDB>,
    Vec<(Vec<TransactionToCommit>, LedgerInfoWithSignatures)>,
) {
    let tmpdir = TempPath::new();
    let db = Arc::new(open_with_native_stores(tmpdir.path()));
    let blocks = ValueGenerator::new().generate(arb_blocks_to_commit_with_collateral());
    commit_blocks(&db, &blocks);
    (tmpdir, db, blocks)
}

/// Like [`tmp_db_with_random_content`], ending with an empty epoch-ending block
/// whose transaction info commits the hot state root.
pub fn tmp_db_with_random_hot_state() -> (TempPath, Arc<AptosDB>) {
    let (tmpdir, db, _blocks) = tmp_db_with_random_content();
    end_epoch_committing_hot_root(&db);
    (tmpdir, db)
}

/// Generated blocks don't commit hot roots, since those depend on how the DB
/// maintains hot state. The empty block changes neither tree, so it can carry
/// the roots the DB holds already.
fn end_epoch_committing_hot_root(db: &AptosDB) {
    let summary = db.get_pre_committed_ledger_summary().unwrap();
    let version = summary.transaction_accumulator.num_leaves();
    let txn = Transaction::block_epilogue_v0(HashValue::zero(), BlockEndInfo::new_empty());
    let write_set = WriteSet::default();
    let txn_info = TransactionInfo::builder_v1()
        .transaction_hash(txn.committed_hash())
        .state_change_hash(write_set.hash())
        .event_root_hash(*ACCUMULATOR_PLACEHOLDER_HASH)
        .state_checkpoint_hash(summary.state_summary.root_hash())
        .hot_state_checkpoint_hash(summary.state_summary.hot_root_hash().unwrap())
        .gas_used(0)
        .status(ExecutionStatus::Success)
        .build();

    let latest_li = db.get_latest_ledger_info().unwrap();
    let epoch = latest_li.ledger_info().next_block_epoch();
    let ledger_info = LedgerInfoWithSignatures::new(
        LedgerInfo::new(
            BlockInfo::new(
                epoch,
                0, /* round */
                HashValue::zero(),
                summary
                    .transaction_accumulator
                    .append(&[txn_info.hash()])
                    .root_hash(),
                version,
                latest_li.ledger_info().timestamp_usecs(),
                Some(EpochState::new(epoch + 1, ValidatorVerifier::new(vec![]))),
            ),
            HashValue::zero(),
        ),
        AggregateSignature::empty(),
    );
    let txn_to_commit = TransactionToCommit::new(
        txn,
        txn_info,
        write_set,
        vec![], /* events */
        true,   /* is_reconfig */
        TransactionAuxiliaryData::default(),
    );
    db.save_transactions_for_test(&[txn_to_commit], version, Some(&ledger_info), true)
        .unwrap();
}

pub fn open_with_native_stores(path: &Path) -> AptosDB {
    AptosDB::open(
        StorageDirPaths::from_path(path),
        false, /* readonly */
        NO_OP_STORAGE_PRUNER_CONFIG,
        RocksdbConfigs {
            enable_trading_native: true,
            ..Default::default()
        },
        BUFFERED_STATE_TARGET_ITEMS_FOR_TEST,
        DEFAULT_MAX_NUM_NODES_PER_LRU_CACHE_SHARD,
        None,
        HotStateConfig::default(),
    )
    .expect("open with native storage")
}

fn commit_blocks(db: &AptosDB, blocks: &[(Vec<TransactionToCommit>, LedgerInfoWithSignatures)]) {
    let mut cur_ver: Version = 0;
    for (txns_to_commit, ledger_info_with_sigs) in blocks {
        db.save_transactions_for_test(
            txns_to_commit,
            cur_ver, /* first_version */
            Some(ledger_info_with_sigs),
            true, /* sync_commit */
        )
        .unwrap();
        cur_ver += txns_to_commit.len() as u64;
    }
}

pub fn start_local_backup_service(db: Arc<AptosDB>) -> (Runtime, u16) {
    let port = get_available_port();
    let rt = start_backup_service(
        SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port),
        db,
        None,
    );
    (rt, port)
}

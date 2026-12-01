// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

use crate::{
    db::{
        aptosdb_internal::get_first_seq_num_and_limit,
        test_helper::{
            arb_blocks_to_commit, arb_blocks_to_commit_with_params, put_transaction_auxiliary_data,
            test_save_blocks_impl, test_sync_transactions_impl,
        },
        AptosDB,
    },
    get_restore_handler::GetRestoreHandler,
    pruner::{LedgerPrunerManager, PrunerManager, StateMerkle, StateMerklePrunerManager},
    schema::{
        epoch_by_version::EpochByVersionSchema,
        hot_state_value_by_key_hash::HotStateValueByKeyHashSchema,
        jellyfish_merkle_node::JellyfishMerkleNodeSchema, ledger_info::LedgerInfoSchema,
        stale_node_index::StaleNodeIndexSchema,
        stale_node_index_cross_epoch::StaleNodeIndexCrossEpochSchema,
        stale_state_value_index_by_key_hash::StaleStateValueIndexByKeyHashSchema,
        state_value_by_key_hash::StateValueByKeyHashSchema, transaction::TransactionSchema,
        transaction_accumulator::TransactionAccumulatorSchema,
        transaction_info::TransactionInfoSchema, version_data::VersionDataSchema,
        write_set::WriteSetSchema,
    },
    state_kv_db::StateKvDb,
    utils::truncation_helper::num_frozen_nodes_in_accumulator,
};
use aptos_config::config::{
    EpochSnapshotPrunerConfig, HotStateConfig, LedgerPrunerConfig, PrunerConfig, RocksdbConfigs,
    StateMerklePrunerConfig, StorageDirPaths, BUFFERED_STATE_TARGET_ITEMS_FOR_TEST,
    DEFAULT_MAX_NUM_NODES_PER_LRU_CACHE_SHARD, NO_OP_STORAGE_PRUNER_CONFIG,
};
use aptos_crypto::{hash::CryptoHash, HashValue};
use aptos_schemadb::schema::Schema;
use aptos_storage_interface::{AptosDbError, CheckpointStateReader, DbReader, Order, StateKind};
use aptos_temppath::TempPath;
use aptos_types::{
    ledger_info::LedgerInfoWithSignatures,
    proof::SparseMerkleLeafNode,
    state_store::{
        state_key::StateKey,
        state_value::{StaleStateValueByKeyHashIndex, StateValue},
        NUM_STATE_SHARDS,
    },
    transaction::{
        ExecutionStatus, PersistedAuxiliaryInfo, Transaction, TransactionAuxiliaryData,
        TransactionAuxiliaryDataV1, TransactionInfo, TransactionToCommit, VMErrorDetail, Version,
    },
    validator_txn::ValidatorTransaction,
    vm_status::StatusCode,
    write_set::WriteSet,
};
use proptest::{collection::vec, option, prelude::*, sample::Index};
use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    sync::Arc,
};

proptest! {
    #![proptest_config(ProptestConfig::with_cases(10))]

    #[test]
    fn test_save_blocks(input in arb_blocks_to_commit(), threshold in 10..20usize) {
        test_save_blocks_impl(input, threshold);
    }

    #[test]
    fn test_sync_transactions(input in arb_blocks_to_commit(), threshold in 10..20usize) {
        test_sync_transactions_impl(input, threshold);
    }
}

#[test]
fn test_get_first_seq_num_and_limit() {
    assert!(get_first_seq_num_and_limit(Order::Ascending, 0, 0).is_err());

    // ascending
    assert_eq!(
        get_first_seq_num_and_limit(Order::Ascending, 0, 4).unwrap(),
        (0, 4)
    );
    assert_eq!(
        get_first_seq_num_and_limit(Order::Ascending, 0, 1).unwrap(),
        (0, 1)
    );

    // descending
    assert_eq!(
        get_first_seq_num_and_limit(Order::Descending, 2, 1).unwrap(),
        (2, 1)
    );
    assert_eq!(
        get_first_seq_num_and_limit(Order::Descending, 2, 2).unwrap(),
        (1, 2)
    );
    assert_eq!(
        get_first_seq_num_and_limit(Order::Descending, 2, 3).unwrap(),
        (0, 3)
    );
    assert_eq!(
        get_first_seq_num_and_limit(Order::Descending, 2, 4).unwrap(),
        (0, 3)
    );
}

#[test]
fn test_too_many_requested() {
    let tmp_dir = TempPath::new();
    let db = AptosDB::new_for_test(&tmp_dir);

    assert!(db.get_transactions(0, 1001 /* limit */, 0, true).is_err());
    assert!(db.get_transaction_outputs(0, 1001 /* limit */, 0).is_err());
}

#[test]
fn test_pruner_config() {
    let tmp_dir = TempPath::new();
    let aptos_db = AptosDB::new_for_test(&tmp_dir);
    for enable in [false, true] {
        let state_merkle_pruner = StateMerklePrunerManager::<StateMerkle>::new(
            Arc::clone(&aptos_db.state_merkle_db()),
            StateMerklePrunerConfig {
                enable,
                prune_window: 20,
                batch_size: 1,
            },
        );
        assert_eq!(state_merkle_pruner.is_pruner_enabled(), enable);
        assert_eq!(state_merkle_pruner.get_prune_window(), 20);

        let ledger_pruner = LedgerPrunerManager::new(
            Arc::clone(&aptos_db.ledger_db),
            LedgerPrunerConfig {
                enable,
                prune_window: 100,
                batch_size: 1,
                user_pruning_window_offset: 0,
            },
            None,
        );
        assert_eq!(ledger_pruner.is_pruner_enabled(), enable);
        assert_eq!(ledger_pruner.get_prune_window(), 100);
    }
}

#[test]
fn test_error_if_version_pruned() {
    let tmp_dir = TempPath::new();
    let db = AptosDB::new_for_test(&tmp_dir);
    db.state_store
        .state_db
        .state_pruner
        .state_merkle_pruner
        .save_min_readable_version(5)
        .unwrap();
    db.ledger_pruner.save_min_readable_version(10).unwrap();
    assert_eq!(
        db.error_if_state_merkle_pruned("State", 4)
            .unwrap_err()
            .to_string(),
        "AptosDB Other Error: Version 4 is not epoch ending."
    );
    assert!(db.error_if_state_merkle_pruned("State", 5).is_ok());
    assert_eq!(
        db.error_if_ledger_pruned("Transaction", 9)
            .unwrap_err()
            .to_string(),
        "Transaction at version 9 is pruned, min available version is 10."
    );
    assert!(db.error_if_ledger_pruned("Transaction", 10).is_ok());

    // Callers match on the variant, so assert its shape and not just the message.
    assert!(matches!(
        db.error_if_ledger_pruned("Transaction", 9).unwrap_err(),
        AptosDbError::LedgerPruned {
            version: 9,
            min_available_version: 10,
            ..
        }
    ));

    // Hot state guards consult the hot pruners, independent of the cold ones set above.
    db.state_store
        .state_db
        .state_pruner
        .hot_state_merkle_pruner
        .save_min_readable_version(5)
        .unwrap();
    db.state_store
        .state_db
        .state_pruner
        .hot_state_kv_pruner
        .save_min_readable_version(10)
        .unwrap();
    assert_eq!(
        db.error_if_hot_state_merkle_pruned("Hot state", 4)
            .unwrap_err()
            .to_string(),
        "AptosDB Other Error: Version 4 is not epoch ending."
    );
    assert!(db.error_if_hot_state_merkle_pruned("Hot state", 5).is_ok());
    assert_eq!(
        db.error_if_hot_state_kv_pruned("HotStateValue", 9)
            .unwrap_err()
            .to_string(),
        "AptosDB Other Error: HotStateValue at version 9 is pruned, min available version is 10."
    );
    assert!(db.error_if_hot_state_kv_pruned("HotStateValue", 10).is_ok());
}

#[test]
fn test_state_proof_ext_guards_with_hot_pruner() {
    let tmp_dir = TempPath::new();
    let db = AptosDB::new_for_test(&tmp_dir);
    // Prune the hot merkle above the queried version; leave the cold merkle unpruned.
    db.state_store
        .state_db
        .state_pruner
        .hot_state_merkle_pruner
        .save_min_readable_version(10)
        .unwrap();
    let key_hash = StateKey::raw(b"key").hash();
    // With use_hot_state the hot pruner must be consulted: version 5 < hot min 10 is rejected at
    // the guard. Were the cold pruner (min 0) used instead, the guard would let version 5 through.
    assert_eq!(
        db.get_state_proof_by_version_ext(&key_hash, 5, 0, true)
            .unwrap_err()
            .to_string(),
        "AptosDB Other Error: Version 5 is not epoch ending."
    );
}

#[test]
fn test_get_transaction_auxiliary_data() {
    let tmp_dir = TempPath::new();
    let db = AptosDB::new_for_test(&tmp_dir);
    let aux_1 = TransactionAuxiliaryData::V1(TransactionAuxiliaryDataV1 {
        detail_error_message: Some(VMErrorDetail::new(StatusCode::TYPE_MISMATCH, None)),
    });
    let aux_2 = TransactionAuxiliaryData::V1(TransactionAuxiliaryDataV1 {
        detail_error_message: Some(VMErrorDetail::new(
            StatusCode::ARITHMETIC_ERROR,
            Some("divided by 0".to_string()),
        )),
    });
    let txns = vec![aux_1.clone(), aux_2.clone()];
    put_transaction_auxiliary_data(&db, 0, &txns);
    assert_eq!(
        db.get_transaction_auxiliary_data_by_version(0).unwrap(),
        Some(aux_1)
    );
    assert_eq!(
        db.get_transaction_auxiliary_data_by_version(1).unwrap(),
        Some(aux_2)
    );
}

#[test]
fn test_get_latest_ledger_summary() {
    let tmp_dir = TempPath::new();
    let db = AptosDB::new_for_test(&tmp_dir);

    db.save_transactions_for_test(
        &[],
        0,    /* first_version */
        None, /* ledger_info_with_sigs */
        true, /* sync_commit */
    )
    .unwrap();

    // entirely empty db
    let empty = db.get_pre_committed_ledger_summary().unwrap();
    assert_eq!(empty.next_version(), 0);

    // bootstrapped db (any transaction info is in)
    let key = StateKey::raw(b"test_key");
    let value = StateValue::from(b"test_val".to_vec());
    let state_hash = SparseMerkleLeafNode::new(key.hash(), value.hash()).hash();
    let auxiliary_info = PersistedAuxiliaryInfo::V1 {
        transaction_index: 0,
    };
    let txn_info = TransactionInfo::builder_v0()
        .transaction_hash(HashValue::random())
        .state_change_hash(HashValue::random())
        .event_root_hash(HashValue::random())
        .state_checkpoint_hash(state_hash)
        .gas_used(0)
        .status(ExecutionStatus::MiscellaneousError(None))
        .auxiliary_info_hash(auxiliary_info.hash())
        .build();
    let root_hash = txn_info.hash();
    let mut txn_to_commit = TransactionToCommit::dummy();
    txn_to_commit.transaction_info = txn_info;
    txn_to_commit.write_set = WriteSet::new_for_test([(key, Some(value))]);

    db.save_transactions_for_test(
        &[txn_to_commit],
        0,    /* first_version */
        None, /* ledger_info_with_sigs */
        true, /* sync_commit */
    )
    .unwrap();

    let bootstrapped = db.get_pre_committed_ledger_summary().unwrap();
    assert_eq!(bootstrapped.next_version(), 1);
    assert_eq!(bootstrapped.transaction_accumulator.root_hash(), root_hash,);
    assert_eq!(bootstrapped.state_summary.root_hash(), state_hash);
}

fn txn_to_commit(write_set: WriteSet, is_block_end: bool) -> TransactionToCommit {
    let transaction = if is_block_end {
        Transaction::StateCheckpoint(HashValue::zero())
    } else {
        Transaction::ValidatorTransaction(ValidatorTransaction::dummy(vec![]))
    };
    let txn_info = TransactionInfo::builder_v0()
        .transaction_hash(HashValue::random())
        .state_change_hash(HashValue::random())
        .event_root_hash(HashValue::random())
        .maybe_state_checkpoint_hash(is_block_end.then(HashValue::random))
        .gas_used(0)
        .status(ExecutionStatus::Success)
        .build();
    TransactionToCommit::new(
        transaction,
        txn_info,
        write_set,
        vec![],                              /* events */
        false,                               /* is_reconfig */
        TransactionAuxiliaryData::default(), /* transaction_auxiliary_data */
    )
}

/// Checks reads of `keys` at every version (and past the last one) against the write sets of
/// `txns`. Below `prune_version` reads must fail, and in the block containing it reads by version
/// may.
fn check_state_reads(
    db: &AptosDB,
    txns: &[TransactionToCommit],
    keys: &[StateKey],
    block_starts: &[Version],
    prune_version: Version,
) {
    for key in keys {
        let mut expected = None;
        for version in 0..txns.len() as Version + 2 {
            if let Some(write_op) = txns
                .get(version as usize)
                .and_then(|txn| txn.write_set().get_write_op(key))
            {
                expected = write_op
                    .as_state_value_opt()
                    .map(|value| (version, value.clone()));
            }

            if txns
                .get(version as usize)
                .is_some_and(TransactionToCommit::has_state_checkpoint_hash)
            {
                // Cold still has every write.
                for result in [
                    db.get_state_value_with_version_at_checkpoint(key, version),
                    db.get_cold_state_value_with_version_at_checkpoint(key, version),
                ] {
                    if version < prune_version {
                        assert!(result.is_err());
                    } else {
                        assert_eq!(result.unwrap(), expected, "{key:?} at block end {version}");
                    }
                }
            }

            let result = db.get_state_value_with_version_by_version(key, version);
            if version < prune_version {
                assert!(result.is_err());
                continue;
            }
            match result {
                Ok(value) => {
                    assert_eq!(value, expected, "{key:?} at version {version}");
                    assert_eq!(
                        db.get_state_value_by_version(key, version).unwrap(),
                        value.map(|(_, value)| value),
                    );
                },
                Err(err) => assert!(
                    block_starts
                        .get(version as usize)
                        .is_some_and(|start| *start <= prune_version),
                    "{key:?} at version {version}: {err}",
                ),
            }
        }
    }
}

/// Per block, per txn, writes as `(key index, value)`; `None` deletes.
fn arb_state_kv_blocks() -> impl Strategy<Value = Vec<Vec<Vec<(u8, Option<u8>)>>>> {
    vec(
        vec(vec((0..3u8, option::of(any::<u8>())), 0..=2), 1..=5),
        1..=8,
    )
}

/// Turns the output of `arb_state_kv_blocks` into blocks of txns, returning the keys too.
fn state_kv_blocks(
    blocks: Vec<Vec<Vec<(u8, Option<u8>)>>>,
) -> (Vec<StateKey>, Vec<Vec<TransactionToCommit>>) {
    // Same shard, so seeks can run into a neighboring key's rows.
    let keys: Vec<_> = (0..=u8::MAX)
        .map(|i| StateKey::raw(&[i]))
        .filter(|key| key.get_shard_id() == 0)
        .take(3)
        .collect();
    assert_eq!(keys.len(), 3);
    let blocks = blocks
        .into_iter()
        .map(|block| {
            let num_txns = block.len();
            block
                .into_iter()
                .enumerate()
                .map(|(i, writes)| {
                    let write_set =
                        WriteSet::new_for_test(writes.into_iter().map(|(key, value)| {
                            (
                                keys[key as usize].clone(),
                                value.map(|v| StateValue::from(vec![v])),
                            )
                        }));
                    txn_to_commit(write_set, i + 1 == num_txns)
                })
                .collect()
        })
        .collect();
    (keys, blocks)
}

/// Like a block epilogue, makes each block end promote the keys in its bit mask.
fn add_block_end_promotions(
    blocks: &mut [Vec<TransactionToCommit>],
    keys: &[StateKey],
    masks: Vec<u8>,
) {
    for (block, mask) in blocks.iter_mut().zip(masks) {
        block.last_mut().unwrap().write_set.add_hotness(
            keys.iter()
                .enumerate()
                .filter(|(i, _key)| mask & (1 << i) != 0)
                .map(|(_i, key)| key.clone())
                .collect(),
        );
    }
}

/// Large enough that nothing is pruned until `prune_state_kv_test_db` asks for it.
const STATE_KV_TEST_PRUNE_WINDOW: Version = 1_000_000;

fn open_state_kv_test_db(
    db_dir: &TempPath,
    squash_state_kv_writes_per_block: bool,
    delete_hot_state_on_restart: bool,
) -> AptosDB {
    AptosDB::open(
        StorageDirPaths::from_path(db_dir.path()),
        /*readonly=*/ false,
        PrunerConfig {
            ledger_pruner_config: LedgerPrunerConfig {
                enable: true,
                prune_window: STATE_KV_TEST_PRUNE_WINDOW,
                batch_size: 1,
                user_pruning_window_offset: 0,
            },
            ..NO_OP_STORAGE_PRUNER_CONFIG
        },
        RocksdbConfigs {
            squash_state_kv_writes_per_block,
            ..Default::default()
        },
        BUFFERED_STATE_TARGET_ITEMS_FOR_TEST,
        DEFAULT_MAX_NUM_NODES_PER_LRU_CACHE_SHARD,
        None,
        HotStateConfig {
            // The test keys share a shard, so they keep evicting each other.
            max_items_per_shard: 2,
            // Short enough that promotions mix refreshes and no-ops.
            refresh_interval_versions: 2,
            delete_on_restart: delete_hot_state_on_restart,
            ..HotStateConfig::default()
        },
    )
    .expect("Unable to open AptosDB")
}

/// Prunes the ledger and state KV so that `prune_version` is the min readable version.
fn prune_state_kv_test_db(db: &AptosDB, prune_version: Version) {
    let latest_version = prune_version + STATE_KV_TEST_PRUNE_WINDOW;
    db.ledger_pruner
        .wake_and_wait_pruner(latest_version)
        .unwrap();
    db.state_store
        .state_pruner
        .state_kv_pruner
        .wake_and_wait_pruner(latest_version)
        .unwrap();
    db.state_store
        .state_pruner
        .hot_state_kv_pruner
        .wake_and_wait_pruner(latest_version)
        .unwrap();
}

/// Commits `blocks` starting at `first_version`, `blocks_per_chunk` blocks at a time, and returns
/// the last version of each chunk.
fn commit_blocks(
    db: &AptosDB,
    blocks: &[Vec<TransactionToCommit>],
    first_version: Version,
    blocks_per_chunk: usize,
) -> Vec<Version> {
    let mut version = first_version;
    let mut chunk_ends = vec![];
    for chunk in blocks.chunks(blocks_per_chunk) {
        let chunk = chunk.concat();
        db.save_transactions_for_test(&chunk, version, None, true)
            .unwrap();
        version += chunk.len() as Version;
        chunk_ends.push(version - 1);
    }
    chunk_ends
}

type StateKvRows = BTreeMap<(HashValue, Version), Option<StateValue>>;
/// `(stale_since_version, version, key_hash)`
type StaleStateValueIndices = BTreeSet<(Version, Version, HashValue)>;

/// The state KV contents expected after committing `txns` to an empty DB.
fn expected_state_kv(
    txns: &[TransactionToCommit],
    squash_state_kv_writes_per_block: bool,
) -> (StateKvRows, StaleStateValueIndices) {
    let mut rows = BTreeMap::new();
    let mut seen = HashSet::new();
    for (version, txn) in txns.iter().enumerate().rev() {
        if txn.has_state_checkpoint_hash() {
            seen.clear();
        }
        for (key, write_op) in txn.write_set().write_op_iter() {
            if seen.insert(key) || !squash_state_kv_writes_per_block {
                rows.insert(
                    (key.hash(), version as Version),
                    write_op.as_state_value_opt().cloned(),
                );
            }
        }
    }

    let mut indices = BTreeSet::new();
    // The previous row's key hash, and its version if it's not a tombstone.
    let mut prev_row = None;
    for (&(key_hash, version), value) in &rows {
        let prev_version = match prev_row {
            Some((prev_key_hash, Some(prev_version))) if prev_key_hash == key_hash => prev_version,
            _ => StaleStateValueByKeyHashIndex::NO_PREV_VERSION,
        };
        indices.insert((version, prev_version, key_hash));
        if value.is_none() {
            indices.insert((version, version, key_hash));
        }
        prev_row = Some((key_hash, value.is_some().then_some(version)));
    }
    (rows, indices)
}

fn state_kv_contents(db: &AptosDB) -> (StateKvRows, StaleStateValueIndices) {
    kv_contents::<StateValueByKeyHashSchema>(&db.state_kv_db)
}

/// The rows of the value schema `S` and the stale indices in `db`.
fn kv_contents<S: Schema>(db: &StateKvDb) -> (BTreeMap<S::Key, S::Value>, StaleStateValueIndices)
where
    S::Key: Ord,
{
    let mut rows = BTreeMap::new();
    let mut indices = BTreeSet::new();
    for shard_id in 0..NUM_STATE_SHARDS {
        let shard = db.db_shard(shard_id);
        let mut iter = shard.iter::<S>().unwrap();
        iter.seek_to_first();
        for item in iter {
            let (key, value) = item.unwrap();
            rows.insert(key, value);
        }
        let mut iter = shard.iter::<StaleStateValueIndexByKeyHashSchema>().unwrap();
        iter.seek_to_first();
        for item in iter {
            let (index, ()) = item.unwrap();
            indices.insert((
                index.stale_since_version,
                index.version,
                index.state_key_hash,
            ));
        }
    }
    (rows, indices)
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(20))]

    #[test]
    fn test_get_state_value_mid_block(
        blocks in arb_state_kv_blocks(),
        make_hot in vec(0..8u8, 8),
        blocks_per_chunk in 1..=3usize,
        squash in any::<bool>(),
        delete_hot_state_on_restart in any::<bool>(),
        restart_index in any::<Index>(),
        truncate_index in any::<Index>(),
        prune_index in any::<Index>(),
    ) {
        let (keys, mut blocks) = state_kv_blocks(blocks);
        add_block_end_promotions(&mut blocks, &keys, make_hot);
        let txns = blocks.concat();
        let mut block_starts = vec![];
        for block in &blocks {
            block_starts.extend(std::iter::repeat_n(block_starts.len() as Version, block.len()));
        }

        // Flipping the flag on restart leaves blocks of both layouts.
        let tmp_dir = TempPath::new();
        let num_txns_before = |num_blocks: usize| {
            blocks[..num_blocks].iter().map(Vec::len).sum::<usize>() as Version
        };
        let restart_block = restart_index.index(blocks.len() + 1);
        let mut chunk_ends = commit_blocks(
            &open_state_kv_test_db(&tmp_dir, squash, delete_hot_state_on_restart),
            &blocks[..restart_block],
            0,
            blocks_per_chunk,
        );
        let db = open_state_kv_test_db(&tmp_dir, !squash, delete_hot_state_on_restart);
        chunk_ends.extend(commit_blocks(
            &db,
            &blocks[restart_block..],
            num_txns_before(restart_block),
            blocks_per_chunk,
        ));
        check_state_reads(&db, &txns, &keys, &block_starts, 0);
        drop(db);

        // Truncate to a chunk end and commit the rest again with the flag flipped back. Truncation
        // needs usage at the target, which is only written at chunk ends.
        let target_version = chunk_ends[truncate_index.index(chunk_ends.len())];
        let num_blocks_kept = (1..=blocks.len())
            .find(|num_blocks| num_txns_before(*num_blocks) == target_version + 1)
            .unwrap();
        AptosDB::truncate_to_version(&StorageDirPaths::from_path(tmp_dir.path()), target_version)
            .unwrap();
        let db = open_state_kv_test_db(&tmp_dir, squash, delete_hot_state_on_restart);
        prop_assert_eq!(db.expect_synced_version(), target_version);
        commit_blocks(
            &db,
            &blocks[num_blocks_kept..],
            target_version + 1,
            blocks_per_chunk,
        );
        check_state_reads(&db, &txns, &keys, &block_starts, 0);

        let prune_version = prune_index.index(txns.len()) as Version;
        prune_state_kv_test_db(&db, prune_version);
        check_state_reads(&db, &txns, &keys, &block_starts, prune_version);
    }

    #[test]
    fn test_state_kv_contents(
        blocks in arb_state_kv_blocks(),
        blocks_per_chunk in 2..=3usize,
    ) {
        let (_keys, blocks) = state_kv_blocks(blocks);
        let txns = blocks.concat();
        for squash in [false, true] {
            let expected = expected_state_kv(&txns, squash);
            // Rows and stale indices don't depend on how blocks are grouped into chunks.
            for blocks_per_chunk in [1, blocks_per_chunk] {
                let tmp_dir = TempPath::new();
                let db = open_state_kv_test_db(&tmp_dir, squash, /*delete_hot_state_on_restart=*/ true);
                commit_blocks(&db, &blocks, 0, blocks_per_chunk);
                prop_assert_eq!(&state_kv_contents(&db), &expected);
            }

            // Restore's KV replay writes the same.
            let tmp_dir = TempPath::new();
            let db = Arc::new(
                AptosDB::open_kv_only(
                    StorageDirPaths::from_path(tmp_dir.path()),
                    /*readonly=*/ false,
                    NO_OP_STORAGE_PRUNER_CONFIG,
                    RocksdbConfigs {
                        squash_state_kv_writes_per_block: squash,
                        ..Default::default()
                    },
                    BUFFERED_STATE_TARGET_ITEMS_FOR_TEST,
                    DEFAULT_MAX_NUM_NODES_PER_LRU_CACHE_SHARD,
                    None,
                )
                .unwrap(),
            );
            let restore_handler = db.get_restore_handler();
            let mut version = 0;
            for chunk in blocks.chunks(blocks_per_chunk) {
                let chunk = chunk.concat();
                restore_handler
                    .save_transactions_and_replay_kv(
                        version,
                        &chunk.iter().map(|txn| txn.transaction().clone()).collect::<Vec<_>>(),
                        &vec![PersistedAuxiliaryInfo::None; chunk.len()],
                        &chunk
                            .iter()
                            .map(|txn| txn.transaction_info().clone())
                            .collect::<Vec<_>>(),
                        &chunk.iter().map(|txn| txn.events().to_vec()).collect::<Vec<_>>(),
                        chunk.iter().map(|txn| txn.write_set().clone()).collect(),
                    )
                    .unwrap();
                version += chunk.len() as Version;
            }
            prop_assert_eq!(&state_kv_contents(&db), &expected);
        }
    }

    #[test]
    fn test_hot_state_kv_contents(
        blocks in arb_state_kv_blocks(),
        make_hot in vec(0..8u8, 8),
        blocks_per_chunk in 2..=3usize,
    ) {
        let (keys, mut blocks) = state_kv_blocks(blocks);
        add_block_end_promotions(&mut blocks, &keys, make_hot);

        // Rows and stale indices don't depend on how blocks are grouped into chunks.
        let [expected, actual] = [1, blocks_per_chunk].map(|blocks_per_chunk| {
            let tmp_dir = TempPath::new();
            let db = open_state_kv_test_db(
                &tmp_dir,
                /*squash_state_kv_writes_per_block=*/ false,
                /*delete_hot_state_on_restart=*/ false,
            );
            commit_blocks(&db, &blocks, 0, blocks_per_chunk);
            kv_contents::<HotStateValueByKeyHashSchema>(&db.hot_state_kv_db)
        });
        prop_assert_eq!(actual, expected);
    }
}

#[test]
fn test_hot_state_kv_supersedes_cold() {
    let tmp_dir = TempPath::new();
    let db = open_state_kv_test_db(
        &tmp_dir, /*squash_state_kv_writes_per_block=*/ false,
        /*delete_hot_state_on_restart=*/ false,
    );
    let key = StateKey::raw(b"key");
    let value = |byte| StateValue::from(vec![byte]);
    // Blocks `[0]`, `[1, 2]` and `[3, 4, 5]`, writing at 0 and 1 and deleting at 3.
    let txns: Vec<_> = (0..6)
        .map(|version| {
            let write_set = WriteSet::new_for_test(match version {
                0 => Some((key.clone(), Some(value(0)))),
                1 => Some((key.clone(), Some(value(1)))),
                3 => Some((key.clone(), None)),
                _ => None,
            });
            txn_to_commit(write_set, [0, 2, 5].contains(&version))
        })
        .collect();
    db.save_transactions_for_test(&txns, 0, None, true).unwrap();

    // Leave cold behind at the write at 0, as deferring the later writes would.
    let cold_shard = db.state_kv_db.db_shard(key.get_shard_id());
    for version in [1, 3] {
        cold_shard
            .delete::<StateValueByKeyHashSchema>(&(key.hash(), version))
            .unwrap();
    }

    for (version, expected) in [
        (0, Some((0, value(0)))),
        (1, Some((1, value(1)))),
        (2, Some((1, value(1)))),
        (3, None),
        (4, None),
        (5, None),
    ] {
        assert_eq!(
            db.get_state_value_with_version_by_version(&key, version)
                .unwrap(),
            expected,
            "at version {version}",
        );
        if txns[version as usize].has_state_checkpoint_hash() {
            assert_eq!(
                db.get_state_value_with_version_at_checkpoint(&key, version)
                    .unwrap(),
                expected,
                "at block end {version}",
            );
            assert_eq!(
                db.get_cold_state_value_with_version_at_checkpoint(&key, version)
                    .unwrap(),
                Some((0, value(0))),
                "at block end {version}",
            );
        }
    }
}

pub fn test_state_merkle_pruning_impl(
    input: Vec<(Vec<TransactionToCommit>, LedgerInfoWithSignatures)>,
) {
    // set up DB with state prune window 5 and epoch ending state prune window 10
    let tmp_dir = TempPath::new();
    let db = AptosDB::open(
        StorageDirPaths::from_path(tmp_dir),
        /*readonly=*/ false,
        PrunerConfig {
            ledger_pruner_config: LedgerPrunerConfig {
                enable: true,
                prune_window: 10,
                batch_size: 1,
                user_pruning_window_offset: 0,
            },
            state_merkle_pruner_config: StateMerklePrunerConfig {
                enable: true,
                prune_window: 5,
                batch_size: 1,
            },
            epoch_snapshot_pruner_config: EpochSnapshotPrunerConfig {
                enable: true,
                prune_window: 10,
                batch_size: 1,
            },
            ..Default::default()
        },
        RocksdbConfigs::default(),
        BUFFERED_STATE_TARGET_ITEMS_FOR_TEST,
        DEFAULT_MAX_NUM_NODES_PER_LRU_CACHE_SHARD,
        None,
        HotStateConfig::default(),
    )
    .unwrap();

    // augment DB in blocks
    let mut next_ver: Version = 0;
    let mut snapshot_versions = vec![];
    for (txns_to_commit, ledger_info_with_sigs) in input.iter() {
        db.save_transactions_for_test(
            txns_to_commit,
            next_ver, /* first_version */
            Some(ledger_info_with_sigs),
            true, /* sync_commit */
        )
        .unwrap();

        next_ver += txns_to_commit.len() as u64;

        let last_version = next_ver - 1;
        let is_epoch_ending = ledger_info_with_sigs.ledger_info().ends_epoch();
        snapshot_versions.push((last_version, is_epoch_ending));

        let state_merkle_min_readable = last_version.saturating_sub(5);
        let epoch_snapshot_min_readable = last_version.saturating_sub(10);
        let snapshots: Vec<_> = snapshot_versions
            .iter()
            .filter(|(v, _is_epoch_ending)| *v >= state_merkle_min_readable)
            .map(|(v, _)| *v)
            .collect();
        let epoch_snapshots: Vec<_> = snapshot_versions
            .iter()
            .filter(|(v, is_epoch_ending)| *is_epoch_ending && *v >= epoch_snapshot_min_readable)
            .map(|(v, _)| *v)
            .collect();

        // Prune till the oldest snapshot readable.
        let pruner = &db.state_store.state_db.state_pruner.state_merkle_pruner;
        let epoch_snapshot_pruner = &db.state_store.state_db.state_pruner.epoch_snapshot_pruner;
        pruner.set_worker_target_version(*snapshots.first().unwrap());
        epoch_snapshot_pruner.set_worker_target_version(std::cmp::min(
            *snapshots.first().unwrap(),
            *epoch_snapshots.first().unwrap_or(&Version::MAX),
        ));
        pruner.wait_for_pruner().unwrap();
        epoch_snapshot_pruner.wait_for_pruner().unwrap();

        // Check strictly that all trees in the window accessible and all those nodes not needed
        // must be gone.
        let non_pruned_versions: HashSet<_> =
            snapshots.into_iter().chain(epoch_snapshots).collect();

        let expected_nodes: HashSet<_> = non_pruned_versions
            .iter()
            .flat_map(|v| db.state_store.get_all_jmt_nodes_referenced(*v).unwrap())
            .collect();
        let all_nodes: HashSet<_> = db
            .state_store
            .get_all_jmt_nodes()
            .unwrap()
            .into_iter()
            .collect();

        assert_eq!(expected_nodes, all_nodes);
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(10))]

    #[test]
    #[ignore]
    // TODO(grao): Fix this.
    fn test_state_merkle_pruning(input in arb_blocks_to_commit()) {
        aptos_logger::Logger::new().init();
        test_state_merkle_pruning_impl(input);
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(5))]

    #[test]
    fn test_truncation(input in arb_blocks_to_commit_with_params(
        500, /* num_accounts — large pool so new key creations continue past target_version */
        2,   /* max_user_txns_per_block */
        80,  /* min_blocks */
        120, /* max_blocks */
        true, /* make_hot_in_epilogue */
    )) {
        aptos_logger::Logger::new().init();
        let tmp_dir = TempPath::new();

        let db = open_db_with_persistent_hot_state(&tmp_dir);
        let mut block_ends = Vec::new();
        let mut version = 0;
        for (txns_to_commit, ledger_info_with_sigs) in input.iter() {
            db.save_transactions_for_test(
                txns_to_commit,
                version,
                Some(ledger_info_with_sigs),
                true,
            )
            .unwrap();
            version += txns_to_commit.len() as u64;
            block_ends.push(version - 1);
        }

        let db_version = db.expect_synced_version();
        prop_assert_eq!(db_version, version - 1);

        drop(db);

        // The DB can't be reopened in the middle of a block.
        let mut target_version = *block_ends
            .iter()
            .rev()
            .find(|v| **v <= db_version - 70)
            .unwrap();

        let db_dir = StorageDirPaths::from_path(tmp_dir.path());
        AptosDB::truncate_to_version(&db_dir, target_version).unwrap();

        let db = open_db_with_persistent_hot_state(&tmp_dir);
        let db_version = db.expect_synced_version();
        prop_assert!(db_version <= target_version);
        target_version = db_version;

        let txn_list_with_proof = db
            .get_transactions(0, db_version + 1, db_version, true)
            .unwrap()
            .into_parts()
            .0;
        prop_assert_eq!(txn_list_with_proof.transactions.len() as u64, db_version + 1);
        prop_assert_eq!(
            txn_list_with_proof.clone().events.unwrap().len() as u64,
            db_version + 1,
        );
        prop_assert_eq!(
            txn_list_with_proof.get_first_transaction_version(),
            Some(0),
        );

        let state_checkpoint_version =
            db.get_latest_state_checkpoint_version().unwrap().unwrap();
        let state_leaf_count =
            db.get_state_item_count(state_checkpoint_version, StateKind::MainState).unwrap();
        let state_value_chunk_with_proof = db
            .get_state_value_chunk_with_proof(
                state_checkpoint_version,
                0,
                state_leaf_count,
                StateKind::MainState,
            )
            .unwrap();
        prop_assert_eq!(state_value_chunk_with_proof.first_index, 0);
        prop_assert_eq!(
            state_value_chunk_with_proof.last_index as usize,
            state_leaf_count - 1,
        );
        prop_assert_eq!(
            state_value_chunk_with_proof.raw_values.len(),
            state_leaf_count,
        );
        prop_assert!(state_value_chunk_with_proof.is_last_chunk());

        // Hot state must end up the same as in a DB that never went past `target_version`.
        let ref_dir = TempPath::new();
        let ref_db = open_db_with_persistent_hot_state(&ref_dir);
        let mut version = 0;
        for (txns_to_commit, ledger_info_with_sigs) in input.iter() {
            let num_txns =
                std::cmp::min(txns_to_commit.len(), (target_version + 1 - version) as usize);
            if num_txns == 0 {
                break;
            }
            ref_db
                .save_transactions_for_test(
                    &txns_to_commit[..num_txns],
                    version,
                    (num_txns == txns_to_commit.len()).then_some(ledger_info_with_sigs),
                    true,
                )
                .unwrap();
            version += num_txns as Version;
        }
        let hot_root_hashes = |db: &AptosDB| {
            let live = db.state_store.live().unwrap();
            let state = live.current_state_locked();
            let s = state.last_checkpoint();
            (s.version(), s.summary().hot_root_hash().unwrap())
        };
        prop_assert_eq!(hot_root_hashes(&db), hot_root_hashes(&ref_db));

        drop(db);
        drop(ref_db);

        // Open raw DBs to verify all column families are properly truncated.
        let (ledger_db, hot_state_merkle_db, state_merkle_db, hot_state_kv_db, state_kv_db) =
            AptosDB::open_dbs(
                &db_dir,
                RocksdbConfigs::default(),
                None,
                None,
                /*readonly=*/ false,
                /*max_num_nodes_per_lru_cache_shard=*/ 0,
                HotStateConfig {
                    delete_on_restart: false,
                    ..HotStateConfig::default()
                },
            )
            .unwrap();

        let ledger_metadata_db = ledger_db.metadata_db_arc();

        let num_frozen_nodes = num_frozen_nodes_in_accumulator(target_version + 1);
        let mut iter = ledger_db
            .transaction_accumulator_db_raw()
            .iter::<TransactionAccumulatorSchema>()
            .unwrap();
        iter.seek_to_last();
        let position = iter.next().transpose().unwrap().unwrap().0;
        prop_assert_eq!(position.to_postorder_index() + 1, num_frozen_nodes);

        let mut iter = ledger_db
            .transaction_info_db_raw()
            .iter::<TransactionInfoSchema>()
            .unwrap();
        iter.seek_to_last();
        prop_assert_eq!(
            iter.next().transpose().unwrap().unwrap().0,
            target_version,
        );

        let mut iter = ledger_db
            .transaction_db_raw()
            .iter::<TransactionSchema>()
            .unwrap();
        iter.seek_to_last();
        prop_assert_eq!(
            iter.next().transpose().unwrap().unwrap().0,
            target_version,
        );

        let mut iter = ledger_metadata_db.iter::<VersionDataSchema>().unwrap();
        iter.seek_to_last();
        prop_assert!(
            iter.next().transpose().unwrap().unwrap().0 <= target_version
        );

        let mut iter = ledger_db
            .write_set_db_raw()
            .iter::<WriteSetSchema>()
            .unwrap();
        iter.seek_to_last();
        prop_assert_eq!(
            iter.next().transpose().unwrap().unwrap().0,
            target_version,
        );

        let mut iter = ledger_metadata_db
            .iter::<EpochByVersionSchema>()
            .unwrap();
        iter.seek_to_last();
        let (version, epoch) = iter.next().transpose().unwrap().unwrap();
        prop_assert!(version <= target_version);

        let mut iter = ledger_metadata_db.iter::<LedgerInfoSchema>().unwrap();
        iter.seek_to_last();
        prop_assert_eq!(iter.next().transpose().unwrap().unwrap().0, epoch);

        {
            let mut iter = state_kv_db
                .metadata_db()
                .iter::<StateValueByKeyHashSchema>()
                .unwrap();
            iter.seek_to_first();
            for item in iter {
                let ((_, version), _) = item.unwrap();
                prop_assert!(version <= target_version);
            }

            let mut iter = state_kv_db
                .metadata_db()
                .iter::<StaleStateValueIndexByKeyHashSchema>()
                .unwrap();
            iter.seek_to_first();
            for item in iter {
                let version = item.unwrap().0.stale_since_version;
                prop_assert!(version <= target_version);
            }
        }

        for state_merkle_db in [&state_merkle_db, &hot_state_merkle_db] {
            let mut iter = state_merkle_db
                .metadata_db()
                .iter::<StaleNodeIndexSchema>()
                .unwrap();
            iter.seek_to_first();
            for item in iter {
                let version = item.unwrap().0.stale_since_version;
                prop_assert!(version <= target_version);
            }

            let mut iter = state_merkle_db
                .metadata_db()
                .iter::<StaleNodeIndexCrossEpochSchema>()
                .unwrap();
            iter.seek_to_first();
            for item in iter {
                let version = item.unwrap().0.stale_since_version;
                prop_assert!(version <= target_version);
            }

            let mut iter = state_merkle_db
                .metadata_db()
                .iter::<JellyfishMerkleNodeSchema>()
                .unwrap();
            iter.seek_to_first();
            for item in iter {
                let version = item.unwrap().0.version();
                prop_assert!(version <= target_version);
            }
        }

        {
            for i in 0..NUM_STATE_SHARDS {
                let mut kv_shard_iter = state_kv_db
                    .db_shard(i)
                    .iter::<StateValueByKeyHashSchema>()
                    .unwrap();
                kv_shard_iter.seek_to_first();
                for item in kv_shard_iter {
                    let ((_, version), _) = item.unwrap();
                    prop_assert!(version <= target_version);
                }

                let value_index_shard_iter = state_kv_db
                    .db_shard(i)
                    .iter::<StaleStateValueIndexByKeyHashSchema>()
                    .unwrap();
                for item in value_index_shard_iter {
                    let version = item.unwrap().0.stale_since_version;
                    prop_assert!(version <= target_version);
                }

                let mut hot_kv_shard_iter = hot_state_kv_db
                    .db_shard(i)
                    .iter::<HotStateValueByKeyHashSchema>()
                    .unwrap();
                hot_kv_shard_iter.seek_to_first();
                for item in hot_kv_shard_iter {
                    let ((_, hot_since_version), _) = item.unwrap();
                    prop_assert!(hot_since_version <= target_version);
                }

                let mut hot_value_index_shard_iter = hot_state_kv_db
                    .db_shard(i)
                    .iter::<StaleStateValueIndexByKeyHashSchema>()
                    .unwrap();
                hot_value_index_shard_iter.seek_to_first();
                for item in hot_value_index_shard_iter {
                    let version = item.unwrap().0.stale_since_version;
                    prop_assert!(version <= target_version);
                }

                for state_merkle_db in [&state_merkle_db, &hot_state_merkle_db] {
                    let mut stale_node_ind_iter = state_merkle_db
                        .db_shard(i)
                        .iter::<StaleNodeIndexSchema>()
                        .unwrap();
                    stale_node_ind_iter.seek_to_first();
                    for item in stale_node_ind_iter {
                        let version = item.unwrap().0.stale_since_version;
                        prop_assert!(version <= target_version);
                    }

                    let mut jelly_iter = state_merkle_db
                        .db_shard(i)
                        .iter::<JellyfishMerkleNodeSchema>()
                        .unwrap();
                    jelly_iter.seek_to_first();
                    for item in jelly_iter {
                        let version = item.unwrap().0.version();
                        prop_assert!(version <= target_version);
                    }

                    let mut cross_iter = state_merkle_db
                        .db_shard(i)
                        .iter::<StaleNodeIndexCrossEpochSchema>()
                        .unwrap();
                    cross_iter.seek_to_first();
                    for item in cross_iter {
                        let version = item.unwrap().0.stale_since_version;
                        prop_assert!(version <= target_version);
                    }
                }
            }
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(5))]

    #[test]
    fn test_truncation_deletes_hot_state_without_root(
        (input, split_at) in arb_blocks_to_commit_with_params(
            50,   /* num_accounts */
            2,    /* max_user_txns_per_block */
            4,    /* min_blocks */
            10,   /* max_blocks */
            true, /* make_hot_in_epilogue */
        ).prop_flat_map(|blocks| {
            let len = blocks.len();
            (Just(blocks), 1..len)
        }),
    ) {
        aptos_logger::Logger::new().init();
        let tmp_dir = TempPath::new();
        let open_db = || {
            AptosDB::new_for_test_with_sharding(&tmp_dir, DEFAULT_MAX_NUM_NODES_PER_LRU_CACHE_SHARD)
        };

        // Reopening deletes hot state, so its history starts at or after the end of the first
        // block, which is the truncation target.
        let mut version = 0;
        for blocks in input.chunks(split_at) {
            let db = open_db();
            for (txns_to_commit, ledger_info_with_sigs) in blocks {
                db.save_transactions_for_test(
                    txns_to_commit,
                    version,
                    Some(ledger_info_with_sigs),
                    true,
                )
                .unwrap();
                version += txns_to_commit.len() as Version;
            }
        }

        let target_version = input[0].0.len() as Version - 1;
        AptosDB::truncate_to_version(&StorageDirPaths::from_path(tmp_dir.path()), target_version)
            .unwrap();

        prop_assert_eq!(
            open_db_with_persistent_hot_state(&tmp_dir).expect_synced_version(),
            target_version
        );
        prop_assert_eq!(open_db().expect_synced_version(), target_version);
    }

    #[test]
    fn test_persistent_hot_state_after_wipe_without_commit(
        input in arb_blocks_to_commit_with_params(
            50,   /* num_accounts */
            2,    /* max_user_txns_per_block */
            1,    /* min_blocks */
            5,    /* max_blocks */
            true, /* make_hot_in_epilogue */
        ),
    ) {
        let tmp_dir = TempPath::new();
        let open_db = || {
            AptosDB::new_for_test_with_sharding(&tmp_dir, DEFAULT_MAX_NUM_NODES_PER_LRU_CACHE_SHARD)
        };

        let db = open_db();
        let mut version = 0;
        for (txns_to_commit, ledger_info_with_sigs) in &input {
            db.save_transactions_for_test(
                txns_to_commit,
                version,
                Some(ledger_info_with_sigs),
                true,
            )
            .unwrap();
            version += txns_to_commit.len() as Version;
        }
        drop(db);
        // Wipes hot state, with no commit before the next restart.
        drop(open_db());

        prop_assert_eq!(
            open_db_with_persistent_hot_state(&tmp_dir).expect_synced_version(),
            version - 1
        );
    }
}

fn open_db_with_persistent_hot_state(db_dir: &TempPath) -> AptosDB {
    AptosDB::open(
        StorageDirPaths::from_path(db_dir.path()),
        /*readonly=*/ false,
        NO_OP_STORAGE_PRUNER_CONFIG,
        RocksdbConfigs::default(),
        BUFFERED_STATE_TARGET_ITEMS_FOR_TEST,
        DEFAULT_MAX_NUM_NODES_PER_LRU_CACHE_SHARD,
        None,
        HotStateConfig {
            delete_on_restart: false,
            ..HotStateConfig::default()
        },
    )
    .unwrap()
}

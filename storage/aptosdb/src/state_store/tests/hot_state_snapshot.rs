// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Tests for the hot state snapshot APIs used by fast sync to serve and restore hot state.

use crate::{
    db::test_helper::arb_blocks_to_commit_with_params,
    get_restore_handler::GetRestoreHandler,
    pruner::PrunerManager,
    schema::{
        db_metadata::{DbMetadataKey, DbMetadataSchema},
        hot_state_value_by_key_hash::HotStateEntry,
        state_value_by_key_hash::StateValueByKeyHashSchema,
    },
    state_restore::StateSnapshotRestoreMode,
    state_store::StateStore,
    utils::truncation_helper::get_state_kv_commit_progress,
    AptosDB,
};
use aptos_config::config::{
    HotStateConfig, RocksdbConfigs, StorageDirPaths, BUFFERED_STATE_TARGET_ITEMS_FOR_TEST,
    DEFAULT_MAX_NUM_NODES_PER_LRU_CACHE_SHARD, NO_OP_STORAGE_PRUNER_CONFIG,
};
use aptos_crypto::{
    hash::{CryptoHash, SPARSE_MERKLE_PLACEHOLDER_HASH},
    HashValue,
};
use aptos_jellyfish_merkle::{
    mock_tree_store::MockTreeStore, restore::JellyfishMerkleRestore, JellyfishMerkleTree,
};
use aptos_schemadb::batch::{SchemaBatch, WriteBatch};
use aptos_storage_interface::{
    DbReader, DbWriter, Result as DbResult, StateKind, StateSnapshotReceiver,
};
use aptos_temppath::TempPath;
use aptos_types::{
    aggregate_signature::AggregateSignature,
    block_info::BlockInfo,
    ledger_info::{LedgerInfo, LedgerInfoWithSignatures},
    on_chain_config::{HotStateConfigV1, OnChainHotStateConfig},
    state_store::{
        hot_state::{HotStateValue, HotStateValueChunkWithProof},
        state_key::StateKey,
        state_value::StateValue,
        NUM_STATE_SHARDS,
    },
    transaction::{
        BlockEndInfo, ExecutionStatus, Transaction, TransactionAuxiliaryData, TransactionInfo,
        TransactionToCommit, Version,
    },
    write_set::WriteSet,
};
use proptest::prelude::*;
use std::{
    collections::{BTreeMap, HashMap},
    sync::Arc,
    time::{Duration, Instant},
};

fn key(seed: &str) -> StateKey {
    StateKey::raw(seed.as_bytes())
}

fn val(seed: &[u8]) -> StateValue {
    StateValue::new_legacy(seed.to_vec().into())
}

/// Builds the block-epilogue transaction that ends a block, carrying `writes` in its write set.
/// A block epilogue is a state checkpoint, so committing it persists a hot state Merkle snapshot
/// at its version.
fn block_epilogue_txn(writes: Vec<(StateKey, Option<StateValue>)>) -> TransactionToCommit {
    // `Some(..)` state checkpoint hash is what marks the version as a checkpoint; the hash values
    // are irrelevant to the hot state reads under test. `None` auxiliary info hash keeps the
    // commit path from resolving per-transaction auxiliary info.
    let txn_info = TransactionInfo::builder_v0()
        .transaction_hash(HashValue::random())
        .state_change_hash(HashValue::random())
        .event_root_hash(HashValue::random())
        .state_checkpoint_hash(HashValue::random())
        .gas_used(0)
        .status(ExecutionStatus::Success)
        .build();
    TransactionToCommit::new(
        Transaction::block_epilogue_v0(HashValue::zero(), BlockEndInfo::new_empty()),
        txn_info,
        WriteSet::new_for_test(writes),
        vec![],                              /* events */
        false,                               /* is_reconfig */
        TransactionAuxiliaryData::default(), /* transaction_auxiliary_data */
    )
}

/// Builds an empty block epilogue whose `TransactionInfo` commits `hot_root`, to serve as a fast
/// sync target.
fn fast_sync_target_txn(hot_root: Option<HashValue>) -> TransactionToCommit {
    let mut txn = block_epilogue_txn(vec![]);
    txn.transaction_info = TransactionInfo::builder_v1()
        .transaction_hash(HashValue::random())
        .state_change_hash(HashValue::random())
        .event_root_hash(HashValue::random())
        .state_checkpoint_hash(HashValue::random())
        .maybe_hot_state_checkpoint_hash(hot_root)
        .gas_used(0)
        .status(ExecutionStatus::Success)
        .build();
    txn
}

/// Commits each element of `blocks` as a one-transaction (block-epilogue) block and returns the
/// last synced version.
fn commit_blocks(db: &AptosDB, blocks: Vec<Vec<(StateKey, Option<StateValue>)>>) -> Version {
    let mut version = 0;
    for writes in blocks {
        db.save_transactions_for_test(&[block_epilogue_txn(writes)], version, None, true)
            .unwrap();
        version += 1;
    }
    version - 1
}

fn collect_chunk(
    db: &AptosDB,
    version: Version,
    first_index: usize,
    chunk_size: usize,
) -> Vec<(StateKey, HotStateValue)> {
    db.get_hot_state_value_chunk_iter(version, first_index, chunk_size)
        .unwrap()
        .collect::<DbResult<Vec<_>>>()
        .unwrap()
}

/// Walks the whole hot state at `version` by repeatedly fetching `chunk_size` items at a time,
/// advancing the start index past what each call returned.
fn collect_paged(
    db: &AptosDB,
    version: Version,
    chunk_size: usize,
) -> Vec<(StateKey, HotStateValue)> {
    let mut out = vec![];
    loop {
        let chunk = collect_chunk(db, version, out.len(), chunk_size);
        if chunk.is_empty() {
            break;
        }
        out.extend(chunk);
    }
    out
}

/// Walks the whole hot state at `version`: read up to `chunk_size` leaves with the iterator, then
/// wrap each batch in a range proof. Returns the proof-carrying chunks in order.
fn collect_chunks_with_proof(
    db: &AptosDB,
    version: Version,
    chunk_size: usize,
) -> Vec<HotStateValueChunkWithProof> {
    let mut chunks = vec![];
    let mut first_index = 0;
    loop {
        let raw_values = collect_chunk(db, version, first_index, chunk_size);
        if raw_values.is_empty() {
            break;
        }
        let num_values = raw_values.len();
        chunks.push(
            db.get_hot_state_value_chunk_proof(version, first_index, raw_values)
                .unwrap(),
        );
        first_index += num_values;
    }
    chunks
}

fn assert_chunks_reconstruct_root(version: Version, chunks: &[HotStateValueChunkWithProof]) {
    assert!(!chunks.is_empty(), "no chunks to verify");
    // Every chunk of the same snapshot carries the same root, and only the final chunk is last.
    let root_hash = chunks[0].root_hash;
    let last = chunks.len() - 1;
    for (i, chunk) in chunks.iter().enumerate() {
        assert_eq!(chunk.root_hash, root_hash);
        assert_eq!(chunk.is_last_chunk(), i == last);
    }

    let store = Arc::new(MockTreeStore::<StateKey>::new(
        false, /* allow_overwrite */
    ));
    let mut restore = JellyfishMerkleRestore::new(
        Arc::clone(&store),
        version,
        root_hash,
        false, /* async */
    )
    .unwrap();
    for chunk in chunks {
        let leaves: Vec<_> = chunk
            .raw_values
            .iter()
            .map(|(k, hsv)| (k, hsv.hash()))
            .collect();
        restore.add_chunk_impl(leaves, chunk.proof.clone()).unwrap();
    }
    restore.finish_impl().unwrap();

    let restored_root = JellyfishMerkleTree::new(store.as_ref())
        .get_root_hash(version)
        .unwrap();
    assert_eq!(restored_root, root_hash);
}

fn assert_chunks_match_full(
    chunks: &[HotStateValueChunkWithProof],
    full: &[(StateKey, HotStateValue)],
) {
    let mut next_index = 0;
    for chunk in chunks {
        assert!(
            !chunk.raw_values.is_empty(),
            "chunk at index {next_index} is empty"
        );

        let first_index = next_index;
        let last_index = first_index + chunk.raw_values.len() - 1;
        assert!(
            last_index < full.len(),
            "chunk range {first_index}..={last_index} exceeds full length {}",
            full.len()
        );
        assert_eq!(chunk.first_index as usize, first_index);
        assert_eq!(chunk.last_index as usize, last_index);
        assert_eq!(chunk.first_key, chunk.raw_values.first().unwrap().0.hash());
        assert_eq!(chunk.last_key, chunk.raw_values.last().unwrap().0.hash());
        assert_eq!(chunk.raw_values, full[first_index..=last_index]);

        next_index += chunk.raw_values.len();
    }
    assert_eq!(next_index, full.len());
}

#[test]
fn test_hot_state_chunk_iter_basic() {
    let tmp = TempPath::new();
    let db = AptosDB::new_for_test(&tmp);

    // v0: write a, b. v1: delete a, re-write b, write c.
    let last = commit_blocks(&db, vec![
        vec![(key("a"), Some(val(b"a0"))), (key("b"), Some(val(b"b0")))],
        vec![
            (key("a"), None),
            (key("b"), Some(val(b"b1"))),
            (key("c"), Some(val(b"c1"))),
        ],
    ]);
    assert_eq!(last, 1);

    // All three keys are hot: `a` vacant (deleted), `b`/`c` occupied with their latest values.
    assert_eq!(db.get_hot_state_item_count(last).unwrap(), 3);

    let items = collect_chunk(&db, last, 0, usize::MAX);
    let by_key: BTreeMap<_, _> = items.iter().cloned().collect();

    assert_eq!(by_key[&key("a")].value_opt(), None);
    assert_eq!(by_key[&key("a")].hot_since_version(), 1);
    assert_eq!(by_key[&key("b")].value_opt(), Some(&val(b"b1")));
    assert_eq!(by_key[&key("b")].hot_since_version(), 1);
    assert_eq!(by_key[&key("c")].value_opt(), Some(&val(b"c1")));
    assert_eq!(by_key[&key("c")].hot_since_version(), 1);

    // Returned in strictly increasing key-hash (JMT) order.
    let hashes: Vec<_> = items.iter().map(|(k, _)| k.hash()).collect();
    assert!(hashes.windows(2).all(|w| w[0] < w[1]));
}

#[test]
fn test_hot_state_chunk_iter_pagination() {
    let tmp = TempPath::new();
    let db = AptosDB::new_for_test(&tmp);

    let writes = (0..5u8)
        .map(|i| (key(&format!("k{i}")), Some(val(&[i]))))
        .collect();
    let version = commit_blocks(&db, vec![writes]);
    let count = db.get_hot_state_item_count(version).unwrap();
    assert_eq!(count, 5);

    let full = collect_chunk(&db, version, 0, usize::MAX);
    assert_eq!(full.len(), count);

    // Any chunk size reconstructs the full, single-pass result.
    for chunk_size in [1, 2, 3, 5, 7] {
        assert_eq!(collect_paged(&db, version, chunk_size), full);
    }

    // `first_index` offsets into the result; at/after the end it yields nothing.
    assert_eq!(
        collect_chunk(&db, version, 2, usize::MAX),
        full[2..].to_vec()
    );
    assert_eq!(collect_chunk(&db, version, count, usize::MAX), vec![]);
    assert_eq!(collect_chunk(&db, version, count + 1, usize::MAX), vec![]);
    // A zero-sized chunk yields nothing.
    assert_eq!(collect_chunk(&db, version, 0, 0), vec![]);
}

#[test]
fn test_hot_state_empty() {
    let tmp = TempPath::new();
    let db = AptosDB::new_for_test(&tmp);

    // A checkpoint that writes nothing leaves the hot state empty.
    let version = commit_blocks(&db, vec![vec![]]);
    assert_eq!(db.get_hot_state_item_count(version).unwrap(), 0);
    assert_eq!(collect_chunk(&db, version, 0, usize::MAX), vec![]);
    assert_eq!(collect_chunk(&db, version, 5, usize::MAX), vec![]);
}

#[test]
fn test_hot_state_drain_across_restart() {
    let tmp = TempPath::new();
    {
        let db = open_persistent_hot_state_db(&tmp);
        let config_key = StateKey::on_chain_config::<OnChainHotStateConfig>().unwrap();
        let writes = (0..)
            .map(|i| key(&format!("k{i}")))
            .filter(|k| k.get_shard_id() == config_key.get_shard_id())
            .take(300)
            .map(|k| (k, Some(val(b"v"))))
            .collect();
        let config = OnChainHotStateConfig::V1(HotStateConfigV1 {
            max_items_per_shard: vec![0; NUM_STATE_SHARDS],
            max_bytes_per_shard: vec![u64::MAX; NUM_STATE_SHARDS],
            refresh_interval_versions: 100,
            max_promotion_bytes_per_block: 0,
            defer_cold_writes_to_eviction: false,
        });
        let bytes = bcs::to_bytes(&bcs::to_bytes(&config).unwrap()).unwrap();
        commit_blocks(&db, vec![writes, vec![(config_key, Some(val(&bytes)))]]);
        assert_eq!(db.get_hot_state_item_count(1).unwrap(), 172);
    }

    let db = open_persistent_hot_state_db(&tmp);
    // Evictions alone should trigger a snapshot at v2. Sync at v3 to wait for it.
    db.save_transactions_for_test(&[block_epilogue_txn(vec![])], 2, None, false)
        .unwrap();
    db.save_transactions_for_test(&[block_epilogue_txn(vec![])], 3, None, true)
        .unwrap();
    assert_eq!(db.get_hot_state_item_count(2).unwrap(), 44);
    assert_eq!(db.get_hot_state_item_count(3).unwrap(), 0);
}

#[test]
fn test_hot_state_chunk_iter_at_older_checkpoint() {
    let tmp = TempPath::new();
    let db = AptosDB::new_for_test(&tmp);

    // v0: write a, b. v1: delete a, write c; b is left untouched.
    commit_blocks(&db, vec![
        vec![(key("a"), Some(val(b"a0"))), (key("b"), Some(val(b"b0")))],
        vec![(key("a"), None), (key("c"), Some(val(b"c1")))],
    ]);

    // Reading the older snapshot sees the state as of v0 only.
    assert_eq!(db.get_hot_state_item_count(0).unwrap(), 2);
    let v0_full = collect_chunk(&db, 0, 0, usize::MAX);
    let at_v0: BTreeMap<_, _> = v0_full.iter().cloned().collect();
    assert_eq!(at_v0[&key("a")].value_opt(), Some(&val(b"a0")));
    assert_eq!(at_v0[&key("a")].hot_since_version(), 0);
    assert_eq!(at_v0[&key("b")].value_opt(), Some(&val(b"b0")));
    assert!(!at_v0.contains_key(&key("c")));

    let v0_chunks = collect_chunks_with_proof(&db, 0, 1);
    assert_chunks_match_full(&v0_chunks, &v0_full);
    assert_chunks_reconstruct_root(0, &v0_chunks);

    // At v1, `b` is untouched — its value and `hot_since_version` are still those from v0, even
    // though its JMT leaf now sits under a newer (v1) snapshot.
    assert_eq!(db.get_hot_state_item_count(1).unwrap(), 3);
    let at_v1: BTreeMap<_, _> = collect_chunk(&db, 1, 0, usize::MAX).into_iter().collect();
    assert_eq!(at_v1[&key("a")].value_opt(), None);
    assert_eq!(at_v1[&key("a")].hot_since_version(), 1);
    assert_eq!(at_v1[&key("b")].value_opt(), Some(&val(b"b0")));
    assert_eq!(at_v1[&key("b")].hot_since_version(), 0);
    assert_eq!(at_v1[&key("c")].value_opt(), Some(&val(b"c1")));
    assert_eq!(at_v1[&key("c")].hot_since_version(), 1);
}

#[test]
fn test_hot_state_chunk_with_proof() {
    let tmp = TempPath::new();
    let db = AptosDB::new_for_test(&tmp);

    // A mix of occupied and vacant (deleted) hot entries across two checkpoints.
    let last = commit_blocks(&db, vec![
        vec![
            (key("a"), Some(val(b"a0"))),
            (key("b"), Some(val(b"b0"))),
            (key("c"), Some(val(b"c0"))),
        ],
        vec![
            (key("a"), None), // vacant
            (key("d"), Some(val(b"d1"))),
            (key("e"), Some(val(b"e1"))),
        ],
    ]);
    let count = db.get_hot_state_item_count(last).unwrap();
    assert_eq!(count, 5); // a (vacant), b, c, d, e

    let iter_items = collect_chunk(&db, last, 0, usize::MAX);

    // A single full chunk: its index/key range and values line up with the iterator output, and it
    // is the last chunk.
    let full = db
        .get_hot_state_value_chunk_proof(last, 0, iter_items.clone())
        .unwrap();
    assert_eq!(full.first_index, 0);
    assert_eq!(full.last_index as usize, count - 1);
    assert_eq!(full.first_key, iter_items.first().unwrap().0.hash());
    assert_eq!(full.last_key, iter_items.last().unwrap().0.hash());
    assert_eq!(full.raw_values, iter_items);
    assert!(full.is_last_chunk());
    assert_chunks_reconstruct_root(last, &[full]);

    // Paginated at various sizes: chunk metadata lines up with the single-pass read and every
    // chunk verifies against the hot state root.
    for chunk_size in [1, 2, 3, 5] {
        let chunks = collect_chunks_with_proof(&db, last, chunk_size);
        assert_chunks_match_full(&chunks, &iter_items);
        assert_chunks_reconstruct_root(last, &chunks);
    }
}

#[test]
fn test_hot_state_chunk_proof_empty_errors() {
    let tmp = TempPath::new();
    let db = AptosDB::new_for_test(&tmp);
    let version = commit_blocks(&db, vec![vec![(key("a"), Some(val(b"a0")))]]);

    // An empty chunk has no rightmost key to anchor a range proof on.
    let err = db
        .get_hot_state_value_chunk_proof(version, 0, vec![])
        .unwrap_err();
    assert!(
        err.to_string().contains("empty"),
        "expected an empty-chunk error, got: {err}"
    );
}

/// The hot state expected at the latest checkpoint: every key ever written, keyed by key hash,
/// carrying its latest value (vacant if last written as a deletion) and the version it was last
/// written at (its `hot_since_version`). Mirrors that any write makes a key hot.
fn expected_hot_state(
    blocks: &[(Vec<TransactionToCommit>, LedgerInfoWithSignatures)],
    up_to: Version,
) -> BTreeMap<HashValue, (StateKey, Option<StateValue>, Version)> {
    let mut expected = BTreeMap::new();
    let mut version: Version = 0;
    for (txns, _li) in blocks {
        for txn in txns {
            if version <= up_to {
                for (state_key, state_value) in txn.write_set().state_update_refs() {
                    expected.insert(
                        state_key.hash(),
                        (state_key.clone(), state_value.cloned(), version),
                    );
                }
            }
            version += 1;
        }
    }
    expected
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(20))]

    /// Commits proptest-generated blocks through the real write path (which populates both the
    /// hot state KV DB and the hot state Merkle tree), then checks the read APIs against an
    /// independently computed model of the hot state at the latest checkpoint.
    #[test]
    fn test_hot_state_value_chunk_iter(
        blocks in arb_blocks_to_commit_with_params(
            10,    /* num_accounts */
            3,     /* max_user_txns_per_block */
            2,     /* min_blocks */
            5,     /* max_blocks */
            false, /* make_hot_in_epilogue */
        ),
        chunk_size in 1usize..=8,
    ) {
        let tmp = TempPath::new();
        let db = AptosDB::new_for_test(&tmp);

        let mut version = 0;
        for (txns, li) in &blocks {
            db.save_transactions_for_test(txns, version, Some(li), true).unwrap();
            version += txns.len() as Version;
        }

        let ckpt = db.get_latest_state_checkpoint_version().unwrap().unwrap();
        let expected = expected_hot_state(&blocks, ckpt);

        // Item count matches the model.
        prop_assert_eq!(db.get_hot_state_item_count(ckpt).unwrap(), expected.len());

        // A single full pass yields every key (in key-hash order) with the right value and
        // `hot_since_version`.
        let full = collect_chunk(&db, ckpt, 0, usize::MAX);
        prop_assert_eq!(full.len(), expected.len());
        for ((k, hsv), (key, value, ver)) in full.iter().zip(expected.values()) {
            prop_assert_eq!(k, key);
            prop_assert_eq!(hsv.value_opt(), value.as_ref());
            prop_assert_eq!(hsv.hot_since_version(), *ver);
        }

        // The proof path produces chunks whose metadata lines up with the single-pass read and
        // reconstructs the hot state Merkle root (what the receiving node verifies).
        let chunks = collect_chunks_with_proof(&db, ckpt, chunk_size);
        assert_chunks_match_full(&chunks, &full);
        if !full.is_empty() {
            assert_chunks_reconstruct_root(ckpt, &chunks);
        }

        // Paging in `chunk_size`-sized steps reconstructs the same sequence.
        prop_assert_eq!(collect_paged(&db, ckpt, chunk_size), full);

        // Reading at/after the end yields nothing.
        prop_assert!(collect_chunk(&db, ckpt, expected.len(), usize::MAX).is_empty());
    }
}

/// Opens a DB that keeps hot state across restarts, as a fast-syncing node must.
fn open_persistent_hot_state_db(path: &TempPath) -> AptosDB {
    AptosDB::open(
        StorageDirPaths::from_path(path.path()),
        false, /* readonly */
        NO_OP_STORAGE_PRUNER_CONFIG,
        RocksdbConfigs::default(),
        BUFFERED_STATE_TARGET_ITEMS_FOR_TEST,
        DEFAULT_MAX_NUM_NODES_PER_LRU_CACHE_SHARD,
        None, /* internal_indexer_db */
        HotStateConfig {
            delete_on_restart: false,
            ..HotStateConfig::default()
        },
    )
    .unwrap()
}

/// Restores cold state so reload can discover the snapshot version.
fn restore_cold_state(src: &AptosDB, dst: &AptosDB, version: Version) {
    let root_hash = src.state_store.get_root_hash(version).unwrap();
    let num_items = src
        .get_state_item_count(version, StateKind::MainState)
        .unwrap();
    let mut receiver = dst
        .get_state_snapshot_receiver(version, root_hash, StateKind::MainState)
        .unwrap();
    let mut first_index = 0;
    while first_index < num_items {
        let chunk = src
            .get_state_value_chunk_with_proof(version, first_index, 2, StateKind::MainState)
            .unwrap();
        first_index += chunk.raw_values.len();
        receiver.add_chunk(chunk.raw_values, chunk.proof).unwrap();
    }
    receiver.finish_box().unwrap();
}

/// Finalizes fast syncing `dst` to `src` at `version`.
fn finalize_fast_sync(src: &AptosDB, dst: &AptosDB, version: Version) {
    let ledger_info = LedgerInfoWithSignatures::new(
        LedgerInfo::new(
            BlockInfo::new(
                0,
                0,
                HashValue::zero(),
                src.get_accumulator_root_hash(version).unwrap(),
                version,
                0,
                None,
            ),
            HashValue::zero(),
        ),
        AggregateSignature::empty(),
    );
    dst.finalize_state_snapshot(
        version,
        src.get_transaction_outputs(version, 1, version).unwrap(),
        &[ledger_info],
    )
    .unwrap();
}

#[test]
fn test_hot_state_restore() {
    let tmp_src = TempPath::new();
    let src = AptosDB::new_for_test(&tmp_src);
    // Spread `hot_since_version` across checkpoints, refresh a key and leave a vacancy.
    let version = commit_blocks(&src, vec![
        vec![(key("a"), Some(val(b"a0"))), (key("b"), Some(val(b"b0")))],
        vec![(key("c"), Some(val(b"c1"))), (key("a"), Some(val(b"a1")))],
        vec![(key("d"), Some(val(b"d2"))), (key("b"), None)],
        vec![(key("e"), Some(val(b"e3")))],
    ]);
    // Fast sync restores a hot state snapshot only for a target that commits its root. The empty
    // target block leaves the hot state unchanged.
    let root_hash = src
        .state_store
        .hot_state_merkle_db
        .get_root_hash(version)
        .unwrap();
    let version = version + 1;
    src.save_transactions_for_test(
        &[fast_sync_target_txn(Some(root_hash))],
        version,
        None,
        true,
    )
    .unwrap();
    let expected = collect_paged(&src, version, usize::MAX);
    assert!(!expected.is_empty());
    let chunks = collect_chunks_with_proof(&src, version, 2);
    assert_eq!(chunks[0].root_hash, root_hash);

    let tmp_dst = TempPath::new();
    let dst = open_persistent_hot_state_db(&tmp_dst);
    let (empty_view, empty_state) = dst.get_persisted_state().unwrap();
    restore_cold_state(&src, &dst, version);
    let mut receiver = dst
        .get_hot_state_snapshot_receiver(version, root_hash)
        .unwrap();
    for chunk in &chunks {
        receiver
            .add_chunk(chunk.raw_values.clone(), chunk.proof.clone())
            .unwrap();
    }
    receiver.finish_box().unwrap();
    finalize_fast_sync(&src, &dst, version);
    assert_eq!(
        dst.get_state_storage_usage(Some(version)).unwrap(),
        src.get_state_storage_usage(Some(version)).unwrap()
    );

    let pruners = &dst.state_store.state_pruner;
    assert_eq!(
        pruners.hot_state_merkle_pruner.get_min_readable_version(),
        version
    );
    assert_eq!(
        pruners.hot_epoch_snapshot_pruner.get_min_readable_version(),
        version
    );
    assert_eq!(
        pruners.hot_state_kv_pruner.get_min_readable_version(),
        version
    );
    assert_eq!(empty_state.version(), None);
    for (key, _) in &expected {
        assert!(empty_view.get_state_slot(key.crypto_hash_ref()).is_none());
    }

    // The restored DB serves the same snapshot.
    assert_eq!(
        dst.get_hot_state_item_count(version).unwrap(),
        expected.len()
    );
    assert_eq!(collect_paged(&dst, version, 3), expected);
    assert_eq!(
        dst.state_store
            .hot_state_merkle_db
            .get_root_hash(version)
            .unwrap(),
        root_hash
    );

    // Finalization must activate the restored hot state before returning.
    assert_hot_state_activated(&dst, &expected, root_hash);

    // Retain a base view across a reload and subsequent writes.
    let (restored_view, restored_state) = dst.get_persisted_state().unwrap();
    dst.state_store.reload();
    assert_hot_state_activated(&dst, &expected, root_hash);

    // Retain this view to keep the next commit's delta from merging into its base.
    let (before_write_view, _) = dst.get_persisted_state().unwrap();
    let txn = block_epilogue_txn(vec![
        (key("a"), None),
        (key("b"), Some(val(b"b-new"))),
        (key("f"), Some(val(b"f-new"))),
    ]);
    src.save_transactions_for_test(std::slice::from_ref(&txn), version + 1, None, true)
        .unwrap();
    dst.save_transactions_for_test(&[txn], version + 1, None, true)
        .unwrap();
    // The snapshot commit can finish before the hot-state committer publishes its view.
    let deadline = Instant::now() + Duration::from_secs(5);
    let (delta_view, delta_state) = loop {
        let persisted = dst.get_persisted_state().unwrap();
        if persisted.1.version() == Some(version + 1) {
            break persisted;
        }
        assert!(Instant::now() < deadline, "hot state commit did not finish");
        std::thread::sleep(Duration::from_millis(1));
    };
    let expected_after_write = collect_paged(&src, version + 1, usize::MAX);
    dst.state_store.reload();

    // Updating a key outside the retained delta must preserve its fall-through reads.
    let txn = block_epilogue_txn(vec![(key("c"), Some(val(b"c-new")))]);
    src.save_transactions_for_test(std::slice::from_ref(&txn), version + 2, None, true)
        .unwrap();
    dst.save_transactions_for_test(&[txn], version + 2, None, true)
        .unwrap();
    let hot_state = dst
        .state_store
        .live()
        .unwrap()
        .persisted_state
        .get_hot_state();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let entries = hot_state.get_all_entries(key("c").get_shard_id());
        if entries
            .get(key("c").crypto_hash_ref())
            .and_then(|slot| slot.as_state_value_opt())
            == Some(&val(b"c-new"))
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "old views blocked the new base's merge"
        );
        std::thread::sleep(Duration::from_millis(1));
    }

    assert_eq!(restored_state.version(), Some(version));
    for (key, hot_value) in &expected {
        for view in [&restored_view, &before_write_view] {
            assert_eq!(
                view.get_state_slot(key.crypto_hash_ref())
                    .unwrap()
                    .as_state_value_opt(),
                hot_value.value_opt()
            );
        }
    }
    assert_eq!(delta_state.version(), Some(version + 1));
    for (key, hot_value) in &expected_after_write {
        assert_eq!(
            delta_view
                .get_state_slot(key.crypto_hash_ref())
                .unwrap()
                .as_state_value_opt(),
            hot_value.value_opt()
        );
    }

    let expected_root = src
        .state_store
        .hot_state_merkle_db
        .get_root_hash(version + 2)
        .unwrap();
    let expected_final = collect_paged(&src, version + 2, usize::MAX);
    assert_eq!(
        dst.state_store.get_root_hash(version + 2).unwrap(),
        src.state_store.get_root_hash(version + 2).unwrap()
    );
    assert_hot_state_activated(&dst, &expected_final, expected_root);
    drop(hot_state);
    drop(dst);
    let reopened = open_persistent_hot_state_db(&tmp_dst);
    assert_hot_state_activated(&reopened, &expected_final, expected_root);
}

/// A restore from backups can leave the cold values at the versions they were written at, which
/// the restored hot entries then have to point at.
#[test]
fn test_hot_state_restore_from_backup() {
    let tmp_src = TempPath::new();
    let src = AptosDB::new_for_test(&tmp_src);
    let version = commit_blocks(&src, vec![
        vec![(key("a"), Some(val(b"a0"))), (key("b"), Some(val(b"b0")))],
        vec![(key("c"), Some(val(b"c1"))), (key("b"), None)],
        vec![(key("d"), Some(val(b"d2")))],
    ]);
    let root_hash = src
        .state_store
        .hot_state_merkle_db
        .get_root_hash(version)
        .unwrap();
    let expected = collect_paged(&src, version, usize::MAX);
    let chunks = collect_chunks_with_proof(&src, version, 2);
    let restore = |dst: &Arc<AptosDB>| {
        let mut receiver = dst
            .get_restore_handler()
            .get_hot_state_restore_receiver(version, root_hash)?;
        for chunk in &chunks {
            receiver.add_chunk(chunk.raw_values.clone(), chunk.proof.clone())?;
        }
        receiver.finish()
    };

    // Without the cold values, the hot ones can't be in sync with them.
    let tmp_dst = TempPath::new();
    let dst = Arc::new(open_persistent_hot_state_db(&tmp_dst));
    restore(&dst).unwrap_err();
    drop(dst);

    let tmp_dst = TempPath::new();
    let dst = Arc::new(open_persistent_hot_state_db(&tmp_dst));
    let mut cold_versions = HashMap::new();
    let mut batches = dst.state_kv_db.new_sharded_native_batches();
    for (key, hot_value) in &expected {
        if hot_value.value_opt().is_none() {
            continue;
        }
        let (cold_version, cold_value) = src
            .state_kv_db
            .get_state_value_row_by_version(key, version)
            .unwrap()
            .unwrap();
        batches[key.get_shard_id()]
            .put::<StateValueByKeyHashSchema>(&(key.hash(), cold_version), &cold_value)
            .unwrap();
        cold_versions.insert(key.clone(), cold_version);
    }
    dst.state_kv_db.commit(version, None, batches).unwrap();
    assert!(cold_versions.values().any(|v| *v < version));

    // An interruption after one hot chunk pins the snapshot even without a main tree root.
    let handler = dst.get_restore_handler();
    let first = &chunks[0];
    handler
        .get_hot_state_restore_receiver(version, root_hash)
        .unwrap()
        .add_chunk(first.raw_values.clone(), first.proof.clone())
        .unwrap();
    assert_eq!(handler.get_restore_tree_version().unwrap(), Some(version));

    restore(&dst).unwrap();
    assert_eq!(collect_paged(&dst, version, usize::MAX), expected);
    for (key, hot_value) in &expected {
        let (hot_since_version, entry) = dst
            .hot_state_kv_db
            .get_hot_state_entry_by_version(key.hash(), version)
            .unwrap()
            .unwrap();
        assert_eq!(hot_since_version, hot_value.hot_since_version());
        match entry.unwrap() {
            HotStateEntry::Occupied {
                value,
                value_version,
                ..
            } => {
                assert_eq!(Some(&value), hot_value.value_opt());
                assert_eq!(value_version, cold_versions[key]);
            },
            HotStateEntry::Vacant { .. } => assert!(hot_value.value_opt().is_none()),
        }
    }

    // A resumed restore gets here again.
    restore(&dst).unwrap();
    assert_eq!(collect_paged(&dst, version, usize::MAX), expected);
}

/// The first hot chunk can be interrupted after writing any one shard, before recording
/// either snapshot progress or overall KV commit progress.
#[test]
fn test_hot_state_restore_pins_tree_version_from_first_shard() {
    let tmp = TempPath::new();
    let db = Arc::new(open_persistent_hot_state_db(&tmp));
    let handler = db.get_restore_handler();
    assert_eq!(handler.get_restore_tree_version().unwrap(), None);

    let version = 42;
    db.hot_state_kv_db
        .commit_single_shard(version, 7, SchemaBatch::new())
        .unwrap();
    assert_eq!(handler.get_restore_tree_version().unwrap(), Some(version));
    for mode in [
        StateSnapshotRestoreMode::Default,
        StateSnapshotRestoreMode::TreeOnly,
    ] {
        assert!(handler
            .get_state_restore_receiver(version + 1, HashValue::random(), mode)
            .is_err());
    }
}

/// A finished snapshot can be restored again after replay has moved past it.
#[test]
fn test_state_restore_reruns_after_replay() {
    let tmp = TempPath::new();
    let db = Arc::new(AptosDB::new_for_test(&tmp));
    let latest = commit_blocks(&db, vec![vec![(key("a"), Some(val(b"a0")))], vec![(
        key("b"),
        Some(val(b"b1")),
    )]]);
    let handler = db.get_restore_handler();
    assert_eq!(handler.get_restore_tree_version().unwrap(), Some(latest));

    let restore = |version, root_hash| {
        handler.get_state_restore_receiver(version, root_hash, StateSnapshotRestoreMode::Default)
    };
    for version in 0..=latest {
        restore(version, db.state_store.get_root_hash(version).unwrap()).unwrap();
    }
    assert!(restore(latest + 1, HashValue::random()).is_err());
}

#[test]
fn test_hot_state_restore_repairs_missing_commit_progress() {
    let tmp_src = TempPath::new();
    let src = AptosDB::new_for_test(&tmp_src);
    let version = commit_blocks(&src, vec![vec![], vec![(key("a"), Some(val(b"a1")))]]);
    let chunk = collect_chunks_with_proof(&src, version, usize::MAX)
        .pop()
        .unwrap();
    let tmp_dst = TempPath::new();
    let dst = Arc::new(open_persistent_hot_state_db(&tmp_dst));
    restore_cold_state(&src, &dst, version);
    let handler = dst.get_restore_handler();
    let receiver = || {
        handler
            .get_hot_state_restore_receiver(version, chunk.root_hash)
            .unwrap()
    };

    // Simulate a crash after recording the last key but before recording KV commit progress.
    receiver()
        .add_chunk(chunk.raw_values.clone(), chunk.proof.clone())
        .unwrap();
    let hot_db = &dst.hot_state_kv_db;
    hot_db
        .metadata_db()
        .delete::<DbMetadataSchema>(&DbMetadataKey::StateKvCommitProgress)
        .unwrap();
    let mut retry = receiver();
    retry.add_chunk(chunk.raw_values, chunk.proof).unwrap();
    assert_eq!(get_state_kv_commit_progress(hot_db).unwrap(), None);
    retry.finish().unwrap();
    assert_eq!(get_state_kv_commit_progress(hot_db).unwrap(), Some(version));

    // Repeating finalization after replay has advanced must preserve the newer progress.
    hot_db.write_progress(version + 1).unwrap();
    receiver().finish().unwrap();
    assert_eq!(
        get_state_kv_commit_progress(hot_db).unwrap(),
        Some(version + 1)
    );
}

/// A state snapshot without hot state leaves an empty one for later commits to build on.
#[test]
fn test_restore_handler_writes_empty_hot_state() {
    let tmp = TempPath::new();
    let db = Arc::new(open_persistent_hot_state_db(&tmp));
    let handler = db.get_restore_handler();
    let version = 5;
    handler.write_empty_hot_state(version).unwrap();
    assert_eq!(
        db.state_store
            .hot_state_merkle_db
            .get_root_hash(version)
            .unwrap(),
        *SPARSE_MERKLE_PLACEHOLDER_HASH
    );
    assert_eq!(db.get_hot_state_item_count(version).unwrap(), 0);
    let kv_commit_progress = || get_state_kv_commit_progress(&db.hot_state_kv_db).unwrap();
    assert_eq!(kv_commit_progress(), Some(version));

    // A resumed restore gets here again, after replaying past the snapshot.
    db.hot_state_kv_db.write_progress(version + 3).unwrap();
    handler.write_empty_hot_state(version).unwrap();
    assert_eq!(kv_commit_progress(), Some(version + 3));
}

#[test]
fn test_hot_state_usage_delta() {
    let cold: HashMap<_, _> = [
        (key("stale"), val(b"old")),
        (key("deleted"), val(b"gone")),
        (key("read"), val(b"read")),
    ]
    .into_iter()
    .collect();
    let hot = [
        (key("stale"), Some(val(b"newer"))),
        (key("deleted"), None),
        (key("created"), Some(val(b"c"))),
        (key("read"), Some(val(b"read"))),
        (key("absent"), None),
    ]
    .into_iter()
    .map(|(k, v)| Ok((k, HotStateValue::new(v, 0))));

    let delta = StateStore::hot_state_usage_delta(hot, |k| Ok(cold.get(k).cloned())).unwrap();

    let size = |k: &str, v: &[u8]| (key(k).size() + val(v).size()) as i64;
    assert_eq!(
        delta,
        (
            0, // "deleted" is gone and "created" is new.
            size("stale", b"newer") - size("stale", b"old") - size("deleted", b"gone")
                + size("created", b"c"),
        )
    );
}

#[test]
fn test_hot_state_restore_empty() {
    fast_sync_empty_hot_state(Some(*SPARSE_MERKLE_PLACEHOLDER_HASH));
}

/// Fast sync targets commit no hot root until `HOT_STATE_ROOT_IN_TXN_INFO` is enabled.
#[test]
fn test_hot_state_restore_without_hot_root() {
    fast_sync_empty_hot_state(None);
}

/// Fast syncs to a target with an empty hot state, whose `TransactionInfo` commits `hot_root`.
fn fast_sync_empty_hot_state(hot_root: Option<HashValue>) {
    let tmp_src = TempPath::new();
    let src = AptosDB::new_for_test(&tmp_src);
    commit_blocks(&src, vec![vec![
        (key("a"), Some(val(b"a0"))),
        (key("b"), Some(val(b"b0"))),
    ]]);
    // Reopening wipes the hot state, so the next checkpoint has an empty hot state but a non-empty
    // cold state.
    drop(src);
    let src = AptosDB::new_for_test(&tmp_src);
    let version = 1;
    src.save_transactions_for_test(&[fast_sync_target_txn(hot_root)], version, None, true)
        .unwrap();
    assert_eq!(
        src.state_store
            .hot_state_merkle_db
            .get_root_hash(version)
            .unwrap(),
        *SPARSE_MERKLE_PLACEHOLDER_HASH
    );

    // Fast sync streams no hot state values here, so it never creates a hot state receiver.
    let tmp_dst = TempPath::new();
    let dst = open_persistent_hot_state_db(&tmp_dst);
    restore_cold_state(&src, &dst, version);
    finalize_fast_sync(&src, &dst, version);
    assert_eq!(
        dst.get_state_storage_usage(Some(version)).unwrap(),
        src.get_state_storage_usage(Some(version)).unwrap()
    );
    assert_eq!(
        dst.state_store
            .hot_state_merkle_db
            .get_root_hash(version)
            .unwrap(),
        *SPARSE_MERKLE_PLACEHOLDER_HASH
    );
    assert_hot_state_activated(&dst, &[], *SPARSE_MERKLE_PLACEHOLDER_HASH);

    // A restart before the next commit reloads the empty hot state.
    drop(dst);
    let dst = open_persistent_hot_state_db(&tmp_dst);
    assert_hot_state_activated(&dst, &[], *SPARSE_MERKLE_PLACEHOLDER_HASH);

    // The next hot state commit builds on the empty root.
    let txn = block_epilogue_txn(vec![(key("c"), Some(val(b"c1")))]);
    src.save_transactions_for_test(std::slice::from_ref(&txn), version + 1, None, true)
        .unwrap();
    dst.save_transactions_for_test(&[txn], version + 1, None, true)
        .unwrap();
    assert_eq!(
        dst.state_store
            .hot_state_merkle_db
            .get_root_hash(version + 1)
            .unwrap(),
        src.state_store
            .hot_state_merkle_db
            .get_root_hash(version + 1)
            .unwrap()
    );
}

/// A restore-mode open has no in-memory state until `reload` loads the state on disk.
#[test]
fn test_restore_mode_loads_state_on_reload() {
    let tmp = TempPath::new();
    let version = commit_blocks(&AptosDB::new_for_test(&tmp), vec![
        vec![(key("a"), Some(val(b"a0")))],
        vec![(key("b"), Some(val(b"b1")))],
    ]);

    let db = AptosDB::open_kv_only(
        StorageDirPaths::from_path(tmp.path()),
        false, /* readonly */
        NO_OP_STORAGE_PRUNER_CONFIG,
        RocksdbConfigs::default(),
        BUFFERED_STATE_TARGET_ITEMS_FOR_TEST,
        DEFAULT_MAX_NUM_NODES_PER_LRU_CACHE_SHARD,
        None, /* internal_indexer_db */
    )
    .unwrap();
    assert!(db.get_persisted_state().is_err());
    assert!(db.get_pre_committed_version().is_err());

    db.state_store.reload();
    assert_eq!(db.get_pre_committed_version().unwrap(), Some(version));
    assert_eq!(db.get_persisted_state().unwrap().1.version(), Some(version));
}

/// Checks hot entries and the current summary root.
fn assert_hot_state_activated(
    db: &AptosDB,
    expected: &[(StateKey, HotStateValue)],
    root_hash: HashValue,
) {
    let (hot_view, state) = db.get_persisted_state().unwrap();
    let num_hot_items: usize = (0..NUM_STATE_SHARDS)
        .map(|shard_id| state.num_hot_items(shard_id))
        .sum();
    assert_eq!(num_hot_items, expected.len());
    for (key, hot_value) in expected {
        let slot = hot_view
            .get_state_slot(key.crypto_hash_ref())
            .expect("restored key must be hot");
        assert_eq!(slot.as_state_value_opt(), hot_value.value_opt());
        assert_eq!(
            slot.expect_hot_since_version(),
            hot_value.hot_since_version()
        );
    }
    assert_eq!(
        db.state_store
            .live()
            .unwrap()
            .current_state_locked()
            .summary()
            .hot_root_hash()
            .unwrap(),
        root_hash
    );
}

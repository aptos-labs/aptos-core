// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Storage-core unit tests for the native-position commit applier
//! and durable layer: `find_prior_version`, stale-index emission,
//! and truncation progress.

use crate::{
    native_state_committer::{new_sharded_kv_batches, InChunkPriorVersions, NativeStateCommitter},
    native_state_store::decode_position_writes,
    native_store::kv_db::PositionDb,
    schema::native_stale_value_index::{NativeStaleValueIndex, NativeStaleValueIndexSchema},
    utils::truncation_helper::{get_native_commit_progress, truncate_native_kv_db_shards},
};
use aptos_crypto::hash::CryptoHash;
use aptos_temppath::TempPath;
use aptos_types::{
    state_store::{native_position::NativePosition, state_key::StateKey},
    transaction::Version,
    write_set::WriteOp,
};
use move_core_types::account_address::AccountAddress;
use std::sync::Arc;

fn open_position_db() -> (TempPath, Arc<PositionDb>) {
    let tmpdir = TempPath::new();
    std::fs::create_dir_all(tmpdir.path()).unwrap();
    let db_paths = aptos_config::config::StorageDirPaths::from_path(tmpdir.path());
    let db = Arc::new(
        PositionDb::new(
            &db_paths,
            aptos_config::config::RocksdbConfig::default(),
            None,
            None,
            /* readonly = */ false,
        )
        .expect("PositionDb::new"),
    );
    (tmpdir, db)
}

fn exchange(byte: u8) -> AccountAddress {
    let mut a = [0u8; AccountAddress::LENGTH];
    a[AccountAddress::LENGTH - 1] = byte;
    AccountAddress::new(a)
}

fn account(byte: u8) -> AccountAddress {
    exchange(byte)
}

fn market(byte: u8) -> AccountAddress {
    exchange(byte)
}

fn position_key(byte: u8) -> StateKey {
    StateKey::position(exchange(1), account(byte), market(1))
}

/// BCS-encoded `NativePosition` whose `size` carries `tag`, so tests can
/// tell writes apart.
fn position_bytes(tag: u64) -> Vec<u8> {
    NativePosition::PerpV1 {
        size: tag,
        is_long: true,
        entry_px_times_size_sum: 0,
        avg_acquire_entry_px: 0,
        user_leverage: 1,
        is_isolated: false,
        funding_index_at_last_update: 0,
        unrealized_funding_amount_before_last_update: 0,
        timestamp: 0,
    }
    .serialize()
    .expect("NativePosition serialize")
}

fn upsert(tag: u64) -> WriteOp {
    WriteOp::legacy_modification(position_bytes(tag).into())
}

fn delete() -> WriteOp {
    WriteOp::legacy_deletion()
}

/// Commit one position write at `version` using the committer's
/// per-chunk-batched path.
fn commit_one(db: &Arc<PositionDb>, version: Version, key: StateKey, op: WriteOp) {
    let committer = NativeStateCommitter::new(Arc::clone(db));
    let mut sharded_kv_batches = new_sharded_kv_batches();
    let mut in_chunk_prior = InChunkPriorVersions::new();
    committer
        .apply(
            version,
            std::iter::once((&key, &op)),
            &mut sharded_kv_batches,
            &mut in_chunk_prior,
        )
        .expect("apply");
    db.commit(version, None, sharded_kv_batches)
        .expect("position_db commit");
}

#[test]
fn find_prior_version_returns_none_for_unwritten_key() {
    let (_tmp, db) = open_position_db();
    let hash = position_key(1).hash();
    assert_eq!(db.find_prior_version(hash, 10).unwrap(), None);
}

#[test]
fn find_prior_version_returns_latest_below_target() {
    let (_tmp, db) = open_position_db();
    let key = position_key(1);
    let hash = key.hash();

    commit_one(&db, 0, key.clone(), upsert(0));
    commit_one(&db, 5, key.clone(), upsert(5));
    commit_one(&db, 10, key.clone(), upsert(10));

    assert_eq!(db.find_prior_version(hash, 11).unwrap(), Some(10));
    assert_eq!(db.find_prior_version(hash, 10).unwrap(), Some(5));
    assert_eq!(db.find_prior_version(hash, 8).unwrap(), Some(5));
    assert_eq!(db.find_prior_version(hash, 5).unwrap(), Some(0));
    assert_eq!(db.find_prior_version(hash, 1).unwrap(), Some(0));
    assert_eq!(db.find_prior_version(hash, 0).unwrap(), None);
}

#[test]
fn apply_emits_no_prev_version_sentinel_for_first_write() {
    let (_tmp, db) = open_position_db();
    let key = position_key(1);
    let hash = key.hash();

    commit_one(&db, 7, key.clone(), upsert(7));

    let shard = crate::sharded_kv_db::ShardedKvDb::shard_of_hash(hash);
    let mut iter = db
        .shard(shard)
        .iter::<NativeStaleValueIndexSchema>()
        .unwrap();
    iter.seek_to_first();
    let mut entries: Vec<NativeStaleValueIndex> = Vec::new();
    for row in iter {
        let (idx, _) = row.unwrap();
        if idx.state_key_hash == hash {
            entries.push(idx);
        }
    }
    assert_eq!(entries.len(), 1, "first write emits one stale-index row");
    assert!(
        entries[0].is_first_write(),
        "first write uses NO_PREV_VERSION sentinel"
    );
    assert_eq!(entries[0].stale_since_version, 7);
}

#[test]
fn apply_emits_prior_version_on_overwrite() {
    let (_tmp, db) = open_position_db();
    let key = position_key(1);
    let hash = key.hash();

    commit_one(&db, 0, key.clone(), upsert(0));
    commit_one(&db, 5, key.clone(), upsert(5));

    let shard = crate::sharded_kv_db::ShardedKvDb::shard_of_hash(hash);
    let mut iter = db
        .shard(shard)
        .iter::<NativeStaleValueIndexSchema>()
        .unwrap();
    iter.seek_to_first();
    let mut entries: Vec<NativeStaleValueIndex> = Vec::new();
    for row in iter {
        let (idx, _) = row.unwrap();
        if idx.state_key_hash == hash {
            entries.push(idx);
        }
    }
    assert_eq!(entries.len(), 2);

    // v0 row is the first write (NO_PREV_VERSION sentinel).
    let v0 = entries
        .iter()
        .find(|i| i.stale_since_version == 0)
        .expect("v0 stale-index");
    assert!(v0.is_first_write());

    // v5 row supersedes v0.
    let v5 = entries
        .iter()
        .find(|i| i.stale_since_version == 5)
        .expect("v5 stale-index");
    assert!(!v5.is_first_write());
    assert_eq!(v5.version, 0);
}

/// One `PositionWrite` per input, in arrival order, correctly decoded.
#[test]
fn decode_emits_one_position_write_per_input() {
    let exch = exchange(1);
    let acct_a = account(2);
    let acct_b = account(3);
    let market_x = market(7);
    let market_y = market(8);

    let inputs = [
        (StateKey::position(exch, acct_a, market_x), upsert(100)),
        (StateKey::position(exch, acct_b, market_y), upsert(200)),
        (StateKey::position(exch, acct_a, market_y), delete()),
    ];

    let writes = decode_position_writes(
        inputs
            .iter()
            .map(|(key, op)| (key, op.as_state_value_opt())),
    )
    .expect("decode");

    assert_eq!(writes.len(), 3, "one PositionWrite per input");

    assert_eq!(writes[0].0.exchange, exch);
    assert_eq!(writes[0].0.account, acct_a);
    assert_eq!(writes[0].0.market, market_x);
    assert_eq!(writes[0].1.as_ref().unwrap().size(), 100);

    assert_eq!(writes[1].0.account, acct_b);
    assert_eq!(writes[1].0.market, market_y);
    assert_eq!(writes[1].1.as_ref().unwrap().size(), 200);

    assert_eq!(writes[2].0.account, acct_a);
    assert_eq!(writes[2].0.market, market_y);
    assert!(writes[2].1.is_none(), "delete carries no value");
}

#[test]
fn truncate_advances_overall_position_commit_progress() {
    let (_tmp, db) = open_position_db();
    let key = position_key(1);
    let hash = key.hash();

    commit_one(&db, 3, key.clone(), upsert(3));
    commit_one(&db, 7, key.clone(), upsert(7));
    assert_eq!(get_native_commit_progress(&db).unwrap(), Some(7));

    truncate_native_kv_db_shards(&db, 3).unwrap();
    assert_eq!(
        get_native_commit_progress(&db).unwrap(),
        Some(3),
        "overall progress marker must reflect the truncated version"
    );

    // The v7 stale-index row is gone; v3 remains.
    let shard = crate::sharded_kv_db::ShardedKvDb::shard_of_hash(hash);
    let mut iter = db
        .shard(shard)
        .iter::<NativeStaleValueIndexSchema>()
        .unwrap();
    iter.seek_to_first();
    let stale_since_versions: Vec<Version> = iter
        .filter_map(|r| r.ok())
        .map(|(idx, _)| idx)
        .filter(|i| i.state_key_hash == hash)
        .map(|i| i.stale_since_version)
        .collect();
    assert_eq!(stale_since_versions, vec![3]);
}

#[test]
fn in_chunk_writes_chain_stale_index_versions() {
    let (_tmp, db) = open_position_db();
    let key = position_key(1);
    let hash = key.hash();
    let committer = NativeStateCommitter::new(Arc::clone(&db));
    let mut sharded_kv_batches = new_sharded_kv_batches();
    let mut in_chunk_prior = InChunkPriorVersions::new();

    // Three writes to the same key inside a single chunk.
    for (i, tag) in [11u64, 12, 13].iter().enumerate() {
        committer
            .apply(
                i as Version,
                std::iter::once((&key, &upsert(*tag))),
                &mut sharded_kv_batches,
                &mut in_chunk_prior,
            )
            .expect("apply");
    }
    db.commit(2, None, sharded_kv_batches)
        .expect("position_db commit");

    let shard = crate::sharded_kv_db::ShardedKvDb::shard_of_hash(hash);
    let mut iter = db
        .shard(shard)
        .iter::<NativeStaleValueIndexSchema>()
        .unwrap();
    iter.seek_to_first();
    let mut entries: Vec<NativeStaleValueIndex> = iter
        .filter_map(|r| r.ok())
        .map(|(idx, _)| idx)
        .filter(|i| i.state_key_hash == hash)
        .collect();
    entries.sort_by_key(|i| i.stale_since_version);

    assert_eq!(entries.len(), 3);
    assert!(entries[0].is_first_write(), "v0 is first write");
    assert_eq!(entries[1].version, 0, "v1's stale-index points at v0");
    assert_eq!(entries[2].version, 1, "v2's stale-index points at v1");
}

mod integration {
    use super::{account, exchange, market};
    use crate::{
        native_state_reader::{InMemoryNativeStateReader, NativeStateReader},
        native_state_store::{PositionBase, PositionKey, PositionOverlay, PositionWrites},
    };
    use aptos_infallible::Mutex;
    use aptos_types::{state_store::native_position::NativePosition, transaction::Version};
    use std::sync::Arc;

    fn position(size: u64) -> NativePosition {
        NativePosition::PerpV1 {
            size,
            is_long: true,
            entry_px_times_size_sum: 0,
            avg_acquire_entry_px: 0,
            user_leverage: 1,
            is_isolated: false,
            funding_index_at_last_update: 0,
            unrealized_funding_amount_before_last_update: 0,
            timestamp: 0,
        }
    }

    /// The writer's post-commit publish of one chunk.
    fn fold_chunk(
        base: &PositionBase,
        handle: &Arc<Mutex<PositionOverlay>>,
        version: Version,
        writes: PositionWrites,
    ) {
        let mut up = handle.lock();
        *up = up.extend(&base.layers(), version, writes);
    }

    /// Inserts, latest-wins overwrites, deletes, and cross-exchange
    /// isolation across chunks, against the overlay the reader holds.
    #[test]
    fn reader_sees_writes_folded_through_positions() {
        let base = Arc::new(PositionBase::new_empty("test"));
        let handle = Arc::new(Mutex::new(base.new_overlay()));
        let reader = InMemoryNativeStateReader::new(Arc::clone(&base), Arc::clone(&handle));

        let exch_a = exchange(1);
        let exch_b = exchange(2);
        let acct_x = account(10);
        let acct_y = account(11);
        let mkt_p = market(100);
        let mkt_q = market(101);

        // Chunk 0: account X on exchange A opens two markets.
        fold_chunk(&base, &handle, 0, vec![
            (
                PositionKey {
                    exchange: exch_a,
                    account: acct_x,
                    market: mkt_p,
                },
                Some(position(100)),
            ),
            (
                PositionKey {
                    exchange: exch_a,
                    account: acct_x,
                    market: mkt_q,
                },
                Some(position(200)),
            ),
        ]);

        let xa = reader.get_account_positions(exch_a, acct_x);
        let xa_sizes: Vec<u64> = xa.iter().map(|(_, p)| p.size()).collect();
        assert_eq!(xa.len(), 2);
        assert!(xa_sizes.contains(&100));
        assert!(xa_sizes.contains(&200));

        assert_eq!(reader.iter_position_accounts_for_exchange(exch_a), vec![
            acct_x
        ]);
        assert_eq!(reader.count_positions_for_exchange(exch_a), 2);

        // Exchange B is empty at this point.
        assert!(reader
            .iter_position_accounts_for_exchange(exch_b)
            .is_empty());
        assert_eq!(reader.count_positions_for_exchange(exch_b), 0);

        // Chunk 1: overwrite mkt_p on X, delete mkt_q on X, open one
        // position for account Y on a different exchange.
        fold_chunk(&base, &handle, 1, vec![
            (
                PositionKey {
                    exchange: exch_a,
                    account: acct_x,
                    market: mkt_p,
                },
                Some(position(300)),
            ),
            (
                PositionKey {
                    exchange: exch_a,
                    account: acct_x,
                    market: mkt_q,
                },
                None,
            ),
            (
                PositionKey {
                    exchange: exch_b,
                    account: acct_y,
                    market: mkt_p,
                },
                Some(position(50)),
            ),
        ]);

        // Account X: latest-wins on mkt_p, mkt_q gone.
        let xa = reader.get_account_positions(exch_a, acct_x);
        assert_eq!(xa.len(), 1);
        assert_eq!(xa[0].0, mkt_p);
        assert_eq!(xa[0].1.size(), 300);
        assert_eq!(reader.count_positions_for_exchange(exch_a), 1);

        // Account Y now visible on exchange B.
        assert_eq!(reader.iter_position_accounts_for_exchange(exch_b), vec![
            acct_y
        ]);
        let yb = reader.get_account_positions(exch_b, acct_y);
        assert_eq!(yb.len(), 1);
        assert_eq!(yb[0].1.size(), 50);

        // Chunk 2: delete X's last position; the tombstone drops the account.
        fold_chunk(&base, &handle, 2, vec![(
            PositionKey {
                exchange: exch_a,
                account: acct_x,
                market: mkt_p,
            },
            None,
        )]);
        assert!(reader
            .iter_position_accounts_for_exchange(exch_a)
            .is_empty());
        assert!(reader.get_account_positions(exch_a, acct_x).is_empty());
        assert_eq!(reader.count_positions_for_exchange(exch_a), 0);
    }

    /// `cargo test -p aptos-db --release -- --ignored --nocapture position_index_cost`
    #[test]
    #[ignore]
    fn position_index_cost_at_200k_positions() {
        use crate::native_state_store::{AccountKey, PositionKey};
        use aptos_types::account_address::AccountAddress;
        use std::time::Instant;

        fn addr_n(n: u64) -> AccountAddress {
            let mut a = [0u8; AccountAddress::LENGTH];
            a[AccountAddress::LENGTH - 8..].copy_from_slice(&n.to_be_bytes());
            AccountAddress::new(a)
        }

        // Same 200k positions over 8 exchanges: a per-exchange scan should
        // cost roughly an eighth, since it ranges rather than filters.
        for (n_accounts, markets, n_exchanges) in
            [(200_000u64, 1u64, 1u64), (20_000, 10, 1), (200_000, 1, 8)]
        {
            let exch = addr_n(1);
            let seed: Vec<_> = (0..n_accounts)
                .flat_map(|a| {
                    (0..markets).map(move |m| {
                        (
                            PositionKey {
                                exchange: addr_n(1 + a % n_exchanges),
                                account: addr_n(a),
                                market: addr_n(1 << 40 | m),
                            },
                            position(a + m),
                        )
                    })
                })
                .collect();
            let total = seed.len();
            let base = Arc::new(PositionBase::new_at_version(Some(0), "bench", seed));

            for writes in [0u64, 1_000] {
                let handle = Arc::new(Mutex::new(base.new_overlay()));
                if writes > 0 {
                    let chunk: PositionWrites = (0..writes)
                        .map(|i| {
                            (
                                PositionKey {
                                    exchange: addr_n(1 + i % n_exchanges),
                                    account: addr_n(i),
                                    market: addr_n(1 << 40),
                                },
                                Some(position(i + 1)),
                            )
                        })
                        .collect();
                    let mut up = handle.lock();
                    *up = up.extend(&base.layers(), 1, chunk);
                }
                let reader = InMemoryNativeStateReader::new(Arc::clone(&base), Arc::clone(&handle));
                println!(
                    "\n=== {n_accounts} accounts x {markets} markets = {total} positions over \
                     {n_exchanges} exchange(s), {writes} writes in overlay ===",
                );

                let t = Instant::now();
                let accounts = reader.iter_position_accounts_for_exchange(exch);
                println!(
                    "iter accounts          {:>10.1?}  ({} accounts)",
                    t.elapsed(),
                    accounts.len()
                );

                let t = Instant::now();
                let counted = reader.count_positions_for_exchange(exch);
                println!("count positions        {:>10.1?}  ({counted})", t.elapsed());
                assert_eq!(counted as u64, total as u64 / n_exchanges);

                let t = Instant::now();
                let mut found = 0usize;
                reader.with_view(|view| {
                    for i in 0..1000u64 {
                        let a = i * (n_accounts / 1000);
                        found += view
                            .get_account_positions(addr_n(1 + a % n_exchanges), addr_n(a))
                            .len();
                    }
                });
                println!(
                    "1000 account reads     {:>10.1?}  ({found} positions)",
                    t.elapsed()
                );

                if writes > 0 {
                    let fresh = Arc::new(PositionBase::new_at_version(
                        Some(0),
                        "bench",
                        base.read(|v| {
                            (0..crate::native_state_store::NUM_POSITION_SHARDS)
                                .flat_map(|s| {
                                    v.shard(s).iter().flat_map(|(account, markets)| {
                                        markets.iter().map(move |(market, p)| {
                                            (
                                                PositionKey {
                                                    exchange: account.exchange,
                                                    account: account.account,
                                                    market: *market,
                                                },
                                                p.clone(),
                                            )
                                        })
                                    })
                                })
                                .collect::<Vec<_>>()
                        }),
                    ));
                    let up = fresh.new_overlay().extend(
                        &fresh.layers(),
                        1,
                        handle.lock().writes_since(&base.layers()),
                    );
                    let t = Instant::now();
                    assert!(fresh.fold(&up));
                    println!("fold                   {:>10.1?}", t.elapsed());
                }

                let _ = AccountKey {
                    exchange: exch,
                    account: addr_n(0),
                };
            }
        }
    }

    /// The base read lock is taken while the tip mutex is still held, so a
    /// fold cannot land mid-view and every query sees the same moment.
    #[test]
    fn a_fold_cannot_land_while_a_view_is_open() {
        use std::{
            sync::atomic::{AtomicBool, Ordering},
            time::Duration,
        };

        let base = Arc::new(PositionBase::new_empty("test"));
        let handle = Arc::new(Mutex::new(base.new_overlay()));
        let reader = InMemoryNativeStateReader::new(Arc::clone(&base), Arc::clone(&handle));

        let exch_a = exchange(1);
        let mkt_p = market(100);
        fold_chunk(&base, &handle, 0, vec![(
            PositionKey {
                exchange: exch_a,
                account: account(10),
                market: mkt_p,
            },
            Some(position(1)),
        )]);

        let folded = Arc::new(AtomicBool::new(false));

        let joiner = reader.with_view(|view| {
            assert_eq!(view.count_positions_for_exchange(exch_a), 1);

            let base_for_thread = Arc::clone(&base);
            let handle_for_thread = Arc::clone(&handle);
            let folded_for_thread = Arc::clone(&folded);
            let joiner = std::thread::spawn(move || {
                let tip = handle_for_thread.lock();
                base_for_thread.fold(&tip);
                folded_for_thread.store(true, Ordering::SeqCst);
            });

            // Deterministic: the fold needs the write lock this view holds.
            std::thread::sleep(Duration::from_millis(50));
            assert!(
                !folded.load(Ordering::SeqCst),
                "a fold landed while a view was open"
            );

            // Repeat queries still agree — same moment throughout.
            assert_eq!(view.count_positions_for_exchange(exch_a), 1);
            assert_eq!(
                view.get_account_positions(exch_a, account(10))[0].1.size(),
                1
            );
            joiner
        });

        joiner.join().unwrap();
        assert!(
            folded.load(Ordering::SeqCst),
            "fold should proceed once the view closes"
        );
        assert_eq!(base.version(), Some(0));
        assert_eq!(reader.count_positions_for_exchange(exch_a), 1);
    }

    /// After the base advances the accounts live only in the base map, and
    /// a freshly seeded overlay carries nothing.
    #[test]
    fn reader_sees_accounts_after_the_overlay_folds_into_the_base() {
        let base = Arc::new(PositionBase::new_empty("test"));
        let handle = Arc::new(Mutex::new(base.new_overlay()));
        let reader = InMemoryNativeStateReader::new(Arc::clone(&base), Arc::clone(&handle));

        let exch_a = exchange(1);
        let acct_x = account(10);
        let acct_y = account(11);
        let mkt_p = market(100);

        fold_chunk(&base, &handle, 0, vec![
            (
                PositionKey {
                    exchange: exch_a,
                    account: acct_x,
                    market: mkt_p,
                },
                Some(position(7)),
            ),
            (
                PositionKey {
                    exchange: exch_a,
                    account: acct_y,
                    market: mkt_p,
                },
                Some(position(9)),
            ),
        ]);
        assert_eq!(reader.count_positions_for_exchange(exch_a), 2);

        // Advance the base, which is what `advance_position_base` does when
        // the executor calls it at the start of a block's execution.
        base.fold(&handle.lock());
        assert_eq!(base.version(), Some(0));
        assert!(handle.lock().writes_since(&base.layers()).is_empty());

        // Same answers, now served entirely from the base.
        assert_eq!(reader.count_positions_for_exchange(exch_a), 2);
        let mut accounts = reader.iter_position_accounts_for_exchange(exch_a);
        accounts.sort();
        let mut expected = vec![acct_x, acct_y];
        expected.sort();
        assert_eq!(accounts, expected);
        assert_eq!(reader.get_account_positions(exch_a, acct_x)[0].1.size(), 7);

        // A write after the fold shadows the base rather than duplicating it.
        fold_chunk(&base, &handle, 1, vec![(
            PositionKey {
                exchange: exch_a,
                account: acct_x,
                market: mkt_p,
            },
            Some(position(70)),
        )]);
        assert_eq!(reader.count_positions_for_exchange(exch_a), 2);
        assert_eq!(reader.get_account_positions(exch_a, acct_x)[0].1.size(), 70);

        // And a delete after the fold removes the base entry from the scan.
        fold_chunk(&base, &handle, 2, vec![(
            PositionKey {
                exchange: exch_a,
                account: acct_y,
                market: mkt_p,
            },
            None,
        )]);
        assert_eq!(reader.iter_position_accounts_for_exchange(exch_a), vec![
            acct_x
        ]);
        assert_eq!(reader.count_positions_for_exchange(exch_a), 1);
    }
}

/// Checks a benchmark checkpoint against the ledger it committed: the
/// orders implied by the committed write sets must match the JMT leaves and
/// KV rows on disk and the resident index, and each market's book must
/// equal one derived from scratch. Run with `ORDER_VERIFY_DB_DIR=<checkpoint
/// dir>`.
#[cfg(test)]
mod verify_orders {
    use crate::AptosDB;
    use aptos_config::config::{
        HotStateConfig, RocksdbConfigs, StorageDirPaths, BUFFERED_STATE_TARGET_ITEMS,
        DEFAULT_MAX_NUM_NODES_PER_LRU_CACHE_SHARD, NO_OP_STORAGE_PRUNER_CONFIG,
    };
    use aptos_storage_interface::state_store::{
        order_books::{BookDelta, BookEntry, BookView, MarketBook},
        orders::{decode_order_writes, MarketKey, NativeOrder, OrderKey},
    };
    use aptos_types::transaction::Version;
    use std::{
        collections::{BTreeMap, BTreeSet},
        sync::Arc,
    };

    type Readout = (
        Vec<(u64, BookEntry)>,
        Vec<(u64, BookEntry)>,
        Vec<(u64, u128)>,
        Vec<(u64, u128)>,
    );

    fn readout(book: &BookView<'_>) -> Readout {
        (
            book.bids().map(|(price, entry)| (price, *entry)).collect(),
            book.asks().map(|(price, entry)| (price, *entry)).collect(),
            book.depth_levels(true).collect(),
            book.depth_levels(false).collect(),
        )
    }

    #[test]
    #[ignore]
    fn verify_order_store_against_ledger() {
        let Ok(dir) = std::env::var("ORDER_VERIFY_DB_DIR") else {
            eprintln!("set ORDER_VERIFY_DB_DIR to a benchmark checkpoint directory");
            return;
        };
        let db = AptosDB::open(
            StorageDirPaths::from_path(&dir),
            false,
            NO_OP_STORAGE_PRUNER_CONFIG,
            RocksdbConfigs {
                enable_trading_native: true,
                ..Default::default()
            },
            BUFFERED_STATE_TARGET_ITEMS,
            DEFAULT_MAX_NUM_NODES_PER_LRU_CACHE_SHARD,
            None,
            HotStateConfig::default(),
        )
        .expect("open");
        let bundle = db.order().expect("native-order storage attached");
        let tip = db
            .ledger_db
            .metadata_db()
            .get_synced_version()
            .unwrap()
            .expect("synced version");
        let snapshot = bundle
            .store
            .merkle_db
            .latest_snapshot_version_at_or_before(tip)
            .unwrap()
            .expect("an order JMT snapshot");

        let txn_info = db
            .ledger_db
            .transaction_info_db()
            .get_transaction_info(snapshot)
            .unwrap();
        match txn_info.order_state_checkpoint_hash() {
            Some(committed_root) => {
                let jmt_root = bundle.store.merkle_db.get_root_hash(snapshot).unwrap();
                assert_eq!(
                    committed_root, jmt_root,
                    "order root in TransactionInfo@{snapshot} disagrees with the JMT"
                );
                eprintln!("TransactionInfo@{snapshot} commits order root {committed_root:x}, equal to the JMT root");
            },
            None => {
                eprintln!("TransactionInfo@{snapshot} carries no order root (root feature off)")
            },
        }

        // Expected: replay every committed native-order write in order.
        let mut expected: BTreeMap<OrderKey, NativeOrder> = BTreeMap::new();
        let mut expected_at_snapshot = None;
        let mut num_writes = 0usize;
        let mut begin: Version = 0;
        while begin <= tip {
            let end = (begin + 10_000).min(tip + 1);
            let write_sets = db
                .ledger_db
                .write_set_db()
                .get_write_sets(begin, end)
                .unwrap();
            for (i, ws) in write_sets.iter().enumerate() {
                let writes = decode_order_writes(
                    ws.native_order_iter()
                        .map(|(key, op)| (key, op.as_write_op().as_state_value_opt())),
                )
                .unwrap();
                num_writes += writes.len();
                for (key, order) in writes {
                    match order {
                        Some(order) => {
                            expected.insert(key, order);
                        },
                        None => {
                            expected.remove(&key);
                        },
                    }
                }
                if begin + i as Version == snapshot {
                    expected_at_snapshot = Some(expected.clone());
                }
            }
            begin = end;
        }
        assert!(
            num_writes > 0,
            "no native-order writes in the ledger: the write path is not wired"
        );
        let expected_at_snapshot = expected_at_snapshot.expect("snapshot within ledger");
        eprintln!(
            "ledger: {num_writes} order writes over {} versions; {} live at tip {tip}, {} at snapshot {snapshot}",
            tip + 1,
            expected.len(),
            expected_at_snapshot.len()
        );

        // Durable: JMT leaves at the snapshot, each agreeing with its KV row.
        let mut on_disk: BTreeMap<OrderKey, NativeOrder> = BTreeMap::new();
        let leaves = bundle
            .store
            .merkle_db
            .iter_active_leaves_with_values(Arc::clone(&bundle.store.kv_db), snapshot, 0)
            .unwrap();
        for row in leaves {
            let (key, value) = row.unwrap();
            let kv = bundle
                .store
                .kv_db
                .expect_value_by_version(&key, snapshot)
                .unwrap();
            assert_eq!(
                kv.bytes(),
                value.bytes(),
                "{key:?}: KV row disagrees with JMT leaf"
            );
            let decoded = decode_order_writes([(&key, Some(&value))]).unwrap();
            for (order_key, order) in decoded {
                let prior = on_disk.insert(order_key, order.expect("a leaf holds a value"));
                assert!(prior.is_none(), "{order_key:?}: duplicate leaf");
            }
        }
        assert_eq!(
            on_disk, expected_at_snapshot,
            "JMT+KV at snapshot {snapshot} disagree with the ledger"
        );

        // Resident: base + overlay through the view, enumeration, point
        // reads and books.
        let markets: BTreeSet<MarketKey> = expected.keys().map(OrderKey::market).collect();
        let mut books: BTreeMap<MarketKey, MarketBook> = BTreeMap::new();
        for (key, order) in &expected {
            let book = books.entry(key.market()).or_default();
            match order {
                NativeOrder::Single(order) => book.insert_single(order),
                NativeOrder::Bulk(order) => book.insert_bulk(order),
            }
        }
        let overlay = bundle.orders.lock().clone();
        let mut in_memory: BTreeMap<OrderKey, NativeOrder> = BTreeMap::new();
        bundle.order_base.with_view(&overlay, |view| {
            for market in &markets {
                for (order_id, order) in view.singles(market) {
                    let key = OrderKey::Single {
                        exchange: market.exchange,
                        market: market.market,
                        order_id,
                    };
                    let prior = in_memory.insert(key, NativeOrder::Single(order.clone()));
                    assert!(prior.is_none(), "{key:?}: duplicate");
                }
                for (account, order) in view.bulks(market) {
                    let key = OrderKey::Bulk {
                        exchange: market.exchange,
                        market: market.market,
                        account,
                    };
                    let prior = in_memory.insert(key, NativeOrder::Bulk(order.clone()));
                    assert!(prior.is_none(), "{key:?}: duplicate");
                }
                assert_eq!(
                    readout(&view.book(market)),
                    readout(&BookView::new(books.get(market), BookDelta::empty())),
                    "{market:?}: resident book disagrees with the book derived from the ledger"
                );
            }
            for (key, order) in &expected {
                assert_eq!(view.get(key).as_ref(), Some(order), "{key:?}: view.get");
            }
        });
        assert_eq!(
            in_memory, expected,
            "resident index disagrees with the ledger at tip {tip}"
        );
        eprintln!(
            "OK: ledger == JMT/KV@{snapshot} == resident index@{tip}, books == derived; {} orders in {} markets",
            expected.len(),
            markets.len()
        );
    }
}

/// Checks a benchmark checkpoint against the ledger it committed: the
/// positions implied by the committed write sets must match the JMT
/// leaves and KV rows on disk, the resident index, and the reader API.
/// Run with `POSITION_VERIFY_DB_DIR=<checkpoint dir>`.
#[cfg(test)]
mod verify {
    use crate::{
        native_state_reader::{InMemoryNativeStateReader, NativeStateReader},
        native_state_store::{position_key_of, PositionKey},
        AptosDB,
    };
    use aptos_config::config::{
        HotStateConfig, RocksdbConfigs, StorageDirPaths, BUFFERED_STATE_TARGET_ITEMS,
        DEFAULT_MAX_NUM_NODES_PER_LRU_CACHE_SHARD, NO_OP_STORAGE_PRUNER_CONFIG,
    };
    use aptos_types::{state_store::native_position::NativePosition, transaction::Version};
    use move_core_types::account_address::AccountAddress;
    use std::{
        collections::{BTreeMap, BTreeSet},
        sync::Arc,
    };

    fn canon(p: &NativePosition) -> Vec<u8> {
        bcs::to_bytes(p).expect("serializable")
    }

    #[test]
    #[ignore]
    fn verify_position_store_against_ledger() {
        let Ok(dir) = std::env::var("POSITION_VERIFY_DB_DIR") else {
            eprintln!("set POSITION_VERIFY_DB_DIR to a benchmark checkpoint directory");
            return;
        };
        let db = AptosDB::open(
            StorageDirPaths::from_path(&dir),
            false,
            NO_OP_STORAGE_PRUNER_CONFIG,
            RocksdbConfigs {
                enable_trading_native: true,
                ..Default::default()
            },
            BUFFERED_STATE_TARGET_ITEMS,
            DEFAULT_MAX_NUM_NODES_PER_LRU_CACHE_SHARD,
            None,
            HotStateConfig::default(),
        )
        .expect("open");
        let bundle = db.position().expect("native-position storage attached");
        let tip = db
            .ledger_db
            .metadata_db()
            .get_synced_version()
            .unwrap()
            .expect("synced version");
        let snapshot = bundle
            .store
            .merkle_db
            .latest_snapshot_version_at_or_before(tip)
            .unwrap()
            .expect("a position JMT snapshot");

        // When the root feature is on, the committed TransactionInfo at the
        // snapshot carries the position root; it must be the JMT's.
        let txn_info = db
            .ledger_db
            .transaction_info_db()
            .get_transaction_info(snapshot)
            .unwrap();
        match txn_info.position_state_checkpoint_hash() {
            Some(committed_root) => {
                let jmt_root = bundle.store.merkle_db.get_root_hash(snapshot).unwrap();
                assert_eq!(
                    committed_root, jmt_root,
                    "position root in TransactionInfo@{snapshot} disagrees with the JMT"
                );
                eprintln!("TransactionInfo@{snapshot} commits position root {committed_root:x}, equal to the JMT root");
            },
            None => eprintln!(
                "TransactionInfo@{snapshot} carries no position root (root feature off); V1={}",
                matches!(txn_info, aptos_types::transaction::TransactionInfo::V1(_))
            ),
        }
        if std::env::var("POSITION_VERIFY_ROOT_ONLY").is_ok() {
            return;
        }

        // Expected: replay every committed native-position op in order.
        let mut expected: BTreeMap<PositionKey, NativePosition> = BTreeMap::new();
        let mut expected_at_snapshot = None;
        let mut num_ops = 0usize;
        let mut begin: Version = 0;
        while begin <= tip {
            let end = (begin + 10_000).min(tip + 1);
            let write_sets = db
                .ledger_db
                .write_set_db()
                .get_write_sets(begin, end)
                .unwrap();
            for (i, ws) in write_sets.iter().enumerate() {
                for (key, op) in ws.native_position_iter() {
                    num_ops += 1;
                    let pk = position_key_of(key).unwrap();
                    match op.as_write_op().as_state_value_opt() {
                        Some(sv) => {
                            expected.insert(pk, NativePosition::deserialize(sv.bytes()).unwrap());
                        },
                        None => {
                            expected.remove(&pk);
                        },
                    }
                }
                if begin + i as Version == snapshot {
                    expected_at_snapshot = Some(expected.clone());
                }
            }
            begin = end;
        }
        assert!(
            num_ops > 0,
            "no native-position ops in the ledger: the write path is not wired"
        );
        let expected_at_snapshot = expected_at_snapshot.expect("snapshot within ledger");
        eprintln!(
            "ledger: {num_ops} position ops over {} versions; {} live at tip {tip}, {} at snapshot {snapshot}",
            tip + 1,
            expected.len(),
            expected_at_snapshot.len()
        );

        // The Move side wrote fixed constants; they must survive the BCS
        // boundary into the Rust type field by field.
        for (pk, p) in &expected {
            let NativePosition::PerpV1 {
                size,
                is_long,
                entry_px_times_size_sum,
                avg_acquire_entry_px,
                user_leverage,
                is_isolated,
                funding_index_at_last_update,
                unrealized_funding_amount_before_last_update,
                timestamp,
            } = p;
            assert!((1..1_000_000).contains(size), "{pk:?}: size {size}");
            assert_eq!(*entry_px_times_size_sum, u128::from(*size) * 1000, "{pk:?}");
            assert!(
                *is_long
                    && !*is_isolated
                    && *avg_acquire_entry_px == 1000
                    && *user_leverage == 10
                    && *funding_index_at_last_update == 0
                    && *unrealized_funding_amount_before_last_update == 0
                    && *timestamp == 0,
                "{pk:?}: Move/Rust field layout mismatch: {p:?}"
            );
        }

        // Durable: JMT leaves at the snapshot, each agreeing with its KV row.
        let mut on_disk: BTreeMap<PositionKey, Vec<u8>> = BTreeMap::new();
        let leaves = bundle
            .store
            .merkle_db
            .iter_active_leaves_with_values(Arc::clone(&bundle.store.kv_db), snapshot, 0)
            .unwrap();
        for row in leaves {
            let (key, value) = row.unwrap();
            let pk = position_key_of(&key).unwrap();
            let kv = bundle
                .store
                .kv_db
                .expect_value_by_version(&key, snapshot)
                .unwrap();
            assert_eq!(
                kv.bytes(),
                value.bytes(),
                "{pk:?}: KV row disagrees with JMT leaf"
            );
            let pos = NativePosition::deserialize(value.bytes()).unwrap();
            assert!(
                on_disk.insert(pk, canon(&pos)).is_none(),
                "{pk:?}: duplicate leaf"
            );
        }
        let want_disk: BTreeMap<_, _> = expected_at_snapshot
            .iter()
            .map(|(k, p)| (*k, canon(p)))
            .collect();
        assert_eq!(
            on_disk, want_disk,
            "JMT+KV at snapshot {snapshot} disagree with the ledger"
        );

        // Resident: base + overlay through the view, enumeration and point reads.
        let exchanges: BTreeSet<AccountAddress> = expected.keys().map(|k| k.exchange).collect();
        let want_tip: BTreeMap<_, _> = expected.iter().map(|(k, p)| (*k, canon(p))).collect();
        let overlay = bundle.positions.lock().clone();
        let mut in_memory: BTreeMap<PositionKey, Vec<u8>> = BTreeMap::new();
        bundle.position_base.with_view(&overlay, |view| {
            for exchange in &exchanges {
                let accounts =
                    view.for_each_account_in_exchange(*exchange, |a, ps| Some((*a, ps.to_vec())));
                for (account, positions) in accounts {
                    for (market, pos) in positions {
                        let pk = PositionKey {
                            exchange: account.exchange,
                            account: account.account,
                            market,
                        };
                        assert!(
                            in_memory.insert(pk, canon(&pos)).is_none(),
                            "{pk:?}: duplicate"
                        );
                    }
                }
            }
            for (pk, p) in &expected {
                let got = view.get(pk).map(|g| canon(&g));
                assert_eq!(
                    got.as_deref(),
                    Some(canon(p).as_slice()),
                    "{pk:?}: view.get"
                );
            }
        });
        assert_eq!(
            in_memory, want_tip,
            "resident index disagrees with the ledger at tip {tip}"
        );

        // Public reader API.
        let reader = InMemoryNativeStateReader::new(
            Arc::clone(&bundle.position_base),
            Arc::clone(&bundle.positions),
        );
        let mut num_accounts = 0;
        for exchange in &exchanges {
            let want_accounts: BTreeSet<_> = expected
                .keys()
                .filter(|k| k.exchange == *exchange)
                .map(|k| k.account)
                .collect();
            num_accounts += want_accounts.len();
            let got: BTreeSet<_> = reader
                .iter_position_accounts_for_exchange(*exchange)
                .into_iter()
                .collect();
            assert_eq!(got, want_accounts, "reader: accounts for {exchange}");
            assert_eq!(
                reader.count_positions_for_exchange(*exchange),
                expected.keys().filter(|k| k.exchange == *exchange).count(),
                "reader: count for {exchange}"
            );
            for account in &want_accounts {
                let want: Vec<_> = expected
                    .iter()
                    .filter(|(k, _)| k.exchange == *exchange && k.account == *account)
                    .map(|(k, p)| (k.market, canon(p)))
                    .collect();
                let got: Vec<_> = reader
                    .get_account_positions(*exchange, *account)
                    .into_iter()
                    .map(|(m, p)| (m, canon(&p)))
                    .collect();
                assert_eq!(got, want, "reader: positions for {account}");
            }
        }
        eprintln!(
            "OK: ledger == JMT/KV@{snapshot} == resident index@{tip} == reader; {} positions across {num_accounts} accounts, {} exchange(s)",
            expected.len(),
            exchanges.len()
        );
    }
}

/// Close/reopen cycles of a real `AptosDB` whose committed write sets carry
/// native-position ops: what the position store holds after open.
mod reopen {
    use super::{exchange, position_bytes, position_key};
    use crate::{native_state_reader::NativeStateReader, AptosDB};
    use aptos_config::config::{
        HotStateConfig, RocksdbConfigs, StorageDirPaths, BUFFERED_STATE_TARGET_ITEMS_FOR_TEST,
        DEFAULT_MAX_NUM_NODES_PER_LRU_CACHE_SHARD, NO_OP_STORAGE_PRUNER_CONFIG,
    };
    use aptos_crypto::{hash::SPARSE_MERKLE_PLACEHOLDER_HASH, HashValue};
    use aptos_storage_interface::DbReader;
    use aptos_temppath::TempPath;
    use aptos_types::{
        state_store::{native_position::NativePosition, state_key::StateKey},
        transaction::{
            BlockEndInfo, ExecutionStatus, Transaction, TransactionAuxiliaryData, TransactionInfo,
            TransactionToCommit, Version,
        },
        write_set::{NativeCollateralOp, NativeOrderOp, NativePositionOp, WriteOp, WriteSet},
    };
    use std::collections::BTreeMap;

    fn open(dir: &TempPath, enable_trading_native: bool) -> AptosDB {
        AptosDB::open(
            StorageDirPaths::from_path(dir.path()),
            false,
            NO_OP_STORAGE_PRUNER_CONFIG,
            RocksdbConfigs {
                enable_trading_native,
                ..Default::default()
            },
            BUFFERED_STATE_TARGET_ITEMS_FOR_TEST,
            DEFAULT_MAX_NUM_NODES_PER_LRU_CACHE_SHARD,
            None,
            HotStateConfig::default(),
        )
        .expect("open")
    }

    /// A one-transaction block whose write set sets each `(key, tag)`;
    /// its transaction info commits `position_root` when given.
    fn block(writes: &[(StateKey, u64)], position_root: Option<HashValue>) -> TransactionToCommit {
        block_with_orders(writes, &[], position_root, None)
    }

    /// As [`block`], also writing each `(order key, value)`; `None` deletes.
    fn block_with_orders(
        writes: &[(StateKey, u64)],
        orders: &[(StateKey, Option<&[u8]>)],
        position_root: Option<HashValue>,
        order_root: Option<HashValue>,
    ) -> TransactionToCommit {
        trading_block(writes, orders, &[], position_root, order_root, None)
    }

    /// As [`block_with_orders`], writing each `(collateral key, value)`
    /// instead of orders; `None` deletes.
    fn block_with_collateral(
        writes: &[(StateKey, u64)],
        collateral: &[(StateKey, Option<&[u8]>)],
        collateral_root: Option<HashValue>,
    ) -> TransactionToCommit {
        trading_block(writes, &[], collateral, None, None, collateral_root)
    }

    /// A one-transaction block writing positions, orders and collateral;
    /// a `None` value deletes.
    fn trading_block(
        writes: &[(StateKey, u64)],
        orders: &[(StateKey, Option<&[u8]>)],
        collateral: &[(StateKey, Option<&[u8]>)],
        position_root: Option<HashValue>,
        order_root: Option<HashValue>,
        collateral_root: Option<HashValue>,
    ) -> TransactionToCommit {
        fn write_op(value: &Option<&[u8]>) -> WriteOp {
            match value {
                Some(bytes) => WriteOp::legacy_modification(bytes.to_vec().into()),
                None => WriteOp::legacy_deletion(),
            }
        }

        let txn_info = TransactionInfo::builder_v1()
            .transaction_hash(HashValue::random())
            .state_change_hash(HashValue::random())
            .event_root_hash(HashValue::random())
            .state_checkpoint_hash(HashValue::random())
            .gas_used(0)
            .status(ExecutionStatus::Success)
            .maybe_position_state_checkpoint_hash(position_root)
            .maybe_order_state_checkpoint_hash(order_root)
            .maybe_collateral_state_checkpoint_hash(collateral_root)
            .build();
        let positions: BTreeMap<_, _> = writes
            .iter()
            .map(|(key, tag)| {
                let op = WriteOp::legacy_modification(position_bytes(*tag).into());
                (key.clone(), NativePositionOp::from_write_op(op))
            })
            .collect();
        let mut write_set = WriteSet::default().into_v1();
        write_set.add_native_positions(positions);
        if !orders.is_empty() {
            write_set.add_native_orders(
                orders
                    .iter()
                    .map(|(key, value)| {
                        (key.clone(), NativeOrderOp::from_write_op(write_op(value)))
                    })
                    .collect(),
            );
        }
        if !collateral.is_empty() {
            write_set.add_native_collateral(
                collateral
                    .iter()
                    .map(|(key, value)| {
                        (
                            key.clone(),
                            NativeCollateralOp::from_write_op(write_op(value)),
                        )
                    })
                    .collect(),
            );
        }
        TransactionToCommit::new(
            Transaction::block_epilogue_v0(HashValue::zero(), BlockEndInfo::new_empty()),
            txn_info,
            write_set,
            vec![],
            false,
            TransactionAuxiliaryData::default(),
        )
    }

    fn commit(db: &AptosDB, version: Version, writes: &[(StateKey, u64)]) {
        commit_with_root(db, version, writes, None);
    }

    fn commit_with_root(
        db: &AptosDB,
        version: Version,
        writes: &[(StateKey, u64)],
        position_root: Option<HashValue>,
    ) {
        db.save_transactions_for_test(&[block(writes, position_root)], version, None, true)
            .expect("commit");
    }

    fn position_root(db: &AptosDB) -> HashValue {
        db.get_pre_committed_position_state_summary()
            .expect("position summary")
            .last_checkpoint()
            .root_hash()
    }

    fn size_of(db: &AptosDB, account: u8) -> Option<u64> {
        db.native_state_reader()
            .expect("position storage attached")
            .get_account_positions(exchange(1), super::account(account))
            .into_iter()
            .map(|(_market, p)| match p {
                NativePosition::PerpV1 { size, .. } => size,
            })
            .next()
    }

    /// Flag on through v1, off for v2..=v3 (which rewrites the key), on again:
    /// the reopened index and a later cold load must both see v3's value.
    #[test]
    fn reenabling_replays_the_gap_into_the_value_store() {
        let dir = TempPath::new();
        {
            let db = open(&dir, true);
            commit(&db, 0, &[(position_key(1), 10)]);
            commit(&db, 1, &[(position_key(2), 20)]);
        }
        {
            let db = open(&dir, false);
            commit(&db, 2, &[(position_key(1), 11)]);
            commit(&db, 3, &[(position_key(1), 12)]);
        }
        {
            let db = open(&dir, true);
            assert_eq!(size_of(&db, 1), Some(12), "replayed overlay");
            assert_eq!(size_of(&db, 2), Some(20));
        }
        // The replay above sync-committed a JMT snapshot at v3, so this open
        // cold-loads from it, resolving each leaf's value from the KV store.
        let db = open(&dir, true);
        assert_eq!(size_of(&db, 1), Some(12), "cold load after replay");
        assert_eq!(size_of(&db, 2), Some(20));
    }

    /// Fast sync to a target whose position root is the empty-tree
    /// placeholder, then commit positions on top.
    #[test]
    fn fast_sync_to_an_empty_position_tree_then_commit() {
        let dir = TempPath::new();
        {
            let db = open(&dir, false);
            commit(&db, 0, &[]);
            commit(&db, 1, &[]);
        }
        let db = open(&dir, true);
        db.reset_position_after_fast_sync(1, *SPARSE_MERKLE_PLACEHOLDER_HASH)
            .expect("reset");
        commit(&db, 2, &[(position_key(1), 10)]);
        assert_eq!(size_of(&db, 1), Some(10));
        drop(db);
        let db = open(&dir, true);
        assert_eq!(size_of(&db, 1), Some(10), "cold load");
    }

    /// Position storage turned on for a node whose history already commits
    /// a non-empty position root must refuse to open rather than start empty.
    #[test]
    fn enabling_on_a_ledger_with_unstored_positions_refuses_to_open() {
        // Reference node with storage on throughout supplies the true root.
        let reference_dir = TempPath::new();
        let root = {
            let db = open(&reference_dir, true);
            commit(&db, 0, &[(position_key(1), 10)]);
            position_root(&db)
        };

        let dir = TempPath::new();
        {
            let db = open(&dir, false);
            commit_with_root(&db, 0, &[(position_key(1), 10)], Some(root));
        }
        let err = match AptosDB::open(
            StorageDirPaths::from_path(dir.path()),
            false,
            NO_OP_STORAGE_PRUNER_CONFIG,
            RocksdbConfigs {
                enable_trading_native: true,
                ..Default::default()
            },
            BUFFERED_STATE_TARGET_ITEMS_FOR_TEST,
            DEFAULT_MAX_NUM_NODES_PER_LRU_CACHE_SHARD,
            None,
            HotStateConfig::default(),
        ) {
            Ok(_) => panic!("open must fail"),
            Err(err) => err,
        };
        assert!(
            err.to_string().contains("disagrees with the position root"),
            "{err}"
        );
    }

    /// Enabling on a ledger whose committed position root is the empty tree
    /// (feature on, no positions yet) is the normal rollout path and opens.
    #[test]
    fn enabling_on_a_ledger_with_an_empty_position_root_opens() {
        let dir = TempPath::new();
        {
            let db = open(&dir, false);
            commit_with_root(&db, 0, &[], Some(*SPARSE_MERKLE_PLACEHOLDER_HASH));
        }
        let db = open(&dir, true);
        commit(&db, 1, &[(position_key(1), 10)]);
        assert_eq!(size_of(&db, 1), Some(10));
    }

    /// A node with storage on throughout reopens cleanly against a ledger
    /// that commits position roots.
    #[test]
    fn reopening_with_matching_committed_roots_succeeds() {
        let dir = TempPath::new();
        {
            let db = open(&dir, true);
            commit(&db, 0, &[(position_key(1), 10)]);
            let root = position_root(&db);
            commit_with_root(&db, 1, &[], Some(root));
        }
        let db = open(&dir, true);
        assert_eq!(size_of(&db, 1), Some(10));
    }

    /// Generated blocks commit position roots that the storage pipeline
    /// reproduces, and reopen passes the open-time root check.
    #[test]
    fn generated_position_blocks_match_committed_roots() {
        use crate::db::test_helper::arb_blocks_to_commit_with_positions;
        use aptos_proptest_helpers::ValueGenerator;

        let dir = TempPath::new();
        let blocks = ValueGenerator::new().generate(arb_blocks_to_commit_with_positions());
        let mut last_root = None;
        {
            let db = open(&dir, true);
            let mut version = 0;
            for (txns, li) in &blocks {
                db.save_transactions_for_test(txns, version, Some(li), true)
                    .expect("commit");
                version += txns.len() as Version;
                last_root = txns
                    .last()
                    .unwrap()
                    .transaction_info()
                    .position_state_checkpoint_hash();
            }
            assert_eq!(Some(position_root(&db)), last_root);
        }
        let db = open(&dir, true);
        assert_eq!(Some(position_root(&db)), last_root);
    }

    /// A restore-mode open leaves the position store where it was persisted;
    /// the reset a replay runs first must bring it to the ledger tip, as a
    /// resumed restore's replay continues from there.
    #[test]
    fn restore_reset_catches_positions_up_to_the_ledger() {
        use crate::get_restore_handler::GetRestoreHandler;
        use std::sync::Arc;

        let dir = TempPath::new();
        let root = {
            let db = open(&dir, true);
            commit(&db, 0, &[(position_key(1), 10)]);
            commit(&db, 1, &[(position_key(2), 20)]);
            commit(&db, 2, &[(position_key(1), 11)]);
            position_root(&db)
        };
        // Lose the in-memory tip: only the oldest snapshot is on disk. The
        // ledger past it stands in for what a previous restore run replayed.
        {
            let db = open(&dir, true);
            let bundle = db.position().unwrap();
            crate::utils::truncation_helper::truncate_native_merkle_db(&bundle.store.merkle_db, 0)
                .unwrap();
        }
        let db = Arc::new(
            AptosDB::open_kv_only(
                StorageDirPaths::from_path(dir.path()),
                false,
                NO_OP_STORAGE_PRUNER_CONFIG,
                RocksdbConfigs {
                    enable_trading_native: true,
                    ..Default::default()
                },
                BUFFERED_STATE_TARGET_ITEMS_FOR_TEST,
                DEFAULT_MAX_NUM_NODES_PER_LRU_CACHE_SHARD,
                None,
            )
            .unwrap(),
        );
        assert_eq!(
            size_of(&db, 1),
            Some(10),
            "restore-mode open does not catch up"
        );
        db.get_restore_handler().reset_state_store().unwrap();
        assert_eq!(position_root(&db), root);
        assert_eq!(size_of(&db, 1), Some(11));
        assert_eq!(size_of(&db, 2), Some(20));
    }

    /// A readonly open loads the index: the snapshot cold-loads and the tail
    /// past it replays into the overlay, so readers see every position.
    #[test]
    fn readonly_open_loads_the_index() {
        let dir = TempPath::new();
        {
            let db = open(&dir, true);
            commit(&db, 0, &[(position_key(1), 10)]);
            commit(&db, 1, &[(position_key(2), 20)]);
            commit(&db, 2, &[(position_key(1), 11), (position_key(3), 30)]);
        }
        // Leave the tail past version 0 un-merklized.
        {
            let db = open(&dir, true);
            crate::utils::truncation_helper::truncate_native_merkle_db(
                &db.position().unwrap().store.merkle_db,
                0,
            )
            .unwrap();
        }
        let db = AptosDB::open(
            StorageDirPaths::from_path(dir.path()),
            true, /* readonly */
            NO_OP_STORAGE_PRUNER_CONFIG,
            RocksdbConfigs {
                enable_trading_native: true,
                ..Default::default()
            },
            BUFFERED_STATE_TARGET_ITEMS_FOR_TEST,
            DEFAULT_MAX_NUM_NODES_PER_LRU_CACHE_SHARD,
            None,
            HotStateConfig {
                delete_on_restart: false,
                ..Default::default()
            },
        )
        .expect("readonly open");
        assert_eq!(size_of(&db, 1), Some(11));
        assert_eq!(size_of(&db, 2), Some(20));
        assert_eq!(size_of(&db, 3), Some(30));
    }

    /// Both replays past a position snapshot refuse a gap they would have to
    /// materialize whole, rather than allocating without bound.
    #[test]
    fn replay_refuses_an_unbounded_gap() {
        use crate::native_store::{
            buffered_state::MAX_NATIVE_WRITE_SETS_AFTER_SNAPSHOT, bundle::NativeStoreBundle,
            PositionStore,
        };

        let dir = TempPath::new();
        let db = open(&dir, true);
        let err = NativeStoreBundle::<PositionStore>::write_sets_after_snapshot(
            &db.ledger_db,
            0,
            MAX_NATIVE_WRITE_SETS_AFTER_SNAPSHOT + 1,
        )
        .expect_err("gap above the limit");
        assert!(
            err.to_string().contains("Too many versions to replay"),
            "{err}"
        );
    }

    /// A serialized single order, told apart by `tag`.
    fn order_value(tag: u8) -> Vec<u8> {
        use aptos_types::state_store::native_order::{
            NativeSingleOrder, SingleOrderV1, TimeInForce,
        };
        NativeSingleOrder::V1(SingleOrderV1 {
            account: super::account(2),
            order_id: 0,
            client_order_id: None,
            price: u64::from(tag),
            orig_size: 1,
            remaining_size: 1,
            is_bid: true,
            trigger_condition: None,
            time_in_force: TimeInForce::Gtc,
            creation_time_micros: 0,
            unique_priority_idx: 0,
            metadata: vec![].into(),
        })
        .serialize()
        .unwrap()
    }

    fn order_key(order_id: u128) -> StateKey {
        StateKey::order(exchange(1), super::market(7), order_id)
    }

    fn commit_orders(
        db: &AptosDB,
        version: Version,
        positions: &[(StateKey, u64)],
        orders: &[(StateKey, Option<&[u8]>)],
    ) {
        commit_orders_with_root(db, version, positions, orders, None);
    }

    fn commit_orders_with_root(
        db: &AptosDB,
        version: Version,
        positions: &[(StateKey, u64)],
        orders: &[(StateKey, Option<&[u8]>)],
        order_root: Option<HashValue>,
    ) {
        db.save_transactions_for_test(
            &[block_with_orders(positions, orders, None, order_root)],
            version,
            None,
            true,
        )
        .expect("commit");
    }

    fn order_root(db: &AptosDB) -> HashValue {
        db.get_pre_committed_order_state_summary()
            .expect("order summary")
            .last_checkpoint()
            .root_hash()
    }

    /// The order store's live rows at its latest JMT snapshot, which must be
    /// at the ledger tip.
    fn order_rows(db: &AptosDB) -> BTreeMap<StateKey, Vec<u8>> {
        let order = db.order.as_ref().expect("order store attached");
        let tip = db.get_synced_version().unwrap().expect("synced version");
        let snapshot = order
            .store
            .merkle_db
            .latest_snapshot_version_at_or_before(tip)
            .unwrap();
        assert_eq!(snapshot, Some(tip), "order snapshot at the tip");
        order
            .store
            .snapshot_rows(tip)
            .unwrap()
            .map(|row| {
                let (key, value) = row.unwrap();
                (key, value.bytes().to_vec())
            })
            .collect()
    }

    fn position_row_keys(db: &AptosDB) -> Vec<StateKey> {
        let bundle = db.position().expect("position store attached");
        let tip = db.get_synced_version().unwrap().expect("synced version");
        let snapshot = bundle
            .store
            .merkle_db
            .latest_snapshot_version_at_or_before(tip)
            .unwrap()
            .expect("position snapshot");
        bundle
            .store
            .snapshot_rows(snapshot)
            .unwrap()
            .map(|row| row.unwrap().0)
            .collect()
    }

    /// Order writes land in the order store, latest-wins with deletes, and
    /// a reopen sees them from the JMT; positions in the same blocks stay
    /// in the position store.
    #[test]
    fn orders_commit_to_their_own_store_and_survive_reopen() {
        let dir = TempPath::new();
        {
            let db = open(&dir, true);
            commit_orders(&db, 0, &[(position_key(1), 10)], &[
                (order_key(1), Some(&order_value(b'a'))),
                (order_key(2), Some(&order_value(b'b'))),
            ]);
            commit_orders(&db, 1, &[], &[
                (order_key(1), None),
                (order_key(3), Some(&order_value(b'c'))),
            ]);
            commit_orders(&db, 2, &[(position_key(2), 20)], &[(
                order_key(2),
                Some(&order_value(b'B')),
            )]);
        }
        let db = open(&dir, true);
        assert_eq!(
            order_rows(&db),
            BTreeMap::from([
                (order_key(2), order_value(b'B')),
                (order_key(3), order_value(b'c')),
            ])
        );
        let positions = position_row_keys(&db);
        assert_eq!(positions.len(), 2, "{positions:?}");
        assert!(positions.contains(&position_key(1)) && positions.contains(&position_key(2)));
        assert_eq!(size_of(&db, 1), Some(10));
        assert_eq!(size_of(&db, 2), Some(20));
    }

    /// Flag on through v0, off for v1..=v2, on again: the reopen replays the
    /// gap into the order store.
    #[test]
    fn reenabling_replays_the_gap_into_the_order_store() {
        let dir = TempPath::new();
        {
            let db = open(&dir, true);
            commit_orders(&db, 0, &[], &[(order_key(1), Some(&order_value(b'a')))]);
        }
        {
            let db = open(&dir, false);
            assert!(db.order.is_none());
            commit_orders(&db, 1, &[], &[(order_key(1), Some(&order_value(b'b')))]);
            commit_orders(&db, 2, &[], &[(order_key(2), Some(&order_value(b'c')))]);
        }
        let db = open(&dir, true);
        assert_eq!(
            order_rows(&db),
            BTreeMap::from([
                (order_key(1), order_value(b'b')),
                (order_key(2), order_value(b'c')),
            ])
        );
    }

    /// Positions-only blocks leave the order store empty.
    #[test]
    fn position_writes_never_reach_the_order_store() {
        let dir = TempPath::new();
        {
            let db = open(&dir, true);
            commit(&db, 0, &[(position_key(1), 10)]);
        }
        let db = open(&dir, true);
        assert!(order_rows(&db).is_empty(), "no order was ever written");
        assert_eq!(size_of(&db, 1), Some(10));
    }

    /// A crash between the order commit and the ledger's progress write
    /// leaves order rows above the chain; the reopen truncates them.
    #[test]
    fn reopening_truncates_order_rows_ahead_of_the_ledger() {
        use crate::{
            native_state_committer::{
                new_sharded_kv_batches, InChunkPriorVersions, NativeStateCommitter,
            },
            utils::truncation_helper::get_native_commit_progress,
        };
        use aptos_crypto::hash::CryptoHash;
        use std::sync::Arc;

        let dir = TempPath::new();
        {
            let db = open(&dir, true);
            commit_orders(&db, 0, &[], &[(order_key(1), Some(&order_value(b'a')))]);
            commit_orders(&db, 1, &[], &[(order_key(2), Some(&order_value(b'b')))]);

            let order = db.order.as_ref().unwrap();
            let committer = NativeStateCommitter::new(Arc::clone(&order.store.kv_db));
            let mut batches = new_sharded_kv_batches();
            let mut in_chunk_prior = InChunkPriorVersions::new();
            let ahead = WriteOp::legacy_modification(order_value(b'x').into());
            committer
                .apply(
                    2,
                    std::iter::once((&order_key(1), &ahead)),
                    &mut batches,
                    &mut in_chunk_prior,
                )
                .unwrap();
            order.store.kv_db.commit(2, None, batches).unwrap();
            assert_eq!(
                get_native_commit_progress(&order.store.kv_db).unwrap(),
                Some(2)
            );
        }
        let db = open(&dir, true);
        let order = db.order.as_ref().unwrap();
        assert_eq!(
            get_native_commit_progress(&order.store.kv_db).unwrap(),
            Some(1)
        );
        let (version, value) = order
            .store
            .kv_db
            .get_value(order_key(1).hash(), 2)
            .unwrap()
            .expect("v0 row survives");
        assert_eq!(version, 0, "the row ahead of the ledger is gone");
        assert_eq!(value.bytes().as_ref(), order_value(b'a'));
        assert_eq!(
            order_rows(&db),
            BTreeMap::from([
                (order_key(1), order_value(b'a')),
                (order_key(2), order_value(b'b')),
            ])
        );
    }

    /// Commits wake the order value pruner, so superseded order rows are
    /// pruned while the node stays up, not only after a restart.
    #[test]
    fn commits_drive_the_order_value_pruner() {
        use crate::pruner::PrunerManager;
        use aptos_config::config::{LedgerPrunerConfig, PrunerConfig};
        use aptos_crypto::hash::CryptoHash;

        let dir = TempPath::new();
        let db = AptosDB::open(
            StorageDirPaths::from_path(dir.path()),
            false,
            PrunerConfig {
                ledger_pruner_config: LedgerPrunerConfig {
                    enable: true,
                    prune_window: 0,
                    batch_size: 1,
                    user_pruning_window_offset: 0,
                },
                ..NO_OP_STORAGE_PRUNER_CONFIG
            },
            RocksdbConfigs {
                enable_trading_native: true,
                ..Default::default()
            },
            BUFFERED_STATE_TARGET_ITEMS_FOR_TEST,
            DEFAULT_MAX_NUM_NODES_PER_LRU_CACHE_SHARD,
            None,
            HotStateConfig::default(),
        )
        .expect("open");
        commit_orders(&db, 0, &[], &[(order_key(1), Some(&order_value(b'a')))]);
        commit_orders(&db, 1, &[], &[(order_key(1), Some(&order_value(b'b')))]);
        commit_orders(&db, 2, &[], &[(order_key(2), Some(&order_value(b'c')))]);

        let order = db.order.as_ref().unwrap();
        let value_pruner = &order.store.pruner.as_ref().unwrap().value_pruner;
        value_pruner.wait_for_pruner().unwrap();
        assert_eq!(value_pruner.get_min_readable_version(), 2);
        assert!(
            order
                .store
                .kv_db
                .get_value(order_key(1).hash(), 0)
                .unwrap()
                .is_none(),
            "the superseded v0 row is pruned"
        );
        let (version, _) = order
            .store
            .kv_db
            .get_value(order_key(1).hash(), 2)
            .unwrap()
            .expect("live row kept");
        assert_eq!(version, 1);
    }

    /// Storage enabled on a running chain, as `test_enable_native_positions_on_running_chain`
    /// does: blocks without order writes must keep committing.
    #[test]
    fn enabling_on_a_running_chain_then_committing_without_orders() {
        let dir = TempPath::new();
        {
            let db = open(&dir, false);
            commit(&db, 0, &[]);
            commit(&db, 1, &[]);
        }
        {
            let db = open(&dir, true);
            commit(&db, 2, &[(position_key(1), 10)]);
            commit(&db, 3, &[]);
        }
        let db = open(&dir, true);
        commit(&db, 4, &[]);
        assert_eq!(size_of(&db, 1), Some(10));
    }

    /// The order tree follows the chain through blocks with no order writes,
    /// so it persists snapshots and a reopen replays only past the latest.
    /// Otherwise a reopen replays from version 0, which a restored or pruned
    /// ledger cannot serve.
    #[test]
    fn order_snapshots_track_the_chain_without_order_writes() {
        let dir = TempPath::new();
        {
            let db = open(&dir, true);
            commit(&db, 0, &[(position_key(1), 10)]);
            commit(&db, 1, &[]);
            commit(&db, 2, &[]);
        }
        let db = open(&dir, true);
        let order = db.order.as_ref().expect("order store attached");
        assert_eq!(
            order
                .store
                .merkle_db
                .latest_snapshot_version_at_or_before(Version::MAX)
                .unwrap(),
            Some(2),
        );
    }

    /// A serialized collateral entry, told apart by `tag`.
    fn collateral_value(tag: u8) -> Vec<u8> {
        use aptos_types::state_store::native_collateral::NativeCollateral;
        NativeCollateral::V1 {
            primary_offset: 1 << 63,
            secondaries: vec![],
            reserved: u64::from(tag),
        }
        .serialize()
        .unwrap()
    }

    fn collateral_key(account: u8) -> StateKey {
        use aptos_types::state_store::state_key::inner::CollateralScope;
        StateKey::collateral(exchange(1), super::account(account), CollateralScope::Cross)
    }

    fn commit_collateral(
        db: &AptosDB,
        version: Version,
        positions: &[(StateKey, u64)],
        collateral: &[(StateKey, Option<&[u8]>)],
    ) {
        commit_collateral_with_root(db, version, positions, collateral, None);
    }

    fn commit_collateral_with_root(
        db: &AptosDB,
        version: Version,
        positions: &[(StateKey, u64)],
        collateral: &[(StateKey, Option<&[u8]>)],
        collateral_root: Option<HashValue>,
    ) {
        db.save_transactions_for_test(
            &[block_with_collateral(
                positions,
                collateral,
                collateral_root,
            )],
            version,
            None,
            true,
        )
        .expect("commit");
    }

    fn collateral_root(db: &AptosDB) -> HashValue {
        db.get_pre_committed_collateral_state_summary()
            .expect("collateral summary")
            .last_checkpoint()
            .root_hash()
    }

    /// A node whose collateral store disagrees with the collateral root the
    /// ledger commits refuses to open: here storage is enabled on a node that
    /// committed collateral it never stored.
    #[test]
    fn reopening_refuses_a_collateral_store_that_disagrees_with_the_committed_root() {
        let root = {
            let reference_dir = TempPath::new();
            let db = open(&reference_dir, true);
            commit_collateral(&db, 0, &[], &[(
                collateral_key(1),
                Some(&collateral_value(b'a')),
            )]);
            collateral_root(&db)
        };

        let dir = TempPath::new();
        {
            let db = open(&dir, false);
            commit_collateral_with_root(
                &db,
                0,
                &[],
                &[(collateral_key(1), Some(&collateral_value(b'a')))],
                Some(root),
            );
        }
        let err = match AptosDB::open(
            StorageDirPaths::from_path(dir.path()),
            false,
            NO_OP_STORAGE_PRUNER_CONFIG,
            RocksdbConfigs {
                enable_trading_native: true,
                ..Default::default()
            },
            BUFFERED_STATE_TARGET_ITEMS_FOR_TEST,
            DEFAULT_MAX_NUM_NODES_PER_LRU_CACHE_SHARD,
            None,
            HotStateConfig::default(),
        ) {
            Ok(_) => panic!("open must fail"),
            Err(err) => err,
        };
        assert!(
            err.to_string()
                .contains("disagrees with the collateral root"),
            "{err}"
        );
    }

    /// A node with storage on throughout reopens cleanly against a ledger
    /// that commits collateral roots.
    #[test]
    fn reopening_with_matching_collateral_roots_succeeds() {
        let dir = TempPath::new();
        {
            let db = open(&dir, true);
            commit_collateral(&db, 0, &[], &[(
                collateral_key(1),
                Some(&collateral_value(b'a')),
            )]);
            let root = collateral_root(&db);
            commit_collateral_with_root(&db, 1, &[], &[], Some(root));
        }
        let db = open(&dir, true);
        assert_eq!(
            collateral_rows(&db),
            BTreeMap::from([(collateral_key(1), collateral_value(b'a'))])
        );
    }

    /// Enabling on a ledger whose committed collateral root is the empty tree
    /// (roots on, no collateral yet) is the normal rollout path and opens.
    #[test]
    fn enabling_on_a_ledger_with_an_empty_collateral_root_opens() {
        let dir = TempPath::new();
        {
            let db = open(&dir, false);
            commit_collateral_with_root(&db, 0, &[], &[], Some(*SPARSE_MERKLE_PLACEHOLDER_HASH));
        }
        let db = open(&dir, true);
        commit_collateral(&db, 1, &[], &[(
            collateral_key(1),
            Some(&collateral_value(b'a')),
        )]);
        assert_eq!(collateral_rows(&db).len(), 1);
    }

    /// Generated blocks commit collateral roots that the storage pipeline
    /// reproduces, and reopen passes the open-time root check.
    #[test]
    fn generated_collateral_blocks_match_committed_roots() {
        use crate::db::test_helper::arb_blocks_to_commit_with_collateral;
        use aptos_proptest_helpers::ValueGenerator;

        let dir = TempPath::new();
        let blocks = ValueGenerator::new().generate(arb_blocks_to_commit_with_collateral());
        let mut last_root = None;
        {
            let db = open(&dir, true);
            let mut version = 0;
            for (txns, li) in &blocks {
                db.save_transactions_for_test(txns, version, Some(li), true)
                    .expect("commit");
                version += txns.len() as Version;
                last_root = txns
                    .last()
                    .unwrap()
                    .transaction_info()
                    .collateral_state_checkpoint_hash();
            }
            assert_eq!(Some(collateral_root(&db)), last_root);
        }
        let db = open(&dir, true);
        assert_eq!(Some(collateral_root(&db)), last_root);
    }

    /// A restore-mode open leaves the collateral store where it was
    /// persisted; the reset a replay runs first brings it to the ledger tip.
    #[test]
    fn restore_reset_catches_collateral_up_to_the_ledger() {
        use crate::get_restore_handler::GetRestoreHandler;
        use aptos_storage_interface::state_store::collateral::CollateralKey;
        use aptos_types::state_store::{
            native_collateral::NativeCollateral, state_key::inner::CollateralScope,
        };
        use std::sync::Arc;

        fn read(db: &AptosDB, account: u8) -> Option<NativeCollateral> {
            let bundle = db.collateral().expect("collateral store attached");
            let tip = bundle.collateral.lock().clone();
            let key = CollateralKey {
                exchange: exchange(1),
                account: super::account(account),
                scope: CollateralScope::Cross,
            };
            bundle
                .collateral_base
                .with_view(&tip, |view| view.get(&key))
        }
        fn decoded(tag: u8) -> NativeCollateral {
            NativeCollateral::deserialize(&collateral_value(tag)).unwrap()
        }

        let dir = TempPath::new();
        let root = {
            let db = open(&dir, true);
            commit_collateral(&db, 0, &[], &[(
                collateral_key(1),
                Some(&collateral_value(b'a')),
            )]);
            commit_collateral(&db, 1, &[], &[(
                collateral_key(2),
                Some(&collateral_value(b'b')),
            )]);
            commit_collateral(&db, 2, &[], &[(
                collateral_key(1),
                Some(&collateral_value(b'c')),
            )]);
            collateral_root(&db)
        };
        // Lose the in-memory tip: only the oldest snapshot is on disk. The
        // ledger past it stands in for what a previous restore run replayed.
        {
            let db = open(&dir, true);
            let bundle = db.collateral().unwrap();
            crate::utils::truncation_helper::truncate_native_merkle_db(&bundle.store.merkle_db, 0)
                .unwrap();
        }
        let db = Arc::new(
            AptosDB::open_kv_only(
                StorageDirPaths::from_path(dir.path()),
                false,
                NO_OP_STORAGE_PRUNER_CONFIG,
                RocksdbConfigs {
                    enable_trading_native: true,
                    ..Default::default()
                },
                BUFFERED_STATE_TARGET_ITEMS_FOR_TEST,
                DEFAULT_MAX_NUM_NODES_PER_LRU_CACHE_SHARD,
                None,
            )
            .unwrap(),
        );
        assert_eq!(
            read(&db, 1),
            Some(decoded(b'a')),
            "restore-mode open does not catch up"
        );
        assert_eq!(read(&db, 2), None);
        db.get_restore_handler().reset_state_store().unwrap();
        assert_eq!(collateral_root(&db), root);
        assert_eq!(read(&db, 1), Some(decoded(b'c')));
        assert_eq!(read(&db, 2), Some(decoded(b'b')));
    }

    /// Fast sync to a target whose collateral root is the empty-tree
    /// placeholder, then commit collateral on top.
    #[test]
    fn fast_sync_to_an_empty_collateral_tree_then_commit() {
        let dir = TempPath::new();
        {
            let db = open(&dir, false);
            commit_collateral(&db, 0, &[], &[]);
            commit_collateral(&db, 1, &[], &[]);
        }
        let db = open(&dir, true);
        db.reset_collateral_after_fast_sync(1, *SPARSE_MERKLE_PLACEHOLDER_HASH)
            .expect("reset");
        commit_collateral(&db, 2, &[], &[(
            collateral_key(1),
            Some(&collateral_value(b'a')),
        )]);
        assert_eq!(collateral_rows(&db).len(), 1);
        drop(db);
        let db = open(&dir, true);
        assert_eq!(collateral_rows(&db).len(), 1, "cold load");
    }

    /// Fast sync streams the collateral snapshot a target commits a root for,
    /// finalizes onto it, and reopens past the open-time root check.
    #[test]
    fn fast_sync_restores_collateral_then_commits() {
        use aptos_storage_interface::{
            state_store::collateral::CollateralKey, DbWriter, StateKind,
        };
        use aptos_types::{
            aggregate_signature::AggregateSignature,
            block_info::BlockInfo,
            ledger_info::{LedgerInfo, LedgerInfoWithSignatures},
            state_store::{
                native_collateral::NativeCollateral, state_key::inner::CollateralScope,
                state_value::StateValue,
            },
        };

        /// A block with one main-state write, so main state has a snapshot
        /// to restore, and `roots` (position, collateral) committed, with
        /// the empty order tree.
        fn block(
            seq: u8,
            collateral: &[(StateKey, Option<&[u8]>)],
            roots: Option<(HashValue, HashValue)>,
        ) -> TransactionToCommit {
            let txn_info = TransactionInfo::builder_v1()
                .transaction_hash(HashValue::random())
                .state_change_hash(HashValue::random())
                .event_root_hash(HashValue::random())
                .state_checkpoint_hash(HashValue::random())
                .gas_used(0)
                .status(ExecutionStatus::Success)
                .maybe_position_state_checkpoint_hash(roots.map(|(position, _)| position))
                .maybe_order_state_checkpoint_hash(roots.map(|_| *SPARSE_MERKLE_PLACEHOLDER_HASH))
                .maybe_collateral_state_checkpoint_hash(roots.map(|(_, collateral)| collateral))
                .build();
            let mut write_set = WriteSet::new_for_test(vec![(
                StateKey::raw(&[seq]),
                Some(StateValue::new_legacy(vec![seq].into())),
            )])
            .into_v1();
            write_set.add_native_collateral(
                collateral
                    .iter()
                    .map(|(key, value)| {
                        let op = match value {
                            Some(bytes) => WriteOp::legacy_modification(bytes.to_vec().into()),
                            None => WriteOp::legacy_deletion(),
                        };
                        (key.clone(), NativeCollateralOp::from_write_op(op))
                    })
                    .collect(),
            );
            TransactionToCommit::new(
                Transaction::block_epilogue_v0(HashValue::zero(), BlockEndInfo::new_empty()),
                txn_info,
                write_set,
                vec![],
                false,
                TransactionAuxiliaryData::default(),
            )
        }
        fn restore(
            src: &AptosDB,
            dst: &AptosDB,
            version: Version,
            kind: StateKind,
            root: HashValue,
        ) {
            let num_items = src.get_state_item_count(version, kind).unwrap();
            let mut receiver = dst
                .get_state_snapshot_receiver(version, root, kind)
                .unwrap();
            let mut first_index = 0;
            while first_index < num_items {
                let chunk = src
                    .get_state_value_chunk_with_proof(version, first_index, 1, kind)
                    .unwrap();
                first_index += chunk.raw_values.len();
                receiver.add_chunk(chunk.raw_values, chunk.proof).unwrap();
            }
            receiver.finish_box().unwrap();
        }
        fn read(db: &AptosDB, account: u8) -> Option<NativeCollateral> {
            let bundle = db.collateral().expect("collateral store attached");
            let tip = bundle.collateral.lock().clone();
            let key = CollateralKey {
                exchange: exchange(1),
                account: super::account(account),
                scope: CollateralScope::Cross,
            };
            bundle
                .collateral_base
                .with_view(&tip, |view| view.get(&key))
        }
        fn decoded(tag: u8) -> NativeCollateral {
            NativeCollateral::deserialize(&collateral_value(tag)).unwrap()
        }

        let (a, b, c) = (
            collateral_value(b'a'),
            collateral_value(b'b'),
            collateral_value(b'c'),
        );
        let writes: Vec<Vec<(StateKey, Option<&[u8]>)>> = vec![
            vec![(collateral_key(1), Some(&a)), (collateral_key(2), Some(&b))],
            vec![(collateral_key(1), None), (collateral_key(3), Some(&c))],
        ];
        let target = writes.len() as Version - 1;
        // A reference node supplies the roots the target commits.
        let roots = {
            let dir = TempPath::new();
            let db = open(&dir, true);
            for (version, w) in writes.iter().enumerate() {
                commit_collateral(&db, version as Version, &[], w);
            }
            (position_root(&db), collateral_root(&db))
        };
        let src_dir = TempPath::new();
        let src = open(&src_dir, true);
        for (version, w) in writes.iter().enumerate() {
            let version = version as Version;
            src.save_transactions_for_test(
                &[block(
                    version as u8,
                    w,
                    (version == target).then_some(roots),
                )],
                version,
                None,
                true,
            )
            .unwrap();
        }
        assert_eq!(collateral_root(&src), roots.1);

        let dst_dir = TempPath::new();
        {
            let dst = open(&dst_dir, true);
            let main_root = src.state_store.get_root_hash(target).unwrap();
            restore(&src, &dst, target, StateKind::MainState, main_root);
            restore(&src, &dst, target, StateKind::Collateral, roots.1);
            let ledger_info = LedgerInfoWithSignatures::new(
                LedgerInfo::new(
                    BlockInfo::new(
                        0,
                        0,
                        HashValue::zero(),
                        src.get_accumulator_root_hash(target).unwrap(),
                        target,
                        0,
                        None,
                    ),
                    HashValue::zero(),
                ),
                AggregateSignature::empty(),
            );
            dst.finalize_state_snapshot(
                target,
                src.get_transaction_outputs(target, 1, target).unwrap(),
                &[ledger_info],
            )
            .unwrap();

            assert_eq!(collateral_root(&dst), roots.1);
            assert_eq!(collateral_rows(&dst), collateral_rows(&src));
            assert_eq!(read(&dst, 1), None);
            assert_eq!(read(&dst, 2), Some(decoded(b'b')));
            assert_eq!(read(&dst, 3), Some(decoded(b'c')));
        }

        let dst = open(&dst_dir, true);
        assert_eq!(collateral_root(&dst), roots.1, "cold load");
        assert_eq!(read(&dst, 3), Some(decoded(b'c')));
        commit_collateral(&dst, target + 1, &[], &[(
            collateral_key(2),
            Some(&collateral_value(b'd')),
        )]);
        assert_eq!(read(&dst, 2), Some(decoded(b'd')));
        assert_eq!(read(&dst, 3), Some(decoded(b'c')));
    }

    /// The collateral store's live rows at its latest JMT snapshot, which
    /// must be at the ledger tip.
    fn collateral_rows(db: &AptosDB) -> BTreeMap<StateKey, Vec<u8>> {
        let collateral = db.collateral.as_ref().expect("collateral store attached");
        let tip = db.get_synced_version().unwrap().expect("synced version");
        let snapshot = collateral
            .store
            .merkle_db
            .latest_snapshot_version_at_or_before(tip)
            .unwrap();
        assert_eq!(snapshot, Some(tip), "collateral snapshot at the tip");
        collateral
            .store
            .snapshot_rows(tip)
            .unwrap()
            .map(|row| {
                let (key, value) = row.unwrap();
                (key, value.bytes().to_vec())
            })
            .collect()
    }

    /// Collateral writes land in the collateral store, latest-wins with
    /// deletes, and a reopen sees them from the JMT; positions in the same
    /// blocks stay in the position store.
    #[test]
    fn collateral_commits_to_its_own_store_and_survives_reopen() {
        let dir = TempPath::new();
        {
            let db = open(&dir, true);
            commit_collateral(&db, 0, &[(position_key(1), 10)], &[
                (collateral_key(1), Some(&collateral_value(b'a'))),
                (collateral_key(2), Some(&collateral_value(b'b'))),
            ]);
            commit_collateral(&db, 1, &[], &[
                (collateral_key(1), None),
                (collateral_key(3), Some(&collateral_value(b'c'))),
            ]);
            commit_collateral(&db, 2, &[(position_key(2), 20)], &[(
                collateral_key(2),
                Some(&collateral_value(b'B')),
            )]);
        }
        let db = open(&dir, true);
        assert_eq!(
            collateral_rows(&db),
            BTreeMap::from([
                (collateral_key(2), collateral_value(b'B')),
                (collateral_key(3), collateral_value(b'c')),
            ])
        );
        let positions = position_row_keys(&db);
        assert_eq!(positions.len(), 2, "{positions:?}");
        assert!(order_rows(&db).is_empty(), "no order was ever written");
        assert_eq!(size_of(&db, 1), Some(10));
        assert_eq!(size_of(&db, 2), Some(20));
    }

    /// Flag on through v0, off for v1..=v2, on again: the reopen replays the
    /// gap into the collateral store.
    #[test]
    fn reenabling_replays_the_gap_into_the_collateral_store() {
        let dir = TempPath::new();
        {
            let db = open(&dir, true);
            commit_collateral(&db, 0, &[], &[(
                collateral_key(1),
                Some(&collateral_value(b'a')),
            )]);
        }
        {
            let db = open(&dir, false);
            assert!(db.collateral.as_ref().is_none());
            commit_collateral(&db, 1, &[], &[(
                collateral_key(1),
                Some(&collateral_value(b'b')),
            )]);
            commit_collateral(&db, 2, &[], &[(
                collateral_key(2),
                Some(&collateral_value(b'c')),
            )]);
        }
        let db = open(&dir, true);
        assert_eq!(
            collateral_rows(&db),
            BTreeMap::from([
                (collateral_key(1), collateral_value(b'b')),
                (collateral_key(2), collateral_value(b'c')),
            ])
        );
    }

    /// Position and order writes leave the collateral store empty.
    #[test]
    fn other_native_writes_never_reach_the_collateral_store() {
        let dir = TempPath::new();
        {
            let db = open(&dir, true);
            commit_orders(&db, 0, &[(position_key(1), 10)], &[(
                order_key(1),
                Some(&order_value(b'a')),
            )]);
        }
        let db = open(&dir, true);
        assert!(
            collateral_rows(&db).is_empty(),
            "no collateral was ever written"
        );
        assert_eq!(order_rows(&db).len(), 1);
        assert_eq!(size_of(&db, 1), Some(10));
    }

    /// A crash between the collateral commit and the ledger's progress write
    /// leaves collateral rows above the chain; the reopen truncates them.
    #[test]
    fn reopening_truncates_collateral_rows_ahead_of_the_ledger() {
        use crate::{
            native_state_committer::{
                new_sharded_kv_batches, InChunkPriorVersions, NativeStateCommitter,
            },
            utils::truncation_helper::get_native_commit_progress,
        };
        use aptos_crypto::hash::CryptoHash;
        use std::sync::Arc;

        let dir = TempPath::new();
        {
            let db = open(&dir, true);
            commit_collateral(&db, 0, &[], &[(
                collateral_key(1),
                Some(&collateral_value(b'a')),
            )]);
            commit_collateral(&db, 1, &[], &[(
                collateral_key(2),
                Some(&collateral_value(b'b')),
            )]);

            let collateral = db.collateral.as_ref().unwrap();
            let committer = NativeStateCommitter::new(Arc::clone(&collateral.store.kv_db));
            let mut batches = new_sharded_kv_batches();
            let mut in_chunk_prior = InChunkPriorVersions::new();
            let ahead = WriteOp::legacy_modification(collateral_value(b'x').into());
            committer
                .apply(
                    2,
                    std::iter::once((&collateral_key(1), &ahead)),
                    &mut batches,
                    &mut in_chunk_prior,
                )
                .unwrap();
            collateral.store.kv_db.commit(2, None, batches).unwrap();
            assert_eq!(
                get_native_commit_progress(&collateral.store.kv_db).unwrap(),
                Some(2)
            );
        }
        let db = open(&dir, true);
        let collateral = db.collateral.as_ref().unwrap();
        assert_eq!(
            get_native_commit_progress(&collateral.store.kv_db).unwrap(),
            Some(1)
        );
        let (version, value) = collateral
            .store
            .kv_db
            .get_value(collateral_key(1).hash(), 2)
            .unwrap()
            .expect("v0 row survives");
        assert_eq!(version, 0, "the row ahead of the ledger is gone");
        assert_eq!(value.bytes().as_ref(), collateral_value(b'a'));
        assert_eq!(
            collateral_rows(&db),
            BTreeMap::from([
                (collateral_key(1), collateral_value(b'a')),
                (collateral_key(2), collateral_value(b'b')),
            ])
        );
    }

    /// Commits wake the collateral value pruner, so superseded collateral
    /// rows are pruned while the node stays up, not only after a restart.
    #[test]
    fn commits_drive_the_collateral_value_pruner() {
        use crate::pruner::PrunerManager;
        use aptos_config::config::{LedgerPrunerConfig, PrunerConfig};
        use aptos_crypto::hash::CryptoHash;

        let dir = TempPath::new();
        let db = AptosDB::open(
            StorageDirPaths::from_path(dir.path()),
            false,
            PrunerConfig {
                ledger_pruner_config: LedgerPrunerConfig {
                    enable: true,
                    prune_window: 0,
                    batch_size: 1,
                    user_pruning_window_offset: 0,
                },
                ..NO_OP_STORAGE_PRUNER_CONFIG
            },
            RocksdbConfigs {
                enable_trading_native: true,
                ..Default::default()
            },
            BUFFERED_STATE_TARGET_ITEMS_FOR_TEST,
            DEFAULT_MAX_NUM_NODES_PER_LRU_CACHE_SHARD,
            None,
            HotStateConfig::default(),
        )
        .expect("open");
        commit_collateral(&db, 0, &[], &[(
            collateral_key(1),
            Some(&collateral_value(b'a')),
        )]);
        commit_collateral(&db, 1, &[], &[(
            collateral_key(1),
            Some(&collateral_value(b'b')),
        )]);
        commit_collateral(&db, 2, &[], &[(
            collateral_key(2),
            Some(&collateral_value(b'c')),
        )]);

        let collateral = db.collateral.as_ref().unwrap();
        let value_pruner = &collateral.store.pruner.as_ref().unwrap().value_pruner;
        value_pruner.wait_for_pruner().unwrap();
        assert_eq!(value_pruner.get_min_readable_version(), 2);
        assert!(
            collateral
                .store
                .kv_db
                .get_value(collateral_key(1).hash(), 0)
                .unwrap()
                .is_none(),
            "the superseded v0 row is pruned"
        );
        let (version, _) = collateral
            .store
            .kv_db
            .get_value(collateral_key(1).hash(), 2)
            .unwrap()
            .expect("live row kept");
        assert_eq!(version, 1);
    }

    /// The collateral tree follows the chain through blocks with no
    /// collateral writes, so it persists snapshots and a reopen replays only
    /// past the latest.
    #[test]
    fn collateral_snapshots_track_the_chain_without_collateral_writes() {
        let dir = TempPath::new();
        {
            let db = open(&dir, true);
            commit(&db, 0, &[(position_key(1), 10)]);
            commit(&db, 1, &[]);
            commit(&db, 2, &[]);
        }
        let db = open(&dir, true);
        let collateral = db.collateral.as_ref().expect("collateral store attached");
        assert_eq!(
            collateral
                .store
                .merkle_db
                .latest_snapshot_version_at_or_before(Version::MAX)
                .unwrap(),
            Some(2),
        );
    }

    /// The collateral index follows commits through the published tip, folds
    /// into its base, and cold-loads the same collateral from the collateral
    /// JMT on reopen.
    #[test]
    fn collateral_index_follows_commits_and_cold_loads() {
        use aptos_storage_interface::{state_store::collateral::CollateralKey, DbWriter};
        use aptos_types::state_store::{
            native_collateral::NativeCollateral, state_key::inner::CollateralScope,
        };

        fn key(account: u8) -> CollateralKey {
            CollateralKey {
                exchange: exchange(1),
                account: super::account(account),
                scope: CollateralScope::Cross,
            }
        }
        fn read(db: &AptosDB, account: u8) -> Option<NativeCollateral> {
            let bundle = db.collateral().expect("collateral store attached");
            let tip = bundle.collateral.lock().clone();
            bundle
                .collateral_base
                .with_view(&tip, |view| view.get(&key(account)))
        }
        fn decoded(tag: u8) -> NativeCollateral {
            NativeCollateral::deserialize(&collateral_value(tag)).unwrap()
        }

        let dir = TempPath::new();
        {
            let db = open(&dir, true);
            commit_collateral(&db, 0, &[], &[
                (collateral_key(1), Some(&collateral_value(b'a'))),
                (collateral_key(2), Some(&collateral_value(b'b'))),
            ]);
            commit_collateral(&db, 1, &[], &[
                (collateral_key(1), None),
                (collateral_key(3), Some(&collateral_value(b'c'))),
            ]);
            assert_eq!(read(&db, 1), None);
            assert_eq!(read(&db, 2), Some(decoded(b'b')));
            assert_eq!(read(&db, 3), Some(decoded(b'c')));

            let bundle = db.collateral().unwrap();
            let tip = bundle.collateral.lock().clone();
            db.advance_collateral_base(Some(&tip)).unwrap();
            assert_eq!(bundle.collateral_base.version(), Some(1));
            bundle
                .collateral_base
                .read(|view| assert_eq!(view.num_entries(), 2));
        }
        let db = open(&dir, true);
        let bundle = db.collateral().unwrap();
        bundle.collateral_base.read(|view| {
            assert_eq!(view.version(), Some(1), "cold-loaded at the snapshot");
            assert_eq!(view.num_entries(), 2);
        });
        assert_eq!(read(&db, 2), Some(decoded(b'b')));
        assert_eq!(read(&db, 3), Some(decoded(b'c')));
    }

    /// The order index follows commits through the published tip, folds into
    /// its base, and cold-loads the same orders from the order JMT on reopen.
    #[test]
    fn order_index_follows_commits_and_cold_loads() {
        use aptos_storage_interface::{
            state_store::orders::{NativeOrder, OrderKey},
            DbWriter,
        };
        use aptos_types::state_store::native_order::{
            NativeSingleOrder, SingleOrderV1, TimeInForce,
        };

        fn order(order_id: u128, price: u64) -> NativeSingleOrder {
            NativeSingleOrder::V1(SingleOrderV1 {
                account: super::account(2),
                order_id,
                client_order_id: None,
                price,
                orig_size: 10,
                remaining_size: 10,
                is_bid: true,
                trigger_condition: None,
                time_in_force: TimeInForce::Gtc,
                creation_time_micros: 0,
                unique_priority_idx: order_id,
                metadata: vec![].into(),
            })
        }
        fn bytes(order_id: u128, price: u64) -> Vec<u8> {
            order(order_id, price).serialize().unwrap()
        }
        fn key(order_id: u128) -> OrderKey {
            OrderKey::Single {
                exchange: exchange(1),
                market: super::market(7),
                order_id,
            }
        }
        fn read(db: &AptosDB, order_id: u128) -> Option<NativeOrder> {
            let bundle = db.order().expect("order store attached");
            let tip = bundle.orders.lock().clone();
            bundle
                .order_base
                .with_view(&tip, |view| view.get(&key(order_id)))
        }

        let dir = TempPath::new();
        {
            let db = open(&dir, true);
            commit_orders(&db, 0, &[], &[
                (order_key(1), Some(&bytes(1, 100))),
                (order_key(2), Some(&bytes(2, 101))),
            ]);
            commit_orders(&db, 1, &[], &[
                (order_key(1), None),
                (order_key(3), Some(&bytes(3, 102))),
            ]);
            assert_eq!(read(&db, 1), None);
            assert_eq!(read(&db, 2), Some(NativeOrder::Single(order(2, 101))));
            assert_eq!(read(&db, 3), Some(NativeOrder::Single(order(3, 102))));

            let bundle = db.order().unwrap();
            let tip = bundle.orders.lock().clone();
            db.advance_order_base(Some(&tip)).unwrap();
            assert_eq!(bundle.order_base.version(), Some(1));
            bundle
                .order_base
                .read(|view| assert_eq!(view.num_orders(), 2));
        }
        let db = open(&dir, true);
        let bundle = db.order().unwrap();
        bundle.order_base.read(|view| {
            assert_eq!(view.version(), Some(1), "cold-loaded at the snapshot");
            assert_eq!(view.num_orders(), 2);
        });
        assert_eq!(read(&db, 2), Some(NativeOrder::Single(order(2, 101))));
        assert_eq!(read(&db, 3), Some(NativeOrder::Single(order(3, 102))));
    }

    /// A node whose order store disagrees with the order root the ledger
    /// commits refuses to open: here storage is enabled on a node that
    /// committed orders it never stored.
    #[test]
    fn reopening_refuses_an_order_store_that_disagrees_with_the_committed_root() {
        let root = {
            let reference_dir = TempPath::new();
            let db = open(&reference_dir, true);
            commit_orders(&db, 0, &[], &[(order_key(1), Some(&order_value(b'a')))]);
            order_root(&db)
        };

        let dir = TempPath::new();
        {
            let db = open(&dir, false);
            commit_orders_with_root(
                &db,
                0,
                &[],
                &[(order_key(1), Some(&order_value(b'a')))],
                Some(root),
            );
        }
        let err = match AptosDB::open(
            StorageDirPaths::from_path(dir.path()),
            false,
            NO_OP_STORAGE_PRUNER_CONFIG,
            RocksdbConfigs {
                enable_trading_native: true,
                ..Default::default()
            },
            BUFFERED_STATE_TARGET_ITEMS_FOR_TEST,
            DEFAULT_MAX_NUM_NODES_PER_LRU_CACHE_SHARD,
            None,
            HotStateConfig::default(),
        ) {
            Ok(_) => panic!("open must fail"),
            Err(err) => err,
        };
        assert!(
            err.to_string().contains("disagrees with the order root"),
            "{err}"
        );
    }

    /// A node with storage on throughout reopens cleanly against a ledger
    /// that commits order roots.
    #[test]
    fn reopening_with_matching_order_roots_succeeds() {
        let dir = TempPath::new();
        {
            let db = open(&dir, true);
            commit_orders(&db, 0, &[], &[(order_key(1), Some(&order_value(b'a')))]);
            let root = order_root(&db);
            commit_orders_with_root(&db, 1, &[], &[], Some(root));
        }
        let db = open(&dir, true);
        assert_eq!(
            order_rows(&db),
            BTreeMap::from([(order_key(1), order_value(b'a'))])
        );
    }

    /// Enabling on a ledger whose committed order root is the empty tree
    /// (roots on, no orders yet) is the normal rollout path and opens.
    #[test]
    fn enabling_on_a_ledger_with_an_empty_order_root_opens() {
        let dir = TempPath::new();
        {
            let db = open(&dir, false);
            commit_orders_with_root(&db, 0, &[], &[], Some(*SPARSE_MERKLE_PLACEHOLDER_HASH));
        }
        let db = open(&dir, true);
        commit_orders(&db, 1, &[], &[(order_key(1), Some(&order_value(b'a')))]);
        assert_eq!(order_rows(&db).len(), 1);
    }

    /// Generated blocks commit order roots that the storage pipeline
    /// reproduces, and reopen passes the open-time root check.
    #[test]
    fn generated_order_blocks_match_committed_roots() {
        use crate::db::test_helper::arb_blocks_to_commit_with_orders;
        use aptos_proptest_helpers::ValueGenerator;

        let dir = TempPath::new();
        let blocks = ValueGenerator::new().generate(arb_blocks_to_commit_with_orders());
        let mut last_root = None;
        {
            let db = open(&dir, true);
            let mut version = 0;
            for (txns, li) in &blocks {
                db.save_transactions_for_test(txns, version, Some(li), true)
                    .expect("commit");
                version += txns.len() as Version;
                last_root = txns
                    .last()
                    .unwrap()
                    .transaction_info()
                    .order_state_checkpoint_hash();
            }
            assert_eq!(Some(order_root(&db)), last_root);
        }
        let db = open(&dir, true);
        assert_eq!(Some(order_root(&db)), last_root);
    }

    /// A restore-mode open leaves the order store where it was persisted;
    /// the reset a replay runs first brings it to the ledger tip.
    #[test]
    fn restore_reset_catches_orders_up_to_the_ledger() {
        use crate::get_restore_handler::GetRestoreHandler;
        use aptos_storage_interface::state_store::orders::{NativeOrder, OrderKey};
        use aptos_types::state_store::native_order::NativeSingleOrder;
        use std::sync::Arc;

        fn read(db: &AptosDB, order_id: u128) -> Option<NativeOrder> {
            let bundle = db.order().expect("order store attached");
            let tip = bundle.orders.lock().clone();
            let key = OrderKey::Single {
                exchange: exchange(1),
                market: super::market(7),
                order_id,
            };
            bundle.order_base.with_view(&tip, |view| view.get(&key))
        }
        fn decoded(tag: u8) -> Option<NativeOrder> {
            Some(NativeOrder::Single(
                NativeSingleOrder::deserialize(&order_value(tag)).unwrap(),
            ))
        }

        let dir = TempPath::new();
        let root = {
            let db = open(&dir, true);
            commit_orders(&db, 0, &[], &[(order_key(1), Some(&order_value(b'a')))]);
            commit_orders(&db, 1, &[], &[(order_key(2), Some(&order_value(b'b')))]);
            commit_orders(&db, 2, &[], &[(order_key(1), Some(&order_value(b'c')))]);
            order_root(&db)
        };
        // Lose the in-memory tip: only the oldest snapshot is on disk. The
        // ledger past it stands in for what a previous restore run replayed.
        {
            let db = open(&dir, true);
            let bundle = db.order().unwrap();
            crate::utils::truncation_helper::truncate_native_merkle_db(&bundle.store.merkle_db, 0)
                .unwrap();
        }
        let db = Arc::new(
            AptosDB::open_kv_only(
                StorageDirPaths::from_path(dir.path()),
                false,
                NO_OP_STORAGE_PRUNER_CONFIG,
                RocksdbConfigs {
                    enable_trading_native: true,
                    ..Default::default()
                },
                BUFFERED_STATE_TARGET_ITEMS_FOR_TEST,
                DEFAULT_MAX_NUM_NODES_PER_LRU_CACHE_SHARD,
                None,
            )
            .unwrap(),
        );
        assert_eq!(
            read(&db, 1),
            decoded(b'a'),
            "restore-mode open does not catch up"
        );
        assert_eq!(read(&db, 2), None);
        db.get_restore_handler().reset_state_store().unwrap();
        assert_eq!(order_root(&db), root);
        assert_eq!(read(&db, 1), decoded(b'c'));
        assert_eq!(read(&db, 2), decoded(b'b'));
    }

    /// Fast sync to a target whose order root is the empty-tree placeholder,
    /// then commit orders on top.
    /// Reads `(position size, order price, collateral reserved)` for
    /// account 1 through one combined view.
    fn read_trading_native(db: &AptosDB) -> (Option<u64>, Option<u64>, Option<u64>) {
        use aptos_storage_interface::state_store::{
            collateral::CollateralKey,
            orders::{NativeOrder, OrderKey},
        };
        use aptos_types::state_store::{
            native_collateral::NativeCollateral, native_order::NativeSingleOrder,
            state_key::inner::CollateralScope,
        };

        let order_key = OrderKey::Single {
            exchange: exchange(1),
            market: super::market(7),
            order_id: 1,
        };
        let collateral_key = CollateralKey {
            exchange: exchange(1),
            account: super::account(1),
            scope: CollateralScope::Cross,
        };
        db.trading_native_reader()
            .expect("native stores attached")
            .with_view(|view| {
                let size = view
                    .positions
                    .expect("position store attached")
                    .get_account_positions(exchange(1), super::account(1))
                    .first()
                    .map(|(_, position)| position.size());
                let price = match view.orders.expect("order store attached").get(&order_key) {
                    Some(NativeOrder::Single(NativeSingleOrder::V1(order))) => Some(order.price),
                    Some(other) => panic!("unexpected order {:?}", other),
                    None => None,
                };
                let reserved = view
                    .collateral
                    .expect("collateral store attached")
                    .get(&collateral_key)
                    .map(|NativeCollateral::V1 { reserved, .. }| reserved);
                (size, price, reserved)
            })
    }

    #[test]
    fn combined_view_reads_every_store_at_the_latest_chunk() {
        let dir = TempPath::new();
        let db = open(&dir, true);
        assert_eq!(read_trading_native(&db), (None, None, None));

        db.save_transactions_for_test(
            &[trading_block(
                &[(position_key(1), 10)],
                &[(order_key(1), Some(&order_value(b'a')))],
                &[(collateral_key(1), Some(&collateral_value(b'a')))],
                None,
                None,
                None,
            )],
            0,
            None,
            true,
        )
        .expect("commit");
        assert_eq!(
            read_trading_native(&db),
            (Some(10), Some(u64::from(b'a')), Some(u64::from(b'a')))
        );

        // A chunk touching only orders leaves the other tips as they were.
        commit_orders(&db, 1, &[], &[(order_key(1), Some(&order_value(b'b')))]);
        assert_eq!(
            read_trading_native(&db),
            (Some(10), Some(u64::from(b'b')), Some(u64::from(b'a')))
        );
    }

    /// Tips are published together: while a reader holds the order tip, a
    /// commit writing every store cannot publish its positions either.
    #[test]
    fn a_commit_publishes_no_tip_while_another_is_held() {
        use std::{
            sync::{mpsc, Arc},
            time::Duration,
        };

        let dir = TempPath::new();
        let db = Arc::new(open(&dir, true));
        commit_collateral(&db, 0, &[(position_key(1), 10)], &[]);

        let order_tip = db.order().expect("order store attached").orders.lock();
        let committer = {
            let db = Arc::clone(&db);
            std::thread::spawn(move || {
                db.save_transactions_for_test(
                    &[trading_block(
                        &[(position_key(1), 20)],
                        &[(order_key(1), Some(&order_value(b'a')))],
                        &[(collateral_key(1), Some(&collateral_value(b'a')))],
                        None,
                        None,
                        None,
                    )],
                    1,
                    None,
                    true,
                )
                .expect("commit")
            })
        };
        // Long enough for the commit to reach the held order tip. The
        // position tip is then either locked by a publish waiting on the
        // order tip, or not yet replaced.
        std::thread::sleep(Duration::from_millis(200));
        let (sender, receiver) = mpsc::channel();
        {
            let db = Arc::clone(&db);
            std::thread::spawn(move || {
                let version = db
                    .position()
                    .expect("position store attached")
                    .positions
                    .lock()
                    .version();
                let _ = sender.send(version);
            });
        }
        match receiver.recv_timeout(Duration::from_millis(200)) {
            Ok(version) => assert_eq!(version, Some(0), "position tip published alone"),
            Err(mpsc::RecvTimeoutError::Timeout) => {},
            Err(error) => panic!("{:?}", error),
        }
        drop(order_tip);

        committer.join().expect("committer");
        assert_eq!(
            read_trading_native(&db),
            (Some(20), Some(u64::from(b'a')), Some(u64::from(b'a')))
        );
    }

    #[test]
    fn fast_sync_to_an_empty_order_tree_then_commit() {
        let dir = TempPath::new();
        {
            let db = open(&dir, false);
            commit_orders(&db, 0, &[], &[]);
            commit_orders(&db, 1, &[], &[]);
        }
        let db = open(&dir, true);
        db.reset_order_after_fast_sync(1, *SPARSE_MERKLE_PLACEHOLDER_HASH)
            .expect("reset");
        commit_orders(&db, 2, &[], &[(order_key(1), Some(&order_value(b'a')))]);
        assert_eq!(order_rows(&db).len(), 1);
        drop(db);
        let db = open(&dir, true);
        assert_eq!(order_rows(&db).len(), 1, "cold load");
    }

    /// Fast sync streams the order snapshot a target commits a root for,
    /// finalizes onto it, and reopens past the open-time root check.
    #[test]
    fn fast_sync_restores_orders_then_commits() {
        use aptos_storage_interface::{
            state_store::orders::{NativeOrder, OrderKey},
            DbWriter, StateKind,
        };
        use aptos_types::{
            aggregate_signature::AggregateSignature,
            block_info::BlockInfo,
            ledger_info::{LedgerInfo, LedgerInfoWithSignatures},
            state_store::{native_order::NativeSingleOrder, state_value::StateValue},
        };

        /// A block with one main-state write, so main state has a snapshot
        /// to restore, and `roots` (position, order) committed, with the
        /// empty collateral tree.
        fn block(
            seq: u8,
            orders: &[(StateKey, Option<&[u8]>)],
            roots: Option<(HashValue, HashValue)>,
        ) -> TransactionToCommit {
            let txn_info = TransactionInfo::builder_v1()
                .transaction_hash(HashValue::random())
                .state_change_hash(HashValue::random())
                .event_root_hash(HashValue::random())
                .state_checkpoint_hash(HashValue::random())
                .gas_used(0)
                .status(ExecutionStatus::Success)
                .maybe_position_state_checkpoint_hash(roots.map(|(position, _)| position))
                .maybe_order_state_checkpoint_hash(roots.map(|(_, order)| order))
                .maybe_collateral_state_checkpoint_hash(
                    roots.map(|_| *SPARSE_MERKLE_PLACEHOLDER_HASH),
                )
                .build();
            let mut write_set = WriteSet::new_for_test(vec![(
                StateKey::raw(&[seq]),
                Some(StateValue::new_legacy(vec![seq].into())),
            )])
            .into_v1();
            write_set.add_native_orders(
                orders
                    .iter()
                    .map(|(key, value)| {
                        let op = match value {
                            Some(bytes) => WriteOp::legacy_modification(bytes.to_vec().into()),
                            None => WriteOp::legacy_deletion(),
                        };
                        (key.clone(), NativeOrderOp::from_write_op(op))
                    })
                    .collect(),
            );
            TransactionToCommit::new(
                Transaction::block_epilogue_v0(HashValue::zero(), BlockEndInfo::new_empty()),
                txn_info,
                write_set,
                vec![],
                false,
                TransactionAuxiliaryData::default(),
            )
        }
        fn restore(
            src: &AptosDB,
            dst: &AptosDB,
            version: Version,
            kind: StateKind,
            root: HashValue,
        ) {
            let num_items = src.get_state_item_count(version, kind).unwrap();
            let mut receiver = dst
                .get_state_snapshot_receiver(version, root, kind)
                .unwrap();
            let mut first_index = 0;
            while first_index < num_items {
                let chunk = src
                    .get_state_value_chunk_with_proof(version, first_index, 1, kind)
                    .unwrap();
                first_index += chunk.raw_values.len();
                receiver.add_chunk(chunk.raw_values, chunk.proof).unwrap();
            }
            receiver.finish_box().unwrap();
        }
        fn read(db: &AptosDB, order_id: u128) -> Option<NativeOrder> {
            let bundle = db.order().expect("order store attached");
            let tip = bundle.orders.lock().clone();
            let key = OrderKey::Single {
                exchange: exchange(1),
                market: super::market(7),
                order_id,
            };
            bundle.order_base.with_view(&tip, |view| view.get(&key))
        }
        fn decoded(tag: u8) -> Option<NativeOrder> {
            Some(NativeOrder::Single(
                NativeSingleOrder::deserialize(&order_value(tag)).unwrap(),
            ))
        }

        let (a, b, c) = (order_value(b'a'), order_value(b'b'), order_value(b'c'));
        let writes: Vec<Vec<(StateKey, Option<&[u8]>)>> = vec![
            vec![(order_key(1), Some(&a)), (order_key(2), Some(&b))],
            vec![(order_key(1), None), (order_key(3), Some(&c))],
        ];
        let target = writes.len() as Version - 1;
        // A reference node supplies the roots the target commits.
        let roots = {
            let dir = TempPath::new();
            let db = open(&dir, true);
            for (version, w) in writes.iter().enumerate() {
                commit_orders(&db, version as Version, &[], w);
            }
            (position_root(&db), order_root(&db))
        };
        let src_dir = TempPath::new();
        let src = open(&src_dir, true);
        for (version, w) in writes.iter().enumerate() {
            let version = version as Version;
            src.save_transactions_for_test(
                &[block(
                    version as u8,
                    w,
                    (version == target).then_some(roots),
                )],
                version,
                None,
                true,
            )
            .unwrap();
        }
        assert_eq!(order_root(&src), roots.1);

        let dst_dir = TempPath::new();
        {
            let dst = open(&dst_dir, true);
            let main_root = src.state_store.get_root_hash(target).unwrap();
            restore(&src, &dst, target, StateKind::MainState, main_root);
            restore(&src, &dst, target, StateKind::Order, roots.1);
            let ledger_info = LedgerInfoWithSignatures::new(
                LedgerInfo::new(
                    BlockInfo::new(
                        0,
                        0,
                        HashValue::zero(),
                        src.get_accumulator_root_hash(target).unwrap(),
                        target,
                        0,
                        None,
                    ),
                    HashValue::zero(),
                ),
                AggregateSignature::empty(),
            );
            dst.finalize_state_snapshot(
                target,
                src.get_transaction_outputs(target, 1, target).unwrap(),
                &[ledger_info],
            )
            .unwrap();

            assert_eq!(order_root(&dst), roots.1);
            assert_eq!(order_rows(&dst), order_rows(&src));
            assert_eq!(read(&dst, 1), None);
            assert_eq!(read(&dst, 2), decoded(b'b'));
            assert_eq!(read(&dst, 3), decoded(b'c'));
        }

        let dst = open(&dst_dir, true);
        assert_eq!(order_root(&dst), roots.1, "cold load");
        assert_eq!(read(&dst, 3), decoded(b'c'));
        commit_orders(&dst, target + 1, &[], &[(
            order_key(2),
            Some(&order_value(b'd')),
        )]);
        assert_eq!(read(&dst, 2), decoded(b'd'));
        assert_eq!(read(&dst, 3), decoded(b'c'));
    }
}

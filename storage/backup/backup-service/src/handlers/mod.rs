// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

mod bytes_sender;
mod utils;

use crate::handlers::utils::{
    handle_rejection, reply_with_bcs_bytes, reply_with_bytes_sender, unwrap_or_500,
    LATENCY_HISTOGRAM,
};
use aptos_crypto::hash::HashValue;
use aptos_db::backup::backup_handler::BackupHandler;
use aptos_metrics_core::TimerHelper;
use aptos_types::transaction::Version;
use warp::{filters::BoxedFilter, reply::Reply, Filter};

static DB_STATE: &str = "db_state";
static STATE_RANGE_PROOF: &str = "state_range_proof";
static STATE_SNAPSHOT: &str = "state_snapshot";
static STATE_ITEM_COUNT: &str = "state_item_count";
static STATE_SNAPSHOT_CHUNK: &str = "state_snapshot_chunk";
static STATE_ROOT_PROOF: &str = "state_root_proof";
static HOT_STATE_RANGE_PROOF: &str = "hot_state_range_proof";
static HOT_STATE_ITEM_COUNT: &str = "hot_state_item_count";
static HOT_STATE_SNAPSHOT_CHUNK: &str = "hot_state_snapshot_chunk";
static POSITION_STATE_RANGE_PROOF: &str = "position_state_range_proof";
static POSITION_STATE_ITEM_COUNT: &str = "position_state_item_count";
static POSITION_STATE_SNAPSHOT_CHUNK: &str = "position_state_snapshot_chunk";
static ORDER_STATE_RANGE_PROOF: &str = "order_state_range_proof";
static ORDER_STATE_ITEM_COUNT: &str = "order_state_item_count";
static ORDER_STATE_SNAPSHOT_CHUNK: &str = "order_state_snapshot_chunk";
static COLLATERAL_STATE_RANGE_PROOF: &str = "collateral_state_range_proof";
static COLLATERAL_STATE_ITEM_COUNT: &str = "collateral_state_item_count";
static COLLATERAL_STATE_SNAPSHOT_CHUNK: &str = "collateral_state_snapshot_chunk";
static EPOCH_ENDING_LEDGER_INFOS: &str = "epoch_ending_ledger_infos";
static TRANSACTIONS: &str = "transactions";
static TRANSACTION_RANGE_PROOF: &str = "transaction_range_proof";

pub(crate) fn get_routes(backup_handler: BackupHandler) -> BoxedFilter<(impl Reply,)> {
    // GET db_state
    let bh = backup_handler.clone();
    let db_state = warp::path::end()
        .map(move || reply_with_bcs_bytes(DB_STATE, &bh.get_db_state()?))
        .map(unwrap_or_500)
        .recover(handle_rejection);

    // GET state_range_proof/<version>/<end_key>
    let bh = backup_handler.clone();
    let state_range_proof = warp::path!(Version / HashValue)
        .map(move |version, end_key| {
            reply_with_bcs_bytes(
                STATE_RANGE_PROOF,
                &bh.get_account_state_range_proof(end_key, version)?,
            )
        })
        .map(unwrap_or_500)
        .recover(handle_rejection);

    // GET state_snapshot/<version>
    let bh = backup_handler.clone();
    let state_snapshot = warp::path!(Version)
        .map(move |version| {
            reply_with_bytes_sender(&bh, STATE_SNAPSHOT, move |bh, sender| {
                bh.get_state_item_iter(version, 0, usize::MAX)?
                    .try_for_each(|record_res| sender.send_size_prefixed_bcs_bytes(record_res?))
            })
        })
        .recover(handle_rejection);

    // GET state_item_count/<version>
    let bh = backup_handler.clone();
    let state_item_count = warp::path!(Version)
        .map(move |version| {
            reply_with_bcs_bytes(
                STATE_ITEM_COUNT,
                &(bh.get_state_item_count(version)? as u64),
            )
        })
        .map(unwrap_or_500)
        .recover(handle_rejection);

    // GET state_snapshot_chunk/<version>/<start_idx>/<limit>
    let bh = backup_handler.clone();
    let state_snapshot_chunk = warp::path!(Version / usize / usize)
        .map(move |version, start_idx, limit| {
            reply_with_bytes_sender(&bh, STATE_SNAPSHOT_CHUNK, move |bh, sender| {
                bh.get_state_item_iter(version, start_idx, limit)?
                    .try_for_each(|record_res| sender.send_size_prefixed_bcs_bytes(record_res?))
            })
        })
        .recover(handle_rejection);

    // GET state_root_proof/<version>
    let bh = backup_handler.clone();
    let state_root_proof = warp::path!(Version)
        .map(move |version| {
            reply_with_bcs_bytes(STATE_ROOT_PROOF, &bh.get_state_root_proof(version)?)
        })
        .map(unwrap_or_500)
        .recover(handle_rejection);

    // GET hot_state_range_proof/<version>/<end_key>
    let bh = backup_handler.clone();
    let hot_state_range_proof = warp::path!(Version / HashValue)
        .map(move |version, end_key| {
            reply_with_bcs_bytes(
                HOT_STATE_RANGE_PROOF,
                &bh.get_hot_state_range_proof(end_key, version)?,
            )
        })
        .map(unwrap_or_500)
        .recover(handle_rejection);

    // GET hot_state_item_count/<version>
    let bh = backup_handler.clone();
    let hot_state_item_count = warp::path!(Version)
        .map(move |version| {
            reply_with_bcs_bytes(
                HOT_STATE_ITEM_COUNT,
                &(bh.get_hot_state_item_count(version)? as u64),
            )
        })
        .map(unwrap_or_500)
        .recover(handle_rejection);

    // GET hot_state_snapshot_chunk/<version>/<start_idx>/<limit>
    let bh = backup_handler.clone();
    let hot_state_snapshot_chunk = warp::path!(Version / usize / usize)
        .map(move |version, start_idx, limit| {
            reply_with_bytes_sender(&bh, HOT_STATE_SNAPSHOT_CHUNK, move |bh, sender| {
                bh.get_hot_state_item_iter(version, start_idx, limit)?
                    .try_for_each(|record_res| sender.send_size_prefixed_bcs_bytes(record_res?))
            })
        })
        .recover(handle_rejection);

    // GET position_state_range_proof/<version>/<end_key>
    let bh = backup_handler.clone();
    let position_state_range_proof = warp::path!(Version / HashValue)
        .map(move |version, end_key| {
            reply_with_bcs_bytes(
                POSITION_STATE_RANGE_PROOF,
                &bh.get_position_state_range_proof(end_key, version)?,
            )
        })
        .map(unwrap_or_500)
        .recover(handle_rejection);

    // GET position_state_item_count/<version>
    let bh = backup_handler.clone();
    let position_state_item_count = warp::path!(Version)
        .map(move |version| {
            reply_with_bcs_bytes(
                POSITION_STATE_ITEM_COUNT,
                &(bh.get_position_state_item_count(version)? as u64),
            )
        })
        .map(unwrap_or_500)
        .recover(handle_rejection);

    // GET position_state_snapshot_chunk/<version>/<start_idx>/<limit>
    let bh = backup_handler.clone();
    let position_state_snapshot_chunk = warp::path!(Version / usize / usize)
        .map(move |version, start_idx, limit| {
            reply_with_bytes_sender(&bh, POSITION_STATE_SNAPSHOT_CHUNK, move |bh, sender| {
                bh.get_position_state_item_iter(version, start_idx, limit)?
                    .try_for_each(|record_res| sender.send_size_prefixed_bcs_bytes(record_res?))
            })
        })
        .recover(handle_rejection);

    // GET order_state_range_proof/<version>/<end_key>
    let bh = backup_handler.clone();
    let order_state_range_proof = warp::path!(Version / HashValue)
        .map(move |version, end_key| {
            reply_with_bcs_bytes(
                ORDER_STATE_RANGE_PROOF,
                &bh.get_order_state_range_proof(end_key, version)?,
            )
        })
        .map(unwrap_or_500)
        .recover(handle_rejection);

    // GET order_state_item_count/<version>
    let bh = backup_handler.clone();
    let order_state_item_count = warp::path!(Version)
        .map(move |version| {
            reply_with_bcs_bytes(
                ORDER_STATE_ITEM_COUNT,
                &(bh.get_order_state_item_count(version)? as u64),
            )
        })
        .map(unwrap_or_500)
        .recover(handle_rejection);

    // GET order_state_snapshot_chunk/<version>/<start_idx>/<limit>
    let bh = backup_handler.clone();
    let order_state_snapshot_chunk = warp::path!(Version / usize / usize)
        .map(move |version, start_idx, limit| {
            reply_with_bytes_sender(&bh, ORDER_STATE_SNAPSHOT_CHUNK, move |bh, sender| {
                bh.get_order_state_item_iter(version, start_idx, limit)?
                    .try_for_each(|record_res| sender.send_size_prefixed_bcs_bytes(record_res?))
            })
        })
        .recover(handle_rejection);

    // GET collateral_state_range_proof/<version>/<end_key>
    let bh = backup_handler.clone();
    let collateral_state_range_proof = warp::path!(Version / HashValue)
        .map(move |version, end_key| {
            reply_with_bcs_bytes(
                COLLATERAL_STATE_RANGE_PROOF,
                &bh.get_collateral_state_range_proof(end_key, version)?,
            )
        })
        .map(unwrap_or_500)
        .recover(handle_rejection);

    // GET collateral_state_item_count/<version>
    let bh = backup_handler.clone();
    let collateral_state_item_count = warp::path!(Version)
        .map(move |version| {
            reply_with_bcs_bytes(
                COLLATERAL_STATE_ITEM_COUNT,
                &(bh.get_collateral_state_item_count(version)? as u64),
            )
        })
        .map(unwrap_or_500)
        .recover(handle_rejection);

    // GET collateral_state_snapshot_chunk/<version>/<start_idx>/<limit>
    let bh = backup_handler.clone();
    let collateral_state_snapshot_chunk = warp::path!(Version / usize / usize)
        .map(move |version, start_idx, limit| {
            reply_with_bytes_sender(&bh, COLLATERAL_STATE_SNAPSHOT_CHUNK, move |bh, sender| {
                bh.get_collateral_state_item_iter(version, start_idx, limit)?
                    .try_for_each(|record_res| sender.send_size_prefixed_bcs_bytes(record_res?))
            })
        })
        .recover(handle_rejection);

    // GET epoch_ending_ledger_infos/<start_epoch>/<end_epoch>/
    let bh = backup_handler.clone();
    let epoch_ending_ledger_infos = warp::path!(u64 / u64)
        .map(move |start_epoch, end_epoch| {
            reply_with_bytes_sender(&bh, EPOCH_ENDING_LEDGER_INFOS, move |bh, sender| {
                bh.get_epoch_ending_ledger_info_iter(start_epoch, end_epoch)?
                    .try_for_each(|record_res| sender.send_size_prefixed_bcs_bytes(record_res?))
            })
        })
        .recover(handle_rejection);

    // GET transactions/<start_version>/<num_transactions>
    let bh = backup_handler.clone();
    let transactions = warp::path!(Version / usize)
        .map(move |start_version, num_transactions| {
            reply_with_bytes_sender(&bh, TRANSACTIONS, move |bh, sender| {
                bh.get_transaction_iter(start_version, num_transactions)?
                    .try_for_each(|record_res| sender.send_size_prefixed_bcs_bytes(record_res?))
            })
        })
        .recover(handle_rejection);

    // GET transaction_range_proof/<first_version>/<last_version>
    let bh = backup_handler;
    let transaction_range_proof = warp::path!(Version / Version)
        .map(move |first_version, last_version| {
            reply_with_bcs_bytes(
                TRANSACTION_RANGE_PROOF,
                &bh.get_transaction_range_proof(first_version, last_version)?,
            )
        })
        .map(unwrap_or_500)
        .recover(handle_rejection);

    // Route by endpoint name.
    let routes = warp::any()
        .and(warp::path(DB_STATE).and(db_state))
        .or(warp::path(STATE_RANGE_PROOF).and(state_range_proof))
        .or(warp::path(STATE_SNAPSHOT).and(state_snapshot))
        .or(warp::path(STATE_ITEM_COUNT).and(state_item_count))
        .or(warp::path(STATE_SNAPSHOT_CHUNK).and(state_snapshot_chunk))
        .or(warp::path(STATE_ROOT_PROOF).and(state_root_proof))
        .or(warp::path(HOT_STATE_RANGE_PROOF).and(hot_state_range_proof))
        .or(warp::path(HOT_STATE_ITEM_COUNT).and(hot_state_item_count))
        .or(warp::path(HOT_STATE_SNAPSHOT_CHUNK).and(hot_state_snapshot_chunk))
        .or(warp::path(POSITION_STATE_RANGE_PROOF).and(position_state_range_proof))
        .or(warp::path(POSITION_STATE_ITEM_COUNT).and(position_state_item_count))
        .or(warp::path(POSITION_STATE_SNAPSHOT_CHUNK).and(position_state_snapshot_chunk))
        .or(warp::path(ORDER_STATE_RANGE_PROOF).and(order_state_range_proof))
        .or(warp::path(ORDER_STATE_ITEM_COUNT).and(order_state_item_count))
        .or(warp::path(ORDER_STATE_SNAPSHOT_CHUNK).and(order_state_snapshot_chunk))
        .or(warp::path(COLLATERAL_STATE_RANGE_PROOF).and(collateral_state_range_proof))
        .or(warp::path(COLLATERAL_STATE_ITEM_COUNT).and(collateral_state_item_count))
        .or(warp::path(COLLATERAL_STATE_SNAPSHOT_CHUNK).and(collateral_state_snapshot_chunk))
        .or(warp::path(EPOCH_ENDING_LEDGER_INFOS).and(epoch_ending_ledger_infos))
        .or(warp::path(TRANSACTIONS).and(transactions))
        .or(warp::path(TRANSACTION_RANGE_PROOF).and(transaction_range_proof));

    // Serve all routes for GET only.
    warp::get()
        .and(routes)
        .with(warp::log::custom(|info| {
            let endpoint = info.path().split('/').nth(1).unwrap_or("-");
            LATENCY_HISTOGRAM.observe_with(
                &[endpoint, info.status().as_str()],
                info.elapsed().as_secs_f64(),
            )
        }))
        .boxed()
}

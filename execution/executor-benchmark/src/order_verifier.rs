// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Checks the in-memory order index at every block boundary.
//!
//! After a block commits, its native-order writes are replayed into an
//! expected map. The block's own overlay from execution and the published
//! tip must both enumerate to it, and each market's book must equal one
//! derived from scratch from the expected orders.

use aptos_db::TradingNativeReader;
use aptos_executor_types::execution_output::ExecutionOutput;
use aptos_infallible::Mutex;
use aptos_logger::info;
use aptos_storage_interface::state_store::{
    order_books::{BookDelta, BookEntry, BookView, MarketBook},
    orders::{decode_order_writes, MarketKey, NativeOrder, OrderKey, OrderView},
};
use std::collections::{BTreeMap, BTreeSet};

pub struct OrderIndexVerifier {
    reader: TradingNativeReader,
    expected: Mutex<BTreeMap<OrderKey, NativeOrder>>,
    /// Markets whose orders from the checkpoint the run started on have
    /// been pulled into `expected`.
    seeded: Mutex<BTreeSet<MarketKey>>,
}

impl std::fmt::Debug for OrderIndexVerifier {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("OrderIndexVerifier")
    }
}

/// What a book answers for a market: price-time entries and depth, both
/// sides, best first.
#[derive(Debug, Eq, PartialEq)]
struct BookReadout {
    bids: Vec<(u64, BookEntry)>,
    asks: Vec<(u64, BookEntry)>,
    bid_depth: Vec<(u64, u128)>,
    ask_depth: Vec<(u64, u128)>,
}

fn readout(book: &BookView<'_>) -> BookReadout {
    BookReadout {
        bids: book.bids().map(|(price, entry)| (price, *entry)).collect(),
        asks: book.asks().map(|(price, entry)| (price, *entry)).collect(),
        bid_depth: book.depth_levels(true).collect(),
        ask_depth: book.depth_levels(false).collect(),
    }
}

/// Each market's book, derived from scratch from the expected orders.
fn derived_books(expected: &BTreeMap<OrderKey, NativeOrder>) -> BTreeMap<MarketKey, MarketBook> {
    let mut books: BTreeMap<MarketKey, MarketBook> = BTreeMap::new();
    for (key, order) in expected {
        let book = books.entry(key.market()).or_default();
        match order {
            NativeOrder::Single(order) => book.insert_single(order),
            NativeOrder::Bulk(order) => book.insert_bulk(order),
        }
    }
    books
}

fn enumerate<'a>(
    view: &OrderView<'_>,
    markets: impl Iterator<Item = &'a MarketKey>,
) -> BTreeMap<OrderKey, NativeOrder> {
    let mut orders = BTreeMap::new();
    for market in markets {
        for (order_id, order) in view.singles(market) {
            let key = OrderKey::Single {
                exchange: market.exchange,
                market: market.market,
                order_id,
            };
            let prior = orders.insert(key, NativeOrder::Single(order.clone()));
            assert!(prior.is_none(), "{key:?}: enumerated twice");
        }
        for (account, order) in view.bulks(market) {
            let key = OrderKey::Bulk {
                exchange: market.exchange,
                market: market.market,
                account,
            };
            let prior = orders.insert(key, NativeOrder::Bulk(order.clone()));
            assert!(prior.is_none(), "{key:?}: enumerated twice");
        }
    }
    orders
}

/// Checks `view` against the expectation: its orders, point reads of
/// them, and each market's book.
fn check_view(
    what: &str,
    view: &OrderView<'_>,
    expected: &BTreeMap<OrderKey, NativeOrder>,
    markets: &BTreeSet<MarketKey>,
    last: u64,
) {
    let got = enumerate(view, markets.iter());
    assert_eq!(
        got.len(),
        expected.len(),
        "v{last}: {what} enumerates {} orders, ledger implies {}",
        got.len(),
        expected.len()
    );
    for (key, want) in expected {
        let got_order = got
            .get(key)
            .unwrap_or_else(|| panic!("{key:?}: missing from {what} at v{last}"));
        assert_eq!(
            got_order, want,
            "{key:?}: {what} disagrees with ledger at v{last}"
        );
        assert_eq!(
            view.get(key).as_ref(),
            Some(want),
            "{key:?}: {what} point read disagrees with ledger at v{last}"
        );
    }
    let books = derived_books(expected);
    for market in markets {
        let derived = readout(&BookView::new(books.get(market), BookDelta::empty()));
        assert_eq!(
            readout(&view.book(market)),
            derived,
            "{market:?}: {what} book disagrees with the book derived from the ledger at v{last}"
        );
    }
}

impl OrderIndexVerifier {
    pub fn new(reader: TradingNativeReader) -> Self {
        Self {
            reader,
            expected: Mutex::new(BTreeMap::new()),
            seeded: Mutex::new(BTreeSet::new()),
        }
    }

    /// Replays the block's order writes into the expectation and checks the
    /// block's overlay and the published tip against it. Panics on any
    /// disagreement.
    pub fn check_block(&self, execution_output: &ExecutionOutput) {
        let outputs = &execution_output.to_commit.transaction_outputs;
        if outputs.is_empty() {
            return;
        }
        let first = execution_output.first_version;
        let last = first + outputs.len() as u64 - 1;

        let writes = decode_order_writes(
            outputs
                .iter()
                .flat_map(|out| out.write_set().native_order_iter())
                .map(|(key, op)| (key, op.as_write_op().as_state_value_opt())),
        )
        .expect("decodable order writes");

        let mut expected = self.expected.lock();
        let mut seeded = self.seeded.lock();

        // A market first seen in this run: take what the index already held
        // for it. The index is read after this block's commit, so replaying
        // the block's writes below changes nothing for it; checking that
        // market for real starts with the next block.
        let fresh: BTreeSet<MarketKey> = writes
            .iter()
            .map(|(key, _)| key.market())
            .filter(|market| seeded.insert(*market))
            .collect();
        if !fresh.is_empty() {
            let prior = self.reader.with_view(|view| {
                view.orders
                    .map(|orders| enumerate(orders, fresh.iter()))
                    .expect("order store attached")
            });
            info!(
                "[order-verify] seeding {} market(s) with {} orders found in the index at v{last}",
                fresh.len(),
                prior.len()
            );
            expected.extend(prior);
        }

        let num_writes = writes.len();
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

        let block_overlay = execution_output
            .orders
            .as_ref()
            .expect("execution output carries an order overlay");
        assert_eq!(block_overlay.version(), Some(last));
        self.reader
            .with_order_view_of(block_overlay, |view| {
                check_view("block overlay", view, &expected, &seeded, last)
            })
            .expect("order store attached");

        let base_version = self.reader.with_view(|view| {
            let orders = view.orders.expect("order store attached");
            check_view("tip", orders, &expected, &seeded, last);
            orders.base_version()
        });
        let tip_version = self.reader.order_tip_version();

        info!(
            "[order-verify] block v{first}..v{last} ({num_writes} writes): block overlay == tip == ledger, books == derived. {} live orders in {} markets; base@{:?}, tip@{:?}",
            expected.len(),
            seeded.len(),
            base_version,
            tip_version,
        );
    }
}

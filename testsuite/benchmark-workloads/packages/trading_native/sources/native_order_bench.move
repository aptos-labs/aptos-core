/// Benchmark driver for `aptos_experimental::native_order_book`. Each user
/// writes only its own orders: single orders in a few slots per market, at
/// most one bulk order per market. The transactions are conflict-free under
/// Block-STM and measure the native write path, not contention.
module 0xABCD::native_order_bench {
    use std::bcs;
    use std::option;
    use std::signer;
    use std::vector;
    use aptos_std::from_bcs;
    use aptos_trading::order_book_types::{
        good_till_cancelled, new_order_id_type, next_increasing_idx_type
    };
    use aptos_experimental::native_order_book;
    use aptos_experimental::native_order_types;
    use aptos_experimental::trading_native_capability::{Self, TradingNativeCapability};

    /// `init_cap` has not run for this exchange.
    const ENOT_INITIALIZED: u64 = 1;
    /// `slot` must be below `BULK_SLOT`, which bulk orders take.
    const EINVALID_SLOT: u64 = 2;

    /// Slot of the account's bulk order, keeping its id and priority apart
    /// from its single orders'.
    const BULK_SLOT: u64 = 0xFFFFFFFF;

    /// The publisher's capability, minted once and reused by every writer.
    struct CapStore has key {
        cap: TradingNativeCapability,
    }

    struct Metadata has store, copy, drop {
        tag: u64,
    }

    /// Publisher-signed, once per package, after the exchange is registered.
    public entry fun init_cap(exchange: &signer) {
        if (!exists<CapStore>(signer::address_of(exchange))) {
            let cap = trading_native_capability::get_capability(exchange);
            move_to(exchange, CapStore { cap });
        }
    }

    /// Unique per `(account, slot)`, so a slot's order replaces its earlier
    /// one.
    fun order_id(account: address, slot: u64): u128 {
        let bytes = bcs::to_bytes(&account);
        let low = from_bcs::to_u64(vector::slice(&bytes, 0, 8));
        ((low as u128) << 32) | (slot as u128)
    }

    /// Place, or replace, the caller's single order in `slot` on `market`.
    public entry fun place_order(
        user: &signer,
        exchange: address,
        market: address,
        slot: u64,
        price: u64,
        size: u64,
        is_bid: bool,
    ) acquires CapStore {
        assert!(exists<CapStore>(exchange), ENOT_INITIALIZED);
        assert!(slot < BULK_SLOT, EINVALID_SLOT);
        let cap = &borrow_global<CapStore>(exchange).cap;
        let account = signer::address_of(user);
        let id = order_id(account, slot);
        let order = native_order_types::new_single_order_v1(
            account,
            new_order_id_type(id),
            option::none(),
            price,
            size,
            size,
            is_bid,
            option::none(),
            good_till_cancelled(),
            /* creation_time_micros */ 0,
            next_increasing_idx_type(),
            Metadata { tag: slot },
        );
        native_order_book::set_single_order(cap, market, order);
    }

    /// Cancel the caller's single order in `slot` on `market`.
    public entry fun cancel_order(
        user: &signer,
        exchange: address,
        market: address,
        slot: u64,
    ) acquires CapStore {
        assert!(exists<CapStore>(exchange), ENOT_INITIALIZED);
        assert!(slot < BULK_SLOT, EINVALID_SLOT);
        let cap = &borrow_global<CapStore>(exchange).cap;
        let id = order_id(signer::address_of(user), slot);
        native_order_book::delete_single_order(cap, market, new_order_id_type(id));
    }

    /// Place, or replace, the caller's bulk order on `market`: `levels`
    /// levels a side of `size` each, one tick apart, around `mid_price`.
    public entry fun place_bulk_order(
        user: &signer,
        exchange: address,
        market: address,
        mid_price: u64,
        levels: u64,
        size: u64,
    ) acquires CapStore {
        assert!(exists<CapStore>(exchange), ENOT_INITIALIZED);
        let cap = &borrow_global<CapStore>(exchange).cap;
        let account = signer::address_of(user);
        let id = order_id(account, BULK_SLOT);
        let bid_prices = vector[];
        let bid_sizes = vector[];
        let ask_prices = vector[];
        let ask_sizes = vector[];
        let i = 1;
        while (i <= levels) {
            vector::push_back(&mut bid_prices, mid_price - i);
            vector::push_back(&mut bid_sizes, size);
            vector::push_back(&mut ask_prices, mid_price + i);
            vector::push_back(&mut ask_sizes, size);
            i = i + 1;
        };
        let order = native_order_types::new_bulk_order_v1(
            account,
            new_order_id_type(id),
            /* sequence_number */ 0,
            bid_prices,
            bid_sizes,
            ask_prices,
            ask_sizes,
            next_increasing_idx_type(),
            /* creation_time_micros */ 0,
            Metadata { tag: BULK_SLOT },
        );
        native_order_book::set_bulk_order(cap, market, order);
    }

    /// Cancel the caller's bulk order on `market`.
    public entry fun cancel_bulk_order(
        user: &signer,
        exchange: address,
        market: address,
    ) acquires CapStore {
        assert!(exists<CapStore>(exchange), ENOT_INITIALIZED);
        let cap = &borrow_global<CapStore>(exchange).cap;
        native_order_book::delete_bulk_order(cap, market, signer::address_of(user));
    }
}

// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

// Copyright © Aptos Foundation
// SPDX-License-Identifier: Apache-2.0

//# init --addresses linear=0x42

//# publish

//! A linear value: a declaration deriving `Linear` is a Move
//! struct without `drop`, Move's hot potato. A `Receipt` is made by one
//! function and consumed by another, which destructures it in the module that
//! declares it; a generic container holds two of them, and a generic function
//! passes a `T` on without discarding it, so its parameter is bounded by no
//! ability.
//!
//! A field of a receipt copies, and the receipt itself does not drop, so the
//! destructuring is Move's `unpack` and not the copying field read: the read
//! would leave the receipt standing, which nothing may discard.

pub mod linear {
    use mv::Linear;

    #[derive(Linear)]
    pub struct Receipt {
        amount: u64,
    }

    #[derive(Linear)]
    pub struct Pair<T> {
        left: T,
        right: T,
    }

    pub fn take(amount: u64) -> Receipt {
        Receipt { amount }
    }

    pub fn settle(receipt: Receipt) -> u64 {
        let Receipt { amount } = receipt;
        amount
    }

    /// A `T` passed on, never discarded.
    pub fn passed<T>(value: T) -> T {
        value
    }

    pub fn pair(left: Receipt, right: Receipt) -> Pair<Receipt> {
        Pair { left, right }
    }

    pub fn settle_pair(held: Pair<Receipt>) -> u64 {
        let Pair { left, right } = held;
        settle(passed(left)) + settle(passed(right))
    }

    /// Two receipts made, paired and settled, which a run observes.
    pub fn settle_pair_of(left: u64, right: u64) -> u64 {
        settle_pair(pair(take(left), take(right)))
    }

    /// Takes and settles, which a run observes as an integer.
    pub fn round_trip(amount: u64) -> u64 {
        settle(take(amount)) + settle_pair(pair(take(1), take(2)))
    }
}

//# run 0x42::linear::round_trip --args 5u64

//# run 0x42::linear::settle_pair_of --args 4u64 6u64

// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

// Copyright © Aptos Foundation
// SPDX-License-Identifier: Apache-2.0

//# init --addresses reject_discard_generic=0x42

//# publish

//! A generic function that discards its `T`, called at a linear type.
//!
//! A type deriving `Linear` has no `drop` in Move, so a value of
//! it is consumed by destructuring it in its own module, moved into storage,
//! passed on or returned, and never left behind. rustc cannot refuse a
//! discard; the baseline records the stage that does.

pub mod reject_discard_generic {
    use mv::Linear;

    #[derive(Linear)]
    pub struct Receipt {
        amount: u64,
    }

    fn take(amount: u64) -> Receipt {
        Receipt { amount }
    }

    fn settle(receipt: Receipt) -> u64 {
        let Receipt { amount } = receipt;
        amount
    }

    fn dropped<T>(value: T, amount: u64) -> u64 {
        amount
    }

    pub fn dropped_receipt(amount: u64) -> u64 {
        dropped(take(amount), amount)
    }
}

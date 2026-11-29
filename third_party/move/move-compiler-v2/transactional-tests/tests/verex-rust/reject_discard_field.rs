// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

// Copyright © Aptos Foundation
// SPDX-License-Identifier: Apache-2.0

//# init --addresses reject_discard_field=0x42

//# publish

//! A field of a destructured value the pattern ignores. `Pair` holds linear
//! fields and is linear without saying so.
//!
//! A type deriving `Linear` has no `drop` in Move, so a value of
//! it is consumed by destructuring it in its own module, moved into storage,
//! passed on or returned, and never left behind. rustc cannot refuse a
//! discard; the baseline records the stage that does.

pub mod reject_discard_field {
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

    /// Linear through its fields, with no mark of its own.
    pub struct Pair {
        left: Receipt,
        right: Receipt,
    }

    pub fn ignored_field(amount: u64) -> u64 {
        let held = Pair {
            left: take(amount),
            right: take(amount + 1),
        };
        let Pair { left, right: _ } = held;
        settle(left)
    }
}

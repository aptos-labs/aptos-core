// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

// Copyright © Aptos Foundation
// SPDX-License-Identifier: Apache-2.0

//# init --addresses drop_inferred=0x42

//# publish

//! A generic function whose type parameter's `drop` is inferred, published
//! and run at a droppable type. Nothing in Rust declares `drop`: `left`
//! leaves its right field behind, so the Move function it becomes is
//! generic in a `T` with `drop`, and `u64` has it.
//!
//! A `Receipt` derives `Linear` and has none, so the hot potato is still
//! enforced: it is made, paired and destructured in the module that declares
//! it, and the call that would discard one is rejected before publication
//! (`reject_discard_generic.rs`).

pub mod drop_inferred {
    use mv::Linear;

    #[derive(Linear)]
    pub struct Receipt {
        amount: u64,
    }

    pub struct Both<T> {
        left: T,
        right: T,
    }

    /// The right field is left behind, which is the discard that gives `T`
    /// its `drop`.
    pub fn left<T>(both: Both<T>) -> T {
        let Both { left, right: _ } = both;
        left
    }

    /// Passes its `T` on, so its binder states nothing and a linear argument
    /// is allowed.
    pub fn passed<T>(value: T) -> T {
        value
    }

    pub fn take(amount: u64) -> Receipt {
        Receipt { amount }
    }

    pub fn settle(receipt: Receipt) -> u64 {
        let Receipt { amount } = receipt;
        amount
    }

    /// The generic discard at a droppable type argument.
    pub fn first_of(left: u64, right: u64) -> u64 {
        self::left(Both { left, right })
    }

    /// A receipt through the generic function that discards nothing, then
    /// destructured: the hot potato travels and is consumed.
    pub fn settle_passed(amount: u64) -> u64 {
        settle(passed(take(amount)))
    }
}

//# run 0x42::drop_inferred::first_of --args 4u64 6u64

//# run 0x42::drop_inferred::settle_passed --args 7u64

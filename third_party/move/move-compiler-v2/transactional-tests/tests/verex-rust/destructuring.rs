// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

// Copyright © Aptos Foundation
// SPDX-License-Identifier: Apache-2.0

//# init --addresses destructuring=0x42

//# publish

//! Moving a field without `copy` out of an owned value, run on the MoveVM: a
//! full destructuring, a partial move with the other field read afterwards, a
//! move of a field of a field, a move in one branch of a conditional, a
//! generic struct at a `copy` and at a non-`copy` argument, and a resource
//! taken out of global storage and destructured.
//!
//! Each task's result is an integer, so what the unpacking compiles to is
//! checked by what it computes.

pub mod destructuring {
    use mv::{Address, Key, Linear, Signer, Store};

    #[derive(Store)]
    pub struct Leaf {
        value: u64,
    }

    pub struct Pair {
        first: Leaf,
        second: Leaf,
    }

    pub struct Nest {
        inner: Pair,
    }

    pub struct Both<T> {
        left: T,
        right: T,
    }

    #[derive(Key, Linear)]
    pub struct Wrapper {
        inner: Leaf,
    }

    fn pair_of(left: u64, right: u64) -> Pair {
        Pair {
            first: Leaf { value: left },
            second: Leaf { value: right },
        }
    }

    fn first_of<T>(both: Both<T>) -> T {
        both.left
    }

    pub fn sum(left: u64, right: u64) -> u64 {
        let Pair { first, second } = pair_of(left, right);
        first.value + second.value
    }

    pub fn first_then_second(left: u64, right: u64) -> u64 {
        let pair = pair_of(left, right);
        let first = pair.first;
        first.value * 100 + pair.second.value
    }

    pub fn nested(value: u64) -> u64 {
        let nest = Nest {
            inner: pair_of(value, value + 1),
        };
        let first = nest.inner.first;
        first.value
    }

    pub fn conditional(value: u64, taken: bool) -> u64 {
        let pair = pair_of(value, value + 1);
        if taken {
            let first = pair.first;
            first.value
        } else {
            7
        }
    }

    pub fn generic_number(left: u64, right: u64) -> u64 {
        first_of(Both { left, right })
    }

    pub fn generic_leaf(value: u64) -> u64 {
        first_of(Both {
            left: Leaf { value },
            right: Leaf { value: value + 1 },
        })
        .value
    }

    pub fn publish(account: &Signer, value: u64) {
        mv::move_to(account, Wrapper {
            inner: Leaf { value },
        });
    }

    pub fn take(addr: Address) -> u64 {
        let Wrapper { inner } = mv::move_from::<Wrapper>(addr);
        inner.value
    }
}

//# run 0x42::destructuring::sum --args 3u64 4u64

//# run 0x42::destructuring::first_then_second --args 3u64 4u64

//# run 0x42::destructuring::nested --args 5u64

//# run 0x42::destructuring::conditional --args 5u64 true

//# run 0x42::destructuring::conditional --args 5u64 false

//# run 0x42::destructuring::generic_number --args 3u64 4u64

//# run 0x42::destructuring::generic_leaf --args 9u64

//# run 0x42::destructuring::publish --signers 0x42 --args 11u64

//# run 0x42::destructuring::take --args @0x42

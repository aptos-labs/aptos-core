// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

// Copyright © Aptos Foundation
// SPDX-License-Identifier: Apache-2.0

//# init --addresses records=0x42

//# publish

//! A plain struct passed by value: built, and a field read. `drop` is
//! `drop` is what a declaration has unless it derives `Linear`.
//!
//! `copy` is `#[derive(Copy, Clone)]`, which this round cannot carry: the
//! derive also exports an implementation of `Clone` whose `clone` takes
//! `&self`, and a trait implementation and a reference are both outside the
//! subset. Abilities are the next round's work.

pub mod records {
    pub struct Pair {
        left: u64,
        right: u64,
    }

    pub struct Counter {
        value: u64,
    }

    pub fn pair(left: u64, right: u64) -> Pair {
        Pair { left, right }
    }

    pub fn left(pair: Pair) -> u64 {
        pair.left
    }

    pub fn total(pair: Pair) -> u64 {
        pair.left + pair.right
    }

    pub fn counter(value: u64) -> Counter {
        Counter { value }
    }

    pub fn doubled(counter: Counter) -> u64 {
        counter.value + counter.value
    }
}

//# run 0x42::records::pair --args 3u64 4u64

//# run 0x42::records::counter --args 5u64

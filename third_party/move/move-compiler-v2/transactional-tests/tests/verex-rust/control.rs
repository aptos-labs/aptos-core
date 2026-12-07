// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

// Copyright © Aptos Foundation
// SPDX-License-Identifier: Apache-2.0

//# init --addresses control=0x42

//# publish

//! Structured control: a conditional, a `while` loop that sums, and a `loop`
//! left by `break`.

pub mod control {
    pub fn choose(flag: bool, when_true: u64, when_false: u64) -> u64 {
        if flag { when_true } else { when_false }
    }

    pub fn total(bound: u64) -> u64 {
        let mut index = 0;
        let mut sum = 0;
        while index < bound {
            sum = sum + index;
            index = index + 1;
        }
        sum
    }

    pub fn first_above(bound: u64) -> u64 {
        let mut value = 0;
        loop {
            if value > bound {
                break;
            }
            value = value + 1;
        }
        value
    }
}

//# run 0x42::control::choose --args true 7u64 9u64

//# run 0x42::control::choose --args false 7u64 9u64

//# run 0x42::control::total --args 5u64

//# run 0x42::control::first_above --args 3u64

//# run 0x42::control::total --args 10u64

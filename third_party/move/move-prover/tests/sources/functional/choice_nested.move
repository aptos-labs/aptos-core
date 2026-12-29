// Copyright © Aptos Foundation
// SPDX-License-Identifier: Apache-2.0

// Regression test for nested choice expressions discovered while a choice
// function is being translated.
module 0x42::nested_choice {
    fun id(x: u64): u64 {
        x
    }
    spec id {
        ensures (choose i: u64 where i == (choose j: u64 where j == x)) == x;
    }
}

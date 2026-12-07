// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

// Copyright © Aptos Foundation
// SPDX-License-Identifier: Apache-2.0

//# init --addresses scalars=0x42

//# publish

//! Checked arithmetic, comparisons, and a call between the module's own
//! functions. Every operation here fails as Move's does.

pub mod scalars {
    pub fn sum(left: u64, right: u64) -> u64 {
        left + right
    }

    pub fn difference(left: u64, right: u64) -> u64 {
        left - right
    }

    pub fn product(left: u64, right: u64) -> u64 {
        left * right
    }

    pub fn quotient(left: u64, right: u64) -> u64 {
        left / right
    }

    pub fn remainder(left: u64, right: u64) -> u64 {
        left % right
    }

    pub fn ordered(left: u64, right: u64) -> bool {
        left < right && right <= left + right
    }

    pub fn equals(left: u64, right: u64) -> bool {
        left == right || left != right
    }

    pub fn masked(value: u32, mask: u32) -> u32 {
        (value & mask) | (value ^ mask)
    }

    pub fn narrowed(value: u64) -> u8 {
        value as u8
    }

    pub fn through_call(left: u64, right: u64) -> u64 {
        sum(left, right) - difference(left, right)
    }
}

//# run 0x42::scalars::sum --args 8u64 2u64

//# run 0x42::scalars::quotient --args 81u64 9u64

//# run 0x42::scalars::ordered --args 1u64 2u64

//# run 0x42::scalars::masked --args 12u32 10u32

//# run 0x42::scalars::through_call --args 8u64 2u64

//# run 0x42::scalars::sum --args 18446744073709551615u64 1u64

//# run 0x42::scalars::quotient --args 9u64 0u64

//# run 0x42::scalars::narrowed --args 256u64

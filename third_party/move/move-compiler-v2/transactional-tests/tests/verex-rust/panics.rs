// Copyright © Aptos Foundation
// SPDX-License-Identifier: Apache-2.0

//# init --addresses panics=0x42

//# publish

//! A panic is an abort with Move's unspecified abort code. Until XIR carries
//! the message, every panic of a module aborts with that one code.

pub mod panics {
    pub fn checked(value: u64) -> u64 {
        assert!(value != 0);
        value
    }

    pub fn refused(value: u64) -> u64 {
        if value == 0 {
            panic!();
        }
        value
    }
}

//# run 0x42::panics::checked --args 7u64

//# run 0x42::panics::checked --args 0u64

//# run 0x42::panics::refused --args 7u64

//# run 0x42::panics::refused --args 0u64

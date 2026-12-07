// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

// Copyright © Aptos Foundation
// SPDX-License-Identifier: Apache-2.0

//# init --addresses reject_external_unknown_function=0x42

//# publish

//! A function the declared Move module does not have.
//!
//! The XIR carries only the address, the module and the name of an external
//! function, so the compiler resolves the real Move function and a binding
//! that names none is refused there.
#[mv::external(std)]
pub mod string {
    pub fn length_of_it(bytes: Vec<u8>) -> u64;
}

pub mod reject_external_unknown_function {
    pub fn size(bytes: Vec<u8>) -> u64 {
        crate::string::length_of_it(bytes)
    }
}

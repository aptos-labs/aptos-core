// Copyright © Aptos Foundation
// SPDX-License-Identifier: Apache-2.0

//# init --addresses reject_external_address=0x42

//# publish

//! A named address the build does not state, which the driver reports on the
//! module it is written at.
#[mv::external(framework)]
pub mod string {
    pub fn length_of(bytes: Vec<u8>) -> u64;
}

pub mod reject_external_address {
    pub fn size(bytes: Vec<u8>) -> u64 {
        crate::string::length_of(bytes)
    }
}

// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

// Copyright © Aptos Foundation
// SPDX-License-Identifier: Apache-2.0

//# init --addresses reject_external_parameter_type=0x42

//# publish

//! A binding stating a parameter type the Move function does not take: its
//! own type where the Move function takes a reference to it.
#[mv::external(std)]
pub mod string {
    use mv::Store;

    #[derive(Store)]
    pub struct String {
        bytes: Vec<u8>,
    }

    pub fn utf8(bytes: Vec<u8>) -> String;

    pub fn length(s: String) -> u64;
}

pub mod reject_external_parameter_type {
    pub fn size(bytes: Vec<u8>) -> u64 {
        let text = crate::string::utf8(bytes);
        crate::string::length(text)
    }
}

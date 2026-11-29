// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

// Copyright © Aptos Foundation
// SPDX-License-Identifier: Apache-2.0

//# init --addresses reject_external_result=0x42

//# publish

//! A binding stating a result type the Move function does not return.
#[mv::external(std)]
pub mod string {
    use mv::Store;

    #[derive(Store)]
    pub struct String {
        bytes: Vec<u8>,
    }

    pub fn utf8(bytes: Vec<u8>) -> String;

    pub fn length(s: &String) -> bool;
}

pub mod reject_external_result {
    pub fn empty(bytes: Vec<u8>) -> bool {
        let text = crate::string::utf8(bytes);
        crate::string::length(&text)
    }
}

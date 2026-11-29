// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

// Copyright © Aptos Foundation
// SPDX-License-Identifier: Apache-2.0

//# init --addresses reject_external_unknown_struct=0x42

//# publish

//! A struct the declared Move module does not have.
#[mv::external(std)]
pub mod string {
    use mv::Store;

    #[derive(Store)]
    pub struct Text {
        bytes: Vec<u8>,
    }

    pub fn utf8(bytes: Vec<u8>) -> Text;

    pub fn length(s: &Text) -> u64;
}

pub mod reject_external_unknown_struct {
    pub fn size(bytes: Vec<u8>) -> u64 {
        let text = crate::string::utf8(bytes);
        crate::string::length(&text)
    }
}

// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

// Copyright © Aptos Foundation
// SPDX-License-Identifier: Apache-2.0

//# init --addresses reject_rustc_move_error=0x42 user=0x43

//# publish --syntax=move
module user::opaque {
    struct Opaque { value: u64 }

    public fun make(value: u64): Opaque {
        Opaque { value }
    }

    public fun consume(held: Opaque): u64 {
        let Opaque { value } = held;
        value
    }
}

//# publish

//! A Rust contract that rustc itself rejects with a move error (`E0382`):
//! `Opaque` derives `Clone` (Move's `copy`, invoked through `.clone()`) but
//! not Rust's implicit `Copy`, so using `first` by value twice is refused by
//! the Rust exporter before XIR is emitted, and the harness normalizes the
//! driver executable path in the reported error.
#[mv::external(user)]
pub mod opaque {
    use mv::Store;

    #[derive(Clone, Store)]
    pub struct Opaque {
        value: u64,
    }

    pub fn make(value: u64) -> Opaque;

    pub fn consume(held: Opaque) -> u64;
}

pub mod reject_rustc_move_error {
    pub fn copied(value: u64) -> u64 {
        let first = crate::opaque::make(value);
        let second = first;
        crate::opaque::consume(first) + crate::opaque::consume(second)
    }
}

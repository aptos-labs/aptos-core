// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

// Copyright © Aptos Foundation
// SPDX-License-Identifier: Apache-2.0

//# init --addresses externals_user=0x42 user=0x43

//# publish --syntax=move
module user::coin {
    struct Coin has store, drop { value: u64 }

    public fun mint(value: u64): Coin {
        Coin { value }
    }

    public fun value(coin: &Coin): u64 {
        coin.value
    }

    public fun burn(coin: Coin): u64 {
        let Coin { value } = coin;
        value
    }
}

//# publish

//! A Rust contract declaring a Move module of this build, published by the
//! task above, rather than one of the standard library.
#[mv::external(user)]
pub mod coin {
    use mv::Store;

    #[derive(Store)]
    pub struct Coin {
        value: u64,
    }

    pub fn mint(value: u64) -> Coin;

    pub fn value(coin: &Coin) -> u64;

    pub fn burn(coin: Coin) -> u64;
}

pub mod externals_user {
    pub fn minted(value: u64) -> u64 {
        let coin = crate::coin::mint(value);
        crate::coin::value(&coin)
    }

    pub fn round_trip(value: u64) -> u64 {
        crate::coin::burn(crate::coin::mint(value))
    }

    /// A function taking and returning one of that module's structs.
    pub fn doubled(coin: crate::coin::Coin) -> crate::coin::Coin {
        let value = crate::coin::value(&coin);
        crate::coin::burn(coin);
        crate::coin::mint(value * 2)
    }

    pub fn doubled_value(value: u64) -> u64 {
        let coin = doubled(crate::coin::mint(value));
        crate::coin::burn(coin)
    }
}

//# run 0x42::externals_user::minted --args 7u64

//# run 0x42::externals_user::round_trip --args 9u64

//# run 0x42::externals_user::doubled_value --args 21u64

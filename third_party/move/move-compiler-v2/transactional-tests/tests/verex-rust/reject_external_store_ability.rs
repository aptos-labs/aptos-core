// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

// Copyright © Aptos Foundation
// SPDX-License-Identifier: Apache-2.0

//# init --addresses reject_external_store_ability=0x42 user=0x43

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

//! The `store` half of a binding claiming abilities the Move struct does not
//! have: the contract holds the external type in a field of a resource of its
//! own, which Move asks `store` of.
#[mv::external(user)]
pub mod opaque {
    use mv::Store;

    #[derive(Store)]
    pub struct Opaque {
        value: u64,
    }

    pub fn make(value: u64) -> Opaque;

    pub fn consume(held: Opaque) -> u64;
}

pub mod reject_external_store_ability {
    use mv::{Key, Linear, Signer};

    #[derive(Key, Linear)]
    struct Vault {
        held: crate::opaque::Opaque,
    }

    pub fn stored(account: &Signer, value: u64) {
        mv::move_to(account, Vault {
            held: crate::opaque::make(value),
        });
    }
}

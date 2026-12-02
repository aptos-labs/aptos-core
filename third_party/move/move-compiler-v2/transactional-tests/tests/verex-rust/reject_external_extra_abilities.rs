// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

// Copyright © Aptos Foundation
// SPDX-License-Identifier: Apache-2.0

//# init --addresses reject_external_extra_abilities=0x42 user=0x43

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

//! Matching binding control: `user::opaque::Opaque` has no Move abilities, and
//! the Rust binding marks it `Linear` without `Clone` or `Store`, so passing
//! the linear value from `make` to `consume` compiles and executes cleanly.
#[mv::external(user)]
pub mod opaque {
    use mv::Linear;

    #[derive(Linear)]
    pub struct Opaque {
        value: u64,
    }

    pub fn make(value: u64) -> Opaque;

    pub fn consume(held: Opaque) -> u64;
}

pub mod reject_external_extra_abilities {
    pub fn passthrough(value: u64) -> u64 {
        crate::opaque::consume(crate::opaque::make(value))
    }
}

//# run 0x42::reject_external_extra_abilities::passthrough --args 7u64

//# publish

//! A struct declared in Rust with abilities the Move struct does not have:
//! `user::opaque::Opaque` has none, and the binding claims `copy` (by deriving
//! `Clone`) and `drop` (by omitting `Linear`; the `store` half is covered in
//! `reject_external_store_ability.rs`). Valid Rust reaches compiler-v2's
//! ability check against the real Move declaration and fails for both claimed
//! abilities.
#[mv::external(user)]
pub mod opaque {
    #[derive(Clone)]
    pub struct Opaque {
        value: u64,
    }

    pub fn make(value: u64) -> Opaque;

    pub fn consume(held: Opaque) -> u64;
}

pub mod reject_external_extra_abilities {
    /// `copy`, which the claimed `Clone` lowers to from `.clone()`.
    pub fn copied(value: u64) -> u64 {
        let first = crate::opaque::make(value);
        let second = first.clone();
        crate::opaque::consume(first) + crate::opaque::consume(second)
    }

    /// `drop`, which omitting `Linear` allows the discard of.
    pub fn dropped(value: u64) {
        let _held = crate::opaque::make(value);
    }
}

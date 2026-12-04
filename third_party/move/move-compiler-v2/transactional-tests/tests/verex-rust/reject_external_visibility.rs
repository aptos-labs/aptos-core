// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

// Copyright © Aptos Foundation
// SPDX-License-Identifier: Apache-2.0

//# init --addresses reject_external_visibility=0x42 user=0x43

//# publish --syntax=move
module user::hidden {
    fun inner(): u64 {
        7
    }

    public fun outer(): u64 {
        inner()
    }

    public(friend) fun friended(): u64 {
        9
    }
}

//# publish

//! A function of the declared Move module that is private. Move reaches a
//! function of another module only through `public`, so a binding of a
//! private one is refused where the compiler resolves the real function.
#[mv::external(user)]
pub mod hidden {
    pub fn inner() -> u64;
}

pub mod reject_external_visibility {
    pub fn hidden() -> u64 {
        crate::hidden::inner()
    }
}

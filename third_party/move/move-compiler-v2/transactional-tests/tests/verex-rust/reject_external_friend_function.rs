// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

// Copyright © Aptos Foundation
// SPDX-License-Identifier: Apache-2.0

//# init --addresses reject_external_friend_function=0x42 user=0x43

//# publish --syntax=move
module user::hidden {
    public(friend) fun friended(): u64 {
        9
    }
}

//# publish

//! A `public(friend)` function of the declared Move module, which the
//! declaring module has to friend the caller for; a contract's crate is not
//! that module's friend.
#[mv::external(user)]
pub mod hidden {
    pub fn friended() -> u64;
}

pub mod reject_external_friend_function {
    pub fn friended() -> u64 {
        crate::hidden::friended()
    }
}

// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

// Copyright © Aptos Foundation
// SPDX-License-Identifier: Apache-2.0

//# init --addresses reject_external_ability_bound=0x42 user=0x43

//# publish --syntax=move
module user::holder {
    public fun forget<T: drop>(value: T) {
        let _ = value;
    }
}

//# publish

//! A binding of a generic Move function written without the ability bound the
//! Move function states, called at a type that does not have it.
#[mv::external(user)]
pub mod holder {
    pub fn forget<T>(value: T);
}

pub mod reject_external_ability_bound {
    use mv::Linear;

    /// No `drop`: a linear value.
    #[derive(Linear)]
    pub struct Receipt {
        value: u64,
    }

    pub fn issued(value: u64) -> Receipt {
        Receipt { value }
    }

    pub fn forgotten(value: u64) {
        crate::holder::forget(issued(value));
    }
}

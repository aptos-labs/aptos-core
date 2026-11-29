// Copyright © Aptos Foundation
// SPDX-License-Identifier: Apache-2.0

//! A `pub(crate)` function called from another module of the crate: a crate
//! is one Move package, so the function is Move's `public(package)` and the
//! compiler declares the calling module a friend of the called one.

pub mod library {
    pub(crate) fn step(value: u64) -> u64 {
        value + 1
    }
}

pub mod user {
    pub fn twice(value: u64) -> u64 {
        crate::library::step(crate::library::step(value))
    }
}

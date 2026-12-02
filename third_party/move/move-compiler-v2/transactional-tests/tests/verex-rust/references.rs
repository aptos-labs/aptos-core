// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

// Copyright © Aptos Foundation
// SPDX-License-Identifier: Apache-2.0

//# init --addresses references=0x42

//# publish

//! References: parameters, locals and results of reference type; a borrow of
//! a local and of a nested field; reading and writing through a reference; a
//! reborrow; and a reference passed on to a function of the module.
//!
//! A Rust lifetime has no Move counterpart and is erased: a Move reference
//! carries the unit's one inferred lifetime.

pub mod references {
    pub struct Inner {
        value: u64,
    }

    pub struct Outer {
        inner: Inner,
    }

    pub fn read(value: &u64) -> u64 {
        *value
    }

    pub fn replace(value: &mut u64, replacement: u64) -> u64 {
        let previous = *value;
        *value = replacement;
        previous
    }

    pub fn borrow_local(value: u64) -> u64 {
        let local = value;
        let borrowed = &local;
        read(borrowed)
    }

    pub fn inner_value(outer: &Outer) -> u64 {
        outer.inner.value
    }

    pub fn bump_field(outer: &mut Outer, amount: u64) {
        let value = &mut outer.inner.value;
        *value = *value + amount;
    }

    pub fn field_of(outer: &mut Outer) -> &mut u64 {
        &mut outer.inner.value
    }

    pub fn reborrow(value: &mut u64) -> u64 {
        let inner = &mut *value;
        *inner = *inner + 1;
        *value
    }

    pub fn pass_on(value: &mut u64, amount: u64) {
        bump(value, amount)
    }

    fn bump(value: &mut u64, amount: u64) {
        *value = *value + amount;
    }
}

//# run 0x42::references::borrow_local --args 9u64

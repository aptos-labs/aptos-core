// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

// Copyright © Aptos Foundation
// SPDX-License-Identifier: Apache-2.0

//# init --addresses generics=0x42

//# publish

/// Type parameters bounded only by abilities: a generic function called at an
/// instantiation, a generic struct built and read, a generic function calling
/// another, a `T: Copy` bound, a lifetime parameter, and a generic resource
/// published and read at an instantiation.
pub mod generics {
    use mv::{Address, Key, Linear, Signer, Store};

    pub struct Pair<T> {
        first: T,
        second: T,
    }

    #[derive(Key, Linear)]
    pub struct Holder<T: 'static> {
        value: T,
    }

    pub fn identity<T>(value: T) -> T {
        value
    }

    pub fn round_trip<T>(value: T) -> T {
        identity(value)
    }

    pub fn pair<T>(first: T, second: T) -> Pair<T> {
        Pair { first, second }
    }

    pub fn first_of_two<T: Copy>(value: &Pair<T>) -> T {
        value.first
    }

    pub fn borrowed<'a, T>(value: &'a Pair<T>) -> &'a T {
        &value.first
    }

    pub fn publish<T: Store + 'static>(account: &Signer, value: T) {
        mv::move_to(account, Holder { value });
    }

    pub fn stored<T: Copy + Store + 'static>(addr: Address) -> T {
        mv::borrow::<Holder<T>>(addr).value
    }

    pub fn identity_u64(value: u64) -> u64 {
        round_trip(value)
    }

    pub fn pair_first_copied(left: u64, right: u64) -> u64 {
        let built = pair(left, right);
        first_of_two(&built)
    }

    pub fn pair_borrowed(left: u64, right: u64) -> u64 {
        let built = pair(left, right);
        *borrowed(&built)
    }

    pub fn publish_u64(account: &Signer, value: u64) {
        publish(account, value);
    }

    pub fn stored_u64(addr: Address) -> u64 {
        stored::<u64>(addr)
    }
}

//# run 0x42::generics::identity_u64 --args 7u64

//# run 0x42::generics::pair_first_copied --args 8u64 9u64

//# run 0x42::generics::pair_borrowed --args 11u64 12u64

//# run 0x42::generics::publish_u64 --signers 0x42 --args 23u64

//# run 0x42::generics::stored_u64 --args @0x42

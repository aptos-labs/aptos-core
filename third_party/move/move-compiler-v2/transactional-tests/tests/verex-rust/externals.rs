// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

// Copyright © Aptos Foundation
// SPDX-License-Identifier: Apache-2.0

//# init --addresses externals=0x42

//# publish

/// Calling already published Move modules.
///
/// `#[mv::external(std)]` says that a module *is* the Move module of its own
/// name at the named address `std`: nothing of it is compiled, its functions
/// are declared without a body, and a call of one is a call of the Move
/// function the chain already has.
#[mv::external(std)]
pub mod string {
    use mv::Store;

    /// Move declares `std::string::String` with `copy, drop, store`, which
    /// the binding states as it is: `copy` is `Clone` here, so a field
    /// holding a `Vec` is no obstacle to it.
    #[derive(Clone, Store)]
    pub struct String {
        bytes: Vec<u8>,
    }

    pub fn utf8(bytes: Vec<u8>) -> String;

    pub fn length(s: &String) -> u64;

    pub fn append(s: &mut String, r: String);
}

#[mv::external(std)]
pub mod bcs {
    /// A generic external function: Move's `to_bytes<MoveValue>(&MoveValue)`.
    pub fn to_bytes<MoveValue>(value: &MoveValue) -> Vec<u8>;
}

#[mv::external(std)]
pub mod hash {
    pub fn sha3_256(data: Vec<u8>) -> Vec<u8>;
}

/// The `std::vector` functions `Vec`'s own methods have no role for, reached
/// through a declared module rather than through a method.
#[mv::external(std)]
pub mod vector {
    pub fn append<Element>(lhs: &mut Vec<Element>, other: Vec<Element>);

    pub fn reverse<Element>(v: &mut Vec<Element>);

    /// A generic external function, at the element the call reads.
    pub fn contains<Element>(v: &Vec<Element>, e: &Element) -> bool;
}

pub mod externals {
    use mv::{entry, Address, Key, Linear, Signer};

    /// A resource of the contract's own holding a value of the external
    /// module's type.
    #[derive(Key, Linear)]
    struct Label {
        text: crate::string::String,
    }

    /// An external value in a local, passed by reference.
    pub fn size(bytes: Vec<u8>) -> u64 {
        let text = crate::string::utf8(bytes);
        crate::string::length(&text)
    }

    /// An external value behind `&mut` and one passed by value.
    pub fn joined(left: Vec<u8>, right: Vec<u8>) -> u64 {
        let mut text = crate::string::utf8(left);
        let more = crate::string::utf8(right);
        crate::string::append(&mut text, more);
        crate::string::length(&text)
    }

    #[entry]
    pub fn publish(account: &Signer, bytes: Vec<u8>) {
        let text = crate::string::utf8(bytes);
        mv::move_to(account, Label { text });
    }

    /// The external value read out of global storage.
    pub fn stored_size(addr: Address) -> u64 {
        let label = mv::borrow::<Label>(addr);
        crate::string::length(&label.text)
    }

    /// A generic external function, at `u64`: BCS writes eight bytes.
    pub fn serialized_size(value: u64) -> u64 {
        crate::bcs::to_bytes(&value).len() as u64
    }

    /// A native external function over vectors: SHA3-256 is 32 bytes.
    pub fn digest_size(bytes: Vec<u8>) -> u64 {
        crate::hash::sha3_256(bytes).len() as u64
    }

    pub fn digest_byte(bytes: Vec<u8>, at: usize) -> u64 {
        crate::hash::sha3_256(bytes)[at] as u64
    }

    fn pair(first: u64, second: u64) -> Vec<u64> {
        let mut values: Vec<u64> = Vec::new();
        values.push(first);
        values.push(second);
        values
    }

    pub fn appended(first: u64, second: u64) -> u64 {
        let mut left: Vec<u64> = Vec::new();
        left.push(first);
        let mut right: Vec<u64> = Vec::new();
        right.push(second);
        crate::vector::append(&mut left, right);
        left.len() as u64
    }

    pub fn reversed_head(first: u64, second: u64) -> u64 {
        let mut values = pair(first, second);
        crate::vector::reverse(&mut values);
        values[0]
    }

    pub fn holds(first: u64, second: u64, wanted: u64) -> bool {
        let values = pair(first, second);
        crate::vector::contains(&values, &wanted)
    }
}

//# run 0x42::externals::size --args x"6d6f7665"

//# run 0x42::externals::joined --args x"6d6f7665" x"766d"

//# run 0x42::externals::serialized_size --args 7u64

//# run 0x42::externals::digest_size --args x"6d6f7665"

//# run 0x42::externals::digest_byte --args x"6d6f7665" 0u64

//# run 0x42::externals::appended --args 3u64 4u64

//# run 0x42::externals::reversed_head --args 3u64 4u64

//# run 0x42::externals::holds --args 3u64 4u64 4u64

//# run 0x42::externals::holds --args 3u64 4u64 5u64

//# run 0x42::externals::publish --signers 0x42 --args x"6d6f7665"

//# run 0x42::externals::stored_size --args @0x42

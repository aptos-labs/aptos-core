// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

// Copyright © Aptos Foundation
// SPDX-License-Identifier: Apache-2.0

//# init --addresses clones=0x42

//# publish

/// Move's `copy` is Rust's `clone`: a value whose type has the ability is
/// copied by writing `value.clone()`, which runs as Move's copy of the
/// referent. What each task observes is an integer, so a copy and its
/// original are seen to be independent values.
///
/// The Move module `std::string`, whose binding states Move's own abilities:
/// `copy` is `Clone` here, so a field holding a `Vec` is no obstacle to it.
#[mv::external(std)]
pub mod string {
    use mv::Store;

    #[derive(Clone, Store)]
    pub struct String {
        bytes: Vec<u8>,
    }

    pub fn utf8(bytes: Vec<u8>) -> String;

    pub fn length(s: &String) -> u64;

    pub fn append(s: &mut String, other: String);
}

pub mod clones {
    /// A type Move copies although Rust's `Copy` cannot hold of it.
    #[derive(Clone)]
    struct Tally {
        label: u64,
        counts: Vec<u64>,
    }

    fn tally(label: u64) -> Tally {
        let mut counts: Vec<u64> = Vec::new();
        counts.push(10);
        counts.push(20);
        Tally { label, counts }
    }

    /// The copy of a struct holding a vector is a value of its own: what the
    /// copy is changed by, the original is not. The result is the copy's
    /// label, its length and the original's length.
    pub fn independent_copies() -> u64 {
        let tally = tally(1);
        let mut copy = tally.clone();
        copy.label = 5;
        copy.counts.push(30);
        copy.label * 100 + copy.counts.len() as u64 * 10 + tally.counts.len() as u64
    }

    /// The original after the copy was grown twice: its own label and length.
    pub fn original_after_copy() -> u64 {
        let tally = tally(7);
        let mut copy = tally.clone();
        copy.counts.push(30);
        copy.counts.push(40);
        tally.label * 10 + tally.counts.len() as u64
    }

    /// A vector copied on its own, through a reference to it.
    pub fn copied_vector() -> u64 {
        let values = tally(0);
        let mut copy = values.counts.clone();
        copy.push(30);
        copy.len() as u64 * 10 + values.counts.len() as u64
    }

    /// A value of an already published module's type, copied: the original
    /// is grown and both lengths are read.
    pub fn copied_text(bytes: Vec<u8>, more: Vec<u8>) -> u64 {
        let mut text = crate::string::utf8(bytes);
        let copy = text.clone();
        crate::string::append(&mut text, crate::string::utf8(more));
        crate::string::length(&text) * 10 + crate::string::length(&copy)
    }

    /// A primitive copies implicitly, with no `clone` written.
    pub fn copied_primitive(value: u64) -> u64 {
        let second = value;
        value * 10 + second
    }
}

//# run 0x42::clones::independent_copies

//# run 0x42::clones::original_after_copy

//# run 0x42::clones::copied_vector

//# run 0x42::clones::copied_text --args x"6d6f7665" x"766d"

//# run 0x42::clones::copied_primitive --args 3u64

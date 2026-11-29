// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

// Copyright © Aptos Foundation
// SPDX-License-Identifier: Apache-2.0

//# init --addresses clone_bound=0x42

//# publish

/// A copy through the ability's bound on the MoveVM. `T: Clone` is Move's
/// `copy` of the parameter, so the function stays a Move generic and the
/// `clone` in it is Move's copy of the referent: the role of the trait's own
/// method, which the ability the bound grants justifies. The generic runs at
/// an integer and at a type whose copy Rust's `Copy` cannot hold of.
pub mod clone_bound {
    #[derive(Clone)]
    pub struct Tally {
        label: u64,
        counts: Vec<u64>,
    }

    pub fn copied<T: Clone>(value: &T) -> T {
        value.clone()
    }

    /// The copy of an integer, read twice.
    pub fn twice(value: u64) -> u64 {
        copied(&value) + value
    }

    /// The copy of a struct holding a vector, which Move copies although
    /// Rust's `Copy` cannot hold of it.
    pub fn tallied(label: u64) -> u64 {
        let tally = Tally {
            label,
            counts: Vec::new(),
        };
        let copy = copied(&tally);
        copy.label + tally.label
    }
}

//# run 0x42::clone_bound::twice --args 21u64

//# run 0x42::clone_bound::tallied --args 7u64

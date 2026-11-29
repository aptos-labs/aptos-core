// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

// Copyright © Aptos Foundation
// SPDX-License-Identifier: Apache-2.0

//# init --addresses traits=0x42

//# publish

/// Methods of trait implementations on the MoveVM: a trait of the module
/// implemented for two of its types, each method called on the concrete type
/// and each the private Move function `<Type>_<Trait>_<method>`, emitted
/// because a function of the module calls it. A derived `clone` of a type
/// with Move's `copy` is no such function: it is Move's copy of the referent.
pub mod traits {
    #[derive(Clone)]
    pub struct Point {
        x: u64,
        y: u64,
    }

    pub struct Counter {
        value: u64,
    }

    pub trait Measured {
        fn measure(&self) -> u64;
    }

    impl Measured for Point {
        fn measure(&self) -> u64 {
            self.x + self.y
        }
    }

    impl Measured for Counter {
        fn measure(&self) -> u64 {
            self.value
        }
    }

    /// The clone is taken before the original is changed, so the result shows
    /// the two values are independent: 3 + 4 of the clone, and 103 of the
    /// changed original.
    pub fn cloned_before_change(x: u64, y: u64) -> u64 {
        let mut point = Point { x, y };
        let saved = point.clone();
        point.x = point.x + 100;
        saved.measure() + point.x
    }

    /// Both implementations of one trait, called on the concrete types.
    pub fn measured_both(x: u64, value: u64) -> u64 {
        let point = Point { x, y: 1 };
        let counter = Counter { value };
        point.measure() + counter.measure()
    }
}

//# run 0x42::traits::cloned_before_change --args 3u64 4u64

//# run 0x42::traits::measured_both --args 5u64 6u64

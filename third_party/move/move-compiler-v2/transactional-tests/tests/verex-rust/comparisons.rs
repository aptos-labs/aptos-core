// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

// Copyright © Aptos Foundation
// SPDX-License-Identifier: Apache-2.0

//# init --addresses comparisons=0x42

//# publish

/// The comparison operators of the primitives inside an instance, on the
/// MoveVM. A body generic over `PartialOrd` or `PartialEq` compares through
/// the standard library's implementation for the type the instance stands at,
/// and the role of the trait's method makes that Move's own operator over the
/// read of each operand. A contract's own derived `PartialEq` is no operator
/// but a function of the module, which the instance at that type calls.
pub mod comparisons {
    #[derive(PartialEq)]
    pub struct Point {
        x: u64,
        y: bool,
    }

    pub fn max<T: PartialOrd>(left: T, right: T) -> T {
        if left > right {
            left
        } else {
            right
        }
    }

    pub fn same<T: PartialEq>(left: &T, right: &T) -> bool {
        PartialEq::eq(left, right)
    }

    /// `max` at `u64`, which is Move's own comparison of two integers.
    pub fn largest(left: u64, right: u64) -> u64 {
        max(left, right)
    }

    /// Equality at `u64`, which is Move's operator.
    pub fn equal(left: u64, right: u64) -> bool {
        same(&left, &right)
    }

    /// Equality at a type of the module, which is its derived `PartialEq`:
    /// the fields are primitives, so the derived body is Move's operators.
    pub fn points(x: u64, y: bool) -> bool {
        let left = Point { x, y };
        let right = Point { x: x + 1, y };
        same(&left, &right) || x == 0
    }
}

//# run 0x42::comparisons::largest --args 3u64 7u64

//# run 0x42::comparisons::equal --args 4u64 4u64

//# run 0x42::comparisons::points --args 9u64 true

// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

// Copyright © Aptos Foundation
// SPDX-License-Identifier: Apache-2.0

//# init --addresses enum_moves=0x42

//# publish

/// A field without `copy` moved out of a variant of an enum matched by value:
/// the match consumes the enum and its arms unpack the variant. A tuple-like
/// and a record-like variant, a field an arm ignores, a default arm, and the
/// same over a type parameter.
pub mod enum_moves {
    pub struct Leaf {
        value: u64,
    }

    pub enum Shape {
        Empty,
        Round(Leaf),
        Pair { left: Leaf, right: Leaf },
    }

    pub enum Maybe<T> {
        Nothing,
        Just(T),
    }

    fn total(shape: Shape) -> u64 {
        match shape {
            Shape::Round(leaf) => leaf.value,
            Shape::Pair { left, right } => left.value + right.value,
            Shape::Empty => 0,
        }
    }

    fn first(shape: Shape) -> u64 {
        match shape {
            Shape::Pair { left, .. } => left.value,
            _ => 0,
        }
    }

    fn unwrap_or<T>(m: Maybe<T>, d: T) -> T {
        match m {
            Maybe::Just(value) => value,
            Maybe::Nothing => d,
        }
    }

    pub fn empty_total() -> u64 {
        total(Shape::Empty)
    }

    pub fn round_total(value: u64) -> u64 {
        total(Shape::Round(Leaf { value }))
    }

    pub fn pair_total(left: u64, right: u64) -> u64 {
        total(Shape::Pair {
            left: Leaf { value: left },
            right: Leaf { value: right },
        })
    }

    pub fn pair_first(left: u64, right: u64) -> u64 {
        first(Shape::Pair {
            left: Leaf { value: left },
            right: Leaf { value: right },
        })
    }

    pub fn round_first(value: u64) -> u64 {
        first(Shape::Round(Leaf { value }))
    }

    pub fn built_total(value: u64) -> u64 {
        let shape = Shape::Round(Leaf { value });
        match shape {
            Shape::Round(leaf) => leaf.value,
            _ => 0,
        }
    }

    pub fn just_or(value: u64, other: u64) -> u64 {
        let leaf = unwrap_or(Maybe::Just(Leaf { value }), Leaf { value: other });
        leaf.value
    }

    pub fn nothing_or(other: u64) -> u64 {
        let leaf = unwrap_or(Maybe::Nothing, Leaf { value: other });
        leaf.value
    }
}

//# run 0x42::enum_moves::empty_total

//# run 0x42::enum_moves::round_total --args 7u64

//# run 0x42::enum_moves::pair_total --args 3u64 4u64

//# run 0x42::enum_moves::pair_first --args 3u64 4u64

//# run 0x42::enum_moves::round_first --args 5u64

//# run 0x42::enum_moves::built_total --args 6u64

//# run 0x42::enum_moves::just_or --args 8u64 9u64

//# run 0x42::enum_moves::nothing_or --args 9u64

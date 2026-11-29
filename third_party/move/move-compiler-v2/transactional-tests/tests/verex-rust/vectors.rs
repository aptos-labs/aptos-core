// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

// Copyright © Aptos Foundation
// SPDX-License-Identifier: Apache-2.0

//# init --addresses vectors=0x42

//# publish

/// `Vec<T>` as Move's `vector<T>`: its methods are calls of the Move standard
/// library's own `vector` functions.
pub mod vectors {
    use mv::{entry, Address, Key, Linear, Signer};

    #[derive(Clone)]
    struct Point {
        x: u64,
        y: u64,
    }

    /// A resource holding a vector.
    #[derive(Key, Linear)]
    struct Registry {
        values: Vec<u64>,
    }

    fn three() -> Vec<u64> {
        let mut values: Vec<u64> = Vec::new();
        values.push(10);
        values.push(20);
        values.push(30);
        values
    }

    pub fn length() -> u64 {
        three().len() as u64
    }

    pub fn element(at: usize) -> u64 {
        three()[at]
    }

    pub fn total() -> u64 {
        let values = three();
        let mut sum = 0u64;
        let mut index = 0usize;
        while index < values.len() {
            sum = sum + values[index];
            index = index + 1;
        }
        sum
    }

    pub fn overwritten(at: usize, value: u64) -> u64 {
        let mut values = three();
        values[at] = value;
        values[at]
    }

    pub fn bumped(at: usize) -> u64 {
        let mut values = three();
        let slot = &mut values[at];
        *slot = *slot + 1;
        values[at]
    }

    pub fn empty_is_empty() -> bool {
        let values: Vec<u64> = Vec::new();
        values.is_empty()
    }

    pub fn three_is_empty() -> bool {
        three().is_empty()
    }

    pub fn removed(at: usize) -> u64 {
        let mut values = three();
        values.remove(at)
    }

    pub fn after_remove(at: usize, read: usize) -> u64 {
        let mut values = three();
        values.remove(at);
        values[read]
    }

    pub fn swap_removed(at: usize) -> u64 {
        let mut values = three();
        values.swap_remove(at)
    }

    pub fn after_swap_remove(at: usize, read: usize) -> u64 {
        let mut values = three();
        values.swap_remove(at);
        values[read]
    }

    pub fn point_sum() -> u64 {
        let mut points: Vec<Point> = Vec::new();
        points.push(Point { x: 3, y: 4 });
        points.push(Point { x: 5, y: 6 });
        let point = &points[1];
        point.x + point.y
    }

    #[entry]
    pub fn publish(account: &Signer) {
        mv::move_to(account, Registry { values: Vec::new() });
    }

    #[entry]
    pub fn record(addr: Address, value: u64) {
        let mut registry = mv::borrow_mut::<Registry>(addr);
        registry.values.push(value);
    }

    pub fn recorded(addr: Address) -> u64 {
        mv::borrow::<Registry>(addr).values.len() as u64
    }

    pub fn recorded_at(addr: Address, at: usize) -> u64 {
        mv::borrow::<Registry>(addr).values[at]
    }
}

//# run 0x42::vectors::length

//# run 0x42::vectors::element --args 1u64

//# run 0x42::vectors::total

//# run 0x42::vectors::overwritten --args 2u64 99u64

//# run 0x42::vectors::bumped --args 0u64

//# run 0x42::vectors::empty_is_empty

//# run 0x42::vectors::three_is_empty

//# run 0x42::vectors::removed --args 0u64

//# run 0x42::vectors::after_remove --args 0u64 0u64

//# run 0x42::vectors::after_remove --args 1u64 1u64

//# run 0x42::vectors::removed --args 3u64

//# run 0x42::vectors::swap_removed --args 0u64

//# run 0x42::vectors::after_swap_remove --args 0u64 0u64

//# run 0x42::vectors::swap_removed --args 3u64

//# run 0x42::vectors::point_sum

//# run 0x42::vectors::element --args 3u64

//# run 0x42::vectors::publish --signers 0x42

//# run 0x42::vectors::recorded --args @0x42

//# run 0x42::vectors::record --args @0x42 7u64

//# run 0x42::vectors::record --args @0x42 8u64

//# run 0x42::vectors::recorded --args @0x42

//# run 0x42::vectors::recorded_at --args @0x42 1u64

//# run 0x42::vectors::recorded_at --args @0x42 2u64

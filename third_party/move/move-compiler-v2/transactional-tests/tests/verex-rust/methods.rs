// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

// Copyright © Aptos Foundation
// SPDX-License-Identifier: Apache-2.0

//# init --addresses methods=0x42

//# publish

//! Inherent methods: a function of an inherent `impl` of a struct of the
//! module is the Move module function of its own name, and a call to it
//! passes through. `self` by value, `&self` and `&mut self` are ordinary
//! parameters.

pub mod methods {
    pub struct Counter {
        value: u64,
    }

    impl Counter {
        pub fn new(value: u64) -> Counter {
            Counter { value }
        }

        pub fn get(&self) -> u64 {
            self.value
        }

        pub fn bump(&mut self, amount: u64) {
            self.value = self.value + amount;
        }

        pub fn into_value(self) -> u64 {
            self.value
        }
    }

    pub fn bumped(value: u64, amount: u64) -> u64 {
        let mut counter = Counter::new(value);
        counter.bump(amount);
        counter.get()
    }
}

//# run 0x42::methods::bumped --args 7u64 5u64

//# run 0x42::methods::bumped --args 18446744073709551615u64 1u64

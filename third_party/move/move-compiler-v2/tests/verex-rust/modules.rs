// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

// Copyright © Aptos Foundation
// SPDX-License-Identifier: Apache-2.0

//! Two modules of one crate are two Move modules at the crate's address. The
//! second calls the first's `pub` functions and holds its type as a value;
//! the type is `pub` so that the second module may name it, and its field
//! stays private, as Move keeps a field to the module that declares the type.

pub mod counter {
    #[derive(Clone)]
    pub struct Counter {
        value: u64,
    }

    pub fn new(value: u64) -> Counter {
        Counter { value }
    }

    pub fn value(counter: &Counter) -> u64 {
        counter.value
    }

    pub(crate) fn step(value: u64) -> u64 {
        value + 1
    }

    pub fn bumped(counter: Counter, amount: u64) -> Counter {
        Counter {
            value: counter.value + step(amount),
        }
    }
}

pub mod client {
    use crate::counter::{bumped, new, value, Counter};

    pub fn total(start: u64, amount: u64) -> u64 {
        let counter: Counter = new(start);
        let raised = bumped(counter, amount);
        value(&raised)
    }
}

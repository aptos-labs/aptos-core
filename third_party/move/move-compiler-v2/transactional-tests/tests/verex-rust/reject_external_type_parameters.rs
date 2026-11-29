// Copyright © Aptos Foundation
// SPDX-License-Identifier: Apache-2.0

//# init --addresses reject_external_type_parameters=0x42

//# publish

//! A binding of a generic Move function written without its type parameter.
#[mv::external(std)]
pub mod vector {
    pub fn contains(v: &Vec<u64>, e: &u64) -> bool;
}

pub mod reject_external_type_parameters {
    pub fn holds(value: u64, wanted: u64) -> bool {
        let mut values: Vec<u64> = Vec::new();
        values.push(value);
        crate::vector::contains(&values, &wanted)
    }
}

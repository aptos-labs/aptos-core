// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

// Copyright © Aptos Foundation
// SPDX-License-Identifier: Apache-2.0

//! The Rust the two XIR modules beside this file stand for: a type of one
//! module of the crate whose fields another module of it reaches into. A
//! crate is one Move package, so the type is emitted with Move's package
//! visibility, and the using module reaches its fields through the struct API
//! the compiler generates for a non-private declaration.

pub mod struct_library {
    pub(crate) struct Item {
        pub(crate) value: u64,
    }
}

pub mod struct_user {
    use crate::struct_library::Item;

    pub fn uses(value: u64) -> u64 {
        let item = Item { value };
        let read = item.value;
        let Item { value: taken } = item;
        read + taken
    }
}

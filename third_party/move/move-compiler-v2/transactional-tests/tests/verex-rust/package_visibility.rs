// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

// Copyright © Aptos Foundation
// SPDX-License-Identifier: Apache-2.0

//# init --addresses package_visibility=0x42

//# publish

/// `pub(crate)` is Move's `public(package)`. Within one module it needs
/// nothing of the package, and the module runs on the VM under the new
/// mapping; the cross-module case is one the runner cannot publish yet, and
/// is covered by `move-compiler-v2`'s own
/// `a_package_function_friends_the_calling_module`.
pub mod package_visibility {
    pub(crate) fn step(value: u64) -> u64 {
        value + 1
    }

    pub fn twice(value: u64) -> u64 {
        step(step(value))
    }
}

//# run 0x42::package_visibility::twice --args 7u64

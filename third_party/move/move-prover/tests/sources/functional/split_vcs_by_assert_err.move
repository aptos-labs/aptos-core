// Copyright © Aptos Foundation
// SPDX-License-Identifier: Apache-2.0

// exclude_for: lean
// The pragma only changes how the Boogie backend checks conditions.

// `pragma split_vcs_by_assert` is valid only in a function specification block.
module 0x42::split_vcs_by_assert_err {
    spec module {
        pragma split_vcs_by_assert;
    }

    struct S { x: u64 }
    spec S {
        pragma split_vcs_by_assert;
    }

    fun f(x: u64): u64 { x }
    spec f {
        ensures result == x;
    }
}

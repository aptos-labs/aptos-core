// Copyright © Aptos Foundation
// SPDX-License-Identifier: Apache-2.0

// exclude_for: lean
// The pragma only changes how the Boogie backend checks conditions.

// The value of `pragma split_vcs_by_assert` must be `true` or `false`.
module 0x42::split_vcs_by_assert_value_err {
    fun f(x: u64): u64 { x }
    spec f {
        pragma split_vcs_by_assert = 1;
        ensures result == x;
    }
}

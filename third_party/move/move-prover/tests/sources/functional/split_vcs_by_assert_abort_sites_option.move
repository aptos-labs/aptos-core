// Copyright © Aptos Foundation
// SPDX-License-Identifier: Apache-2.0

// flag: --split-vcs-by-assert
// exclude_for: lean
// The Lean backend does not check conditions one at a time.

// With the option, the abort-coverage check is made at each abort site of every function,
// except where the pragma turns the option off.
module 0x42::split_vcs_by_assert_abort_sites_option {
    // Two uncovered aborts, the two additions: one error for each.
    fun by_option(x: u64, y: u64, z: u64): u64 {
        assert!(x > 0, 1);
        (x + y) / x + z
    }
    spec by_option {
        aborts_if x == 0 with 1;
    }

    fun by_option_complete(x: u64, y: u64, z: u64): u64 {
        assert!(x > 0, 1);
        (x + y) / x + z
    }
    spec by_option_complete {
        aborts_if x == 0 with 1;
        aborts_if x + y > MAX_U64;
        aborts_if (x + y) / x + z > MAX_U64;
    }

    // The same two uncovered aborts, checked together: one error.
    fun turned_off(x: u64, y: u64, z: u64): u64 {
        assert!(x > 0, 1);
        (x + y) / x + z
    }
    spec turned_off {
        pragma split_vcs_by_assert = false;
        aborts_if x == 0 with 1;
    }
}

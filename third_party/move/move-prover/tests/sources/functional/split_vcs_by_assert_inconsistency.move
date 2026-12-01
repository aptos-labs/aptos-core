// Copyright © Aptos Foundation
// SPDX-License-Identifier: Apache-2.0

// flag: --check-inconsistency
// flag: --unconditional-abort-as-inconsistency
// exclude_for: lean
// The pragma only changes how the Boogie backend checks conditions.

// The pragma also splits the inconsistency check: an inconsistency is still reported, once, and a
// consistent function is not.
module 0x42::split_vcs_by_assert_inconsistency {
    // The inconsistency is reported, once.
    fun always_abort(x: u64): u64 {
        if (x == x) { abort 0 };
        x
    }
    spec always_abort {
        pragma split_vcs_by_assert;
        ensures result == x;
        ensures false;
    }

    // A consistent function is not reported.
    fun id(x: u64): u64 { x }
    spec id {
        pragma split_vcs_by_assert;
        ensures result == x;
        ensures result >= 0;
    }
}

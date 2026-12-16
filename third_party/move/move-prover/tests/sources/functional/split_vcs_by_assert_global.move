// Copyright © Aptos Foundation
// SPDX-License-Identifier: Apache-2.0

// flag: --language-version=2.4
// flag: --split-vcs-by-assert
// exclude_for: lean
// The option only changes how the Boogie backend checks conditions.

// With `--split-vcs-by-assert`, each condition is checked on its own and reported at its line.
module 0x42::split_vcs_by_assert_global {

    // All six false postconditions are reported. Each is checked assuming the ones before it,
    // and each is false for a value that satisfies those (`result > k` fails at `x == k`).
    // Later false conditions are not reported in general: when no input satisfies the
    // conditions before one, it passes vacuously.
    fun six_false(x: u64): u64 {
        x
    }
    spec six_false {
        ensures result > 1;
        ensures result > 2;
        ensures result > 3;
        ensures result > 4;
        ensures result > 5;
        ensures result > 6;
    }

    // Only the one false postcondition is reported.
    fun one_false(x: u64): u64 {
        x / 2
    }
    spec one_false {
        ensures result <= x;
        ensures result * 2 == x;
        ensures result <= x / 2;
        ensures x > 1 ==> result > 0;
    }

    // A true loop invariant verifies.
    fun count(n: u64): u64 {
        let i = 0;
        while ({
            spec {
                invariant i <= n;
            };
            i < n
        }) {
            i = i + 1;
        };
        i
    }
    spec count {
        ensures result == n;
    }

    // A false loop invariant is reported at its line.
    fun count_false(n: u64): u64 {
        let i = 0;
        while ({
            spec {
                invariant i < n;
            };
            i < n
        }) {
            i = i + 1;
        };
        i
    }
    spec count_false {
        ensures result == n;
    }

    // `pragma split_vcs_by_assert = false` is accepted under the option; its two false
    // postconditions are reported. The attribute it writes is pinned by a unit test of the
    // prover crate.
    fun opted_out(x: u64): u64 {
        x
    }
    spec opted_out {
        pragma split_vcs_by_assert = false;
        ensures result >= x;
        ensures result > 1;
        ensures result <= x;
        ensures result > 2;
    }
}

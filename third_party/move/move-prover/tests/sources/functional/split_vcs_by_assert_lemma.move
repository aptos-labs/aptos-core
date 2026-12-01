// Copyright © Aptos Foundation
// SPDX-License-Identifier: Apache-2.0

// flag: --language-version=2.4
// exclude_for: lean
// The pragma only changes how the Boogie backend checks conditions.

// `pragma split_vcs_by_assert` in a lemma checks each of its conditions on its own.
module 0x42::split_vcs_by_assert_lemma {

    spec module {
        // Several true conditions verify.
        lemma add_bounds(a: u64, b: u64) {
            pragma split_vcs_by_assert;
            requires a + b <= MAX_U64;
            ensures a <= a + b;
            ensures b <= a + b;
            ensures a + b == b + a;
        }

        // Exactly the one false condition is reported.
        lemma half(x: u64) {
            pragma split_vcs_by_assert = true;
            ensures x / 2 <= x;
            ensures (x / 2) * 2 == x;
            ensures x / 2 <= x / 2 + 1;
        }
    }

    // A function that applies the lemma verifies.
    fun sum(a: u64, b: u64): u64 {
        a + b
    }
    spec sum {
        requires a + b <= MAX_U64;
        ensures a <= result;
    } proof {
        apply add_bounds(a, b);
    }
}

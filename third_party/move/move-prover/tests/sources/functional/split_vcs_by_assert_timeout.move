// Copyright © Aptos Foundation
// SPDX-License-Identifier: Apache-2.0

// flag: --language-version=2.4
// flag: --split-vcs-by-assert
// exclude_for: lean
// The option only changes how the Boogie backend checks conditions.

// With `--split-vcs-by-assert`, a condition that runs out of time is reported as a timeout at
// its own line, and a false condition of the same function is still reported as an error.
module 0x42::split_vcs_by_assert_timeout {

    // Eleven pairwise different numbers below ten. No such numbers exist, and the solver does
    // not find that out within the time limit.
    spec fun eleven_below_ten(
        a0: u64, a1: u64, a2: u64, a3: u64, a4: u64, a5: u64,
        a6: u64, a7: u64, a8: u64, a9: u64, a10: u64
    ): bool {
        a0 < 10 && a1 < 10 && a2 < 10 && a3 < 10 && a4 < 10 && a5 < 10
            && a6 < 10 && a7 < 10 && a8 < 10 && a9 < 10 && a10 < 10
            && a0 != a1 && a0 != a2 && a0 != a3 && a0 != a4 && a0 != a5
            && a0 != a6 && a0 != a7 && a0 != a8 && a0 != a9 && a0 != a10
            && a1 != a2 && a1 != a3 && a1 != a4 && a1 != a5 && a1 != a6
            && a1 != a7 && a1 != a8 && a1 != a9 && a1 != a10
            && a2 != a3 && a2 != a4 && a2 != a5 && a2 != a6 && a2 != a7
            && a2 != a8 && a2 != a9 && a2 != a10
            && a3 != a4 && a3 != a5 && a3 != a6 && a3 != a7 && a3 != a8
            && a3 != a9 && a3 != a10
            && a4 != a5 && a4 != a6 && a4 != a7 && a4 != a8 && a4 != a9 && a4 != a10
            && a5 != a6 && a5 != a7 && a5 != a8 && a5 != a9 && a5 != a10
            && a6 != a7 && a6 != a8 && a6 != a9 && a6 != a10
            && a7 != a8 && a7 != a9 && a7 != a10
            && a8 != a9 && a8 != a10
            && a9 != a10
    }

    // The second postcondition is true and runs out of time. It is reported as a timeout at
    // its line, and the first postcondition is not reported.
    fun timeout_only(
        a0: u64, _a1: u64, _a2: u64, _a3: u64, _a4: u64, _a5: u64,
        _a6: u64, _a7: u64, _a8: u64, _a9: u64, _a10: u64
    ): u64 {
        a0
    }
    spec timeout_only {
        pragma timeout = 2;
        ensures result == a0;
        ensures !eleven_below_ten(a0, _a1, _a2, _a3, _a4, _a5, _a6, _a7, _a8, _a9, _a10);
    }

    // The second postcondition runs out of time and the third is false. The timeout and the
    // error are both reported, each at its own line.
    fun timeout_and_error(
        a0: u64, _a1: u64, _a2: u64, _a3: u64, _a4: u64, _a5: u64,
        _a6: u64, _a7: u64, _a8: u64, _a9: u64, _a10: u64
    ): u64 {
        a0
    }
    spec timeout_and_error {
        pragma timeout = 2;
        ensures result == a0;
        ensures !eleven_below_ten(a0, _a1, _a2, _a3, _a4, _a5, _a6, _a7, _a8, _a9, _a10);
        ensures result > a0;
    }
}

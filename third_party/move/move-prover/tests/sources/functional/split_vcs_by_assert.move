// Copyright © Aptos Foundation
// SPDX-License-Identifier: Apache-2.0

// flag: --language-version=2.4
// exclude_for: lean
// The pragma only changes how the Boogie backend checks conditions.

// `pragma split_vcs_by_assert` checks each condition of a function on its own.
module 0x42::split_vcs_by_assert {

    // Several true postconditions verify.
    fun clamp(x: u64, lo: u64, hi: u64): u64 {
        if (x < lo) { lo } else if (x > hi) { hi } else { x }
    }
    spec clamp {
        pragma split_vcs_by_assert;
        requires lo <= hi;
        ensures result >= lo;
        ensures result <= hi;
        ensures x >= lo && x <= hi ==> result == x;
        ensures x < lo ==> result == lo;
        ensures x > hi ==> result == hi;
    }

    // Exactly the one false postcondition is reported.
    fun one_false(x: u64): u64 {
        x / 2
    }
    spec one_false {
        pragma split_vcs_by_assert = true;
        ensures result <= x;
        ensures result * 2 == x;
        ensures result <= x / 2;
        ensures x > 1 ==> result > 0;
    }

    // A false `aborts_if` and an uncovered abort are reported.
    fun div(x: u64, y: u64): u64 {
        x / y
    }
    spec div {
        pragma split_vcs_by_assert;
        aborts_if y == 1;
        ensures result == x / y;
    }

    // A generic function verifies.
    fun pick<T: drop>(b: bool, x: T, y: T): T {
        if (b) { x } else { y }
    }
    spec pick {
        pragma split_vcs_by_assert;
        ensures b ==> result == x;
        ensures !b ==> result == y;
    }

    // An opaque function with the pragma, and a caller without it: the caller uses the
    // callee's specification as before.
    fun inc(x: u64): u64 {
        x + 1
    }
    spec inc {
        pragma opaque;
        pragma split_vcs_by_assert;
        aborts_if x == MAX_U64;
        ensures result == x + 1;
    }

    fun inc_twice(x: u64): u64 {
        inc(inc(x))
    }
    spec inc_twice {
        aborts_if x + 2 > MAX_U64;
        ensures result == x + 2;
    }

    // Composes with a case split: the conditions of each case are checked one at a time.
    fun max(a: u64, b: u64): u64 {
        if (a >= b) { a } else { b }
    }
    spec max {
        pragma split_vcs_by_assert;
        ensures result >= a;
        ensures result >= b;
        ensures result == a || result == b;
    } proof {
        split a >= b;
    }

    // A false postcondition under a case split is reported in the case where it fails.
    fun max_false(a: u64, b: u64): u64 {
        if (a >= b) { a } else { b }
    }
    spec max_false {
        pragma split_vcs_by_assert;
        ensures result >= a;
        ensures result == a;
    } proof {
        split a >= b;
    }
}

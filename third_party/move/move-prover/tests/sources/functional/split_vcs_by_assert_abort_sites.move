// Copyright © Aptos Foundation
// SPDX-License-Identifier: Apache-2.0

// exclude_for: lean
// The Lean backend does not check conditions one at a time.

// With `pragma split_vcs_by_assert`, the check that an abort is covered by the
// `aborts_if` clauses is made at each place where the function can abort.
module 0x42::split_vcs_by_assert_abort_sites {
    struct R has key { v: u64 }

    fun callee(x: u64): u64 {
        assert!(x != 7, 3);
        x + 1
    }
    spec callee {
        pragma opaque;
        aborts_if x == 7 with 3;
        aborts_if x == 18446744073709551615;
        ensures result == x + 1;
    }

    // Complete list: an explicit abort, arithmetic, a resource read, an opaque call.
    fun complete(a: address, x: u64, y: u64): u64 acquires R {
        assert!(x > 0, 1);
        let s = x + y;
        let r = borrow_global<R>(a);
        callee(s) / x + r.v
    }
    spec complete {
        pragma split_vcs_by_assert;
        aborts_if x == 0 with 1;
        aborts_if x + y > MAX_U64;
        aborts_if !exists<R>(a);
        aborts_if x + y == 7 with 3;
        aborts_if x + y == MAX_U64;
        aborts_if (x + y + 1) / x + R[a].v > MAX_U64;
        ensures result == (x + y + 1) / x + R[a].v;
    }

    // Two conditions are missing: the addition and the resource read.
    fun two_missing(a: address, x: u64, y: u64): u64 acquires R {
        assert!(x > 0, 1);
        let s = x + y;
        let r = borrow_global<R>(a);
        s / x + r.v
    }
    spec two_missing {
        pragma split_vcs_by_assert;
        aborts_if x == 0 with 1;
        aborts_if (x + y) / x + R[a].v > MAX_U64;
    }

    // The condition is listed but with the wrong code.
    fun wrong_code(x: u64) {
        assert!(x > 0, 1);
        assert!(x < 10, 2);
    }
    spec wrong_code {
        pragma split_vcs_by_assert;
        aborts_if x == 0 with 1;
        aborts_if x >= 10 with 5;
    }

    // An abort in a loop body.
    fun in_loop(n: u64): u64 {
        let i = 0;
        let s = 0;
        while (i < n) {
            s = s + 100;
            i = i + 1;
        } spec {
            invariant i <= n;
            invariant s == i * 100;
        };
        s
    }
    spec in_loop {
        pragma split_vcs_by_assert;
        aborts_if n * 100 > MAX_U64;
        ensures result == n * 100;
    }

    // A listed condition under which the function does not abort is still reported.
    fun never_aborts(x: u64): u64 {
        x / 2
    }
    spec never_aborts {
        pragma split_vcs_by_assert;
        aborts_if x == 3;
    }

    // An inlined callee: the multiplication inside it is covered, the addition here is not.
    fun inner(x: u64): u64 {
        x * 2
    }
    fun outer_missing(x: u64): u64 {
        inner(x) + 2
    }
    spec outer_missing {
        pragma split_vcs_by_assert;
        aborts_if x * 2 > MAX_U64;
    }

    // The second abort condition of an opaque callee is missing.
    fun opaque_missing(x: u64): u64 {
        callee(x)
    }
    spec opaque_missing {
        pragma split_vcs_by_assert;
        aborts_if x == 7 with 3;
    }

    // An uncovered abort in a loop body, next to a covered one after the loop.
    fun loop_missing(n: u64, d: u64): u64 {
        let i = 0;
        let s = 0;
        while (i < n) {
            s = s + 100;
            i = i + 1;
        } spec {
            invariant i <= n;
            invariant s == i * 100;
        };
        s / d
    }
    spec loop_missing {
        pragma split_vcs_by_assert;
        aborts_if d == 0;
    }

    // A function-value call and the addition after it, both uncovered: one error each.
    fun invoke_missing(f: |u64| u64 has drop, x: u64): u64 {
        assert!(x > 0, 1);
        f(x) + x
    }
    spec invoke_missing {
        pragma split_vcs_by_assert;
        aborts_if x == 0 with 1;
    }

    // Abort codes only, and a list declared incomplete: only the code is checked at a site.
    fun codes_only(x: u64, y: u64): u64 {
        assert!(x > 0, 1);
        assert!(y > 0, 2);
        x + y
    }
    spec codes_only {
        pragma split_vcs_by_assert;
        pragma aborts_if_is_partial;
        aborts_with 1, EXECUTION_FAILURE;
    }
}

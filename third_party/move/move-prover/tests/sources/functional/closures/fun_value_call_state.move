// exclude_for: lean
// The expected output of this test is specific to the Boogie backend.
//
// The state a predicate over a function value starts from is the state at the
// call, not the state at the entry of the calling function and not the state
// after the call. Names: `t_` holds and must be proved, `f_` does not hold and
// must be rejected.
module 0x42::fun_value_call_state {
    struct C has key { n: u64 }
    struct Other has key { m: u64 }

    fun bump_c(a: address) acquires C {
        C[a].n = C[a].n + 1;
    }
    spec bump_c {
        pragma opaque;
        modifies C[a];
        aborts_if !exists<C>(a);
        aborts_if C[a].n + 1 > MAX_U64;
        ensures exists<C>(a);
        ensures C[a].n == old(C[a].n) + 1;
    }

    fun set_other(a: address) acquires Other {
        Other[a].m = 5;
    }
    spec set_other {
        pragma opaque;
        modifies Other[a];
        aborts_if !exists<Other>(a);
        ensures exists<Other>(a);
        ensures Other[a].m == 5;
    }

    // Adds Other to C: reads one resource, writes another.
    fun add_other(a: address) acquires C, Other {
        C[a].n = C[a].n + Other[a].m;
    }
    spec add_other {
        pragma opaque;
        modifies C[a];
        aborts_if !exists<C>(a);
        aborts_if !exists<Other>(a);
        aborts_if C[a].n + Other[a].m > MAX_U64;
        ensures exists<C>(a);
        ensures C[a].n == old(C[a].n) + Other[a].m;
    }

    fun t_apply(f: |address| has copy + drop, a: address) {
        f(a)
    }
    spec t_apply {
        pragma opaque;
        modifies_of<f>(x: address) C[x];
        reads_of<f> Other;
        aborts_if aborts_of<f>(a);
        ensures ensures_of<f>(a);
    }

    // ------------------------------------------------------------------
    // A write before the call.

    fun t_write_then_call(a: address) acquires C, Other {
        set_other(a);
        t_apply(|x| add_other(x), a);
    }
    spec t_write_then_call {
        aborts_if !exists<Other>(a);
        aborts_if !exists<C>(a);
        aborts_if C[a].n + 5 > MAX_U64;
        ensures C[a].n == old(C[a].n) + 5;
    }

    // Uses the value Other had at entry.
    fun f_write_then_call(a: address) acquires C, Other {
        set_other(a);
        t_apply(|x| add_other(x), a);
    }
    spec f_write_then_call {
        pragma aborts_if_is_partial = true;
        requires Other[a].m == 7;
        ensures C[a].n == old(C[a].n) + 7;
    }

    // The abort condition uses the value Other had at entry.
    fun f_write_then_call_aborts(a: address) acquires C, Other {
        set_other(a);
        t_apply(|x| add_other(x), a);
    }
    spec f_write_then_call_aborts {
        requires exists<Other>(a) && Other[a].m == 0;
        aborts_if !exists<C>(a);
        aborts_if C[a].n + 0 > MAX_U64;
    }

    // An unknown value run after a write: its abort is not the one at entry.
    fun f_unknown_after_write(f: |address| has copy + drop, a: address) acquires Other {
        set_other(a);
        t_apply(f, a);
    }
    spec f_unknown_after_write {
        modifies_of<f>(x: address) C[x];
        reads_of<f> Other;
        aborts_if !exists<Other>(a);
        aborts_if aborts_of<f>(a);
    }

    // Forwarding only: the same contract as the callee.
    fun t_forward(f: |address| has copy + drop, a: address) {
        t_apply(f, a)
    }
    spec t_forward {
        modifies_of<f>(x: address) C[x];
        reads_of<f> Other;
        aborts_if aborts_of<f>(a);
        ensures ensures_of<f>(a);
    }

    // ------------------------------------------------------------------
    // Two calls: the second starts where the first ended.

    fun t_two_calls(a: address) acquires C {
        t_apply(|x| bump_c(x), a);
        t_apply(|x| bump_c(x), a);
    }
    spec t_two_calls {
        aborts_if !exists<C>(a);
        aborts_if C[a].n + 2 > MAX_U64;
        ensures C[a].n == old(C[a].n) + 2;
    }

    fun f_two_calls(a: address) acquires C {
        t_apply(|x| bump_c(x), a);
        t_apply(|x| bump_c(x), a);
    }
    spec f_two_calls {
        pragma aborts_if_is_partial = true;
        ensures C[a].n == old(C[a].n) + 1;
    }

    // Misses the overflow of the second call.
    fun f_two_calls_aborts(a: address) acquires C {
        t_apply(|x| bump_c(x), a);
        t_apply(|x| bump_c(x), a);
    }
    spec f_two_calls_aborts {
        aborts_if !exists<C>(a);
        aborts_if C[a].n + 1 > MAX_U64;
    }

    // ------------------------------------------------------------------
    // A call on one branch only.

    fun t_branch(a: address, c: bool) acquires C {
        if (c) {
            t_apply(|x| bump_c(x), a);
        };
        t_apply(|x| bump_c(x), a);
    }
    spec t_branch {
        pragma aborts_if_is_partial = true;
        ensures C[a].n == old(C[a].n) + (if (c) { 2 } else { 1 });
    }

    fun f_branch(a: address, c: bool) acquires C {
        if (c) {
            t_apply(|x| bump_c(x), a);
        };
        t_apply(|x| bump_c(x), a);
    }
    spec f_branch {
        pragma aborts_if_is_partial = true;
        ensures C[a].n == old(C[a].n) + 1;
    }

    // ------------------------------------------------------------------
    // The call sits in a function that is not opaque.

    fun wrap(a: address) acquires C, Other {
        set_other(a);
        t_apply(|x| add_other(x), a);
    }

    fun t_through_wrapper(a: address) acquires C, Other {
        wrap(a);
        wrap(a);
    }
    spec t_through_wrapper {
        pragma aborts_if_is_partial = true;
        ensures C[a].n == old(C[a].n) + 10;
    }

    fun f_through_wrapper(a: address) acquires C, Other {
        wrap(a);
        wrap(a);
    }
    spec f_through_wrapper {
        pragma aborts_if_is_partial = true;
        requires Other[a].m == 7;
        ensures C[a].n == old(C[a].n) + 12;
    }

    // ------------------------------------------------------------------
    // A call in a loop, with the closure built before the loop.

    fun t_loop(a: address, k: u64) acquires C {
        let c0 = C[a].n;
        let g = |x| bump_c(x);
        let i = 0;
        while (i < k) {
            t_apply(g, a);
            i = i + 1;
        }
        spec {
            invariant i <= k;
            invariant exists<C>(a) && C[a].n == c0 + i;
        };
    }
    spec t_loop {
        pragma aborts_if_is_partial = true;
        ensures C[a].n == old(C[a].n) + k;
    }

    fun f_loop(a: address, k: u64) acquires C {
        let g = |x| bump_c(x);
        let i = 0;
        while (i < k) {
            t_apply(g, a);
            i = i + 1;
        }
        spec {
            invariant i <= k;
        };
    }
    spec f_loop {
        pragma aborts_if_is_partial = true;
        requires k == 2;
        ensures C[a].n == old(C[a].n) + 1;
    }
}

// exclude_for: lean
// The expected output of this test is specific to the Boogie backend.
//
// A behavioral predicate under `old(..)` is evaluated with both of its states at the saved
// pre-state. It is a fact over that one state and defines no state label: it is not assumed
// before a call's abort check, and its memory is read from the saved state rather than from
// the entry state of the function making the call. The comment on each claim says whether it
// holds.
module 0x42::lambda_old_label {
    struct Counter has key { n: u64 }
    struct R has key { v: u64 }

    fun bump_at(a: address) acquires Counter {
        Counter[a].n = Counter[a].n + 1;
    }
    spec bump_at {
        pragma opaque;
        modifies Counter[a];
        aborts_if !exists<Counter>(a);
        aborts_if Counter[a].n + 1 > MAX_U64;
        ensures Counter[a].n == old(Counter[a].n) + 1;
    }

    fun read_r(a: address): u64 acquires R {
        R[a].v
    }
    spec read_r {
        pragma opaque;
        aborts_if !exists<R>(a);
        ensures result == R[a].v;
    }

    fun set_r(a: address, k: u64) acquires R {
        R[a].v = k;
    }
    spec set_r {
        pragma opaque;
        modifies R[a];
        aborts_if !exists<R>(a);
        ensures exists<R>(a);
        ensures R[a].v == k;
    }

    // Never returns, so every postcondition is true of it.
    fun run_then_abort(f: |address| has drop, a: address) {
        f(a);
        abort 7
    }
    spec run_then_abort {
        pragma opaque;
        pragma verify = false;
        modifies_of<f>(x: address) Counter[x];
        aborts_if true;
        ensures old(ensures_of<f>(a));
    }

    fun apply_old(f: |address| u64 has drop, a: address): u64 {
        f(a)
    }
    spec apply_old {
        pragma opaque;
        pragma verify = false;
        pragma aborts_if_is_partial = true;
        reads_of<f> R;
        ensures result == old(result_of<f>(a));
    }

    // Holds: the call always aborts.
    fun abort_always(a: address) acquires Counter {
        run_then_abort(|x| bump_at(x), a)
    }
    spec abort_always {
        requires exists<Counter>(a);
        requires Counter[a].n == 0;
        aborts_if true;
    }

    // Does not hold: the call always aborts.
    fun abort_never(a: address) acquires Counter {
        run_then_abort(|x| bump_at(x), a)
    }
    spec abort_never {
        requires exists<Counter>(a);
        requires Counter[a].n == 0;
        aborts_if false;
    }

    // Does not hold: the call aborts also where the counter exists.
    fun abort_when_missing(a: address) acquires Counter {
        run_then_abort(|x| bump_at(x), a)
    }
    spec abort_when_missing {
        aborts_if !exists<Counter>(a);
    }

    // Holds: the closure reads the value written just before the call.
    fun old_read(a: address): u64 acquires R {
        set_r(a, 7);
        apply_old(|x| read_r(x), a)
    }
    spec old_read {
        pragma aborts_if_is_partial = true;
        ensures result == 7;
    }

    // Does not hold: the closure reads the state at the call, not at entry.
    fun old_read_entry(a: address): u64 acquires R {
        set_r(a, 7);
        apply_old(|x| read_r(x), a)
    }
    spec old_read_entry {
        pragma aborts_if_is_partial = true;
        ensures result == old(R[a].v);
    }

    // Does not hold: nothing after the call is contradictory.
    fun old_read_false(a: address): u64 acquires R {
        set_r(a, 7);
        apply_old(|x| read_r(x), a)
    }
    spec old_read_false {
        pragma aborts_if_is_partial = true;
        ensures false;
    }

    // Holds: the result is the value at entry.
    fun old_named(a: address): u64 acquires R {
        read_r(a)
    }
    spec old_named {
        pragma aborts_if_is_partial = true;
        ensures result == old(result_of<read_r>(a));
    }

    // Does not hold: the value is written before it is read.
    fun old_named_written(a: address): u64 acquires R {
        set_r(a, 7);
        read_r(a)
    }
    spec old_named_written {
        pragma aborts_if_is_partial = true;
        ensures result == old(result_of<read_r>(a));
    }

    // Does not hold: nothing in the function is contradictory.
    fun old_named_false(a: address): u64 acquires R {
        set_r(a, 7);
        read_r(a)
    }
    spec old_named_false {
        pragma aborts_if_is_partial = true;
        ensures old(result_of<read_r>(a)) == old(result_of<read_r>(a));
        ensures false;
    }
}

// The same under `old(..)` for a parameter whose frame is left to the call site: the label
// holds the state at the call, saved there for the closure passed.
module 0x42::lambda_old_label_call_site {
    struct R has key { v: u64 }

    fun read_r(a: address): u64 acquires R {
        R[a].v
    }
    spec read_r {
        pragma opaque;
        aborts_if !exists<R>(a);
        ensures result == R[a].v;
    }

    fun set_r(a: address, k: u64) acquires R {
        R[a].v = k;
    }
    spec set_r {
        pragma opaque;
        modifies R[a];
        aborts_if !exists<R>(a);
        ensures exists<R>(a);
        ensures R[a].v == k;
    }

    fun apply_old(f: |address| u64 has drop, a: address): u64 {
        f(a)
    }
    spec apply_old {
        pragma opaque;
        pragma verify = false;
        pragma aborts_if_is_partial = true;
        ensures result == old(result_of<f>(a));
    }

    // Holds: the closure reads the value written just before the call.
    fun old_read(a: address): u64 acquires R {
        set_r(a, 7);
        apply_old(|x| read_r(x), a)
    }
    spec old_read {
        pragma aborts_if_is_partial = true;
        ensures result == 7;
    }

    // Holds: called first, the state at the call is the entry state.
    fun old_read_first(a: address): u64 acquires R {
        apply_old(|x| read_r(x), a)
    }
    spec old_read_first {
        pragma aborts_if_is_partial = true;
        requires exists<R>(a);
        ensures result == old(R[a].v);
    }

    // Does not hold: the closure reads the state at the call, not at entry.
    fun old_read_entry(a: address): u64 acquires R {
        set_r(a, 7);
        apply_old(|x| read_r(x), a)
    }
    spec old_read_entry {
        pragma aborts_if_is_partial = true;
        ensures result == old(R[a].v);
    }

    // Does not hold: nothing after the call is contradictory.
    fun old_read_false(a: address): u64 acquires R {
        set_r(a, 7);
        apply_old(|x| read_r(x), a)
    }
    spec old_read_false {
        pragma aborts_if_is_partial = true;
        ensures false;
    }
}

// A predicate under `old(..)` and a `..S` predicate over the same parameter left to the call
// site share the entry label: the closure reads, at the call, memory the caller wrote just
// before it.
module 0x42::lambda_old_label_mixed {
    struct Counter has key { n: u64 }
    struct Other has key { m: u64 }

    // Reads Other, writes Counter, returns the new Counter value.
    fun add_get(a: address): u64 acquires Counter, Other {
        let o = borrow_global<Other>(a).m;
        let c = borrow_global_mut<Counter>(a);
        c.n = c.n + o;
        c.n
    }
    spec add_get {
        pragma opaque;
        modifies Counter[a];
        aborts_if !exists<Counter>(a);
        aborts_if !exists<Other>(a);
        aborts_if Counter[a].n + Other[a].m > MAX_U64;
        ensures Counter[a].n == old(Counter[a].n) + old(Other[a].m);
        ensures result == old(Counter[a].n) + old(Other[a].m);
    }

    fun set_other(a: address, k: u64) acquires Other {
        Other[a].m = k;
    }
    spec set_other {
        pragma opaque;
        modifies Other[a];
        aborts_if !exists<Other>(a);
        ensures exists<Other>(a);
        ensures Other[a].m == k;
    }

    fun run(f: |address| u64 has drop, a: address): u64 {
        f(a)
    }
    spec run {
        pragma opaque;
        pragma verify = false;
        pragma aborts_if_is_partial = true;
        ensures old(result_of<f>(a)) == old(result_of<f>(a));
        ensures ..S |~ ensures_of<f>(a, result);
        ensures (S.. |~ requires_of<f>(a)) || true;
    }

    // Holds: Counter is 0 and Other is 2 at the call, so the result is 2.
    fun mix_true(a: address): u64 acquires Counter, Other {
        set_other(a, 2);
        run(|x| add_get(x), a)
    }
    spec mix_true {
        pragma aborts_if_is_partial = true;
        requires exists<Counter>(a) && exists<Other>(a);
        requires Counter[a].n == 0;
        requires Other[a].m == 5;
        ensures result == 2;
    }

    // Does not hold: the closure reads Other at the call (2), not at entry (5).
    fun mix_entry(a: address): u64 acquires Counter, Other {
        set_other(a, 2);
        run(|x| add_get(x), a)
    }
    spec mix_entry {
        pragma aborts_if_is_partial = true;
        requires exists<Counter>(a) && exists<Other>(a);
        requires Counter[a].n == 0;
        requires Other[a].m == 5;
        ensures result == 5;
    }

    // Does not hold: nothing after the call is contradictory.
    fun mix_false(a: address): u64 acquires Counter, Other {
        set_other(a, 2);
        run(|x| add_get(x), a)
    }
    spec mix_false {
        pragma aborts_if_is_partial = true;
        requires exists<Counter>(a) && exists<Other>(a);
        requires Counter[a].n == 0;
        requires Other[a].m == 5;
        ensures false;
    }
}

// A predicate under `old(..)` next to a plain predicate in a callee that never returns: the
// plain one saves the call state under the entry label the `old(..)` one shares.
module 0x42::lambda_old_label_abort {
    struct Counter has key { n: u64 }
    struct Other has key { m: u64 }

    fun bump_at(a: address) acquires Counter {
        Counter[a].n = Counter[a].n + 1;
    }
    spec bump_at {
        pragma opaque;
        modifies Counter[a];
        aborts_if !exists<Counter>(a);
        aborts_if Counter[a].n + 1 > MAX_U64;
        ensures Counter[a].n == old(Counter[a].n) + 1;
    }

    fun bump_other(a: address, _b: bool) acquires Other {
        Other[a].m = Other[a].m + 1;
    }
    spec bump_other {
        pragma opaque;
        modifies Other[a];
        aborts_if !exists<Other>(a);
        aborts_if Other[a].m + 1 > MAX_U64;
        ensures Other[a].m == old(Other[a].m) + 1;
    }

    // Never returns, frames left to the call site.
    fun run_abort(f: |address, bool| has drop, g: |address| has drop, a: address) {
        g(a);
        f(a, true);
        abort 7
    }
    spec run_abort {
        pragma opaque;
        pragma verify = false;
        aborts_if true;
        ensures ensures_of<f>(a, true);
        ensures old(ensures_of<g>(a));
    }

    // Never returns, frames declared.
    fun run_abort_d(f: |address, bool| has drop, g: |address| has drop, a: address) {
        g(a);
        f(a, true);
        abort 7
    }
    spec run_abort_d {
        pragma opaque;
        pragma verify = false;
        modifies_of<f>(x: address, b: bool) Other[x];
        modifies_of<g>(x: address) Counter[x];
        aborts_if true;
        ensures ensures_of<f>(a, true);
        ensures old(ensures_of<g>(a));
    }

    // Holds: the call always aborts.
    fun ab_true(a: address) acquires Counter, Other {
        run_abort(|x, b| bump_other(x, b), |x| bump_at(x), a)
    }
    spec ab_true {
        requires exists<Counter>(a);
        requires exists<Other>(a);
        requires Counter[a].n == 0;
        requires Other[a].m == 0;
        aborts_if true;
    }

    // Does not hold: the call always aborts.
    fun ab_false(a: address) acquires Counter, Other {
        run_abort(|x, b| bump_other(x, b), |x| bump_at(x), a)
    }
    spec ab_false {
        requires exists<Counter>(a);
        requires exists<Other>(a);
        requires Counter[a].n == 0;
        requires Other[a].m == 0;
        aborts_if false;
    }

    // Does not hold: the call always aborts.
    fun abd_false(a: address) acquires Counter, Other {
        run_abort_d(|x, b| bump_other(x, b), |x| bump_at(x), a)
    }
    spec abd_false {
        requires exists<Counter>(a);
        requires exists<Other>(a);
        requires Counter[a].n == 0;
        requires Other[a].m == 0;
        aborts_if false;
    }
}

// exclude_for: lean
// The expected output of this test is specific to the Boogie backend.
//
// Memory that may change on the way to an intermediate state label S named by a specification
// must not be read at S from S's pre-state. That covers what a closure writes without a
// `modifies` for it, what any value passed for a parameter may write when the value is not
// one known closure, and what an opaque callee writes itself between two closure runs. The
// comment on each claim says whether it holds.
module 0x42::lambda_label_modified {
    struct C has key { n: u64 }
    struct D has key { m: u64 }
    struct Other has key { m: u64 }

    struct Cb has drop { f: |&mut u64| has drop + copy }
    spec Cb {
        modifies_of<f>(_v: &mut u64) C[@0x42], D[@0x42];
    }

    // Writes C without a `modifies` for it.
    fun inc(v: &mut u64) acquires C {
        C[@0x42].n = C[@0x42].n + 1;
        *v = *v + 1;
    }
    spec inc {
        pragma opaque;
        aborts_if !exists<C>(@0x42);
        aborts_if C[@0x42].n + 1 > MAX_U64;
        aborts_if v + 1 > MAX_U64;
        ensures C[@0x42].n == old(C[@0x42].n) + 1;
        ensures v == old(v) + 1;
    }

    // Writes C from D; its specification reads C only in the post-state.
    fun setc(v: &mut u64) acquires C, D {
        let d = borrow_global<D>(@0x42).m;
        C[@0x42].n = d + 1;
        *v = *v;
    }
    spec setc {
        pragma opaque;
        modifies C[@0x42];
        aborts_if !exists<C>(@0x42);
        aborts_if !exists<D>(@0x42);
        aborts_if D[@0x42].m + 1 > MAX_U64;
        ensures C[@0x42].n == old(D[@0x42].m) + 1;
        ensures v == old(v);
    }

    fun bump_c(a: address) acquires C {
        C[a].n = C[a].n + 1;
    }
    spec bump_c {
        pragma opaque;
        modifies C[a];
        aborts_if !exists<C>(a);
        aborts_if C[a].n + 1 > MAX_U64;
        ensures C[a].n == old(C[a].n) + 1;
    }

    fun read_other(a: address): u64 acquires Other {
        Other[a].m
    }
    spec read_other {
        pragma opaque;
        aborts_if !exists<Other>(a);
        ensures result == Other[a].m;
    }

    fun set_other(a: address, v: u64) acquires Other {
        Other[a].m = v;
    }
    spec set_other {
        pragma opaque;
        modifies Other[a];
        aborts_if !exists<Other>(a);
        ensures Other[a].m == v;
    }

    fun twice(x: &mut u64, f: |&mut u64| has copy + drop) {
        f(x);
        f(x)
    }
    spec twice {
        pragma opaque;
        pragma verify = false;
        pragma aborts_if_is_partial = true;
        modifies_of<f>(v: &mut u64) C[@0x42], D[@0x42];
        ensures ..S |~ ensures_of<f>(x);
        ensures S.. |~ ensures_of<f>(x);
    }

    // f runs, the body writes Other, g reads Other.
    fun gap_read(f: |address| has drop, g: |address| u64 has drop, a: address): u64
        acquires Other {
        f(a);
        set_other(a, 100);
        g(a)
    }
    spec gap_read {
        pragma opaque;
        pragma verify = false;
        pragma aborts_if_is_partial = true;
        modifies_of<f>(x: address) C[x];
        reads_of<g> Other;
        modifies Other[a];
        ensures ..S |~ ensures_of<f>(a);
        ensures S.. |~ result == result_of<g>(a);
    }

    // Holds: two runs add 2.
    fun nomod_two(x: &mut u64) acquires C {
        twice(x, |v| inc(v))
    }
    spec nomod_two {
        pragma aborts_if_is_partial = true;
        ensures C[@0x42].n == old(C[@0x42].n) + 2;
    }

    // Does not hold: two runs add 2, not 1.
    fun nomod_as_one(x: &mut u64) acquires C {
        twice(x, |v| inc(v))
    }
    spec nomod_as_one {
        pragma aborts_if_is_partial = true;
        ensures C[@0x42].n == old(C[@0x42].n) + 1;
    }

    // Does not hold: nothing after the call is contradictory.
    fun nomod_false(x: &mut u64) acquires C {
        twice(x, |v| inc(v))
    }
    spec nomod_false {
        pragma aborts_if_is_partial = true;
        ensures false;
    }

    // Holds: the body runs inc twice.
    fun named_two(x: &mut u64) acquires C {
        inc(x);
        inc(x)
    }
    spec named_two {
        pragma aborts_if_is_partial = true;
        ensures ..S |~ ensures_of<inc>(x);
        ensures S.. |~ ensures_of<inc>(x);
    }

    // Does not hold: the body runs inc once.
    fun named_once(x: &mut u64) acquires C {
        inc(x)
    }
    spec named_once {
        pragma aborts_if_is_partial = true;
        ensures ..S |~ ensures_of<inc>(x);
        ensures S.. |~ ensures_of<inc>(x);
    }

    // Holds, but is not established: the value is not one known closure, and the frame lets
    // it write D, which the second run reads.
    fun branch_six(x: &mut u64, b: bool) acquires C, D {
        let c = if (b) { |v| setc(v) } else { |v| setc(v) };
        twice(x, c)
    }
    spec branch_six {
        pragma aborts_if_is_partial = true;
        requires exists<C>(@0x42) && exists<D>(@0x42);
        requires C[@0x42].n == 0;
        requires D[@0x42].m == 5;
        ensures C[@0x42].n == 6;
    }

    // Does not hold: C ends at D + 1 = 6.
    fun branch_wrong(x: &mut u64, b: bool) acquires C, D {
        let c = if (b) { |v| setc(v) } else { |v| setc(v) };
        twice(x, c)
    }
    spec branch_wrong {
        pragma aborts_if_is_partial = true;
        requires exists<C>(@0x42) && exists<D>(@0x42);
        requires C[@0x42].n == 0;
        requires D[@0x42].m == 5;
        ensures C[@0x42].n == 7;
    }

    // Does not hold: nothing after the call is contradictory.
    fun branch_false(x: &mut u64, b: bool) acquires C, D {
        let c = if (b) { |v| setc(v) } else { |v| setc(v) };
        twice(x, c)
    }
    spec branch_false {
        pragma aborts_if_is_partial = true;
        requires exists<C>(@0x42) && exists<D>(@0x42);
        requires C[@0x42].n == 0;
        requires D[@0x42].m == 5;
        ensures false;
    }

    // Does not hold: the field may hold any value within its frame.
    fun field_wrong(x: &mut u64, cb: Cb) {
        twice(x, cb.f)
    }
    spec field_wrong {
        pragma aborts_if_is_partial = true;
        requires exists<C>(@0x42) && exists<D>(@0x42);
        requires C[@0x42].n == 0;
        requires D[@0x42].m == 5;
        ensures C[@0x42].n == 7;
    }

    // Does not hold: nothing after the call is contradictory.
    fun field_false(x: &mut u64, cb: Cb) {
        twice(x, cb.f)
    }
    spec field_false {
        pragma aborts_if_is_partial = true;
        requires exists<C>(@0x42) && exists<D>(@0x42);
        ensures false;
    }

    // Does not hold: the body writes Other between the runs, so g reads 100, not 5.
    fun gap_entry(a: address): u64 acquires C, Other {
        gap_read(|x| bump_c(x), |x| read_other(x), a)
    }
    spec gap_entry {
        pragma aborts_if_is_partial = true;
        requires exists<C>(a);
        requires exists<Other>(a);
        requires Other[a].m == 5;
        ensures result == 5;
    }

    // Holds of the body, but the callee's specification does not say what it writes.
    fun gap_hundred(a: address): u64 acquires C, Other {
        gap_read(|x| bump_c(x), |x| read_other(x), a)
    }
    spec gap_hundred {
        pragma aborts_if_is_partial = true;
        requires exists<C>(a);
        requires exists<Other>(a);
        requires Other[a].m == 5;
        ensures result == 100;
    }

    // Does not hold: nothing after the call is contradictory.
    fun gap_false(a: address): u64 acquires C, Other {
        gap_read(|x| bump_c(x), |x| read_other(x), a)
    }
    spec gap_false {
        pragma aborts_if_is_partial = true;
        requires exists<C>(a);
        requires exists<Other>(a);
        ensures false;
    }
}

// A closure whose body calls an opaque function that only reads, and which itself calls a
// function of a dependency, before an opaque function whose postcondition relates the states
// around it. What the reading function may write is bounded from its code as it was before
// the instrumentation, which clears the bodies of functions this run does not verify.
module 0x42::lambda_label_modified_dep {
    use std::option;

    struct Clock has key { t: u64 }
    struct Counter has key { n: u64 }

    fun now(): u64 acquires Clock {
        option::destroy_some(option::some(Clock[@0x1].t))
    }
    spec now {
        pragma opaque;
        aborts_if !exists<Clock>(@0x1);
        ensures result == Clock[@0x1].t;
    }

    fun add(a: address, t: u64) acquires Counter {
        Counter[a].n = Counter[a].n + t;
    }
    spec add {
        pragma opaque;
        modifies Counter[a];
        aborts_if !exists<Counter>(a);
        aborts_if Counter[a].n + t > MAX_U64;
        ensures Counter[a].n == old(Counter[a].n) + t;
    }

    fun apply(f: |address| has drop, a: address) {
        f(a)
    }
    spec apply {
        pragma opaque;
        pragma verify = false;
        modifies_of<f>(x: address) Counter[x], Clock[@0x1];
        aborts_if aborts_of<f>(a);
        ensures ensures_of<f>(a);
    }

    // Holds: the closure's derived contract is proved for its body.
    fun stamp(a: address) acquires Clock, Counter {
        apply(|x| add(x, now()), a)
    }

    // Does not hold: the counter changes by the clock's value.
    fun stamp_unchanged(a: address) acquires Clock, Counter {
        apply(|x| add(x, now()), a)
    }
    spec stamp_unchanged {
        pragma aborts_if_is_partial = true;
        requires exists<Clock>(@0x1);
        requires Clock[@0x1].t > 0;
        ensures Counter[a].n == old(Counter[a].n);
    }
}

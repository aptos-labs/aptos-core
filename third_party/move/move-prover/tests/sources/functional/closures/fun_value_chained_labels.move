// exclude_for: lean
// The expected output of this test is specific to the Boogie backend.
//
// An opaque higher-order function with two function parameters whose frames are left to the
// call site, and a state label chained across them; the program has two closures of the
// reading type over different resources. A read at a later label walks back to the state
// saved at the call, which must hold the memory of every closure of that type. Names: `t_`
// holds and must be proved, `f_` does not hold and must be rejected.
module 0x42::fun_value_chained_labels {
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

    fun read_c(a: address): u64 acquires C {
        C[a].n
    }
    spec read_c {
        pragma opaque;
        aborts_if !exists<C>(a);
        ensures result == C[a].n;
    }

    fun read_other(a: address): u64 acquires Other {
        Other[a].m
    }
    spec read_other {
        pragma opaque;
        aborts_if !exists<Other>(a);
        ensures result == Other[a].m;
    }

    // g, read with f, g again: labels S1 and S2.
    fun run_read_run(g: |address| has copy + drop, f: |address| u64 has copy + drop, a: address): u64 {
        g(a);
        let r = f(a);
        g(a);
        r
    }
    spec run_read_run {
        pragma opaque;
        pragma verify = false;
        pragma aborts_if_is_partial = true;
        ensures ..S1 |~ ensures_of<g>(a);
        ensures S1..S2 |~ result == result_of<f>(a);
        ensures S2.. |~ ensures_of<g>(a);
    }

    fun t_three_labels(a: address): (u64, u64) acquires C, Other {
        let x = run_read_run(|y| bump_c(y), |y| read_c(y), a);
        let z = run_read_run(|y| bump_c(y), |y| read_other(y), a);
        (x, z)
    }
    spec t_three_labels {
        pragma aborts_if_is_partial = true;
        ensures result_1 == old(C[a].n) + 1;
        ensures C[a].n == old(C[a].n) + 4;
    }

    fun f_three_labels(a: address): (u64, u64) acquires C, Other {
        let x = run_read_run(|y| bump_c(y), |y| read_c(y), a);
        let z = run_read_run(|y| bump_c(y), |y| read_other(y), a);
        (x, z)
    }
    spec f_three_labels {
        pragma aborts_if_is_partial = true;
        ensures result_1 == old(C[a].n) + 2;
    }

    fun f_three_labels_end(a: address): (u64, u64) acquires C, Other {
        let x = run_read_run(|y| bump_c(y), |y| read_c(y), a);
        let z = run_read_run(|y| bump_c(y), |y| read_other(y), a);
        (x, z)
    }
    spec f_three_labels_end {
        pragma aborts_if_is_partial = true;
        ensures C[a].n == old(C[a].n) + 3;
    }

    // --- a call passing only pure closures, beside calls passing closures that touch memory

    fun noop(_a: address) {}
    spec noop {
        pragma opaque;
        aborts_if false;
    }

    fun seven(_a: address): u64 {
        7
    }
    spec seven {
        pragma opaque;
        aborts_if false;
        ensures result == 7;
    }

    fun read_other_old(a: address): u64 acquires Other {
        Other[a].m
    }
    spec read_other_old {
        pragma opaque;
        aborts_if !exists<Other>(a);
        ensures result == old(Other[a].m);
    }

    // Run g, then read with f; S is the state between them.
    fun run_then_read(g: |address| has copy + drop, f: |address| u64 has copy + drop, a: address): u64 {
        g(a);
        f(a)
    }
    spec run_then_read {
        pragma opaque;
        pragma verify = false;
        pragma aborts_if_is_partial = true;
        ensures ..S |~ ensures_of<g>(a);
        ensures S.. |~ result == result_of<f>(a);
    }

    fun t_pure_call(a: address): (u64, u64, u64) acquires C, Other {
        let x = run_then_read(|y| noop(y), |y| seven(y), a);
        let z = run_then_read(|y| bump_c(y), |y| read_other(y), a);
        let w = run_then_read(|y| bump_c(y), |y| read_other_old(y), a);
        (x, z, w)
    }
    spec t_pure_call {
        pragma aborts_if_is_partial = true;
        ensures result_1 == 7;
    }

    fun f_pure_call(a: address): (u64, u64, u64) acquires C, Other {
        let x = run_then_read(|y| noop(y), |y| seven(y), a);
        let z = run_then_read(|y| bump_c(y), |y| read_other(y), a);
        let w = run_then_read(|y| bump_c(y), |y| read_other_old(y), a);
        (x, z, w)
    }
    spec f_pure_call {
        pragma aborts_if_is_partial = true;
        ensures result_1 == 8;
    }
}

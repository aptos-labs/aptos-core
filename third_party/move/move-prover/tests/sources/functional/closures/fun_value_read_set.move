// exclude_for: lean
// The expected output of this test is specific to the Boogie backend.
//
// What a predicate over a function value reads, when closures of the same
// function type touch different resources. Names: `t_` holds and must be proved,
// `f_` does not hold and must be rejected.
module 0x42::fun_value_read_set {
    struct C has key { n: u64 }
    struct Other has key { m: u64 }
    struct G<phantom T> has key { n: u64 }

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

    fun bump_g<T>(a: address) acquires G {
        G<T>[a].n = G<T>[a].n + 1;
    }
    spec bump_g {
        pragma opaque;
        modifies G<T>[a];
        aborts_if !exists<G<T>>(a);
        aborts_if G<T>[a].n + 1 > MAX_U64;
        ensures exists<G<T>>(a);
        ensures G<T>[a].n == old(G<T>[a].n) + 1;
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

    // ------------------------------------------------------------------
    // One call, any frame, complete abort list.

    fun t_apply(f: |address| has copy + drop, a: address) {
        f(a)
    }
    spec t_apply {
        pragma opaque;
        modifies_of<f>(x: address) C[x], Other[x], G<u64>[x], G<bool>[x];
        aborts_if aborts_of<f>(a);
        ensures ensures_of<f>(a);
    }

    // Two closures of the same type in one function: each call sees its own.
    fun t_two_closures(a: address) acquires C, Other {
        t_apply(|x| bump_c(x), a);
        t_apply(|x| set_other(x), a);
    }
    spec t_two_closures {
        aborts_if !exists<C>(a);
        aborts_if C[a].n + 1 > MAX_U64;
        aborts_if !exists<Other>(a);
        ensures C[a].n == old(C[a].n) + 1;
        ensures Other[a].m == 5;
    }

    fun f_two_closures_absurd(a: address) acquires C, Other {
        t_apply(|x| bump_c(x), a);
        t_apply(|x| set_other(x), a);
    }
    spec f_two_closures_absurd {
        pragma aborts_if_is_partial = true;
        ensures false;
    }

    // The abort list misses the second closure.
    fun f_two_closures_aborts(a: address) acquires C, Other {
        t_apply(|x| bump_c(x), a);
        t_apply(|x| set_other(x), a);
    }
    spec f_two_closures_aborts {
        aborts_if !exists<C>(a);
        aborts_if C[a].n + 1 > MAX_U64;
    }

    // The first closure does not write Other; the second does not run.
    fun t_first_only(a: address, both: bool) acquires C, Other {
        t_apply(|x| bump_c(x), a);
        if (both) {
            t_apply(|x| set_other(x), a);
        }
    }
    spec t_first_only {
        pragma aborts_if_is_partial = true;
        ensures !both ==> Other[a].m == old(Other[a].m);
        ensures C[a].n == old(C[a].n) + 1;
    }

    fun f_first_only(a: address, both: bool) acquires C, Other {
        t_apply(|x| bump_c(x), a);
        if (both) {
            t_apply(|x| set_other(x), a);
        }
    }
    spec f_first_only {
        pragma aborts_if_is_partial = true;
        requires Other[a].m == 7;
        ensures Other[a].m == 7;
    }

    fun f_closure_and_unknown(f: |address| has copy + drop, a: address) acquires C {
        t_apply(|x| bump_c(x), a);
        t_apply(f, a);
    }
    spec f_closure_and_unknown {
        pragma aborts_if_is_partial = true;
        modifies_of<f>(x: address) Other[x];
        ensures Other[a].m == old(Other[a].m);
    }

    // ------------------------------------------------------------------
    // Two instances of one generic resource.

    fun t_generic(a: address) acquires G {
        t_apply(|x| bump_g<u64>(x), a);
        t_apply(|x| bump_g<bool>(x), a);
        t_apply(|x| bump_g<u64>(x), a);
    }
    spec t_generic {
        pragma aborts_if_is_partial = true;
        ensures G<u64>[a].n == old(G<u64>[a].n) + 2;
        ensures G<bool>[a].n == old(G<bool>[a].n) + 1;
    }

    fun f_generic(a: address) acquires G {
        t_apply(|x| bump_g<u64>(x), a);
        t_apply(|x| bump_g<bool>(x), a);
        t_apply(|x| bump_g<u64>(x), a);
    }
    spec f_generic {
        pragma aborts_if_is_partial = true;
        ensures G<bool>[a].n == old(G<bool>[a].n) + 2;
    }

    // ------------------------------------------------------------------
    // A function value with a result.

    fun t_get(f: |address| u64 has copy + drop, a: address): u64 {
        f(a)
    }
    spec t_get {
        pragma opaque;
        reads_of<f> C, Other;
        aborts_if aborts_of<f>(a);
        ensures result == result_of<f>(a);
    }

    fun t_get_both(a: address): u64 acquires C, Other {
        t_get(|x| read_c(x), a) + t_get(|x| read_other(x), a)
    }
    spec t_get_both {
        pragma aborts_if_is_partial = true;
        ensures result == C[a].n + Other[a].m;
        ensures C[a].n == old(C[a].n);
        ensures Other[a].m == old(Other[a].m);
    }

    fun f_get_both(a: address): u64 acquires C, Other {
        t_get(|x| read_c(x), a) + t_get(|x| read_other(x), a)
    }
    spec f_get_both {
        pragma aborts_if_is_partial = true;
        requires C[a].n != Other[a].m;
        ensures result == C[a].n + C[a].n;
    }

    // Reads after a write in between: the second read sees the new value.
    fun t_get_after_write(a: address): u64 acquires C {
        let before = t_get(|x| read_c(x), a);
        t_apply(|x| bump_c(x), a);
        let after = t_get(|x| read_c(x), a);
        after - before
    }
    spec t_get_after_write {
        pragma aborts_if_is_partial = true;
        ensures result == 1;
    }

    fun f_get_after_write(a: address): u64 acquires C {
        let before = t_get(|x| read_c(x), a);
        t_apply(|x| bump_c(x), a);
        let after = t_get(|x| read_c(x), a);
        after - before
    }
    spec f_get_after_write {
        pragma aborts_if_is_partial = true;
        ensures result == 0;
    }
}

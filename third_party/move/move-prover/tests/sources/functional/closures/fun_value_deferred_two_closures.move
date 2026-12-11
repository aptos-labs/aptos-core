// exclude_for: lean
// The expected output of this test is specific to the Boogie backend.
//
// Higher-order functions that leave the frame of their parameter to the call
// site (opaque, not verified, no `modifies_of`), in a program with two
// closures of each function type over different resources. Names: `t_` holds
// and must be proved, `f_` does not hold and must be rejected.
module 0x42::fun_value_deferred_two_closures {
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

    fun bump_other(a: address) acquires Other {
        Other[a].m = Other[a].m + 2;
    }
    spec bump_other {
        pragma opaque;
        modifies Other[a];
        aborts_if !exists<Other>(a);
        aborts_if Other[a].m + 2 > MAX_U64;
        ensures exists<Other>(a);
        ensures Other[a].m == old(Other[a].m) + 2;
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

    // One run.
    fun once(f: |address| has copy + drop, a: address) {
        f(a)
    }
    spec once {
        pragma opaque;
        pragma verify = false;
        pragma aborts_if_is_partial = true;
        ensures ensures_of<f>(a);
    }

    // Two runs with a named state between them.
    fun twice(f: |address| has copy + drop, a: address) {
        f(a);
        f(a)
    }
    spec twice {
        pragma opaque;
        pragma verify = false;
        pragma aborts_if_is_partial = true;
        ensures ..S |~ ensures_of<f>(a);
        ensures S.. |~ ensures_of<f>(a);
    }

    // A read, with the entry state named explicitly.
    fun get(g: |address| u64 has copy + drop, a: address): u64 {
        g(a)
    }
    spec get {
        pragma opaque;
        pragma verify = false;
        pragma aborts_if_is_partial = true;
        ensures result == old(result_of<g>(a));
    }

    fun t_once_both(a: address) acquires C, Other {
        once(|x| bump_c(x), a);
        once(|x| bump_other(x), a);
    }
    spec t_once_both {
        pragma aborts_if_is_partial = true;
        ensures C[a].n == old(C[a].n) + 1;
        ensures Other[a].m == old(Other[a].m) + 2;
    }

    fun f_once_both(a: address) acquires C, Other {
        once(|x| bump_c(x), a);
        once(|x| bump_other(x), a);
    }
    spec f_once_both {
        pragma aborts_if_is_partial = true;
        ensures Other[a].m == old(Other[a].m);
    }

    fun t_twice_c(a: address) acquires C {
        twice(|x| bump_c(x), a)
    }
    spec t_twice_c {
        pragma aborts_if_is_partial = true;
        ensures C[a].n == old(C[a].n) + 2;
    }

    fun f_twice_c(a: address) acquires C {
        twice(|x| bump_c(x), a)
    }
    spec f_twice_c {
        pragma aborts_if_is_partial = true;
        ensures C[a].n == old(C[a].n) + 1;
    }

    fun f_twice_absurd(a: address) acquires C {
        twice(|x| bump_c(x), a)
    }
    spec f_twice_absurd {
        pragma aborts_if_is_partial = true;
        ensures false;
    }

    // The other closure of the same type is used in another function only.
    fun t_twice_other(a: address) acquires Other {
        twice(|x| bump_other(x), a)
    }
    spec t_twice_other {
        pragma aborts_if_is_partial = true;
        ensures Other[a].m == old(Other[a].m) + 4;
    }

    // A write before the read: the read sees the new value.
    fun t_get_after_write(a: address): u64 acquires C {
        bump_c(a);
        get(|x| read_c(x), a)
    }
    spec t_get_after_write {
        pragma aborts_if_is_partial = true;
        ensures result == old(C[a].n) + 1;
    }

    fun f_get_after_write(a: address): u64 acquires C {
        bump_c(a);
        get(|x| read_c(x), a)
    }
    spec f_get_after_write {
        pragma aborts_if_is_partial = true;
        ensures result == old(C[a].n);
    }

    fun t_get_other(a: address): u64 acquires Other {
        get(|x| read_other(x), a)
    }
    spec t_get_other {
        pragma aborts_if_is_partial = true;
        requires exists<Other>(a);
        ensures result == Other[a].m;
    }
}

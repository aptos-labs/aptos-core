// exclude_for: lean
// The expected output of this test is specific to the Boogie backend.
//
// A frame declared for a function-typed parameter is relied on inside the declaring
// function and checked where a function is passed for the parameter. With a wildcard
// (`modifies_of<f> *`) a call site may pass a function that writes anything, so inside
// the declaring function a call of the parameter may change any memory. The comment on
// each function says whether its claim holds.
module 0x42::fun_param_frame_wildcard {
    struct C has key { n: u64 }
    struct Other has key { m: u64 }

    struct Holder has drop { f: |address| has drop + copy }
    spec Holder {
        modifies_of<f> *;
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

    fun set_other(a: address) acquires Other {
        Other[a].m = 5;
    }
    spec set_other {
        pragma opaque;
        modifies Other[a];
        aborts_if !exists<Other>(a);
        ensures Other[a].m == 5;
    }

    // Does not hold: f may write Other.
    fun star_keeps_other(f: |address| has drop, a: address) {
        f(a)
    }
    spec star_keeps_other {
        pragma aborts_if_is_partial = true;
        modifies_of<f> *;
        ensures Other[a].m == old(Other[a].m);
    }

    // Does not hold: f may publish or remove Other.
    fun star_keeps_exists(f: |address| has drop, a: address) {
        f(a)
    }
    spec star_keeps_exists {
        pragma aborts_if_is_partial = true;
        modifies_of<f> *;
        ensures exists<Other>(a) == old(exists<Other>(a));
    }

    // Holds: the function's effect is what its specification says.
    fun star_effect(f: |address| has drop, a: address) {
        f(a)
    }
    spec star_effect {
        pragma aborts_if_is_partial = true;
        modifies_of<f> *;
        ensures ensures_of<f>(a);
    }

    // Holds: a reader changes nothing.
    fun reads_star_keeps_other(f: |address| u64 has drop, a: address): u64 {
        f(a)
    }
    spec reads_star_keeps_other {
        pragma aborts_if_is_partial = true;
        reads_of<f> *;
        ensures Other[a].m == old(Other[a].m);
    }

    // Holds: the frame names C only.
    fun decl_keeps_other(f: |address| has drop, a: address) {
        f(a)
    }
    spec decl_keeps_other {
        pragma aborts_if_is_partial = true;
        modifies_of<f>(x: address) C[x];
        ensures Other[a].m == old(Other[a].m);
    }

    // Does not hold: the frame names C.
    fun decl_keeps_c(f: |address| has drop, a: address) {
        f(a)
    }
    spec decl_keeps_c {
        pragma aborts_if_is_partial = true;
        modifies_of<f>(x: address) C[x];
        ensures C[a].n == old(C[a].n);
    }

    // Does not hold: the frame names C at x, and the claim is about x.
    fun decl_keeps_c_elsewhere(f: |address| has drop, a: address, b: address) {
        f(a)
    }
    spec decl_keeps_c_elsewhere {
        pragma aborts_if_is_partial = true;
        modifies_of<f>(x: address) C[x];
        // Holds for b other than a.
        ensures b != a ==> C[b].n == old(C[b].n);
        // Does not hold.
        ensures C[a].n == old(C[a].n);
    }

    // Does not hold: two calls, either may write Other.
    fun star_twice_keeps_other(f: |address| has drop + copy, a: address) {
        f(a);
        f(a)
    }
    spec star_twice_keeps_other {
        pragma aborts_if_is_partial = true;
        modifies_of<f> *;
        ensures Other[a].m == old(Other[a].m);
    }

    // Does not hold: one parameter has a wildcard, the other a declared frame.
    fun star_and_decl(f: |address| has drop, h: |address| has drop, a: address) {
        f(a);
        h(a)
    }
    spec star_and_decl {
        pragma aborts_if_is_partial = true;
        modifies_of<f> *;
        modifies_of<h>(x: address) C[x];
        ensures Other[a].m == old(Other[a].m);
    }

    // Holds: h writes C only and f only reads.
    fun reader_and_decl(f: |address| u64 has drop, h: |address| has drop, a: address): u64 {
        h(a);
        f(a)
    }
    spec reader_and_decl {
        pragma aborts_if_is_partial = true;
        reads_of<f> *;
        modifies_of<h>(x: address) C[x];
        ensures Other[a].m == old(Other[a].m);
    }

    // The struct field with a wildcard, for comparison. Does not hold.
    fun field_star_keeps_other(s: Holder, a: address) {
        (s.f)(a)
    }
    spec field_star_keeps_other {
        pragma aborts_if_is_partial = true;
        ensures Other[a].m == old(Other[a].m);
    }

    // A caller of a function with a wildcard parameter.
    fun apply(f: |address| has drop, a: address) {
        f(a)
    }
    spec apply {
        pragma opaque;
        pragma aborts_if_is_partial = true;
        modifies_of<f> *;
        ensures ensures_of<f>(a);
    }

    // Holds: the closure leaves 5.
    fun caller_effect(a: address) acquires Other {
        apply(|x| set_other(x), a)
    }
    spec caller_effect {
        pragma aborts_if_is_partial = true;
        ensures Other[a].m == 5;
    }

    // Does not hold: the closure leaves 5.
    fun caller_keeps_other(a: address) acquires Other {
        apply(|x| set_other(x), a)
    }
    spec caller_keeps_other {
        pragma aborts_if_is_partial = true;
        requires Other[a].m == 7;
        ensures Other[a].m == 7;
    }

    // Holds: this closure writes C only.
    fun caller_other_closure(a: address) acquires C {
        apply(|x| bump_c(x), a)
    }
    spec caller_other_closure {
        pragma aborts_if_is_partial = true;
        ensures Other[a].m == old(Other[a].m);
    }

    // Does not hold: an unknown function may write Other.
    fun forward_keeps_other(f: |address| has drop, a: address) {
        apply(f, a)
    }
    spec forward_keeps_other {
        pragma aborts_if_is_partial = true;
        modifies_of<f> *;
        ensures Other[a].m == old(Other[a].m);
    }
}

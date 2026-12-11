// exclude_for: lean
// The expected output of this test is specific to the Boogie backend.
// A state label defined by a closure whose target reaches a function that is encoded from
// its contract (opaque, not verified) and declares a frame for its function parameter. The
// contract speaks of running that parameter, so what the frame allows counts as written on
// the way to the label, whatever the unverified body does.
module 0x42::lambda_label_contract_callee {
    struct Other has key { m: u64 }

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

    // The body does not run `h`; the contract says it does.
    fun stub(h: |address| has copy + drop, a: address) {
        let _ = h;
        let _ = a;
    }
    spec stub {
        pragma opaque;
        pragma verify = false;
        pragma aborts_if_is_partial = true;
        modifies_of<h>(x: address) Other[x];
        ensures ensures_of<h>(a);
    }

    fun wrapper(a: address) {
        stub(|x| set_other(x), a)
    }

    fun one(f: |address| has copy + drop, a: address): u64 acquires Other {
        f(a);
        Other[a].m
    }
    spec one {
        pragma opaque;
        pragma verify = false;
        pragma aborts_if_is_partial = true;
        modifies_of<f>(x: address) Other[x];
        ensures ..S |~ ensures_of<f>(a);
        ensures result == (S |~ Other[a].m);
    }

    // Does not hold: `Other` at the label is not its value at entry.
    fun entry_value(a: address): u64 acquires Other {
        one(|x| wrapper(x), a)
    }
    spec entry_value {
        pragma aborts_if_is_partial = true;
        requires Other[a].m == 7;
        ensures result == 7; // error
    }

    // Does not hold: nothing is contradictory.
    fun absurd(a: address): u64 acquires Other {
        one(|x| wrapper(x), a)
    }
    spec absurd {
        pragma aborts_if_is_partial = true;
        ensures false; // error
    }
}

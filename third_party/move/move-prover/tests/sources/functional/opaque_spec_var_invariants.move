// flag: --language-version=2.4
// exclude_for: lean
// The expected output of this test is specific to the Boogie backend.
// Opaque calls writing spec variables, inside a loop and under a global invariant relating
// a spec variable to a resource. Functions named `*_invalid` state a false claim.
module 0x42::loops {
    spec module {
        global g: num;
    }

    fun tick() {
        spec { update g = g + 1; };
    }
    spec tick {
        pragma opaque;
        aborts_if false;
        ensures g == old(g) + 1;
    }

    fun loop_ticks(n: u64) {
        spec { update g = 0; };
        let i = 0;
        while ({
            spec {
                invariant i <= n;
                invariant g == i;
            };
            i < n
        }) {
            tick();
            i = i + 1;
        };
    }
    spec loop_ticks { ensures g == n; }

    fun loop_ticks_invalid(n: u64) {
        spec { update g = 0; };
        let i = 0;
        while ({
            spec {
                invariant i <= n;
                invariant g == 0;
            };
            i < n
        }) {
            tick();
            i = i + 1;
        };
    }
    spec loop_ticks_invalid { ensures g == 0; }
}

module 0x42::inv {
    struct R has key { n: u64 }

    spec module {
        global total: num;
    }

    invariant [suspendable] exists<R>(@0x42) ==> total == global<R>(@0x42).n;

    // The body moves the resource and the spec variable together.
    fun incr() acquires R {
        let r = borrow_global_mut<R>(@0x42);
        r.n = r.n + 1;
        spec { update total = total + 1; };
    }
    spec incr {
        pragma opaque;
        pragma disable_invariants_in_body;
        modifies global<R>(@0x42);
        aborts_if !exists<R>(@0x42);
        aborts_if global<R>(@0x42).n + 1 > MAX_U64;
        ensures exists<R>(@0x42);
        ensures global<R>(@0x42).n == old(global<R>(@0x42).n) + 1;
    }

    fun call_incr() acquires R { incr() }
    spec call_incr { ensures total == old(total) + 1; }

    fun call_incr_invalid() acquires R { incr() }
    spec call_incr_invalid { ensures total == old(total); }
}

module 0x42::inv_declared {
    struct R has key { n: u64 }

    spec module {
        global total: num;
    }

    invariant [suspendable] exists<R>(@0x42) ==> total == global<R>(@0x42).n;

    // As above, with half of the change to the spec variable in the declared update.
    fun incr2() acquires R {
        let r = borrow_global_mut<R>(@0x42);
        r.n = r.n + 2;
        spec { update total = total + 1; };
    }
    spec incr2 {
        pragma opaque;
        pragma disable_invariants_in_body;
        modifies global<R>(@0x42);
        aborts_if !exists<R>(@0x42);
        aborts_if global<R>(@0x42).n + 2 > MAX_U64;
        update total = total + 1;
        ensures exists<R>(@0x42);
        ensures global<R>(@0x42).n == old(global<R>(@0x42).n) + 2;
    }

    fun call_incr2() acquires R { incr2() }
    spec call_incr2 { ensures total == old(total) + 2; }

    fun call_incr2_invalid() acquires R { incr2() }
    spec call_incr2_invalid { ensures total == old(total) + 1; }

    fun call_incr2_plus3_invalid() acquires R { incr2() }
    spec call_incr2_plus3_invalid { ensures total == old(total) + 3; }
}

module 0x42::inv_declared_exact {
    struct R has key { n: u64 }

    spec module {
        global total: num;
    }

    invariant [suspendable] exists<R>(@0x42) ==> total == global<R>(@0x42).n;

    // The declared update does not read the spec variable: it sets the final value whatever
    // the body did, and the call applies it.
    fun incr4() acquires R {
        let r = borrow_global_mut<R>(@0x42);
        r.n = r.n + 2;
        spec { update total = total + 5; };
    }
    spec incr4 {
        pragma opaque;
        pragma disable_invariants_in_body;
        modifies global<R>(@0x42);
        aborts_if !exists<R>(@0x42);
        aborts_if global<R>(@0x42).n + 2 > MAX_U64;
        update total = global<R>(@0x42).n;
        ensures exists<R>(@0x42);
        ensures global<R>(@0x42).n == old(global<R>(@0x42).n) + 2;
    }

    fun call_incr4() acquires R { incr4() }
    spec call_incr4 { ensures total == old(total) + 2; }

    fun call_incr4_invalid() acquires R { incr4() }
    spec call_incr4_invalid { ensures total == old(total) + 1; }

    fun call_incr4_false_invalid() acquires R { incr4() }
    spec call_incr4_false_invalid { ensures false; }
}

module 0x42::inv_unframed {
    struct R has key { n: u64 }

    spec module {
        global total: num;
    }

    invariant [suspendable] exists<R>(@0x42) ==> total == global<R>(@0x42).n;

    // No `modifies` clause: the call havocs all of R. The invariant holds after the declared
    // update, not before it.
    fun incr5() acquires R {
        let r = borrow_global_mut<R>(@0x42);
        r.n = r.n + 1;
    }
    spec incr5 {
        pragma opaque;
        pragma verify = false;
        update total = total + 1;
        ensures global<R>(@0x42).n == old(global<R>(@0x42).n) + 1;
    }

    fun call_incr5() acquires R { incr5() }
    spec call_incr5 { ensures total == old(total) + 1; }

    fun call_incr5_false_invalid() acquires R { incr5() }
    spec call_incr5_false_invalid { ensures false; }
}

module 0x42::inv_declared_only {
    struct R has key { n: u64 }

    spec module {
        global total: num;
    }

    invariant [suspendable] exists<R>(@0x42) ==> total == global<R>(@0x42).n;

    // The body does not write the spec variable; the declared update is its whole change.
    fun incr3() acquires R {
        let r = borrow_global_mut<R>(@0x42);
        r.n = r.n + 1;
    }
    spec incr3 {
        pragma opaque;
        pragma verify = false;
        modifies global<R>(@0x42);
        update total = total + 1;
        ensures global<R>(@0x42).n == old(global<R>(@0x42).n) + 1;
    }

    fun call_incr3() acquires R { incr3() }
    spec call_incr3 { ensures total == old(total) + 1; }

    fun call_incr3_false_invalid() acquires R { incr3() }
    spec call_incr3_false_invalid { ensures false; }
}

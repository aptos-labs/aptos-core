// flag: --language-version=2.4
// exclude_for: lean
// The expected output of this test is specific to the Boogie backend.
// Opaque callees writing spec variables that global invariants mention. A delegating callee
// leaves the check to its caller; a checking callee establishes the invariant on what its body
// leaves. Functions named `*_false` or `*_unchanged` state a false claim.

// An invariant over a spec variable only; the delegating callee's body breaks it.
module 0x42::d1 {
    spec module { global g: num; }
    invariant [suspendable] g <= 10;

    fun bump() { spec { update g = g + 20; }; }
    spec bump { pragma opaque; pragma delegate_invariants_to_caller; aborts_if false; }

    // The invariant is violated after the call and must be reported here.
    public fun call_bump() { bump() }
}

// An invariant over a framed resource and a spec variable the delegating callee's body writes.
module 0x42::d3 {
    struct R has key { n: u64 }
    spec module { global g: num; }
    invariant [suspendable] exists<R>(@0x42) ==> global<R>(@0x42).n <= g;

    fun set_big() acquires R {
        borrow_global_mut<R>(@0x42).n = 100;
        spec { update g = g + 1; };
    }
    spec set_big {
        pragma opaque; pragma delegate_invariants_to_caller;
        modifies global<R>(@0x42);
        aborts_if !exists<R>(@0x42);
        ensures exists<R>(@0x42);
        ensures global<R>(@0x42).n == 100;
    }

    // The invariant is violated after the call and must be reported here.
    public fun call_set_big() acquires R { set_big() }

    fun call_set_big_post() acquires R { set_big() }
    spec call_set_big_post { ensures global<R>(@0x42).n <= g; }
}

// As d3, the spec variable written through a helper of the callee.
module 0x42::d3h {
    struct R has key { n: u64 }
    spec module { global g: num; }
    invariant [suspendable] exists<R>(@0x42) ==> global<R>(@0x42).n <= g;

    fun note() { spec { update g = g + 1; }; }

    fun set_big() acquires R {
        borrow_global_mut<R>(@0x42).n = 100;
        note();
    }
    spec set_big {
        pragma opaque; pragma delegate_invariants_to_caller;
        modifies global<R>(@0x42);
        aborts_if !exists<R>(@0x42);
        ensures exists<R>(@0x42);
        ensures global<R>(@0x42).n == 100;
    }

    // The invariant is violated after the call and must be reported here.
    public fun call_set_big() acquires R { set_big() }
}

// As d3, the callee also states the spec variable's change.
module 0x42::d3e {
    struct R has key { n: u64 }
    spec module { global g: num; }
    invariant [suspendable] exists<R>(@0x42) ==> global<R>(@0x42).n <= g;

    fun set_big() acquires R {
        borrow_global_mut<R>(@0x42).n = 100;
        spec { update g = g + 1; };
    }
    spec set_big {
        pragma opaque; pragma delegate_invariants_to_caller;
        modifies global<R>(@0x42);
        aborts_if !exists<R>(@0x42);
        ensures exists<R>(@0x42);
        ensures global<R>(@0x42).n == 100;
        ensures g == old(g) + 1;
    }

    // False: the call is possible with g == 0.
    fun call_pre_big() acquires R { set_big() }
    spec call_pre_big { ensures old(g) >= 99; }
}

// The delegating callee keeps the invariant: the caller's check succeeds.
module 0x42::d4 {
    struct R has key { n: u64 }
    spec module { global g: num; }
    invariant [suspendable] exists<R>(@0x42) ==> global<R>(@0x42).n <= g;

    fun reset() acquires R {
        borrow_global_mut<R>(@0x42).n = 0;
        spec { update g = g + 1; };
    }
    spec reset {
        pragma opaque; pragma delegate_invariants_to_caller;
        modifies global<R>(@0x42);
        aborts_if !exists<R>(@0x42);
        ensures exists<R>(@0x42);
        ensures global<R>(@0x42).n == 0;
        ensures g == old(g) + 1;
    }

    public fun call_reset() acquires R { reset() }

    fun call_reset_false() acquires R { reset() }
    spec call_reset_false { ensures false; }
}

// The d3 callee without delegation: the callee itself is reported, not its caller.
module 0x42::d5 {
    struct R has key { n: u64 }
    spec module { global g: num; }
    invariant [suspendable] exists<R>(@0x42) ==> global<R>(@0x42).n <= g;

    fun set_big() acquires R {
        borrow_global_mut<R>(@0x42).n = 100;
        spec { update g = g + 1; };
    }
    spec set_big {
        pragma opaque;
        modifies global<R>(@0x42);
        aborts_if !exists<R>(@0x42);
        ensures exists<R>(@0x42);
        ensures global<R>(@0x42).n == 100;
    }

    public fun call_set_big() acquires R { set_big() }
}

// A non-suspendable invariant over a spec variable; a declared update only.
module 0x42::p5a {
    spec module { global g: num; }
    invariant g <= 10;

    fun reset() {}
    spec reset { pragma opaque; aborts_if false; update g = 0; }

    fun call_reset() { reset() }
    spec call_reset { ensures g == 0; }

    fun call_reset_false() { reset() }
    spec call_reset_false { ensures false; }
}

// The body writes g and the spec declares an update of it.
module 0x42::p5b {
    spec module { global g: num; }
    invariant g <= 10;

    fun reset() { spec { update g = 5; }; }
    spec reset { pragma opaque; aborts_if false; update g = 0; }

    fun call_reset() { reset() }
    spec call_reset { ensures g == 0; }

    fun call_reset_false() { reset() }
    spec call_reset_false { ensures false; }
}

// The body writes g; the spec says nothing about g: the invariant is what a caller knows.
module 0x42::p5c {
    spec module { global g: num; }
    invariant g <= 10;

    fun five() { spec { update g = 5; }; }
    spec five { pragma opaque; aborts_if false; }

    fun call_five() { five() }
    spec call_five { ensures g <= 10; }

    fun call_five_unchanged() { five() }
    spec call_five_unchanged { ensures g == old(g); }

    fun call_five_false() { five() }
    spec call_five_false { ensures false; }
}

// A non-suspendable invariant over a framed resource and a spec variable the body writes.
module 0x42::p5m {
    struct R has key { n: u64 }
    spec module { global g: num; }
    invariant exists<R>(@0x42) ==> global<R>(@0x42).n <= g;

    fun inc() acquires R {
        spec { update g = g + 1; };
        let r = borrow_global_mut<R>(@0x42);
        r.n = r.n + 1;
    }
    spec inc {
        pragma opaque;
        modifies global<R>(@0x42);
        aborts_if !exists<R>(@0x42);
        aborts_if global<R>(@0x42).n + 1 > MAX_U64;
        ensures exists<R>(@0x42);
        ensures global<R>(@0x42).n == old(global<R>(@0x42).n) + 1;
    }

    fun call_inc() acquires R { inc() }
    spec call_inc { ensures global<R>(@0x42).n <= g; }

    fun call_inc_false() acquires R { inc() }
    spec call_inc_false { ensures false; }
}

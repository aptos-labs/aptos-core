// flag: --language-version=2.4
// exclude_for: lean
// The expected output of this test is specific to the Boogie backend.
// After the havocs of an opaque call, a global invariant is assumed only where the callee
// establishes it: on the state its body leaves if it checks the invariant throughout its
// body, on its final state if it checks it at exit, and nowhere if it delegates the check to
// its caller, which then asserts it. A callee without its own proof (a native, or an opaque
// function under `pragma verify = false`) keeps the trust it had. Functions named `*_false`
// state a false claim.

// The delegating callee breaks the invariant; the call havocs R (no `modifies` clause).
module 0x42::d2 {
    struct R has key { n: u64 }
    invariant [suspendable] exists<R>(@0x42) ==> global<R>(@0x42).n <= 10;

    fun set_big() acquires R { borrow_global_mut<R>(@0x42).n = 100; }
    spec set_big {
        pragma opaque;
        pragma delegate_invariants_to_caller;
        aborts_if !exists<R>(@0x42);
        ensures exists<R>(@0x42);
        ensures global<R>(@0x42).n == 100;
    }

    // The invariant is violated after the call and must be reported here.
    public fun call_set_big() acquires R { set_big() }

    fun call_set_big_false() acquires R { set_big() }
    spec call_set_big_false { ensures false; }
}

// As above with a `modifies` frame.
module 0x42::d2f {
    struct R has key { n: u64 }
    invariant [suspendable] exists<R>(@0x42) ==> global<R>(@0x42).n <= 10;

    fun set_big() acquires R { borrow_global_mut<R>(@0x42).n = 100; }
    spec set_big {
        pragma opaque;
        pragma delegate_invariants_to_caller;
        modifies global<R>(@0x42);
        aborts_if !exists<R>(@0x42);
        ensures exists<R>(@0x42);
        ensures global<R>(@0x42).n == 100;
    }

    // The invariant is violated after the call and must be reported here.
    public fun call_set_big() acquires R { set_big() }
}

// The delegating callee keeps the invariant: the caller's check succeeds.
module 0x42::d4r {
    struct R has key { n: u64 }
    invariant [suspendable] exists<R>(@0x42) ==> global<R>(@0x42).n <= 10;

    fun reset() acquires R { borrow_global_mut<R>(@0x42).n = 0; }
    spec reset {
        pragma opaque;
        pragma delegate_invariants_to_caller;
        aborts_if !exists<R>(@0x42);
        ensures exists<R>(@0x42);
        ensures global<R>(@0x42).n == 0;
    }

    public fun call_reset() acquires R { reset() }

    fun call_reset_false() acquires R { reset() }
    spec call_reset_false { ensures false; }
}

// A callee that checks the invariant itself is reported, not its caller.
module 0x42::d5r {
    struct R has key { n: u64 }
    invariant [suspendable] exists<R>(@0x42) ==> global<R>(@0x42).n <= 10;

    fun set_big() acquires R { borrow_global_mut<R>(@0x42).n = 100; }
    spec set_big {
        pragma opaque;
        aborts_if !exists<R>(@0x42);
        ensures exists<R>(@0x42);
        ensures global<R>(@0x42).n == 100;
    }

    public fun call_set_big() acquires R { set_big() }
}

// A callee checking the invariant throughout its body: the invariant holds on the state the
// body leaves, before the declared update.
module 0x42::r1 {
    struct R has key { n: u64 }
    spec module { global g: num; }
    invariant exists<R>(@0x42) ==> global<R>(@0x42).n >= g;

    fun inc() acquires R {
        let r = borrow_global_mut<R>(@0x42);
        r.n = r.n + 1;
    }
    spec inc {
        pragma opaque;
        aborts_if !exists<R>(@0x42);
        aborts_if global<R>(@0x42).n + 1 > MAX_U64;
        update g = 0;
    }

    fun call_inc() acquires R { inc() }
    spec call_inc { ensures exists<R>(@0x42) ==> global<R>(@0x42).n >= old(g); }

    fun call_inc_false() acquires R { inc() }
    spec call_inc_false { ensures false; }
}

// A callee checking the invariant only at exit: it holds on the final state, after the
// declared update, not on the state the body leaves.
module 0x42::r2 {
    struct R has key { n: u64 }
    spec module { global g: num; }
    invariant [suspendable] exists<R>(@0x42) ==> global<R>(@0x42).n == g;

    fun inc() acquires R {
        let r = borrow_global_mut<R>(@0x42);
        r.n = r.n + 1;
    }
    spec inc {
        pragma opaque;
        pragma disable_invariants_in_body;
        aborts_if !exists<R>(@0x42);
        aborts_if global<R>(@0x42).n + 1 > MAX_U64;
        update g = g + 1;
        ensures exists<R>(@0x42);
        ensures global<R>(@0x42).n == old(global<R>(@0x42).n) + 1;
    }

    fun call_inc() acquires R { inc() }
    spec call_inc { ensures g == old(g) + 1; }

    fun call_inc_false() acquires R { inc() }
    spec call_inc_false { ensures false; }
}

// A callee that does not check the invariant only because a disabling function calls it; a
// normal caller calls it too.
module 0x42::c1 {
    struct R has key { n: u64 }
    invariant [suspendable] exists<R>(@0x42) ==> global<R>(@0x42).n <= 10;

    fun f() acquires R { borrow_global_mut<R>(@0x42).n = 100; }
    spec f {
        pragma opaque;
        aborts_if !exists<R>(@0x42);
        ensures exists<R>(@0x42);
        ensures global<R>(@0x42).n == 100;
    }

    // The invariant is violated at exit and must be reported.
    public fun e() acquires R { f() }
    spec e { pragma disable_invariants_in_body; }

    // The invariant is violated after the call and must be reported.
    public fun c() acquires R { f() }

    fun c_false() acquires R { f() }
    spec c_false { ensures false; }
}

// A caller disabling invariants in its body; its delegating callee breaks the invariant and a
// later call repairs it.
module 0x42::c2 {
    struct R has key { n: u64 }
    invariant [suspendable] exists<R>(@0x42) ==> global<R>(@0x42).n <= 10;

    fun set(v: u64) acquires R { borrow_global_mut<R>(@0x42).n = v; }
    spec set {
        pragma opaque;
        pragma delegate_invariants_to_caller;
        aborts_if !exists<R>(@0x42);
        ensures exists<R>(@0x42);
        ensures global<R>(@0x42).n == v;
    }

    public fun repair() acquires R { set(100); set(3) }
    spec repair { pragma disable_invariants_in_body; }

    // Ends with n == 100: the invariant must be reported.
    public fun broken() acquires R { set(3); set(100) }
    spec broken { pragma disable_invariants_in_body; }

    public fun repair_false() acquires R { set(100); set(3) }
    spec repair_false { pragma disable_invariants_in_body; ensures false; }
}

// Delegation through two levels: the public caller must catch the violation.
module 0x42::c3 {
    struct R has key { n: u64 }
    invariant [suspendable] exists<R>(@0x42) ==> global<R>(@0x42).n <= 10;

    fun set_big() acquires R { borrow_global_mut<R>(@0x42).n = 100; }
    spec set_big {
        pragma opaque;
        pragma delegate_invariants_to_caller;
        aborts_if !exists<R>(@0x42);
        ensures exists<R>(@0x42);
        ensures global<R>(@0x42).n == 100;
    }

    fun mid() acquires R { set_big() }
    spec mid {
        pragma opaque;
        pragma delegate_invariants_to_caller;
        aborts_if !exists<R>(@0x42);
        ensures exists<R>(@0x42);
        ensures global<R>(@0x42).n == 100;
    }

    // The invariant is violated after the call and must be reported.
    public fun top() acquires R { mid() }

    fun top_false() acquires R { mid() }
    spec top_false { ensures false; }
}

// A non-suspendable invariant: a delegating callee still checks it and is reported itself.
module 0x42::c4 {
    struct R has key { n: u64 }
    invariant exists<R>(@0x42) ==> global<R>(@0x42).n <= 10;

    // The invariant must be reported here.
    fun set_big() acquires R { borrow_global_mut<R>(@0x42).n = 100; }
    spec set_big { pragma opaque; pragma delegate_invariants_to_caller; aborts_if !exists<R>(@0x42); }

    public fun call() acquires R { set_big() }
    spec call { ensures exists<R>(@0x42) ==> global<R>(@0x42).n <= 10; }

    fun call_false() acquires R { set_big() }
    spec call_false { ensures false; }
}

// A generic invariant and a generic delegating callee.
module 0x42::c5 {
    struct R<phantom T> has key { n: u64 }
    invariant<T> [suspendable] exists<R<T>>(@0x42) ==> global<R<T>>(@0x42).n <= 10;

    fun set_big<T>() acquires R { borrow_global_mut<R<T>>(@0x42).n = 100; }
    spec set_big {
        pragma opaque;
        pragma delegate_invariants_to_caller;
        aborts_if !exists<R<T>>(@0x42);
        ensures exists<R<T>>(@0x42);
        ensures global<R<T>>(@0x42).n == 100;
    }

    // The invariant is violated after the call and must be reported.
    public fun call_u8() acquires R { set_big<u8>() }

    // The invariant is violated after the call and must be reported.
    public fun call_gen<T>() acquires R { set_big<T>() }

    fun call_false() acquires R { set_big<u64>() }
    spec call_false { ensures false; }
}

// A delegating callee twice in a row, in a loop, and in one branch.
module 0x42::c6 {
    struct R has key { n: u64 }
    invariant [suspendable] exists<R>(@0x42) ==> global<R>(@0x42).n <= 10;

    fun add(v: u64) acquires R { let r = borrow_global_mut<R>(@0x42); r.n = r.n + v; }
    spec add {
        pragma opaque;
        pragma delegate_invariants_to_caller;
        aborts_if !exists<R>(@0x42);
        aborts_if global<R>(@0x42).n + v > MAX_U64;
        ensures exists<R>(@0x42);
        ensures global<R>(@0x42).n == old(global<R>(@0x42).n) + v;
    }

    // Each of these must report the invariant.
    public fun twice() acquires R { add(6); add(6) }

    public fun looped(k: u64) acquires R {
        let i = 0;
        while (i < k) { add(6); i = i + 1; }
    }

    public fun branch(b: bool) acquires R {
        if (b) { add(20) } else { borrow_global_mut<R>(@0x42).n = 0; }
    }

    fun twice_false() acquires R { add(6); add(6) }
    spec twice_false { ensures false; }
}

// A native whose declared update breaks the invariant. Known gap, tracked separately: the
// violation is not detected in any of the functions calling it.
module 0x42::v4 {
    spec module { global g: num; }
    invariant g >= 0 && g <= 10;

    native fun bump_native();
    spec bump_native { pragma opaque; aborts_if false; update g = g + 100; }

    fun direct() { bump_native() }

    fun w() { bump_native() }
    spec w { pragma opaque; aborts_if false; ensures g == old(g) + 100; }

    fun w_silent() { bump_native() }
    spec w_silent { pragma opaque; aborts_if false; }

    fun call_w_false() { w() }
    spec call_w_false { ensures false; }

    fun call_w_silent_small() { w_silent() }
    spec call_w_silent_small { ensures g <= 10; }
}

// An opaque function under `pragma verify = false` whose declared update breaks the invariant:
// its contract is trusted; a caller's false claims about the final value are rejected.
module 0x42::uf1 {
    spec module { global g: num; }
    invariant g >= 0 && g <= 10;

    fun jump() { spec { update g = 0; }; }
    spec jump { pragma opaque; pragma verify = false; aborts_if false; update g = g + 100; }

    fun call_jump_false() { jump() }
    spec call_jump_false { ensures false; }

    fun call_jump_small() { jump() }
    spec call_jump_small { ensures g <= 10; }
}

// As uf1, with a declared update keeping the invariant from the value the body leaves.
module 0x42::uf1k {
    spec module { global g: num; }
    invariant g >= 0 && g <= 10;

    fun jump() { spec { update g = 0; }; }
    spec jump { pragma opaque; pragma verify = false; aborts_if false; update g = g + 1; ensures g == 1; }

    fun call_jump_one() { jump() }
    spec call_jump_one { ensures g == 1; }

    fun call_jump_one_false() { jump() }
    spec call_jump_one_false { ensures false; }
}

// As uf1, with a declared update whose result does not depend on the body.
module 0x42::uf1z {
    spec module { global g: num; }
    invariant g >= 0 && g <= 10;

    fun zero() { spec { update g = 5; }; }
    spec zero { pragma opaque; pragma verify = false; aborts_if false; update g = 0; }

    fun call_zero() { zero() }
    spec call_zero { ensures g == 0; }

    fun call_zero_false() { zero() }
    spec call_zero_false { ensures false; }
}

// A native whose postcondition states the final value.
module 0x42::v4n {
    spec module { global g: num; }
    invariant g >= 0 && g <= 10;

    native fun one_native();
    spec one_native { pragma opaque; aborts_if false; update g = g + 1; ensures g == 1; }

    fun call_one() { one_native() }
    spec call_one { ensures g == 1; }

    fun call_one_false() { one_native() }
    spec call_one_false { ensures false; }
}

// An update invariant and a native whose declared update breaks it. Known gap, tracked
// separately: the violation is not detected.
module 0x42::c8n {
    spec module { global g: num; }
    invariant update [suspendable] g >= old(g);

    native fun dec_native();
    spec dec_native { pragma opaque; aborts_if false; update g = g - 1; }

    public fun call_dec() { dec_native() }

    fun call_dec_false() { dec_native() }
    spec call_dec_false { ensures false; }
}

// As c8n, with a declared update keeping the update invariant.
module 0x42::c8nk {
    spec module { global g: num; }
    invariant update [suspendable] g >= old(g);

    native fun inc_native();
    spec inc_native { pragma opaque; aborts_if false; update g = g + 1; }

    public fun call_inc() { inc_native() }

    fun call_inc_false() { inc_native() }
    spec call_inc_false { ensures false; }
}

// As v4, with a declared update that keeps the invariant.
module 0x42::v4k {
    spec module { global g: num; }
    invariant g >= 0 && g <= 10;

    native fun reset_native();
    spec reset_native { pragma opaque; aborts_if false; update g = 0; }

    fun direct() { reset_native() }

    fun w() { reset_native() }
    spec w { pragma opaque; aborts_if false; ensures g == 0; }

    fun w_silent() { reset_native() }
    spec w_silent { pragma opaque; aborts_if false; }

    fun call_w() { w() }
    spec call_w { ensures g == 0; }

    fun call_w_false() { w() }
    spec call_w_false { ensures false; }

    fun call_w_silent_small() { w_silent() }
    spec call_w_silent_small { ensures g <= 10; }
}

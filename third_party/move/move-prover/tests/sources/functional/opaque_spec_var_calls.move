// flag: --language-version=2.4
// exclude_for: lean
// The expected output of this test is specific to the Boogie backend.
// Opaque calls writing spec variables: invariants checked at exit, update invariants, calls
// across modules, unverified callees, bounded spec variables, and coin- and counter-like code.
// Functions named `*_false`, `*_unchanged` or `*_noreq` state a false claim.

// A callee checking the invariant at exit only; it holds on the final state.
module 0x42::c7 {
    struct R has key { n: u64 }
    spec module { global g: num; }
    invariant [suspendable] exists<R>(@0x42) ==> global<R>(@0x42).n == g;

    fun inc() acquires R {
        spec { update g = g + 1; };
        let r = borrow_global_mut<R>(@0x42);
        r.n = r.n + 1;
    }
    spec inc {
        pragma opaque;
        pragma disable_invariants_in_body;
        aborts_if !exists<R>(@0x42);
        aborts_if global<R>(@0x42).n + 1 > MAX_U64;
        ensures exists<R>(@0x42);
        ensures global<R>(@0x42).n == old(global<R>(@0x42).n) + 1;
    }

    fun call_inc() acquires R { inc() }
    spec call_inc { ensures g == old(g) + 1; }

    fun call_inc_false() acquires R { inc() }
    spec call_inc_false { ensures false; }
}

// An update invariant over a spec variable; the delegating callee decreases it.
module 0x42::c8 {
    spec module { global g: num; }
    invariant update [suspendable] g >= old(g);

    fun dec() { spec { update g = g - 1; }; }
    spec dec { pragma opaque; pragma delegate_invariants_to_caller; aborts_if false; ensures g == old(g) - 1; }

    // The update invariant is violated by the call and must be reported here.
    public fun call_dec() { dec() }

    fun call_dec_false() { dec() }
    spec call_dec_false { ensures false; }
}

// Three levels across three modules.
module 0x42::v1a {
    spec module { global g: num; }
    public fun leaf() { spec { update g = g + 1; }; }
}

module 0x42::v1b {
    use 0x42::v1a;
    public fun mid() { v1a::leaf() }
}

module 0x42::v1c {
    use 0x42::v1b;
    use 0x42::v1a;

    fun top() { v1b::mid() }
    spec top { pragma opaque; aborts_if false; }

    fun call_top_unchanged() { top() }
    spec call_top_unchanged { ensures v1a::g == old(v1a::g); }

    fun top2() { v1b::mid() }
    spec top2 { pragma opaque; aborts_if false; ensures v1a::g == old(v1a::g) + 1; }

    fun call_top2() { top2() }
    spec call_top2 { ensures v1a::g == old(v1a::g) + 1; }

    fun call_top2_false() { top2() }
    spec call_top2_false { ensures false; }
}

// An unverified, non-opaque function with an inline update, called by an opaque function.
module 0x42::v2 {
    spec module { global g: num; }
    fun raw() { spec { update g = g + 1; }; }
    spec raw { pragma verify = false; }

    fun w() { raw() }
    spec w { pragma opaque; aborts_if false; }

    fun call_w_unchanged() { w() }
    spec call_w_unchanged { ensures g == old(g); }
}

// An inline update inside a loop of an opaque callee (not verified itself here).
module 0x42::v3 {
    spec module { global g: num; }
    fun loop_bump(k: u64) {
        let i = 0;
        while (i < k) { spec { update g = g + 1; }; i = i + 1; }
    }
    spec loop_bump { pragma opaque; pragma verify = false; aborts_if false; }

    // `loop_bump` is unverified and trusted to change nothing its specification does not state.
    fun call_trusted() { loop_bump(3) }
    spec call_trusted { ensures g == old(g); }

    fun call_false() { loop_bump(3) }
    spec call_false { ensures false; }
}

// A bounded spec variable: the body sets it to 0, the declared update adds 1.
module 0x42::v5 {
    spec module { global g: u8; }

    fun reset_inc() { spec { update g = 0; }; }
    spec reset_inc { pragma opaque; aborts_if false; update g = g + 1; ensures g == 1; }

    fun call_reset_inc() { reset_inc() }
    spec call_reset_inc { aborts_if false; ensures g == 1; }

    fun call_reset_inc_req() { reset_inc() }
    spec call_reset_inc_req { requires g < 255; aborts_if false; ensures g == 1; }

    fun call_reset_inc_false() { reset_inc() }
    spec call_reset_inc_false { ensures false; }
}

// As v5 with an unbounded variable.
module 0x42::v5n {
    spec module { global g: num; }
    fun reset_inc() { spec { update g = 0; }; }
    spec reset_inc { pragma opaque; aborts_if false; update g = g + 1; ensures g == 1; }

    fun call_reset_inc() { reset_inc() }
    spec call_reset_inc { aborts_if false; ensures g == 1; }
}

// A bounded variable, a declared update only, and a precondition keeping it in range.
module 0x42::v5r {
    spec module { global g: u8; }
    fun inc() {}
    spec inc { pragma opaque; aborts_if false; requires g < 255; update g = g + 1; }

    fun call_inc() { inc() }
    spec call_inc { requires g < 255; ensures g == old(g) + 1; }

    // The precondition of `inc` may fail here.
    fun call_inc_noreq() { inc() }
}

// A verified callee whose declared update can leave the range: the callee is reported, not
// its caller.
module 0x42::v5o {
    spec module { global g: u8; }
    fun over() {}
    spec over { pragma opaque; aborts_if false; update g = g + 1; }

    fun call_over() { over() }
}

// A native whose declared update can leave the range: nothing proved it, so the call site
// checks it.
module 0x42::v5x {
    spec module { global g: u8; }
    native fun nat_inc();
    spec nat_inc { pragma opaque; aborts_if false; update g = g + 1; }

    fun call_nat() { nat_inc() }
}

// Coin-like supply with inline updates, opaque mint and burn, and a wrapper.
module 0x42::v6 {
    struct Coin<phantom T> has store, drop { value: u64 }
    struct Info<phantom T> has key { total: u64 }
    spec module { global supply<T>: num; }
    invariant<T> [suspendable] exists<Info<T>>(@0x42) ==> global<Info<T>>(@0x42).total == supply<T>;

    public fun mint<T>(amount: u64): Coin<T> acquires Info {
        let i = borrow_global_mut<Info<T>>(@0x42);
        i.total = i.total + amount;
        spec { update supply<T> = supply<T> + amount; };
        Coin<T> { value: amount }
    }
    spec mint {
        pragma opaque;
        pragma disable_invariants_in_body;
        modifies global<Info<T>>(@0x42);
        aborts_if !exists<Info<T>>(@0x42);
        aborts_if global<Info<T>>(@0x42).total + amount > MAX_U64;
        ensures exists<Info<T>>(@0x42);
        ensures result.value == amount;
        ensures global<Info<T>>(@0x42).total == old(global<Info<T>>(@0x42).total) + amount;
        ensures supply<T> == old(supply<T>) + amount;
    }

    public fun burn<T>(c: Coin<T>) acquires Info {
        let Coin { value } = c;
        let i = borrow_global_mut<Info<T>>(@0x42);
        i.total = i.total - value;
        spec { update supply<T> = supply<T> - value; };
    }
    spec burn {
        pragma opaque;
        pragma disable_invariants_in_body;
        modifies global<Info<T>>(@0x42);
        aborts_if !exists<Info<T>>(@0x42);
        aborts_if global<Info<T>>(@0x42).total < c.value;
        ensures exists<Info<T>>(@0x42);
        ensures global<Info<T>>(@0x42).total == old(global<Info<T>>(@0x42).total) - c.value;
        ensures supply<T> == old(supply<T>) - c.value;
    }

    public fun round_trip<T>(amount: u64) acquires Info { let c = mint<T>(amount); burn(c) }
    spec round_trip {
        pragma opaque;
        modifies global<Info<T>>(@0x42);
        aborts_if !exists<Info<T>>(@0x42);
        aborts_if global<Info<T>>(@0x42).total + amount > MAX_U64;
        ensures supply<T> == old(supply<T>);
    }

    fun call_round_trip() acquires Info { round_trip<u64>(5) }
    spec call_round_trip {
        ensures supply<u64> == old(supply<u64>);
        ensures supply<u8> == old(supply<u8>);
    }

    fun mint_two(): (Coin<u64>, Coin<u64>) acquires Info { (mint<u64>(2), mint<u64>(3)) }
    spec mint_two {
        ensures supply<u64> == old(supply<u64>) + 5;
        ensures global<Info<u64>>(@0x42).total == supply<u64>;
    }

    fun mint_two_false(): (Coin<u64>, Coin<u64>) acquires Info { (mint<u64>(2), mint<u64>(3)) }
    spec mint_two_false { ensures false; }
}

// A counter-like native with a declared update, and the order of its results.
module 0x42::v7 {
    spec module { global counter: num; }
    native fun next_native(): u64;
    spec next_native { pragma opaque; aborts_if false; ensures result == old(counter); update counter = counter + 1; }

    fun next(): u64 { next_native() }
    spec next { pragma opaque; aborts_if false; ensures result == old(counter); ensures counter == old(counter) + 1; }

    fun two(): (u64, u64) { let a = next(); let b = next(); (a, b) }
    spec two { ensures result_1 < result_2; ensures counter == old(counter) + 2; }

    fun two_eq(): (u64, u64) { let a = next(); let b = next(); (a, b) }
    spec two_eq { ensures result_1 == result_2; }

    fun two_false(): (u64, u64) { let a = next(); let b = next(); (a, b) }
    spec two_false { ensures false; }
}

// An unverified opaque callee: nothing proved the range of its declared update, so the call
// checks it.
module 0x42::uf2 {
    spec module { global g: u8; }

    fun inc() {}
    spec inc { pragma opaque; pragma verify = false; aborts_if false; update g = g + 1; }

    // The update leaves the range from g == 255.
    fun call_at_max() { inc() }
    spec call_at_max { requires g == 255; ensures false; }

    fun call_low() { inc() }
    spec call_low { requires g < 255; ensures g == old(g) + 1; }
}

// An unverified opaque callee writing a spec variable in its body only: it is trusted to change
// nothing its specification does not state.
module 0x42::uf3 {
    spec module { global g: num; }
    invariant g >= 0 && g <= 10;

    fun set5() { spec { update g = 5; }; }
    spec set5 { pragma opaque; pragma verify = false; aborts_if false; }

    fun call_small() { set5() }
    spec call_small { ensures g <= 10; }

    fun call_trusted() { set5() }
    spec call_trusted { ensures g == old(g); }
}

// An unverified opaque callee with a bounded variable: its body sets it to 0 and its declared
// update adds 1. It is trusted to do what its specification says, so the call applies the
// update to the value before the call, as before.
module 0x42::m5 {
    spec module { global b: u8; }
    fun reset_inc() { spec { update b = 0; }; }
    spec reset_inc { pragma opaque; pragma verify = false; aborts_if false; update b = b + 1; }

    fun call_req() { reset_inc() }
    spec call_req { requires b < 255; ensures b <= 255; }

    fun call_false() { reset_inc() }
    spec call_false { requires b < 255; ensures false; }
}

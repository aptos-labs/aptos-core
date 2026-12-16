// flag: --language-version=2.4
// exclude_for: lean
// The expected output of this test is specific to the Boogie backend.
// The spec variables an opaque callee's body writes, found through inline functions, lambdas,
// nested generic instantiations, mutual recursion, natives, and other modules. Functions named
// `*_false` or `*_unchanged` state a false claim.

// An inline function with an inline update, inlined into an opaque function.
module 0x42::u1 {
    spec module { global g: num; }

    inline fun bump_inline() { spec { update g = g + 1; }; }

    fun w() { bump_inline() }
    spec w { pragma opaque; aborts_if false; ensures g == old(g) + 1; }

    fun call_w() { w() }
    spec call_w { ensures g == old(g) + 1; }

    fun call_w_false() { w() }
    spec call_w_false { ensures false; }

    fun silent() { bump_inline() }
    spec silent { pragma opaque; aborts_if false; }

    fun call_silent_unchanged() { silent() }
    spec call_silent_unchanged { ensures g == old(g); }
}

// A lambda argument of an inline function carrying an update.
module 0x42::u2 {
    spec module { global g: num; }

    inline fun apply(f: |u64|) { f(3) }

    fun w() { apply(|x| { spec { update g = g + x; }; }) }
    spec w { pragma opaque; aborts_if false; }

    fun call_w_unchanged() { w() }
    spec call_w_unchanged { ensures g == old(g); }
}

// A generic spec variable written at a nested instantiation through a generic helper.
module 0x42::u3 {
    spec module { global s<T>: num; }

    fun add<T>() { spec { update s<T> = s<T> + 1; }; }

    fun mid<T>() { add<vector<T>>() }
    spec mid { pragma opaque; aborts_if false; ensures s<vector<T>> == old(s<vector<T>>) + 1; }

    fun call_mid() { mid<u8>() }
    spec call_mid {
        ensures s<vector<u8>> == old(s<vector<u8>>) + 1;
        ensures s<u8> == old(s<u8>);
    }

    fun call_mid_false() { mid<u8>() }
    spec call_mid_false { ensures false; }

    fun mid_silent<T>() { add<vector<T>>() }
    spec mid_silent { pragma opaque; aborts_if false; }

    fun call_mid_silent_unchanged() { mid_silent<u8>() }
    spec call_mid_silent_unchanged { ensures s<vector<u8>> == old(s<vector<u8>>); }
}

// Mutual recursion; only h writes g.
module 0x42::u4 {
    spec module { global g: num; }

    fun f(n: u64) { if (n > 0) h(n - 1) }
    spec f { pragma opaque; aborts_if false; ensures g == old(g) + n; }

    fun h(n: u64) { spec { update g = g + 1; }; f(n) }
    spec h { pragma opaque; aborts_if false; ensures g == old(g) + n + 1; }

    fun call_f() { f(3) }
    spec call_f { ensures g == old(g) + 3; }

    fun call_f_false() { f(3) }
    spec call_f_false { ensures false; }

    fun call_h_false() { h(3) }
    spec call_h_false { ensures false; }
}

// Mutual recursion with no clause about g.
module 0x42::u5 {
    spec module { global g: num; }

    fun f(n: u64) { if (n > 0) h(n - 1) }
    spec f { pragma opaque; aborts_if false; }

    fun h(n: u64) { spec { update g = g + 1; }; f(n) }
    spec h { pragma opaque; aborts_if false; }

    fun call_f_unchanged() { f(3) }
    spec call_f_unchanged { ensures g == old(g); }
}

// As u5 with the functions defined in the other order, so the cycle is analyzed starting from
// the other function.
module 0x42::u5r {
    spec module { global g: num; }

    fun h(n: u64) { spec { update g = g + 1; }; f(n) }
    spec h { pragma opaque; aborts_if false; }

    fun f(n: u64) { if (n > 0) h(n - 1) }
    spec f { pragma opaque; aborts_if false; }

    fun call_f_unchanged() { f(3) }
    spec call_f_unchanged { ensures g == old(g); }
}

// Mutual recursion: g's declared update applies to the value f's body leaves, which f's spec
// states; a bounded variable.
module 0x42::sa {
    spec module { global b: u8; }

    fun f(n: u64) { if (n > 0) g(n - 1); spec { update b = 0; }; }
    spec f { pragma opaque; aborts_if false; ensures b == 0; }

    fun g(n: u64) { f(n) }
    spec g { pragma opaque; aborts_if false; update b = b + 1; }

    // From b == 255, g(0) ends with b == 1 without aborting.
    fun call_g_false() { g(0) }
    spec call_g_false { requires b == 255; ensures false; }

    fun call_f_any() { f(0) }
    spec call_f_any { ensures b == 0; }
}

// As sa with the functions defined in the other order.
module 0x42::sa_rev {
    spec module { global b: u8; }

    fun g(n: u64) { f(n) }
    spec g { pragma opaque; aborts_if false; update b = b + 1; }

    fun f(n: u64) { if (n > 0) g(n - 1); spec { update b = 0; }; }
    spec f { pragma opaque; aborts_if false; ensures b == 0; }

    fun call_g_false() { g(0) }
    spec call_g_false { requires b == 255; ensures false; }

    fun call_f_any() { f(0) }
    spec call_f_any { ensures b == 0; }
}

// As sa with an unbounded variable.
module 0x42::sc {
    spec module { global c: num; }

    fun f(n: u64) { if (n > 0) g(n - 1); spec { update c = 0; }; }
    spec f { pragma opaque; aborts_if false; ensures c == 0; }

    fun g(n: u64) { f(n) }
    spec g { pragma opaque; aborts_if false; update c = c + 1; }

    // The final value is 1.
    fun call_g_false() { g(0) }
    spec call_g_false { requires c == 5; ensures c == 6; }
}

// Mutual recursion, each function writing its own variable.
module 0x42::rc {
    spec module { global c1: num; global c2: num; }

    fun f(n: u64) { spec { update c1 = c1 + 1; }; if (n > 0) g(n - 1) }
    spec f { pragma opaque; aborts_if false; }

    fun g(n: u64) { spec { update c2 = c2 + 1; }; if (n > 0) f(n - 1) }
    spec g { pragma opaque; aborts_if false; }

    fun call_f_unchanged() { f(1) }
    spec call_f_unchanged { ensures c2 == old(c2); }

    fun call_g_unchanged() { g(1) }
    spec call_g_unchanged { ensures c1 == old(c1); }
}

// Self recursion whose body writes b only through the recursive call's declared update.
module 0x42::rd {
    spec module { global b: num; }

    fun f(n: u64) { if (n > 0) f(n - 1) }
    spec f { pragma opaque; aborts_if false; update b = b + 1; ensures b == old(b) + n + 1; }

    fun call_f_false() { f(2) }
    spec call_f_false { ensures false; }
}

// Mutual recursion writing resources: what the cycle writes is havocked at a call into it.
module 0x42::re {
    struct R1 has key { n: u64 }
    struct R2 has key { n: u64 }

    fun f(n: u64) acquires R1, R2 {
        if (exists<R1>(@0x42)) { borrow_global_mut<R1>(@0x42).n = 7; };
        if (n > 0) g(n - 1)
    }
    spec f { pragma opaque; aborts_if false; }

    fun g(n: u64) acquires R1, R2 {
        if (exists<R2>(@0x42)) { borrow_global_mut<R2>(@0x42).n = 7; };
        if (n > 0) f(n - 1)
    }
    spec g { pragma opaque; aborts_if false; }

    fun call_f_unchanged() acquires R1, R2 { f(1) }
    spec call_f_unchanged { ensures global<R2>(@0x42) == old(global<R2>(@0x42)); }

    fun call_g_unchanged() acquires R1, R2 { g(1) }
    spec call_g_unchanged { ensures global<R1>(@0x42) == old(global<R1>(@0x42)); }
}

// An opaque call in one branch.
module 0x42::u6 {
    spec module { global g: num; }

    fun tick() { spec { update g = g + 1; }; }
    spec tick { pragma opaque; aborts_if false; ensures g == old(g) + 1; }

    fun maybe(b: bool) { if (b) tick() }
    spec maybe {
        ensures b ==> g == old(g) + 1;
        ensures !b ==> g == old(g);
    }

    fun maybe_false(b: bool) { if (b) tick() }
    spec maybe_false { ensures g == old(g) + 1; }
}

// A native with a declared update, through one and two opaque wrappers.
module 0x42::u7 {
    spec module { global c: num; }

    native fun tick_native();
    spec tick_native { pragma opaque; aborts_if false; update c = c + 1; }

    fun w1() { tick_native() }
    spec w1 { pragma opaque; aborts_if false; ensures c == old(c) + 1; }

    fun w2() { w1() }
    spec w2 { pragma opaque; aborts_if false; ensures c == old(c) + 1; }

    fun call_w2() { w2() }
    spec call_w2 { ensures c == old(c) + 1; }

    fun call_w1_false() { w1() }
    spec call_w1_false { ensures false; }

    fun call_w2_false() { w2() }
    spec call_w2_false { ensures false; }

    fun w1_silent() { tick_native() }
    spec w1_silent { pragma opaque; aborts_if false; }

    fun call_w1_silent_unchanged() { w1_silent() }
    spec call_w1_silent_unchanged { ensures c == old(c); }

    fun direct_false() { tick_native() }
    spec direct_false { ensures false; }
}

// An unverified opaque callee calling a function of another module that writes g.
module 0x42::u8lib {
    spec module { global g: num; }
    public fun add() { spec { update g = g + 1; }; }
}

module 0x42::u8 {
    use 0x42::u8lib;

    fun w() { u8lib::add() }
    spec w { pragma opaque; pragma verify = false; aborts_if false; }

    // `w` is unverified and trusted to change nothing its specification does not state.
    fun call_w_trusted() { w() }
    spec call_w_trusted { ensures u8lib::g == old(u8lib::g); }
}

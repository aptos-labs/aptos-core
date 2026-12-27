// The abort condition derived from the body of a function without a
// specification, where a branch returns early: the code behind the branch
// runs only if the branch was not taken.
module 0x42::derived_aborts_early_return {
    struct P has drop, copy { a: u64, b: u64 }
    fun upd(r: &mut P, x: u64) { if (r.a == 0) { return }; r.b = r.b / r.a + x; }
    fun apply(f: |&mut P, u64| has copy + drop, p: &mut P, x: u64) { f(p, x) }
    spec apply { pragma opaque; aborts_if aborts_of<f>(p, x); ensures ensures_of<f>(old(p), x, p); }
    // FALSE: `upd` returns when a == 0, it never aborts with x == 0.
    fun caller_false(p: &mut P) { apply(upd, p, 0) }
    spec caller_false { aborts_if p.a == 0; }
    // TRUE
    fun caller_true(p: &mut P) { apply(upd, p, 0) }
    spec caller_true { aborts_if false; }
    fun ret(a: u64, b: u64): u64 { if (a == 0) { return 0 }; b / a }
    fun apply2(f: |u64, u64|u64 has copy + drop, a: u64, b: u64): u64 { f(a, b) }
    spec apply2 { pragma opaque; aborts_if aborts_of<f>(a, b); ensures result == result_of<f>(a, b); }
    fun c2_false(a: u64, b: u64): u64 { apply2(ret, a, b) }
    spec c2_false { aborts_if a == 0; }
    fun c2_true(a: u64, b: u64): u64 { apply2(ret, a, b) }
    spec c2_true { aborts_if false; ensures a == 0 ==> result == 0; ensures a != 0 ==> result == b / a; }
}

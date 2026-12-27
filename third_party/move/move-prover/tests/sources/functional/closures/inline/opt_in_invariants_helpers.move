// use-aptos-stdlib
// flag: --aptos
// flag: --dependency=../../../aptos-move/framework/aptos-stdlib/sources/math64.move
// flag: --dependency=../../../aptos-move/framework/aptos-stdlib/sources/math64.spec.move
// flag: --dependency=../../../aptos-move/framework/aptos-stdlib/sources/table.move
// flag: --dependency=../../../aptos-move/framework/aptos-stdlib/sources/table.spec.move
// flag: --dependency=../../../aptos-move/framework/aptos-stdlib/sources/table_with_length.move
// flag: --dependency=../../../aptos-move/framework/aptos-stdlib/sources/table_with_length.spec.move
// flag: --dependency=../../../aptos-move/framework/aptos-stdlib/sources/data_structures/storage_slots_allocator.move
// flag: --dependency=../../../aptos-move/framework/aptos-stdlib/sources/data_structures/storage_slots_allocator.spec.move
// flag: --dependency=../../../aptos-move/framework/aptos-framework/sources/datastructures/ordered_map.move
// flag: --dependency=../../../aptos-move/framework/aptos-framework/sources/datastructures/ordered_map.spec.move
// flag: --dependency=../../../aptos-move/framework/aptos-framework/sources/datastructures/big_ordered_map.move
// flag: --dependency=../../../aptos-move/framework/aptos-framework/sources/datastructures/big_ordered_map.spec.move
// flag: --named-addresses=aptos_std=0x1
// flag: --named-addresses=aptos_framework=0x1
// A closure which calls a helper function without a specification: the helper
// has an early return, calls an inline function, or has an abort condition
// which cannot be derived from its body.
module 0x42::opt_in_invariants_helpers {
    use aptos_framework::big_ordered_map::{BigOrderedMap, spec_contains_key as has, spec_get as get, spec_len as len};
    use aptos_std::math64;
    spec module { pragma inline_opt_in_invariants = true; }
    fun control(m: &mut BigOrderedMap<u64, u64>) { m.for_each_mut(|_k, v| { *v = 0; }); }
    spec control { ensures false; }

    struct P has store, drop { a: u64, b: u64 }
    enum Pos has store, drop { V1 { size: u64 }, V2 { size: u64, lev: u64 } }

    // ---- helper with an early return and a division
    fun ret(r: &mut P, x: u64) { if (r.a == 0) { return }; r.b = r.b / r.a + x; }
    spec fun ret_aborts(p: P, x: u64): bool { p.a != 0 && p.b / p.a + x > MAX_U64 }

    // TRUE: exact abort list
    fun ret_true(m: &mut BigOrderedMap<u64, P>, x: u64) { m.for_each_mut(|_k, v| ret(v, x)); }
    spec ret_true { aborts_if exists k: u64: has(m, k) && ret_aborts(get(m, k), x); }
    // TRUE: no abort with x == 0
    fun ret_true0(m: &mut BigOrderedMap<u64, P>) { m.for_each_mut(|_k, v| ret(v, 0)); }
    spec ret_true0 { aborts_if false; }
    // FALSE f02: the returning path as a lower bound of the aborts (one entry, so the
    // counterexample is found quickly)
    fun f02(m: &mut BigOrderedMap<u64, P>, x: u64) { m.for_each_mut(|_k, v| ret(v, x)); }
    spec f02 { pragma aborts_if_is_partial = true; requires len(m) == 1; aborts_if exists k: u64: has(m, k) && get(m, k).a == 0; }
    // FALSE f04: wrong threshold
    fun f04(m: &mut BigOrderedMap<u64, P>, x: u64) { m.for_each_mut(|_k, v| ret(v, x)); }
    spec f04 { requires len(m) == 1; aborts_if exists k: u64: has(m, k) && get(m, k).a != 0 && get(m, k).b / get(m, k).a + x > MAX_U64 - 1; }

    // ---- helper which calls an inline function
    fun muldiv(r: &mut P, x: u64) { r.b = math64::mul_div(r.b, x, 100); }
    // TRUE: exact abort list
    fun md_true(m: &mut BigOrderedMap<u64, P>, x: u64) { m.for_each_mut(|_k, v| muldiv(v, x)); }
    spec md_true { aborts_if exists k: u64: has(m, k) && (get(m, k).b as u128) * (x as u128) / 100 > MAX_U64; }

    // ---- helper whose abort condition is not derived (binds a field of a `&mut` in a match)
    fun mh(r: &mut Pos) { match (r) { Pos::V1 { size } => { *size = 0; }, Pos::V2 { size, lev: _ } => { assert!(*size != 5, 3); } } }
    // TRUE (partial): the length does not matter here, only that the caller verifies
    fun mh_true(m: &mut BigOrderedMap<u64, Pos>) { m.for_each_mut(|_k, v| mh(v)); }
    spec mh_true { pragma aborts_if_is_partial = true; }
    // FALSE f07: never aborts
    fun f07(m: &mut BigOrderedMap<u64, Pos>) { m.for_each_mut(|_k, v| mh(v)); }
    spec f07 { aborts_if false; }
    // FALSE f08: a list which leaves out the abort of the helper
    fun f08(m: &mut BigOrderedMap<u64, Pos>) { m.for_each_mut(|_k, v| mh(v)); }
    spec f08 { aborts_if exists k: u64: has(m, k) && (get(m, k) is Pos::V1) && get(m, k).size == 5; }

    // ---- helper which writes what it checks afterwards
    fun wc(r: &mut P, x: u64) { r.b = r.b + 1; assert!(r.b != x, 7); }
    // TRUE
    fun wc_true(m: &mut BigOrderedMap<u64, P>, x: u64) { m.for_each_mut(|_k, v| wc(v, x)); }
    spec wc_true { aborts_if exists k: u64: has(m, k) && (get(m, k).b == MAX_U64 || get(m, k).b + 1 == x); }
    // FALSE f09: the check read against the value before the write
    fun f09(m: &mut BigOrderedMap<u64, P>, x: u64) { m.for_each_mut(|_k, v| wc(v, x)); }
    spec f09 { aborts_if exists k: u64: has(m, k) && (get(m, k).b == MAX_U64 || get(m, k).b == x); }

    // ---- helper which aborts on another element than the list names
    fun chk(r: &mut P) { assert!(r.a != 0, 9); r.b = 0; }
    // TRUE
    fun chk_true(m: &mut BigOrderedMap<u64, P>) { m.for_each_mut(|k, v| if (*k == 7) chk(v)); }
    spec chk_true { aborts_if has(m, 7) && get(m, 7).a == 0; }
    // FALSE f10
    fun f10(m: &mut BigOrderedMap<u64, P>) { m.for_each_mut(|k, v| if (*k == 7) chk(v)); }
    spec f10 { aborts_if has(m, 8) && get(m, 8).a == 0; }

    // ---- early return in a nested branch
    fun nest(r: &mut P, x: u64) { if (x > 5) { if (r.a == 0) { return }; r.b = r.b / r.a; }; r.b = r.b + x; }
    // TRUE
    fun nest_true(m: &mut BigOrderedMap<u64, P>, x: u64) { m.for_each_mut(|_k, v| nest(v, x)); }
    spec nest_true {
        aborts_if exists k: u64: has(m, k) && (
            (x > 5 && get(m, k).a != 0 && get(m, k).b / get(m, k).a + x > MAX_U64)
            || (x <= 5 && get(m, k).b + x > MAX_U64));
    }

    // ---- early return in a match arm
    fun mret(r: &mut Pos) { match (r) { Pos::V1 { .. } => return, Pos::V2 { .. } => {} }; r.size = r.size + 1; }
    // TRUE
    fun mret_true(m: &mut BigOrderedMap<u64, Pos>) { m.for_each_mut(|_k, v| mret(v)); }
    spec mret_true { aborts_if exists k: u64: has(m, k) && (get(m, k) is Pos::V2) && get(m, k).size == MAX_U64; }
    // FALSE f12: the list counts the variant which returns
    fun f12(m: &mut BigOrderedMap<u64, Pos>) { m.for_each_mut(|_k, v| mret(v)); }
    spec f12 { aborts_if exists k: u64: has(m, k) && get(m, k).size == MAX_U64; }

    // ---- a return behind an abort, and an abort behind a return
    fun ra(r: &mut P, x: u64) { assert!(x != 3, 1); if (r.a == 1) { return }; assert!(r.b != 4, 2); if (r.a == 2) { return }; r.b = r.b + x; }
    // TRUE
    fun ra_true(m: &mut BigOrderedMap<u64, P>, x: u64) { m.for_each_mut(|_k, v| ra(v, x)); }
    spec ra_true {
        aborts_if exists k: u64: has(m, k) && (x == 3 || (get(m, k).a != 1 && (get(m, k).b == 4 || (get(m, k).a != 2 && get(m, k).b + x > MAX_U64))));
    }
    // FALSE f13: the second check without the first return
    fun f13(m: &mut BigOrderedMap<u64, P>, x: u64) { m.for_each_mut(|_k, v| ra(v, x)); }
    spec f13 {
        aborts_if exists k: u64: has(m, k) && (x == 3 || get(m, k).b == 4 || (get(m, k).a != 1 && get(m, k).a != 2 && get(m, k).b + x > MAX_U64));
    }
}

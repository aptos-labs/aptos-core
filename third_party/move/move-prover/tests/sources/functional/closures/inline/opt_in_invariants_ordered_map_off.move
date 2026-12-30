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
// Callers of the walk of the framework's big ordered map which do NOT set
// `pragma inline_opt_in_invariants`. The `[opt_in]` invariants of the walk are
// not part of their loops, so these callers verify without any diagnostic:
// closures `aborts_of` cannot be resolved for, a closure which reads global
// state, and a key type the invariants over keys are slow for.
module 0x42::opt_in_invariants_ordered_map_off {
    use std::option::Option;
    use std::string::String;
    use aptos_framework::big_ordered_map::{Self, BigOrderedMap};

    enum Pos has store, drop { V1 { size: u64 }, V2 { size: u64, lev: u64 } }

    // A `match` in the closure.
    fun reset(m: &mut BigOrderedMap<u64, Pos>) {
        m.for_each_mut(|_k, v| {
            let r: &mut Pos = v;
            match (r) {
                Pos::V1 { size } => { *size = 0; },
                Pos::V2 { size, lev: _ } => { *size = 1; },
            }
        });
    }
    spec reset {
        pragma aborts_if_is_partial = true;
        ensures big_ordered_map::spec_len(m) == big_ordered_map::spec_len(old(m));
    }

    struct Pair has store, drop, copy { size: u64, lev: u64 }

    // A destructuring `let` in the closure.
    fun resize(m: &mut BigOrderedMap<u64, Pair>) {
        m.for_each_mut(|_k, v| { let r: &mut Pair = v; let Pair { size, lev: _ } = r; *size = 1; });
    }
    spec resize {
        aborts_if false;
        ensures big_ordered_map::spec_len(m) == big_ordered_map::spec_len(old(m));
    }

    // `borrow_mut` on an `Option` value.
    fun clear(m: &mut BigOrderedMap<u64, Option<u64>>) {
        m.for_each_mut(|_k, v| { if (v.is_some()) { let x = v.borrow_mut(); *x = 0; } });
    }
    spec clear {
        pragma aborts_if_is_partial = true;
        ensures big_ordered_map::spec_len(m) == big_ordered_map::spec_len(old(m));
    }

    // A write through a captured reference.
    fun sum(m: &mut BigOrderedMap<u64, u64>, total: &mut u64) {
        m.for_each_mut(|_k, v| { *total = *total + *v; });
    }
    spec sum {
        pragma aborts_if_is_partial = true;
        ensures big_ordered_map::spec_len(m) == big_ordered_map::spec_len(old(m));
    }

    struct Limit has key { max: u64 }

    // A closure which reads global state.
    fun check_all(m: &mut BigOrderedMap<u64, u64>) acquires Limit {
        m.for_each_mut(|_k, v| assert!(*v <= Limit[@0x1].max, 7));
    }
    spec check_all {
        pragma aborts_if_is_partial = true;
        ensures big_ordered_map::spec_len(m) == big_ordered_map::spec_len(old(m));
    }

    // A `String` key.
    fun set_all(m: &mut BigOrderedMap<String, u64>) {
        m.for_each_mut(|_k, v| { *v = 1; });
    }
    spec set_all {
        aborts_if false;
        ensures big_ordered_map::spec_len(m) == big_ordered_map::spec_len(old(m));
    }

    // A false specification is rejected as before.
    fun set_all_false(m: &mut BigOrderedMap<String, u64>) {
        m.for_each_mut(|_k, v| { *v = 1; });
    }
    spec set_all_false {
        ensures false;
    }
}

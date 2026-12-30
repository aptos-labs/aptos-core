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
// Callers of the walk of the framework's big ordered map which opt in to its
// `[opt_in]` invariants, with closures `aborts_of` cannot be resolved for. The
// invariant with `aborts_of<f>` is dropped with a warning. The callers verify
// what they verify without it, and a false specification is still rejected.
module 0x42::keep_entry_state_ordered_map_captures {
    use std::option::Option;
    use aptos_framework::big_ordered_map::{Self, BigOrderedMap};

    spec module {
        pragma inline_opt_in_invariants = true;
    }

    // A walk which counts into a captured local.
    fun count(m: &mut BigOrderedMap<u64, u64>): u64 {
        let c = 0u64;
        m.for_each_mut(|_k, v| { *v = 0; c = c + 1; });
        c
    }
    spec count {
        pragma aborts_if_is_partial = true;
        ensures big_ordered_map::spec_len(m) == big_ordered_map::spec_len(old(m));
    }

    // A closure whose abort condition cannot be derived (a loop).
    fun halve(m: &mut BigOrderedMap<u64, u64>) {
        m.for_each_mut(|_k, v| { let i = 0; while (i < 3) { *v = *v / 2; i = i + 1; }; });
    }
    spec halve {
        pragma aborts_if_is_partial = true;
        ensures big_ordered_map::spec_len(m) == big_ordered_map::spec_len(old(m));
    }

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

    // The closure aborts when the captured counter reaches 3, so this
    // specification is false: rejected.
    fun count_to_three(m: &mut BigOrderedMap<u64, u64>): u64 {
        let c = 0u64;
        m.for_each_mut(|_k, v| { assert!(c < 3, 9); *v = 0; c = c + 1; });
        c
    }
    spec count_to_three {
        aborts_if false;
    }

    // The point after the walk is reachable: rejected.
    fun count_then_false(m: &mut BigOrderedMap<u64, u64>): u64 {
        let c = 0u64;
        m.for_each_mut(|_k, v| { *v = 0; c = c + 1; });
        spec { assert false; };
        c
    }
}

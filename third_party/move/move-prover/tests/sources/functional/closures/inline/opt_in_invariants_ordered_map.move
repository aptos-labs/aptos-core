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
// The `[opt_in]` invariants of the walk of the framework's big ordered map,
// for callers which set `pragma inline_opt_in_invariants`: the key set is
// unchanged, the entries at or after the cursor keep their values, and the
// closure did not abort on the entries before the cursor.
module 0x42::opt_in_invariants_ordered_map {
    use aptos_framework::big_ordered_map::{Self, BigOrderedMap};

    spec module {
        pragma inline_opt_in_invariants = true;
    }

    // The closure writes the value: the exact list proves.
    fun bump(m: &mut BigOrderedMap<u64, u64>) {
        m.for_each_mut(|_k, v| *v = *v + 1);
    }
    spec bump {
        aborts_if exists k: u64: big_ordered_map::spec_contains_key(m, k)
            && big_ordered_map::spec_get(m, k) == MAX_U64;
    }

    // Off by one: rejected.
    fun bump_off_by_one(m: &mut BigOrderedMap<u64, u64>) {
        m.for_each_mut(|_k, v| *v = *v + 1);
    }
    spec bump_off_by_one {
        aborts_if exists k: u64: big_ordered_map::spec_contains_key(m, k)
            && big_ordered_map::spec_get(m, k) >= MAX_U64 - 1;
    }

    // The walk can abort: rejected.
    fun bump_never(m: &mut BigOrderedMap<u64, u64>) {
        m.for_each_mut(|_k, v| *v = *v + 1);
    }
    spec bump_never {
        aborts_if false;
    }

    // An exact list for a closure which reads no global state. It needs no
    // `pragma inline_keep_entry_state_aborts`.
    fun check(m: &mut BigOrderedMap<u64, u64>) {
        m.for_each_mut(|_k, v| assert!(*v <= 10, 7));
    }
    spec check {
        aborts_if exists k: u64: big_ordered_map::spec_contains_key(m, k)
            && big_ordered_map::spec_get(m, k) > 10;
        ensures forall k: u64: big_ordered_map::spec_contains_key(m, k)
            == big_ordered_map::spec_contains_key(old(m), k);
    }

    // A wrong threshold: rejected.
    fun check_wrong(m: &mut BigOrderedMap<u64, u64>) {
        m.for_each_mut(|_k, v| assert!(*v <= 10, 7));
    }
    spec check_wrong {
        aborts_if exists k: u64: big_ordered_map::spec_contains_key(m, k)
            && big_ordered_map::spec_get(m, k) > 11;
    }

    // A function of the module which switches the invariants off again: the
    // list is true but cannot be proved.
    fun check_off(m: &mut BigOrderedMap<u64, u64>) {
        m.for_each_mut(|_k, v| assert!(*v <= 10, 7));
    }
    spec check_off {
        pragma inline_opt_in_invariants = false;
        aborts_if exists k: u64: big_ordered_map::spec_contains_key(m, k)
            && big_ordered_map::spec_get(m, k) > 10;
    }
}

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
// `pragma inline_keep_entry_state_aborts` with the walk of the framework's big
// ordered map. The loop of the walk has an `[opt_in]` invariant which says
// that the closure did not abort on the entries before the cursor, so a caller
// needs `pragma inline_opt_in_invariants` as well.
module 0x42::keep_entry_state_ordered_map {
    use aptos_framework::big_ordered_map::{Self, BigOrderedMap};

    struct Limit has key { max: u64 }

    spec fun over(x: u64): bool {
        !exists<Limit>(@0x1) || x > global<Limit>(@0x1).max
    }

    // The closure reads the limit and writes nothing: with both pragmas the
    // invariant is kept and the exact list proves.
    fun check_all(m: &mut BigOrderedMap<u64, u64>) acquires Limit {
        m.for_each_mut(|_k, v| assert!(*v <= Limit[@0x1].max, 7));
    }
    spec check_all {
        pragma inline_opt_in_invariants = true;
        pragma inline_keep_entry_state_aborts = true;
        aborts_if exists k: u64: big_ordered_map::spec_contains_key(m, k)
            && over(big_ordered_map::spec_get(m, k));
    }

    // Without the entry-state pragma the invariant is weakened, with a
    // warning, and the list is rejected.
    fun check_all_no_entry_state(m: &mut BigOrderedMap<u64, u64>) acquires Limit {
        m.for_each_mut(|_k, v| assert!(*v <= Limit[@0x1].max, 7));
    }
    spec check_all_no_entry_state {
        pragma inline_opt_in_invariants = true;
        aborts_if exists k: u64: big_ordered_map::spec_contains_key(m, k)
            && over(big_ordered_map::spec_get(m, k));
    }

    // Without the opt-in pragma the invariant is not in the loop. The list is
    // rejected, and the entry-state pragma has nothing to apply to.
    fun check_all_no_opt_in(m: &mut BigOrderedMap<u64, u64>) acquires Limit {
        m.for_each_mut(|_k, v| assert!(*v <= Limit[@0x1].max, 7));
    }
    spec check_all_no_opt_in {
        pragma inline_keep_entry_state_aborts = true;
        aborts_if exists k: u64: big_ordered_map::spec_contains_key(m, k)
            && over(big_ordered_map::spec_get(m, k));
    }

    // The closure lowers the limit it reads, so the list over the limit at
    // function entry is false: rejected.
    fun check_all_lowering(m: &mut BigOrderedMap<u64, u64>) acquires Limit {
        m.for_each_mut(|_k, v| {
            let l = &mut Limit[@0x1];
            assert!(*v <= l.max, 7);
            l.max = *v;
        });
    }
    spec check_all_lowering {
        pragma inline_opt_in_invariants = true;
        pragma inline_keep_entry_state_aborts = true;
        aborts_if exists k: u64: big_ordered_map::spec_contains_key(m, k)
            && over(big_ordered_map::spec_get(m, k));
    }
}

// use-aptos-stdlib
// flag: --aptos
// flag: --dependency=../../../aptos-move/framework/aptos-framework/sources/aggregator_v2/aggregator_v2.move
// flag: --dependency=../../../aptos-move/framework/aptos-framework/sources/aggregator_v2/aggregator_v2.spec.move
// flag: --dependency=../../../aptos-move/framework/aptos-stdlib/sources/type_info.move
// flag: --dependency=../../../aptos-move/framework/aptos-stdlib/sources/type_info.spec.move
// flag: --dependency=../../../aptos-move/framework/aptos-stdlib/sources/table.move
// flag: --dependency=../../../aptos-move/framework/aptos-stdlib/sources/table.spec.move
// flag: --named-addresses=aptos_std=0x1
// flag: --named-addresses=aptos_framework=0x1
// `pragma inline_keep_entry_state_aborts` with a closure which calls a native
// that is known to call no function value and to write no global memory
// (`aggregator_v2::try_add`): the pragma is applied.
module 0x42::keep_entry_state_listed_native {
    use std::vector;
    use aptos_framework::aggregator_v2::{Self, Aggregator};

    struct Limit has key { max: u64 }
    struct Sum has key { total: Aggregator<u64> }

    spec fun over(x: u64): bool {
        !exists<Limit>(@0x1) || x > global<Limit>(@0x1).max
    }

    inline fun each(v: &vector<u64>, f: |u64|) {
        let i = 0;
        let n = vector::length(v);
        while (i < n) {
            f(v[i]);
            i = i + 1;
        } spec {
            invariant i <= n;
            invariant n == len(v);
            // The walk keeps the resource the closure writes in place.
            invariant exists<Sum>(@0x1) == old(exists<Sum>(@0x1));
            invariant forall j in 0..i: !aborts_of<f>(v[j]);
        };
    }

    // The closure reads the limit and adds to an aggregator in another
    // resource; its abort condition is attached, since none is derived through
    // the native. The invariant is kept: an element over the limit at function
    // entry makes the function abort.
    fun check_and_add(v: &vector<u64>) acquires Limit, Sum {
        each(v, |x| {
            assert!(x <= Limit[@0x1].max, 7);
            aggregator_v2::try_add(&mut Sum[@0x1].total, x);
        } spec {
            aborts_if over(x);
            aborts_if !exists<Sum>(@0x1);
        });
    }
    spec check_and_add {
        pragma inline_keep_entry_state_aborts = true;
        pragma aborts_if_is_partial = true;
        aborts_if exists j in 0..len(v): over(v[j]);
    }

    // Without the pragma the invariant is weakened and the list is rejected.
    fun check_and_add_no_pragma(v: &vector<u64>) acquires Limit, Sum {
        each(v, |x| {
            assert!(x <= Limit[@0x1].max, 7);
            aggregator_v2::try_add(&mut Sum[@0x1].total, x);
        } spec {
            aborts_if over(x);
            aborts_if !exists<Sum>(@0x1);
        });
    }
    spec check_and_add_no_pragma {
        pragma aborts_if_is_partial = true;
        aborts_if exists j in 0..len(v): over(v[j]);
    }
}

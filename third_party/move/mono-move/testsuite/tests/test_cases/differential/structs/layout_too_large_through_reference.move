// RUN: publish
module 0x42::through_ref {
    use std::bcs;
    use std::vector;

    struct S0 has store, drop { f0: u256, f1: u256, f2: u256, f3: u256, f4: u256, f5: u256, f6: u256, f7: u256 }
    struct S1 has store, drop { f0: S0, f1: S0, f2: S0, f3: S0, f4: S0, f5: S0, f6: S0, f7: S0 }
    struct S2 has store, drop { f0: S1, f1: S1, f2: S1, f3: S1, f4: S1, f5: S1, f6: S1, f7: S1 }
    struct S3 has store, drop { f0: S2, f1: S2, f2: S2, f3: S2, f4: S2, f5: S2, f6: S2, f7: S2 }
    struct S4 has store, drop { f0: S3, f1: S3, f2: S3, f3: S3, f4: S3, f5: S3, f6: S3, f7: S3 }
    struct S5 has store, drop { f0: S4, f1: S4, f2: S4, f3: S4, f4: S4, f5: S4, f6: S4, f7: S4 }
    struct S6 has store, drop { f0: S5, f1: S5, f2: S5, f3: S5, f4: S5, f5: S5, f6: S5, f7: S5 }
    struct S7 has store, drop { f0: S6, f1: S6, f2: S6, f3: S6, f4: S6, f5: S6, f6: S6, f7: S6 }
    struct S8 has key, drop { f0: S7, f1: S7, f2: S7, f3: S7, f4: S7, f5: S7, f6: S7, f7: S7 }

    public fun read_field_if(addr: address, take: bool): u256 {
        if (take) borrow_global<S8>(addr).f7.f7.f7.f7.f7.f7.f7.f7.f7 else 7
    }

    public fun empty_length(): u64 {
        let items = vector::empty<S8>();
        vector::length(&items)
    }

    public fun nested_items_length(): u64 {
        let outer = vector[vector::empty<S8>()];
        vector::push_back(&mut outer, vector::empty<S8>());
        vector::length(&outer)
    }

    public fun destroy_empty_items(): u64 {
        let items = vector::empty<S8>();
        vector::destroy_empty(items);
        7
    }

    public fun empty_bytes(): vector<u8> {
        let items = vector::empty<S8>();
        bcs::to_bytes(&items)
    }

    fun keep_extra(_items: vector<S8>, extra: u64): u64 { extra }

    public fun capture_empty(): u64 {
        let items = vector::empty<S8>();
        let func: |u64|u64 has drop = |extra| keep_extra(items, extra);
        func(7)
    }

    public fun equal_items(): bool {
        let left = vector::empty<S8>();
        let right = vector::empty<S8>();
        left == right
    }

    public fun equal_item_refs(): bool {
        let left = vector::empty<S8>();
        let right = vector::empty<S8>();
        &left == &right
    }

    public fun branch_on_equal_items(): u64 {
        let left = vector::empty<S8>();
        let right = vector::empty<S8>();
        if (left == right) 7 else 8
    }

    public fun branch_on_equal_item_refs(): u64 {
        let left = vector::empty<S8>();
        let right = vector::empty<S8>();
        if (&left == &right) 7 else 8
    }

    public fun unequal_nested_items(): bool {
        let left = vector[vector::empty<S8>()];
        let right = vector[vector::empty<S8>()];
        left != right
    }
}

// RUN: execute 0x42::through_ref::read_field_if --args 0x42, false
// CHECK-V1: results: 7
// CHECK-V2: error: failed to load function: type is too large

// RUN: execute 0x42::through_ref::empty_length
// CHECK: results: 0

// RUN: execute 0x42::through_ref::nested_items_length
// CHECK: results: 2

// RUN: execute 0x42::through_ref::destroy_empty_items
// CHECK-V1: results: 7
// CHECK-V2: error: failed to load function: type is too large

// RUN: execute 0x42::through_ref::empty_bytes
// CHECK-V1: results: 0x00
// CHECK-V2: error: type is too large

// RUN: execute 0x42::through_ref::capture_empty
// CHECK-V1: results: 7
// CHECK-V2: error: failed to load function: type is too large

// RUN: execute 0x42::through_ref::equal_items
// CHECK-V1: results: true
// CHECK-V2: error: failed to load function: type is too large

// RUN: execute 0x42::through_ref::equal_item_refs
// CHECK-V1: results: true
// CHECK-V2: error: failed to load function: type is too large

// RUN: execute 0x42::through_ref::branch_on_equal_items
// CHECK-V1: results: 7
// CHECK-V2: error: failed to load function: type is too large

// RUN: execute 0x42::through_ref::branch_on_equal_item_refs
// CHECK-V1: results: 7
// CHECK-V2: error: failed to load function: type is too large

// RUN: execute 0x42::through_ref::unequal_nested_items
// CHECK-V1: results: false
// CHECK-V2: error: failed to load function: type is too large

// RUN: publish
module 0x42::stored {
    use std::vector;

    struct S0 has store { f0: u256, f1: u256, f2: u256, f3: u256, f4: u256, f5: u256, f6: u256, f7: u256 }
    struct S1 has store { f0: S0, f1: S0, f2: S0, f3: S0, f4: S0, f5: S0, f6: S0, f7: S0 }
    struct S2 has store { f0: S1, f1: S1, f2: S1, f3: S1, f4: S1, f5: S1, f6: S1, f7: S1 }
    struct S3 has store { f0: S2, f1: S2, f2: S2, f3: S2, f4: S2, f5: S2, f6: S2, f7: S2 }
    struct S4 has store { f0: S3, f1: S3, f2: S3, f3: S3, f4: S3, f5: S3, f6: S3, f7: S3 }
    struct S5 has store { f0: S4, f1: S4, f2: S4, f3: S4, f4: S4, f5: S4, f6: S4, f7: S4 }
    struct S6 has store { f0: S5, f1: S5, f2: S5, f3: S5, f4: S5, f5: S5, f6: S5, f7: S5 }
    struct S7 has store { f0: S6, f1: S6, f2: S6, f3: S6, f4: S6, f5: S6, f6: S6, f7: S6 }
    struct S8 has store { f0: S7, f1: S7, f2: S7, f3: S7, f4: S7, f5: S7, f6: S7, f7: S7 }

    struct Holder has key { items: vector<S8> }

    public fun store_empty(account: signer) {
        move_to(&account, Holder { items: vector::empty<S8>() });
    }

    public fun holder_exists(addr: address): bool { exists<Holder>(addr) }

    public fun borrow_holder(addr: address): u64 {
        let _ = borrow_global<Holder>(addr);
        7
    }
}

// RUN: execute 0x42::stored::store_empty --args 0x42 --commit
// CHECK-V1: writes: create 0x42::stored::Holder at 0x42 0x00

// RUN: execute 0x42::stored::holder_exists --args 0x42
// CHECK-V1: results: true
// CHECK-V2: error: resource provider: type is too large

// RUN: execute 0x42::stored::borrow_holder --args 0x42
// CHECK-V1: results: 7
// CHECK-V2: error: resource provider: type is too large

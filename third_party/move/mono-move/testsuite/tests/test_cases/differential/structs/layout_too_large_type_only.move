// RUN: publish
module 0x42::type_only {
    struct S0 has store, drop { f0: u256, f1: u256, f2: u256, f3: u256, f4: u256, f5: u256, f6: u256, f7: u256 }
    struct S1 has store, drop { f0: S0, f1: S0, f2: S0, f3: S0, f4: S0, f5: S0, f6: S0, f7: S0 }
    struct S2 has store, drop { f0: S1, f1: S1, f2: S1, f3: S1, f4: S1, f5: S1, f6: S1, f7: S1 }
    struct S3 has store, drop { f0: S2, f1: S2, f2: S2, f3: S2, f4: S2, f5: S2, f6: S2, f7: S2 }
    struct S4 has store, drop { f0: S3, f1: S3, f2: S3, f3: S3, f4: S3, f5: S3, f6: S3, f7: S3 }
    struct S5 has store, drop { f0: S4, f1: S4, f2: S4, f3: S4, f4: S4, f5: S4, f6: S4, f7: S4 }
    struct S6 has store, drop { f0: S5, f1: S5, f2: S5, f3: S5, f4: S5, f5: S5, f6: S5, f7: S5 }
    struct S7 has store, drop { f0: S6, f1: S6, f2: S6, f3: S6, f4: S6, f5: S6, f6: S6, f7: S6 }
    struct S8 has key { f0: S7, f1: S7, f2: S7, f3: S7, f4: S7, f5: S7, f6: S7, f7: S7 }
    struct H has drop { f0: S7, f1: S7, f2: S7, f3: S7 }

    fun make_h(): H { abort 1 }
    fun touch_two(_first: &H, _second: &H) {}

    public fun s8_exists(addr: address): bool { exists<S8>(addr) }

    public fun borrow_s8_if(addr: address, take: bool): u64 {
        if (take) { let _ = borrow_global<S8>(addr); };
        7
    }

    fun hold_two_h(take: bool): u64 {
        if (take) {
            let first = make_h();
            let second = make_h();
            touch_two(&first, &second);
        };
        7
    }

    public fun call_hold_two_h_if(take: bool): u64 {
        if (take) hold_two_h(true) else 7
    }

    public fun unrelated(): u64 { 7 }
}

// RUN: execute 0x42::type_only::s8_exists --args 0x42
// CHECK: results: false

// RUN: execute 0x42::type_only::borrow_s8_if --args 0x42, false
// CHECK: results: 7

// RUN: execute 0x42::type_only::borrow_s8_if --args 0x42, true
// CHECK-V1-SUBSTR: MISSING_DATA
// CHECK-V2-SUBSTR: BorrowGlobal: resource does not exist
// CHECK-ERROR-PARITY

// RUN: execute 0x42::type_only::call_hold_two_h_if --args false
// CHECK: results: 7

// RUN: execute 0x42::type_only::unrelated
// CHECK: results: 7

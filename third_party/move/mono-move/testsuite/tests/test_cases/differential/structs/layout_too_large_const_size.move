// `S7` fits within the type size limit, and `S8` exceeds it.
// Checks that a BCS size query can reach that limit without constructing a value.

// RUN: publish
module 0x42::const_size {
    use std::bcs;
    use std::option;

    struct S0 { f0: u256, f1: u256, f2: u256, f3: u256, f4: u256, f5: u256, f6: u256, f7: u256 }
    struct S1 { f0: S0, f1: S0, f2: S0, f3: S0, f4: S0, f5: S0, f6: S0, f7: S0 }
    struct S2 { f0: S1, f1: S1, f2: S1, f3: S1, f4: S1, f5: S1, f6: S1, f7: S1 }
    struct S3 { f0: S2, f1: S2, f2: S2, f3: S2, f4: S2, f5: S2, f6: S2, f7: S2 }
    struct S4 { f0: S3, f1: S3, f2: S3, f3: S3, f4: S3, f5: S3, f6: S3, f7: S3 }
    struct S5 { f0: S4, f1: S4, f2: S4, f3: S4, f4: S4, f5: S4, f6: S4, f7: S4 }
    struct S6 { f0: S5, f1: S5, f2: S5, f3: S5, f4: S5, f5: S5, f6: S5, f7: S5 }
    struct S7 { f0: S6, f1: S6, f2: S6, f3: S6, f4: S6, f5: S6, f6: S6, f7: S6 }
    struct S8 { f0: S7, f1: S7, f2: S7, f3: S7, f4: S7, f5: S7, f6: S7, f7: S7 }

    public fun serialized_size_s7(): u64 {
        option::destroy_some(bcs::constant_serialized_size<S7>())
    }

    public fun serialized_size_s8(): u64 {
        option::destroy_some(bcs::constant_serialized_size<S8>())
    }

    public fun vector_s8_has_no_size(): bool {
        option::is_none(&bcs::constant_serialized_size<vector<S8>>())
    }
}

// RUN: execute 0x42::const_size::serialized_size_s7
// CHECK: results: 536870912

// RUN: execute 0x42::const_size::serialized_size_s8
// CHECK-V1: results: 4294967296
// CHECK-V2: error: type is too large

// RUN: execute 0x42::const_size::vector_s8_has_no_size
// CHECK-V1: results: true
// CHECK-V2: error: type is too large

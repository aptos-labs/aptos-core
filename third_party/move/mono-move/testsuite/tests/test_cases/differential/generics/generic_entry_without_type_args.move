// RUN: publish
module 0x42::generic_entry {
    public fun pick<T>(value: u64): u64 { value }
}

// RUN: execute 0x42::generic_entry::pick --args 7
// CHECK-V1-SUBSTR: NUMBER_OF_TYPE_ARGUMENTS_MISMATCH
// CHECK-V2-SUBSTR: takes 1 type arguments, got 0
// CHECK-ERROR-PARITY

// Checks that missing and extra type arguments produce matching errors in both VMs.

// RUN: publish
module 0x42::generic_entry_type_arg_count {
    struct Box<T> has drop { value: T }

    public fun id<T>(value: T): T { value }

    public fun boxed<T: drop>(value: T): Box<T> { Box { value } }

    public fun plain(value: u64): u64 { value }
}

// RUN: execute 0x42::generic_entry_type_arg_count::id --args 7
// CHECK-V1-SUBSTR: NUMBER_OF_TYPE_ARGUMENTS_MISMATCH
// CHECK-V2-SUBSTR: takes 1 type arguments, got 0
// CHECK-ERROR-PARITY

// RUN: execute 0x42::generic_entry_type_arg_count::boxed --args 7
// CHECK-V1-SUBSTR: NUMBER_OF_TYPE_ARGUMENTS_MISMATCH
// CHECK-V2-SUBSTR: takes 1 type arguments, got 0
// CHECK-ERROR-PARITY

// RUN: execute 0x1::option::none
// CHECK-V1-SUBSTR: NUMBER_OF_TYPE_ARGUMENTS_MISMATCH
// CHECK-V2-SUBSTR: takes 1 type arguments, got 0
// CHECK-ERROR-PARITY

// RUN: execute 0x42::generic_entry_type_arg_count::plain --type-args u64 --args 7
// CHECK-V1-SUBSTR: NUMBER_OF_TYPE_ARGUMENTS_MISMATCH
// CHECK-V2-SUBSTR: takes 0 type arguments, got 1
// CHECK-ERROR-PARITY

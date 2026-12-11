// Checks that a function with a struct return type reports its abort code and module.

// RUN: publish
module 0x42::struct_return_abort {
    struct Box has drop { value: u64 }

    public fun fail(): Box { abort 7 }
}

// RUN: execute 0x42::struct_return_abort::fail
// CHECK: aborted: code 7 in 0x42::struct_return_abort

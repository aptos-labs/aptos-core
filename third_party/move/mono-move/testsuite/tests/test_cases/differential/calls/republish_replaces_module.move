// Checks that a call to `combine` uses its new signature and body after republishing.

// RUN: publish
module 0x42::republished {
    public fun combine(lhs: u64, rhs: u64): u64 { lhs + rhs }
}

// RUN: execute 0x42::republished::combine --args 3, 4
// CHECK: results: 7

// RUN: publish
module 0x42::republished {
    public fun combine(value: u64): u64 { value * 10 }
}

// RUN: execute 0x42::republished::combine --args 3
// CHECK: results: 30

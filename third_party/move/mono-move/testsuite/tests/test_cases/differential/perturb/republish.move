// Republishing changes `value()` from 1 to 2. Subsequent calls must return 2
// both with the harness default and with `poison=7,skip=renumber`. This checks
// that cached code from the first publication cannot determine the result.

// RUN: publish
module 0x42::republished {
    public fun value(): u64 {
        1
    }
}

// RUN: execute 0x42::republished::value
// CHECK: results: 1

// RUN: publish
module 0x42::republished {
    public fun value(): u64 {
        2
    }
}

// RUN: execute 0x42::republished::value
// CHECK: results: 2

// RUN: execute 0x42::republished::value --perturb poison=7,skip=renumber
// CHECK: results: 2

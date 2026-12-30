// Copyright © Aptos Foundation
// SPDX-License-Identifier: Apache-2.0

// Regression for ghost field initializers whose values are bit-vector classified
// (reading bv fields or calling bv spec functions). Ghost fields store as int in
// Boogie; the initializer must use the declared spec-function instance and
// convert bv results to int.

// Case 1: reading a bit-vector classified runtime field (`mk` bytecode pack plus
// spec-level `hold` on the same initializer).
module 0x42::ghost_init_bv_field {
    struct Inner has drop, copy { n: u64 }
    spec Inner {
        pragma bv = b"0";
    }
    struct Outer has drop { inner: Inner }
    spec Outer {
        ghost g: u64 = inner.n;
    }
    fun mk(x: u64): Outer {
        Outer { inner: Inner { n: x | 1 } }
    }
    spec mk {
        pragma verify = false;
    }

    fun hold(): bool {
        true
    }
    spec hold {
        ensures Outer { inner: Inner { n: 5 } }.g == 5;
    }
}

// Case 2: calling a non-generic spec function whose result is a bit vector.
module 0x43::ghost_init_bv_spec_fun {
    struct Bag has drop { items: vector<u8> }
    spec Bag {
        ghost size: u64 = f(items);
    }
    spec fun f(v: vector<u8>): u64 { (len(v) as u64) ^ 1 }
    fun make_two(): Bag {
        Bag { items: vector[1, 2] }
    }
    spec make_two {
        ensures f(result.items) == 3;
        ensures result.size == 3;
    }
}

// Case 3: generic spec function — instance name must use the bv suffix.
module 0x44::ghost_init_bv_generic_spec_fun {
    struct Bag has drop { items: vector<u8> }
    spec Bag {
        ghost size: u64 = f(items);
    }
    spec fun f<T>(v: vector<T>): u64 { (len(v) as u64) ^ 1 }
    fun make_two(): Bag {
        Bag { items: vector[1, 2] }
    }
    spec make_two {
        ensures f(result.items) == 3;
        ensures result.size == 3;
    }
}
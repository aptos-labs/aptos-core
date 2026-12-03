// A closure capturing an `Outer` (two `Inner` structs of three vectors each) is stored in a
// resource, then called in a later transaction that collects garbage before reading the capture.
// Checks that the stored bytes match and that both VMs return the same digest of the capture.

// RUN: publish
module 0x42::nested_map_stored_capture_gc {
    use std::vector;

    struct Inner has copy, drop, store { a: vector<u8>, b: vector<u8>, c: vector<u8> }

    struct Outer has copy, drop, store { left: Inner, right: Inner }

    struct Holder has key, drop {
        f: |u64|u64 has copy + drop + store,
    }

    fun fill(count: u64): u64 {
        let acc = 0;
        let idx = 0;
        while (idx < count) {
            let junk = vector[idx];
            acc = acc + vector::length(&junk);
            idx = idx + 1;
        };
        acc
    }

    fun scribble(count: u64): u64 {
        let acc = 0;
        let idx = 0;
        while (idx < count) {
            let junk = vector[idx, idx];
            acc = acc + vector::length(&junk);
            idx = idx + 1;
        };
        acc
    }

    fun bytes(first: u8, len: u8): vector<u8> {
        let vals = vector::empty<u8>();
        let idx = 0;
        while (idx < len) {
            vector::push_back(&mut vals, first + idx);
            idx = idx + 1;
        };
        vals
    }

    fun inner(seed: u8): Inner {
        Inner { a: bytes(seed, 3), b: bytes(seed + 10, 4), c: bytes(seed + 20, 5) }
    }

    fun outer(seed: u8): Outer {
        Outer { left: inner(seed), right: inner(seed + 100) }
    }

    fun fold_bytes(acc: u64, vals: &vector<u8>): u64 {
        let idx = 0;
        let len = vector::length(vals);
        while (idx < len) {
            acc = (acc * 257 + (*vector::borrow(vals, idx) as u64) + 1) % 1000000007;
            idx = idx + 1;
        };
        (acc * 257 + len) % 1000000007
    }

    fun fold_inner(acc: u64, inner: &Inner): u64 {
        fold_bytes(fold_bytes(fold_bytes(acc, &inner.a), &inner.b), &inner.c)
    }

    fun digest(outer: &Outer): u64 {
        fold_inner(fold_inner(0, &outer.left), &outer.right)
    }

    #[persistent]
    fun weigh(held: Outer, fill_n: u64): u64 {
        let filled = fill(fill_n);
        0x0::test_utils::force_gc();
        scribble(1100);
        digest(&held) + filled
    }

    public fun store(s: signer) {
        let held = outer(3);
        move_to(&s, Holder { f: |fill_n| weigh(held, fill_n) });
    }

    public fun call(a: address, fill_n: u64): u64 acquires Holder {
        let f = borrow_global<Holder>(a).f;
        f(fill_n)
    }
}

// RUN: execute 0x42::nested_map_stored_capture_gc::store --args 0x42 --commit
// CHECK: writes: create 0x42::nested_map_stored_capture_gc::Holder at 0x42 0x07010000000000000000000000000000000000000000000000000000000000000000421c6e65737465645f6d61705f73746f7265645f636170747572655f676305776569676800010000000000000006000206000305010501050106000305010501050103030405040d0e0f10051718191a1b036768690471727374057b7c7d7e7f

// RUN: execute 0x42::nested_map_stored_capture_gc::call --args 0x42, 1500 --heap-size 32768
// CHECK: results: 512014065
// CHECK-GC-COUNT: 3

// An `Outer` resource (two `Inner` structs of three vectors each) stays in global storage
// while garbage is collected. Checks that reading it with `borrow_global` and after
// `move_from` gives the same digest.

// RUN: publish
module 0x42::nested_map_resource_gc {
    use std::vector;

    struct Inner has copy, drop, store { a: vector<u8>, b: vector<u8>, c: vector<u8> }

    struct Outer has copy, drop, store, key { left: Inner, right: Inner }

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

    public fun store_then_reuse(
        account: signer, addr: address, seed: u8, fill_n: u64, scribble_n: u64
    ): (u64, u64) {
        move_to(&account, outer(seed));
        fill(fill_n);
        0x0::test_utils::force_gc();
        scribble(scribble_n);
        let borrowed = digest(borrow_global<Outer>(addr));
        let moved = move_from<Outer>(addr);
        (borrowed, digest(&moved))
    }
}

// RUN: execute 0x42::nested_map_resource_gc::store_then_reuse --args 0x42, 0x42, 3, 1500, 1100 --heap-size 32768
// CHECK: results: 512012565, 512012565
// CHECK-GC-COUNT: 3

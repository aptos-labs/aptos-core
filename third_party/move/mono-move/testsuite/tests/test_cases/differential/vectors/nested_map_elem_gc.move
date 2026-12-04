// A vector of `Outer` elements (two `Inner` structs of three vectors each) and its copy
// survive garbage collection, with one element and with several. Checks that mutating every
// vector in the copy leaves the source's digest unchanged.

// RUN: publish
module 0x42::nested_map_elem_gc {
    use std::vector;

    struct Inner has copy, drop, store { a: vector<u8>, b: vector<u8>, c: vector<u8> }

    struct Outer has copy, drop, store { left: Inner, right: Inner }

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

    fun digest_all(outers: &vector<Outer>): u64 {
        let acc = 0;
        let idx = 0;
        while (idx < vector::length(outers)) {
            acc = (acc * 31 + digest(vector::borrow(outers, idx))) % 1000000007;
            idx = idx + 1;
        };
        acc
    }

    fun poke(outer: &mut Outer) {
        *vector::borrow_mut(&mut outer.left.a, 0) = 200;
        *vector::borrow_mut(&mut outer.left.b, 0) = 201;
        *vector::borrow_mut(&mut outer.left.c, 0) = 202;
        *vector::borrow_mut(&mut outer.right.a, 0) = 203;
        *vector::borrow_mut(&mut outer.right.b, 0) = 204;
        *vector::borrow_mut(&mut outer.right.c, 0) = 205;
    }

    public fun push_then_reuse(seed: u8, count: u8, fill_n: u64, scribble_n: u64): (u64, u64) {
        let outers = vector::empty<Outer>();
        let idx = 0;
        while (idx < count) {
            vector::push_back(&mut outers, outer(seed + idx));
            idx = idx + 1;
        };
        let copied = copy outers;
        fill(fill_n);
        0x0::test_utils::force_gc();
        scribble(scribble_n);
        let idx = 0;
        while (idx < vector::length(&copied)) {
            poke(vector::borrow_mut(&mut copied, idx));
            idx = idx + 1;
        };
        (digest_all(&outers), digest_all(&copied))
    }
}

// RUN: execute 0x42::nested_map_elem_gc::push_then_reuse --args 3, 1, 1500, 1100 --heap-size 32768
// CHECK: results: 512012565, 780951127
// CHECK-GC-COUNT: 3

// RUN: execute 0x42::nested_map_elem_gc::push_then_reuse --args 3, 3, 1500, 1100 --heap-size 32768
// CHECK: results: 124243649, 172249415
// CHECK-GC-COUNT: 3

// RUN: execute 0x42::nested_map_elem_gc::push_then_reuse --args 3, 5, 1500, 1100 --heap-size 32768
// CHECK: results: 645872239, 543795759
// CHECK-GC-COUNT: 3

// RUN: execute 0x42::nested_map_elem_gc::push_then_reuse --args 3, 5, 1500, 1100 --heap-size 32768 --perturb heap=5,heap-dead,heap-guard
// CHECK: results: 645872239, 543795759
// CHECK-GC-COUNT: 3

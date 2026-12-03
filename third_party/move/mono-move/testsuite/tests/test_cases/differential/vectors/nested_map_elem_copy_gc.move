// A vector of structs that each hold two structs of three vectors is copied while the heap
// runs out partway through. Checks that both VMs return the same digests and that the copy
// shares no vector with the source.

// RUN: publish
module 0x42::nested_map_elem_copy_gc {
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

    fun outer(seed: u8): Outer {
        Outer {
            left: Inner { a: bytes(seed, 3), b: bytes(seed + 10, 4), c: bytes(seed + 20, 5) },
            right: Inner { a: bytes(seed + 30, 3), b: bytes(seed + 40, 4), c: bytes(seed + 50, 5) },
        }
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

    fun digest(outers: &vector<Outer>): u64 {
        let acc = 0;
        let idx = 0;
        while (idx < vector::length(outers)) {
            let outer = vector::borrow(outers, idx);
            acc = fold_inner(fold_inner(acc, &outer.left), &outer.right);
            idx = idx + 1;
        };
        acc
    }

    fun poke(outers: &mut vector<Outer>) {
        let idx = 0;
        while (idx < vector::length(outers)) {
            let outer = vector::borrow_mut(outers, idx);
            *vector::borrow_mut(&mut outer.left.a, 0) = 200;
            *vector::borrow_mut(&mut outer.left.b, 0) = 201;
            *vector::borrow_mut(&mut outer.left.c, 0) = 202;
            *vector::borrow_mut(&mut outer.right.a, 0) = 203;
            *vector::borrow_mut(&mut outer.right.b, 0) = 204;
            *vector::borrow_mut(&mut outer.right.c, 0) = 205;
            idx = idx + 1;
        };
    }

    public fun copy_only(fill_n: u64): (u64, u64) {
        let live = vector[outer(3), outer(60), outer(120)];
        fill(fill_n);
        let copied = copy live;
        poke(&mut copied);
        (digest(&live), digest(&copied))
    }

    public fun copy_gc(fill_n: u64, scribble_n: u64): (u64, u64, u64) {
        let live = vector[outer(3), outer(60), outer(120)];
        fill(fill_n);
        let copied = copy live;
        0x0::test_utils::force_gc();
        scribble(scribble_n);
        let again = copy live;
        poke(&mut copied);
        (digest(&live), digest(&copied), digest(&again))
    }
}

// RUN: execute 0x42::nested_map_elem_copy_gc::copy_only --args 1316 --heap-size 32768
// CHECK: results: 785666986, 242249372
// CHECK-GC-COUNT: 0

// RUN: execute 0x42::nested_map_elem_copy_gc::copy_only --args 1317 --heap-size 32768
// CHECK: results: 785666986, 242249372
// CHECK-GC-COUNT: 1

// RUN: execute 0x42::nested_map_elem_copy_gc::copy_gc --args 1317, 1100 --heap-size 32768
// CHECK: results: 785666986, 242249372, 785666986
// CHECK-GC-COUNT: 3

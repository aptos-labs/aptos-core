// `Outer` values (two `Inner` structs of three vectors each) are copied out through references
// to vector elements and a struct field, one reference held across garbage collection. Checks
// that mutating the copies leaves every original unchanged.

// RUN: publish
module 0x42::nested_map_ref_read_gc {
    use std::vector;

    struct Inner has copy, drop, store { a: vector<u8>, b: vector<u8>, c: vector<u8> }

    struct Outer has copy, drop, store { left: Inner, right: Inner }

    struct Wrap has drop { tag: u64, outer: Outer }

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

    fun digest(outer: &Outer): u64 {
        fold_inner(fold_inner(0, &outer.left), &outer.right)
    }

    fun poke(outer: &mut Outer) {
        *vector::borrow_mut(&mut outer.left.a, 0) = 200;
        *vector::borrow_mut(&mut outer.left.b, 0) = 201;
        *vector::borrow_mut(&mut outer.left.c, 0) = 202;
        *vector::borrow_mut(&mut outer.right.a, 0) = 203;
        *vector::borrow_mut(&mut outer.right.b, 0) = 204;
        *vector::borrow_mut(&mut outer.right.c, 0) = 205;
    }

    fun read(outer: &Outer): Outer {
        *outer
    }

    fun read_field(wrap: &Wrap): Outer {
        wrap.outer
    }

    public fun read_through_refs(
        seed: u8,
        fill_n: u64,
        scribble_n: u64,
    ): (u64, u64, u64, u64, u64, u64) {
        let outers = vector[outer(seed), outer(seed + 60)];
        let wrap = Wrap { tag: 9, outer: outer(seed + 120) };
        let early = read(vector::borrow(&outers, 0));
        let early_field = read_field(&wrap);
        let held = vector::borrow(&outers, 1);
        fill(fill_n);
        0x0::test_utils::force_gc();
        scribble(scribble_n);
        let late = read(held);
        poke(&mut early);
        poke(&mut early_field);
        poke(&mut late);
        (
            digest(vector::borrow(&outers, 0)),
            digest(vector::borrow(&outers, 1)),
            digest(&wrap.outer) + wrap.tag,
            digest(&early),
            digest(&early_field),
            digest(&late),
        )
    }
}

// RUN: execute 0x42::nested_map_ref_read_gc::read_through_refs --args 3, 1500, 1100 --heap-size 32768
// CHECK: results: 675104872, 394686983, 114269103, 298334870, 799373896, 548854383
// CHECK-GC-COUNT: 3

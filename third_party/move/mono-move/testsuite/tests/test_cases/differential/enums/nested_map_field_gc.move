// Two enum variants hold an `Outer` (two `Inner` structs of three vectors each): one after a
// `u64` field, the other after a `u256` field and before another vector. Checks that after
// garbage collection both VMs return the same digests of each variant's fields.

// RUN: publish
module 0x42::nested_map_field_gc {
    use std::vector;

    struct Inner has copy, drop, store { a: vector<u8>, b: vector<u8>, c: vector<u8> }

    struct Outer has copy, drop, store { left: Inner, right: Inner }

    enum Slot has copy, drop {
        Full { tag: u64, outer: Outer },
        Shifted { pad: u256, outer: Outer, extra: vector<u8> },
        Empty,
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

    fun weigh(slot: &Slot): u64 {
        match (slot) {
            Slot::Full { tag, outer } => *tag * 1000000007 + digest(outer),
            Slot::Shifted { pad, outer, extra } => {
                (*pad as u64) * 1000000007 + fold_bytes(digest(outer), extra)
            },
            Slot::Empty => 0,
        }
    }

    public fun hold_then_reuse(seed: u8, fill_n: u64, scribble_n: u64): (u64, u64) {
        let full = Slot::Full { tag: 7, outer: outer(seed) };
        let shifted = Slot::Shifted { pad: 9, outer: outer(seed + 50), extra: bytes(seed + 90, 6) };
        fill(fill_n);
        0x0::test_utils::force_gc();
        scribble(scribble_n);
        (weigh(&full), weigh(&shifted))
    }
}

// RUN: execute 0x42::nested_map_field_gc::hold_then_reuse --args 3, 1500, 1100 --heap-size 32768
// CHECK: results: 7512012614, 9286260471
// CHECK-GC-COUNT: 3

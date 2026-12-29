// An `Outer` event (two `Inner` structs of three vectors each) is emitted, garbage is
// collected, and the first read of the emitted events is mutated. Checks that a second read
// and the serialized event still hold the original vectors.

// RUN: publish
module 0x1::event {
    use std::vector;

    struct Inner has copy, drop, store { a: vector<u8>, b: vector<u8>, c: vector<u8> }

    struct Outer has copy, drop, store { left: Inner, right: Inner }

    native fun write_module_event_to_store<T: drop + store>(msg: T);
    native fun emitted_events<T: drop + store>(): vector<T>;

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

    fun emit(outer: Outer) {
        write_module_event_to_store(outer);
    }

    fun poke(outer: &mut Outer) {
        *vector::borrow_mut(&mut outer.left.a, 0) = 200;
        *vector::borrow_mut(&mut outer.left.b, 0) = 201;
        *vector::borrow_mut(&mut outer.left.c, 0) = 202;
        *vector::borrow_mut(&mut outer.right.a, 0) = 203;
        *vector::borrow_mut(&mut outer.right.b, 0) = 204;
        *vector::borrow_mut(&mut outer.right.c, 0) = 205;
    }

    public fun emit_live(seed: u8, fill_n: u64, scribble_n: u64): (u64, u64, u64) {
        emit(outer(seed));
        fill(fill_n);
        0x0::test_utils::force_gc();
        scribble(scribble_n);
        let events = emitted_events<Outer>();
        poke(vector::borrow_mut(&mut events, 0));
        let again = emitted_events<Outer>();
        (vector::length(&again), digest(vector::borrow(&events, 0)), digest(vector::borrow(&again, 0)))
    }
}

// RUN: execute 0x1::event::emit_live --args 3, 1500, 1100 --heap-size 32768
// CHECK: results: 1, 298334870, 675104872 | events: module 0x1::event::Outer 0x03030405040d0e0f10051718191a1b03212223042b2c2d2e053536373839
// CHECK-GC-COUNT: 3

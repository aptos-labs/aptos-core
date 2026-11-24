// The harness prints one module, runs it under `layout=3,skip=slot-reuse`,
// then prints a second module. The second micro-op listing must have the
// same instructions and descriptor IDs regardless of the intervening step's
// perturbations or the `MONO_PERTURB` default.

// RUN: publish --print(micro-ops)
module 0x42::printed_first {
    use std::vector;

    struct Item has copy, drop {
        id: u64,
        tags: vector<u8>,
    }

    public fun count(n: u64): u64 {
        let items = vector::empty<Item>();
        let i = 0;
        while (i < n) {
            vector::push_back(&mut items, Item { id: i, tags: vector[1, 2] });
            i = i + 1;
        };
        vector::length(&items)
    }

    public fun words(n: u64): u64 {
        let rows = vector::empty<vector<u64>>();
        let i = 0;
        while (i < n) {
            vector::push_back(&mut rows, vector[i, i + 1]);
            i = i + 1;
        };
        vector::length(&rows)
    }
}

// RUN: execute 0x42::printed_first::words --args 5 --perturb layout=3,skip=slot-reuse
// CHECK: results: 5

// RUN: publish --print(micro-ops)
module 0x42::printed_second {
    use std::vector;

    enum Shape has copy, drop {
        Dot,
        Line { points: vector<u64> },
    }

    public fun lines(n: u64): u64 {
        let shapes = vector::empty<Shape>();
        let i = 0;
        while (i < n) {
            if (i % 2 == 0) vector::push_back(&mut shapes, Shape::Dot)
            else vector::push_back(&mut shapes, Shape::Line { points: vector[i] });
            i = i + 1;
        };
        vector::length(&shapes)
    }
}

// RUN: execute 0x42::printed_second::lines --args 4
// CHECK: results: 4

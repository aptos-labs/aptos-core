// `vector::move_range` can leave dead slots in the source and force the
// destination to grow. These cases move integers, padded structs, and byte
// vectors, both directly and through `insert`, `remove`, `append`, and `trim`.
// The remaining elements and the moved range must retain their values when
// `heap-dead` poisons the vacated storage. The same checks also run with heap
// poisoning, forced GC, or frame poisoning enabled.

// RUN: publish
module 0x45::heap_dead_move_range {
    use std::bcs;
    use std::hash;
    use std::vector;

    // Padding after `small` (before `wide`).
    struct Cell has copy, drop, store {
        small: u16,
        wide: u128,
    }

    fun cell(seed: u64): Cell {
        Cell { small: ((seed % 65536) as u16), wide: (seed as u128) * 1000003 }
    }

    fun cells(first: u64, count: u64): vector<Cell> {
        let out = vector::empty<Cell>();
        let index = 0;
        while (index < count) {
            vector::push_back(&mut out, cell(first + index));
            index = index + 1;
        };
        out
    }

    public fun move_cells(count: u64): u64 {
        let source = cells(0, count);
        let target = cells(1000, 2);
        vector::move_range(&mut source, 1, count / 2, &mut target, 1);
        assert!(vector::length(&source) == count - count / 2, 1);
        let expected_target = vector[cell(1000)];
        vector::append(&mut expected_target, cells(1, count / 2));
        vector::push_back(&mut expected_target, cell(1001));
        assert!(target == expected_target, 2);
        let source_length = vector::length(&source);
        vector::move_range(&mut target, 0, 3, &mut source, source_length);
        vector::pop_back(&mut source);
        vector::push_back(&mut source, cell(77));
        let digest = hash::sha3_256(bcs::to_bytes(&source));
        vector::length(&source) * 1000 + vector::length(&target) * 10
            + (*vector::borrow(&digest, 0) as u64)
    }

    public fun work_list(rounds: u64): vector<u8> {
        let list = vector::empty<vector<u8>>();
        let round = 0;
        while (round < rounds) {
            let position = if (vector::is_empty(&list)) 0 else round % vector::length(&list);
            vector::insert(&mut list, position, vector[((round % 256) as u8)]);
            if (round % 3 == 2) {
                let removed = vector::remove(&mut list, position / 2);
                vector::push_back(&mut removed, 9);
                vector::append(&mut list, vector[removed, vector[1, 2, 3]]);
            };
            if (vector::length(&list) > 6) {
                let tail = vector::trim(&mut list, 4);
                let tail_length = vector::length(&tail);
                vector::push_back(vector::borrow_mut(&mut list, 0), (tail_length as u8));
            };
            round = round + 1;
        };
        0x0::test_utils::force_gc();
        bcs::to_bytes(&list)
    }

    public fun split_and_join(count: u64): u64 {
        let original = vector::empty<u64>();
        let index = 0;
        while (index < count) {
            vector::push_back(&mut original, index * index + 3);
            index = index + 1;
        };
        let rest = original;
        let chunks = vector::empty<vector<u64>>();
        while (vector::length(&rest) > 5) {
            let length = vector::length(&rest);
            let chunk = vector::trim(&mut rest, length - 5);
            vector::push_back(&mut chunks, chunk);
        };
        let joined = rest;
        while (!vector::is_empty(&chunks)) {
            vector::append(&mut joined, vector::pop_back(&mut chunks));
        };
        assert!(joined == original, 1);
        assert!(bcs::to_bytes(&joined) == bcs::to_bytes(&original), 2);
        vector::length(&joined) + (*vector::borrow(&hash::sha2_256(bcs::to_bytes(&joined)), 0) as u64)
    }
}

// RUN: execute 0x45::heap_dead_move_range::move_cells --args 12
// CHECK: results: 9156
// RUN: execute 0x45::heap_dead_move_range::move_cells --args 12 --perturb heap-dead
// CHECK: results: 9156
// RUN: execute 0x45::heap_dead_move_range::move_cells --args 12 --perturb heap,heap-dead
// CHECK: results: 9156
// RUN: execute 0x45::heap_dead_move_range::move_cells --args 12 --perturb gc,heap-dead
// CHECK: results: 9156
// RUN: execute 0x45::heap_dead_move_range::move_cells --args 12 --perturb poison,heap=5,heap-dead
// CHECK: results: 9156

// RUN: execute 0x45::heap_dead_move_range::work_list --args 20
// CHECK: results: 0x06030c040401100112030104040113010f
// RUN: execute 0x45::heap_dead_move_range::work_list --args 20 --perturb heap-dead
// CHECK: results: 0x06030c040401100112030104040113010f
// RUN: execute 0x45::heap_dead_move_range::work_list --args 20 --perturb heap,heap-dead
// CHECK: results: 0x06030c040401100112030104040113010f
// RUN: execute 0x45::heap_dead_move_range::work_list --args 20 --perturb gc,heap-dead
// CHECK: results: 0x06030c040401100112030104040113010f
// RUN: execute 0x45::heap_dead_move_range::work_list --args 20 --perturb poison,heap=5,heap-dead
// CHECK: results: 0x06030c040401100112030104040113010f

// RUN: execute 0x45::heap_dead_move_range::split_and_join --args 23
// CHECK: results: 212
// RUN: execute 0x45::heap_dead_move_range::split_and_join --args 23 --perturb heap-dead
// CHECK: results: 212
// RUN: execute 0x45::heap_dead_move_range::split_and_join --args 23 --perturb heap,heap-dead
// CHECK: results: 212
// RUN: execute 0x45::heap_dead_move_range::split_and_join --args 23 --perturb gc,heap-dead
// CHECK: results: 212
// RUN: execute 0x45::heap_dead_move_range::split_and_join --args 23 --perturb poison,heap=5,heap-dead
// CHECK: results: 212

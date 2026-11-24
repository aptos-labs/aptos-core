// Pushing, popping, and removing elements from stacks and queues leaves
// unused slots and can replace a vector's buffer. The tests read through
// references taken after these changes and compare rebuilt and shrunken
// vectors for equality, serialized bytes, and hashes. None of these results
// may depend on bytes poisoned by `heap-dead`, including when combined
// with heap poisoning, forced GC, or frame poisoning.

// RUN: publish
module 0x44::heap_dead_stacks {
    use std::bcs;
    use std::hash;
    use std::vector;

    // Padding after `tag` (before `depth`) and after `open`.
    struct Frame has copy, drop, store {
        tag: u8,
        depth: u64,
        open: bool,
    }

    fun frame(seed: u64): Frame {
        Frame { tag: ((seed % 256) as u8), depth: seed * 7 + 1, open: seed % 2 == 0 }
    }

    public fun integer_stack(rounds: u64): vector<u8> {
        let stack = vector::empty<u64>();
        let popped = 0;
        let round = 0;
        while (round < rounds) {
            let pushes = round % 5 + 1;
            let index = 0;
            while (index < pushes) {
                vector::push_back(&mut stack, round * 100 + index);
                index = index + 1;
            };
            let pops = round % 4;
            while (pops > 0 && !vector::is_empty(&stack)) {
                popped = popped + vector::pop_back(&mut stack);
                pops = pops - 1;
            };
            round = round + 1;
        };
        let out = bcs::to_bytes(&stack);
        vector::append(&mut out, bcs::to_bytes(&popped));
        out
    }

    public fun struct_queue(rounds: u64): u64 {
        let queue = vector::empty<Frame>();
        let taken = 0;
        let round = 0;
        while (round < rounds) {
            vector::push_back(&mut queue, frame(round));
            vector::push_back(&mut queue, frame(round + 1000));
            if (round % 3 != 0) {
                let front = vector::remove(&mut queue, 0);
                taken = taken + front.depth + (front.tag as u64);
            };
            round = round + 1;
        };
        let rebuilt = vector::empty<Frame>();
        let position = 0;
        while (position < vector::length(&queue)) {
            vector::push_back(&mut rebuilt, *vector::borrow(&queue, position));
            position = position + 1;
        };
        assert!(rebuilt == queue, 1);
        let digest = hash::sha3_256(bcs::to_bytes(&queue));
        taken + vector::length(&queue) * 1000 + (*vector::borrow(&digest, 0) as u64)
    }

    public fun nested_stack(rounds: u64): vector<u8> {
        let stack = vector::empty<vector<u8>>();
        let round = 0;
        while (round < rounds) {
            vector::push_back(&mut stack, vector[((round % 256) as u8)]);
            if (round % 4 == 3) {
                let dropped = vector::pop_back(&mut stack);
                vector::push_back(&mut dropped, 0);
            };
            let length = vector::length(&stack);
            let top = vector::borrow_mut(&mut stack, length - 1);
            vector::push_back(top, ((round * 3 % 256) as u8));
            let bottom = vector::borrow_mut(&mut stack, 0);
            vector::push_back(bottom, ((round % 251) as u8));
            round = round + 1;
        };
        0x0::test_utils::force_gc();
        while (vector::length(&stack) > rounds / 2) {
            vector::pop_back(&mut stack);
        };
        bcs::to_bytes(&stack)
    }

    public fun references_after_changes(count: u64): u64 {
        let values = vector::empty<u64>();
        let index = 0;
        while (index < count) {
            vector::push_back(&mut values, index);
            index = index + 1;
        };
        vector::pop_back(&mut values);
        vector::pop_back(&mut values);
        let last = vector::borrow_mut(&mut values, count - 3);
        *last = *last + 1000;
        while (index < count * 3) {
            vector::push_back(&mut values, index);
            index = index + 1;
        };
        let middle = vector::borrow_mut(&mut values, count);
        *middle = *middle * 2;
        let acc = *vector::borrow(&values, count - 3) + *vector::borrow(&values, count);
        acc * 1000 + vector::length(&values)
    }

    public fun shrunk_equals_built(count: u64): u64 {
        let built = vector::empty<Frame>();
        let shrunk = vector::empty<Frame>();
        let built_rows = vector::empty<vector<u8>>();
        let shrunk_rows = vector::empty<vector<u8>>();
        let index = 0;
        while (index < count * 2) {
            if (index < count) {
                vector::push_back(&mut built, frame(index));
                vector::push_back(&mut built_rows, vector[((index % 256) as u8), 1]);
            };
            vector::push_back(&mut shrunk, frame(index));
            vector::push_back(&mut shrunk_rows, vector[((index % 256) as u8), 1]);
            index = index + 1;
        };
        while (vector::length(&shrunk) > count) {
            vector::pop_back(&mut shrunk);
            vector::pop_back(&mut shrunk_rows);
        };
        assert!(built == shrunk, 1);
        assert!(built_rows == shrunk_rows, 2);
        assert!(bcs::to_bytes(&built) == bcs::to_bytes(&shrunk), 3);
        let digest = hash::sha2_256(bcs::to_bytes(&shrunk_rows));
        assert!(digest == hash::sha2_256(bcs::to_bytes(&built_rows)), 4);
        vector::length(&shrunk) * 1000 + (*vector::borrow(&digest, 1) as u64)
    }
}

// RUN: execute 0x44::heap_dead_stacks::integer_stack --args 30
// CHECK: results: 0x2f00000000000000006400000000000000c8000000000000002c0100000000000090010000000000009101000000000000920100000000000093010000000000009401000000000000200300000000000021030000000000002203000000000000230300000000000084030000000000008503000000000000b004000000000000b104000000000000b204000000000000140500000000000015050000000000001605000000000000780500000000000040060000000000004106000000000000a406000000000000a506000000000000080700000000000009070000000000006c070000000000006d07000000000000d00700000000000034080000000000009808000000000000fc0800000000000060090000000000006109000000000000620900000000000063090000000000006409000000000000f00a000000000000f10a000000000000f20a000000000000f30a000000000000540b000000000000550b000000000000560b000000000000570b000000000000cff4000000000000
// RUN: execute 0x44::heap_dead_stacks::integer_stack --args 30 --perturb heap-dead
// CHECK: results: 0x2f00000000000000006400000000000000c8000000000000002c0100000000000090010000000000009101000000000000920100000000000093010000000000009401000000000000200300000000000021030000000000002203000000000000230300000000000084030000000000008503000000000000b004000000000000b104000000000000b204000000000000140500000000000015050000000000001605000000000000780500000000000040060000000000004106000000000000a406000000000000a506000000000000080700000000000009070000000000006c070000000000006d07000000000000d00700000000000034080000000000009808000000000000fc0800000000000060090000000000006109000000000000620900000000000063090000000000006409000000000000f00a000000000000f10a000000000000f20a000000000000f30a000000000000540b000000000000550b000000000000560b000000000000570b000000000000cff4000000000000
// RUN: execute 0x44::heap_dead_stacks::integer_stack --args 30 --perturb heap,heap-dead
// CHECK: results: 0x2f00000000000000006400000000000000c8000000000000002c0100000000000090010000000000009101000000000000920100000000000093010000000000009401000000000000200300000000000021030000000000002203000000000000230300000000000084030000000000008503000000000000b004000000000000b104000000000000b204000000000000140500000000000015050000000000001605000000000000780500000000000040060000000000004106000000000000a406000000000000a506000000000000080700000000000009070000000000006c070000000000006d07000000000000d00700000000000034080000000000009808000000000000fc0800000000000060090000000000006109000000000000620900000000000063090000000000006409000000000000f00a000000000000f10a000000000000f20a000000000000f30a000000000000540b000000000000550b000000000000560b000000000000570b000000000000cff4000000000000
// RUN: execute 0x44::heap_dead_stacks::integer_stack --args 30 --perturb gc,heap-dead
// CHECK: results: 0x2f00000000000000006400000000000000c8000000000000002c0100000000000090010000000000009101000000000000920100000000000093010000000000009401000000000000200300000000000021030000000000002203000000000000230300000000000084030000000000008503000000000000b004000000000000b104000000000000b204000000000000140500000000000015050000000000001605000000000000780500000000000040060000000000004106000000000000a406000000000000a506000000000000080700000000000009070000000000006c070000000000006d07000000000000d00700000000000034080000000000009808000000000000fc0800000000000060090000000000006109000000000000620900000000000063090000000000006409000000000000f00a000000000000f10a000000000000f20a000000000000f30a000000000000540b000000000000550b000000000000560b000000000000570b000000000000cff4000000000000
// RUN: execute 0x44::heap_dead_stacks::integer_stack --args 30 --perturb poison,heap=5,heap-dead
// CHECK: results: 0x2f00000000000000006400000000000000c8000000000000002c0100000000000090010000000000009101000000000000920100000000000093010000000000009401000000000000200300000000000021030000000000002203000000000000230300000000000084030000000000008503000000000000b004000000000000b104000000000000b204000000000000140500000000000015050000000000001605000000000000780500000000000040060000000000004106000000000000a406000000000000a506000000000000080700000000000009070000000000006c070000000000006d07000000000000d00700000000000034080000000000009808000000000000fc0800000000000060090000000000006109000000000000620900000000000063090000000000006409000000000000f00a000000000000f10a000000000000f20a000000000000f30a000000000000540b000000000000550b000000000000560b000000000000570b000000000000cff4000000000000

// RUN: execute 0x44::heap_dead_stacks::struct_queue --args 25
// CHECK: results: 92379
// RUN: execute 0x44::heap_dead_stacks::struct_queue --args 25 --perturb heap-dead
// CHECK: results: 92379
// RUN: execute 0x44::heap_dead_stacks::struct_queue --args 25 --perturb heap,heap-dead
// CHECK: results: 92379
// RUN: execute 0x44::heap_dead_stacks::struct_queue --args 25 --perturb gc,heap-dead
// CHECK: results: 92379
// RUN: execute 0x44::heap_dead_stacks::struct_queue --args 25 --perturb poison,heap=5,heap-dead
// CHECK: results: 92379

// RUN: execute 0x44::heap_dead_stacks::nested_stack --args 16
// CHECK: results: 0x08120000000102030405060708090a0b0c0d0e0f0201030302060902040c02050f0306121502081802091b
// RUN: execute 0x44::heap_dead_stacks::nested_stack --args 16 --perturb heap-dead
// CHECK: results: 0x08120000000102030405060708090a0b0c0d0e0f0201030302060902040c02050f0306121502081802091b
// RUN: execute 0x44::heap_dead_stacks::nested_stack --args 16 --perturb heap,heap-dead
// CHECK: results: 0x08120000000102030405060708090a0b0c0d0e0f0201030302060902040c02050f0306121502081802091b
// RUN: execute 0x44::heap_dead_stacks::nested_stack --args 16 --perturb gc,heap-dead
// CHECK: results: 0x08120000000102030405060708090a0b0c0d0e0f0201030302060902040c02050f0306121502081802091b
// RUN: execute 0x44::heap_dead_stacks::nested_stack --args 16 --perturb poison,heap=5,heap-dead
// CHECK: results: 0x08120000000102030405060708090a0b0c0d0e0f0201030302060902040c02050f0306121502081802091b

// RUN: execute 0x44::heap_dead_stacks::references_after_changes --args 10
// CHECK: results: 1031028
// RUN: execute 0x44::heap_dead_stacks::references_after_changes --args 10 --perturb heap-dead
// CHECK: results: 1031028
// RUN: execute 0x44::heap_dead_stacks::references_after_changes --args 10 --perturb heap,heap-dead
// CHECK: results: 1031028
// RUN: execute 0x44::heap_dead_stacks::references_after_changes --args 10 --perturb gc,heap-dead
// CHECK: results: 1031028
// RUN: execute 0x44::heap_dead_stacks::references_after_changes --args 10 --perturb poison,heap=5,heap-dead
// CHECK: results: 1031028

// RUN: execute 0x44::heap_dead_stacks::shrunk_equals_built --args 9
// CHECK: results: 9254
// RUN: execute 0x44::heap_dead_stacks::shrunk_equals_built --args 9 --perturb heap-dead
// CHECK: results: 9254
// RUN: execute 0x44::heap_dead_stacks::shrunk_equals_built --args 9 --perturb heap,heap-dead
// CHECK: results: 9254
// RUN: execute 0x44::heap_dead_stacks::shrunk_equals_built --args 9 --perturb gc,heap-dead
// CHECK: results: 9254
// RUN: execute 0x44::heap_dead_stacks::shrunk_equals_built --args 9 --perturb poison,heap=5,heap-dead
// CHECK: results: 9254

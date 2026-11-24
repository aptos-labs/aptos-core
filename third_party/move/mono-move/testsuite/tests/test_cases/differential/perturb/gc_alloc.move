// Nested vectors, structs, enums, closures, and resources keep heap values
// reachable while temporary allocations become garbage. Deep copies and
// collections must preserve the values each function returns. The steps
// check those results with frame poisoning and forced GC, using the default
// heap and a 4096-byte heap.

// RUN: publish
module 0x42::gc_alloc {
    use std::string::{Self, String};
    use std::vector;

    struct Record has copy, drop, store {
        id: u64,
        tags: vector<u8>,
        name: String,
        wide: u128,
    }

    enum Shape has copy, drop {
        Empty,
        Line { points: vector<u64> },
        Named { record: Record, scale: u8 },
    }

    struct Store has key {
        records: vector<Record>,
        total: u64,
    }

    fun record(id: u64): Record {
        let tags = vector::empty<u8>();
        let index = 0;
        while (index < id % 7) {
            vector::push_back(&mut tags, ((id + index) % 256) as u8);
            index = index + 1;
        };
        let name = string::utf8(b"rec-");
        if (id % 2 == 0) string::append_utf8(&mut name, b"even") else string::append_utf8(&mut name, b"odd");
        Record { id, tags, name, wide: (id as u128) << 72 }
    }

    fun weight(record: &Record): u64 {
        let acc = record.id + string::length(&record.name) + ((record.wide >> 72) as u64);
        let index = 0;
        let len = vector::length(&record.tags);
        while (index < len) {
            acc = acc + (*vector::borrow(&record.tags, index) as u64);
            index = index + 1;
        };
        acc
    }

    public fun nested_vectors(count: u64): u64 {
        let outer = vector::empty<vector<u64>>();
        let outer_index = 0;
        while (outer_index < count) {
            let inner = vector::empty<u64>();
            let inner_index = 0;
            while (inner_index < outer_index % 9) {
                vector::push_back(&mut inner, outer_index * inner_index);
                inner_index = inner_index + 1;
            };
            vector::push_back(&mut outer, inner);
            if (outer_index % 3 == 2) {
                let copy_of_first = *vector::borrow(&outer, 0);
                vector::push_back(&mut copy_of_first, outer_index);
                *vector::borrow_mut(&mut outer, 0) = copy_of_first;
                let middle = vector::length(&outer) / 2;
                vector::swap_remove(&mut outer, middle);
            };
            outer_index = outer_index + 1;
        };
        let acc = 0;
        let row = 0;
        while (row < vector::length(&outer)) {
            let inner = vector::borrow(&outer, row);
            let column = 0;
            while (column < vector::length(inner)) {
                acc = acc + *vector::borrow(inner, column) * (row + 1);
                column = column + 1;
            };
            row = row + 1;
        };
        acc + vector::length(&outer)
    }

    public fun records_and_shapes(count: u64): u64 {
        let window = vector::empty<Record>();
        let shapes = vector::empty<Shape>();
        let acc = 0;
        let index = 0;
        while (index < count) {
            let current = record(index);
            let duplicate = current;
            vector::push_back(&mut window, current);
            if (vector::length(&window) > 8) {
                vector::remove(&mut window, 0);
            };
            let shape = if (index % 3 == 0) {
                Shape::Empty
            } else if (index % 3 == 1) {
                Shape::Line { points: vector[index, index + 1, index + 2] }
            } else {
                Shape::Named { record: duplicate, scale: (index % 5) as u8 }
            };
            let again = shape;
            if (again == shape) acc = acc + 1;
            vector::push_back(&mut shapes, shape);
            if (vector::length(&shapes) > 5) {
                vector::pop_back(&mut shapes);
            };
            index = index + 1;
        };
        let position = 0;
        while (position < vector::length(&window)) {
            acc = acc + weight(vector::borrow(&window, position));
            position = position + 1;
        };
        let shape_index = 0;
        while (shape_index < vector::length(&shapes)) {
            acc = acc + match (vector::borrow(&shapes, shape_index)) {
                Shape::Empty => 1,
                Shape::Line { points } => vector::length(points) + *vector::borrow(points, 0),
                Shape::Named { record, scale } => weight(record) * (*scale as u64),
            };
            shape_index = shape_index + 1;
        };
        acc
    }

    public fun closures(count: u64): u64 {
        let funcs = vector::empty<|u64| u64 has drop>();
        let index = 0;
        while (index < count) {
            let current = record(index);
            let points = vector[index, index * 2];
            vector::push_back(
                &mut funcs,
                |input| input + weight(&current) + vector::length(&points)
            );
            index = index + 1;
        };
        let acc = 0;
        while (!vector::is_empty(&funcs)) {
            let func = vector::pop_back(&mut funcs);
            acc = acc + func(acc % 13);
        };
        acc
    }

    public fun globals(account: signer, addr: address, count: u64): u64 {
        move_to(&account, Store { records: vector::empty(), total: 0 });
        let index = 0;
        while (index < count) {
            let junk = record(index + 100);
            let store = borrow_global_mut<Store>(addr);
            vector::push_back(&mut store.records, record(index));
            store.total = store.total + weight(&junk);
            index = index + 1;
        };
        let store = borrow_global<Store>(addr);
        let acc = store.total;
        let position = 0;
        while (position < vector::length(&store.records)) {
            acc = acc + weight(vector::borrow(&store.records, position));
            position = position + 1;
        };
        acc
    }

    // The test's 40 elements fit in the default heap. Without forced GC on
    // allocation, the explicit `force_gc` accounts for the one expected collection.
    public fun one_collection(count: u64): u64 {
        let numbers = vector::empty<u64>();
        let index = 0;
        while (index < count) {
            vector::push_back(&mut numbers, index);
            index = index + 1;
        };
        0x0::test_utils::force_gc();
        let acc = 0;
        while (!vector::is_empty(&numbers)) {
            acc = acc + vector::pop_back(&mut numbers);
        };
        acc
    }
}

// RUN: execute 0x42::gc_alloc::nested_vectors --args 60
// CHECK: results: 299511
// RUN: execute 0x42::gc_alloc::nested_vectors --args 60 --perturb gc
// CHECK: results: 299511
// RUN: execute 0x42::gc_alloc::nested_vectors --args 60 --perturb poison
// CHECK: results: 299511
// RUN: execute 0x42::gc_alloc::nested_vectors --args 60 --perturb poison=11
// CHECK: results: 299511
// RUN: execute 0x42::gc_alloc::nested_vectors --args 60 --perturb poison,gc
// CHECK: results: 299511
// RUN: execute 0x42::gc_alloc::nested_vectors --args 60 --heap-size 4096
// CHECK: results: 299511
// RUN: execute 0x42::gc_alloc::nested_vectors --args 60 --heap-size 4096 --perturb gc
// CHECK: results: 299511
// RUN: execute 0x42::gc_alloc::nested_vectors --args 60 --heap-size 4096 --perturb poison,gc
// CHECK: results: 299511

// RUN: execute 0x42::gc_alloc::records_and_shapes --args 50
// CHECK: results: 1893
// RUN: execute 0x42::gc_alloc::records_and_shapes --args 50 --perturb gc
// CHECK: results: 1893
// RUN: execute 0x42::gc_alloc::records_and_shapes --args 50 --perturb poison
// CHECK: results: 1893
// RUN: execute 0x42::gc_alloc::records_and_shapes --args 50 --perturb poison=11
// CHECK: results: 1893
// RUN: execute 0x42::gc_alloc::records_and_shapes --args 50 --perturb poison,gc
// CHECK: results: 1893
// RUN: execute 0x42::gc_alloc::records_and_shapes --args 50 --heap-size 4096
// CHECK: results: 1893
// RUN: execute 0x42::gc_alloc::records_and_shapes --args 50 --heap-size 4096 --perturb gc
// CHECK: results: 1893
// RUN: execute 0x42::gc_alloc::records_and_shapes --args 50 --heap-size 4096 --perturb poison,gc
// CHECK: results: 1893

// RUN: execute 0x42::gc_alloc::closures --args 20
// CHECK: results: 1380
// RUN: execute 0x42::gc_alloc::closures --args 20 --perturb gc
// CHECK: results: 1380
// RUN: execute 0x42::gc_alloc::closures --args 20 --perturb poison
// CHECK: results: 1380
// RUN: execute 0x42::gc_alloc::closures --args 20 --perturb poison=11
// CHECK: results: 1380
// RUN: execute 0x42::gc_alloc::closures --args 20 --perturb poison,gc
// CHECK: results: 1380
// RUN: execute 0x42::gc_alloc::closures --args 20 --heap-size 4096
// CHECK: results: 1380
// RUN: execute 0x42::gc_alloc::closures --args 20 --heap-size 4096 --perturb gc
// CHECK: results: 1380
// RUN: execute 0x42::gc_alloc::closures --args 20 --heap-size 4096 --perturb poison,gc
// CHECK: results: 1380

// RUN: execute 0x42::gc_alloc::globals --args 0x42, 0x42, 30
// CHECK: results: 19898
// RUN: execute 0x42::gc_alloc::globals --args 0x42, 0x42, 30 --perturb gc
// CHECK: results: 19898
// RUN: execute 0x42::gc_alloc::globals --args 0x42, 0x42, 30 --perturb poison
// CHECK: results: 19898
// RUN: execute 0x42::gc_alloc::globals --args 0x42, 0x42, 30 --perturb poison=11
// CHECK: results: 19898
// RUN: execute 0x42::gc_alloc::globals --args 0x42, 0x42, 30 --perturb poison,gc
// CHECK: results: 19898
// RUN: execute 0x42::gc_alloc::globals --args 0x42, 0x42, 30 --heap-size 4096
// CHECK: results: 19898
// RUN: execute 0x42::gc_alloc::globals --args 0x42, 0x42, 30 --heap-size 4096 --perturb gc
// CHECK: results: 19898
// RUN: execute 0x42::gc_alloc::globals --args 0x42, 0x42, 30 --heap-size 4096 --perturb poison,gc
// CHECK: results: 19898

// Under `gc`, which collects before every allocation, the collection count is
// not checked.
// RUN: execute 0x42::gc_alloc::one_collection --args 40
// CHECK: results: 780
// CHECK-GC-COUNT: 1
// RUN: execute 0x42::gc_alloc::one_collection --args 40 --perturb poison
// CHECK: results: 780
// CHECK-GC-COUNT: 1
// RUN: execute 0x42::gc_alloc::one_collection --args 40 --perturb gc
// CHECK: results: 780
// CHECK-GC-COUNT: 1
// RUN: execute 0x42::gc_alloc::one_collection --args 40 --perturb poison,gc
// CHECK: results: 780
// CHECK-GC-COUNT: 1

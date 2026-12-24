// Growing and shrinking vectors leaves unused capacity. Padded structs and
// enums can also have unused bytes within an element. Neither kind of byte
// should affect vector equality, BCS serialization, or hashes.
//
// The cases include nested growth, pops, removals, and range moves. They
// check results with two heap poison seeds and with frame poisoning or forced GC.

// RUN: publish
module 0x43::heap_vectors {
    use std::bcs;
    use std::hash;
    use std::vector;

    // Padding after `key` (before `value`) and after `mark`.
    struct Entry has copy, drop, store {
        key: u8,
        value: u64,
        mark: bool,
    }

    enum Item has copy, drop, store {
        Small { byte: u8 },
        Large { entry: Entry, extra: u128 },
        List { values: vector<u16> },
    }

    fun entry(seed: u64): Entry {
        Entry { key: ((seed % 256) as u8), value: seed * 1009, mark: seed % 3 == 0 }
    }

    fun item(seed: u64): Item {
        let kind = seed % 3;
        if (kind == 0) {
            Item::Small { byte: ((seed % 256) as u8) }
        } else if (kind == 1) {
            Item::Large { entry: entry(seed), extra: (seed as u128) << 100 }
        } else {
            let values = vector::empty<u16>();
            let index = 0;
            while (index < seed % 5) {
                vector::push_back(&mut values, ((seed + index) % 65536 as u16));
                index = index + 1;
            };
            Item::List { values }
        }
    }

    fun digest_byte(bytes: vector<u8>): u64 {
        (*vector::borrow(&hash::sha2_256(bytes), 0) as u64)
    }

    public fun grow_and_shrink(count: u64): vector<u8> {
        let numbers = vector::empty<u64>();
        let index = 0;
        while (index < count) {
            vector::push_back(&mut numbers, index * index);
            index = index + 1;
        };
        while (vector::length(&numbers) > count / 2) {
            vector::pop_back(&mut numbers);
        };
        vector::remove(&mut numbers, 0);
        vector::swap_remove(&mut numbers, 1);
        vector::insert(&mut numbers, 2, 77);
        vector::reverse(&mut numbers);
        let rebuilt = vector::empty<u64>();
        let position = 0;
        while (position < vector::length(&numbers)) {
            vector::push_back(&mut rebuilt, *vector::borrow(&numbers, position));
            position = position + 1;
        };
        assert!(rebuilt == numbers, 1);
        vector::push_back(&mut rebuilt, 5);
        assert!(rebuilt != numbers, 2);
        bcs::to_bytes(&numbers)
    }

    public fun empty_and_padded(): u64 {
        let emptied = vector[entry(1), entry(2)];
        vector::pop_back(&mut emptied);
        vector::pop_back(&mut emptied);
        let never = vector::empty<Entry>();
        assert!(emptied == never, 1);
        assert!(bcs::to_bytes(&emptied) == bcs::to_bytes(&never), 2);
        let pushed = vector::empty<Entry>();
        vector::push_back(&mut pushed, entry(3));
        vector::push_back(&mut pushed, entry(4));
        vector::push_back(&mut pushed, entry(5));
        let literal = vector[entry(3), entry(4), entry(5)];
        assert!(pushed == literal, 3);
        vector::push_back(&mut emptied, entry(6));
        vector::length(&emptied) + digest_byte(bcs::to_bytes(&pushed))
            + digest_byte(bcs::to_bytes(&literal))
    }

    public fun nested(count: u64): vector<u8> {
        let items = vector::empty<Item>();
        let rows = vector::empty<vector<u8>>();
        let index = 0;
        while (index < count) {
            vector::push_back(&mut items, item(index));
            vector::push_back(&mut rows, vector::empty());
            let row_index = 0;
            while (row_index < vector::length(&rows)) {
                let row = vector::borrow_mut(&mut rows, row_index);
                vector::push_back(row, ((index + row_index) % 256 as u8));
                row_index = row_index + 1;
            };
            index = index + 1;
        };
        0x0::test_utils::force_gc();
        let item_copy = items;
        let rows_copy = rows;
        assert!(item_copy == items, 1);
        assert!(rows_copy == rows, 2);
        let position = 0;
        while (position < vector::length(&items)) {
            match (vector::borrow_mut(&mut items, position)) {
                Item::Small { byte } => *byte = *byte + 1,
                Item::Large { entry, extra: _ } => entry.value = entry.value + 1,
                Item::List { values } => vector::push_back(values, 9),
            };
            position = position + 1;
        };
        assert!(item_copy != items, 3);
        let out = bcs::to_bytes(&items);
        vector::append(&mut out, bcs::to_bytes(&rows));
        out
    }

    public fun moved_ranges(count: u64): u64 {
        let source = vector::empty<Entry>();
        let index = 0;
        while (index < count) {
            vector::push_back(&mut source, entry(index));
            index = index + 1;
        };
        let target = vector[entry(100)];
        vector::move_range(&mut source, 2, count / 2, &mut target, 1);
        vector::move_range(&mut source, 0, 1, &mut target, 0);
        let expected = vector[entry(0), entry(100)];
        let position = 2;
        while (position < 2 + count / 2) {
            vector::push_back(&mut expected, entry(position));
            position = position + 1;
        };
        assert!(target == expected, 1);
        vector::length(&source) * 10 + vector::length(&target)
            + digest_byte(bcs::to_bytes(&source)) + digest_byte(bcs::to_bytes(&target))
    }
}

// RUN: execute 0x43::heap_vectors::grow_and_shrink --args 40
// CHECK: results: 0x13440100000000000021010000000000000001000000000000e100000000000000c400000000000000a90000000000000090000000000000007900000000000000640000000000000051000000000000004000000000000000310000000000000024000000000000001900000000000000100000000000000009000000000000004d0000000000000069010000000000000100000000000000
// RUN: execute 0x43::heap_vectors::grow_and_shrink --args 40 --perturb heap
// CHECK: results: 0x13440100000000000021010000000000000001000000000000e100000000000000c400000000000000a90000000000000090000000000000007900000000000000640000000000000051000000000000004000000000000000310000000000000024000000000000001900000000000000100000000000000009000000000000004d0000000000000069010000000000000100000000000000
// RUN: execute 0x43::heap_vectors::grow_and_shrink --args 40 --perturb heap=31
// CHECK: results: 0x13440100000000000021010000000000000001000000000000e100000000000000c400000000000000a90000000000000090000000000000007900000000000000640000000000000051000000000000004000000000000000310000000000000024000000000000001900000000000000100000000000000009000000000000004d0000000000000069010000000000000100000000000000
// RUN: execute 0x43::heap_vectors::grow_and_shrink --args 40 --perturb poison,heap
// CHECK: results: 0x13440100000000000021010000000000000001000000000000e100000000000000c400000000000000a90000000000000090000000000000007900000000000000640000000000000051000000000000004000000000000000310000000000000024000000000000001900000000000000100000000000000009000000000000004d0000000000000069010000000000000100000000000000
// RUN: execute 0x43::heap_vectors::grow_and_shrink --args 40 --perturb gc,heap
// CHECK: results: 0x13440100000000000021010000000000000001000000000000e100000000000000c400000000000000a90000000000000090000000000000007900000000000000640000000000000051000000000000004000000000000000310000000000000024000000000000001900000000000000100000000000000009000000000000004d0000000000000069010000000000000100000000000000

// RUN: execute 0x43::heap_vectors::empty_and_padded
// CHECK: results: 249
// RUN: execute 0x43::heap_vectors::empty_and_padded --perturb heap
// CHECK: results: 249
// RUN: execute 0x43::heap_vectors::empty_and_padded --perturb heap=31
// CHECK: results: 249
// RUN: execute 0x43::heap_vectors::empty_and_padded --perturb poison,heap
// CHECK: results: 249
// RUN: execute 0x43::heap_vectors::empty_and_padded --perturb gc,heap
// CHECK: results: 249

// RUN: execute 0x43::heap_vectors::nested --args 14
// CHECK: results: 0x0e00010101f2030000000000000000000000000000000000000010000000020302000300090000040104c50f00000000000000000000000000000000000000400000000201090000070107981b00000000000000000000000000000000000000700000000204080009000a000900000a010a6b2700000000000000000000000000000000000000a000000002020b000900000d010d3e3300000000000000000000000000000000000000d00000000e0e000102030405060708090a0b0c0d0d02030405060708090a0b0c0d0e0c0405060708090a0b0c0d0e0f0b060708090a0b0c0d0e0f100a08090a0b0c0d0e0f1011090a0b0c0d0e0f101112080c0d0e0f10111213070e0f101112131406101112131415051213141516041415161703161718021819011a
// RUN: execute 0x43::heap_vectors::nested --args 14 --perturb heap
// CHECK: results: 0x0e00010101f2030000000000000000000000000000000000000010000000020302000300090000040104c50f00000000000000000000000000000000000000400000000201090000070107981b00000000000000000000000000000000000000700000000204080009000a000900000a010a6b2700000000000000000000000000000000000000a000000002020b000900000d010d3e3300000000000000000000000000000000000000d00000000e0e000102030405060708090a0b0c0d0d02030405060708090a0b0c0d0e0c0405060708090a0b0c0d0e0f0b060708090a0b0c0d0e0f100a08090a0b0c0d0e0f1011090a0b0c0d0e0f101112080c0d0e0f10111213070e0f101112131406101112131415051213141516041415161703161718021819011a
// RUN: execute 0x43::heap_vectors::nested --args 14 --perturb heap=31
// CHECK: results: 0x0e00010101f2030000000000000000000000000000000000000010000000020302000300090000040104c50f00000000000000000000000000000000000000400000000201090000070107981b00000000000000000000000000000000000000700000000204080009000a000900000a010a6b2700000000000000000000000000000000000000a000000002020b000900000d010d3e3300000000000000000000000000000000000000d00000000e0e000102030405060708090a0b0c0d0d02030405060708090a0b0c0d0e0c0405060708090a0b0c0d0e0f0b060708090a0b0c0d0e0f100a08090a0b0c0d0e0f1011090a0b0c0d0e0f101112080c0d0e0f10111213070e0f101112131406101112131415051213141516041415161703161718021819011a
// RUN: execute 0x43::heap_vectors::nested --args 14 --perturb poison,heap
// CHECK: results: 0x0e00010101f2030000000000000000000000000000000000000010000000020302000300090000040104c50f00000000000000000000000000000000000000400000000201090000070107981b00000000000000000000000000000000000000700000000204080009000a000900000a010a6b2700000000000000000000000000000000000000a000000002020b000900000d010d3e3300000000000000000000000000000000000000d00000000e0e000102030405060708090a0b0c0d0d02030405060708090a0b0c0d0e0c0405060708090a0b0c0d0e0f0b060708090a0b0c0d0e0f100a08090a0b0c0d0e0f1011090a0b0c0d0e0f101112080c0d0e0f10111213070e0f101112131406101112131415051213141516041415161703161718021819011a
// RUN: execute 0x43::heap_vectors::nested --args 14 --perturb gc,heap
// CHECK: results: 0x0e00010101f2030000000000000000000000000000000000000010000000020302000300090000040104c50f00000000000000000000000000000000000000400000000201090000070107981b00000000000000000000000000000000000000700000000204080009000a000900000a010a6b2700000000000000000000000000000000000000a000000002020b000900000d010d3e3300000000000000000000000000000000000000d00000000e0e000102030405060708090a0b0c0d0d02030405060708090a0b0c0d0e0c0405060708090a0b0c0d0e0f0b060708090a0b0c0d0e0f100a08090a0b0c0d0e0f1011090a0b0c0d0e0f101112080c0d0e0f10111213070e0f101112131406101112131415051213141516041415161703161718021819011a

// RUN: execute 0x43::heap_vectors::moved_ranges --args 12
// CHECK: results: 232
// RUN: execute 0x43::heap_vectors::moved_ranges --args 12 --perturb heap
// CHECK: results: 232
// RUN: execute 0x43::heap_vectors::moved_ranges --args 12 --perturb heap=31
// CHECK: results: 232
// RUN: execute 0x43::heap_vectors::moved_ranges --args 12 --perturb poison,heap
// CHECK: results: 232
// RUN: execute 0x43::heap_vectors::moved_ranges --args 12 --perturb gc,heap
// CHECK: results: 232

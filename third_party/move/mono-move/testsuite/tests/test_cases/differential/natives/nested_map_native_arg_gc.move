// A new `Outer` (two `Inner` structs of three vectors each) is added to a table just as the
// heap runs out, so the insertion collects garbage. Checks that removing it after more
// collections gives the same digest as a value that never went through a collection.

// RUN: publish
module 0x1::table {
    struct Table<phantom K: copy + drop, phantom V> has store {
        handle: address,
    }

    struct Box<V> has key, drop, store {
        val: V,
    }

    public fun make<K: copy + drop, V: store>(): Table<K, V> {
        Table { handle: new_table_handle<K, V>() }
    }

    public fun wrap<V>(val: V): Box<V> {
        Box { val }
    }

    public fun unwrap<V>(boxed: Box<V>): V {
        let Box { val } = boxed;
        val
    }

    public fun remove<K: copy + drop, V>(table: &mut Table<K, V>, key: K): V {
        let Box { val } = remove_box<K, V, Box<V>>(table, key);
        val
    }

    public fun destroy<K: copy + drop, V>(table: Table<K, V>) {
        destroy_empty_box<K, V, Box<V>>(&table);
        drop_unchecked_box<K, V, Box<V>>(table)
    }

    native fun new_table_handle<K, V>(): address;
    public native fun add_box<K: copy + drop, V, B>(table: &mut Table<K, V>, key: K, val: Box<V>);
    native fun remove_box<K: copy + drop, V, B>(table: &mut Table<K, V>, key: K): Box<V>;
    native fun destroy_empty_box<K: copy + drop, V, B>(table: &Table<K, V>);
    native fun drop_unchecked_box<K: copy + drop, V, B>(table: Table<K, V>);
}
module 0x42::nested_map_native_arg_gc {
    use std::vector;
    use 0x1::table;

    struct Inner has copy, drop, store { a: vector<u8>, b: vector<u8>, c: vector<u8> }

    struct Outer has copy, drop, store { left: Inner, right: Inner }

    fun churn(rounds: u64) {
        let counter = 0;
        while (counter < rounds) {
            let junk = vector[counter, counter, counter, counter];
            counter = counter + junk.length();
        };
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

    public fun pack_fill(seed: u8, rounds: u64): u64 {
        let map = table::make<u64, Outer>();
        churn(rounds);
        let boxed = table::wrap(outer(seed));
        table::destroy(map);
        digest(&table::unwrap(boxed))
    }

    public fun add_only(seed: u8, rounds: u64) {
        let map = table::make<u64, Outer>();
        churn(rounds);
        table::add_box<u64, Outer, table::Box<Outer>>(&mut map, 7, table::wrap(outer(seed)));
        table::destroy(map);
    }

    public fun add_gc(seed: u8, rounds: u64, more: u64): u64 {
        let map = table::make<u64, Outer>();
        churn(rounds);
        table::add_box<u64, Outer, table::Box<Outer>>(&mut map, 7, table::wrap(outer(seed)));
        0x0::test_utils::force_gc();
        churn(more);
        let got = table::remove(&mut map, 7);
        table::destroy(map);
        digest(&got)
    }
}

// RUN: execute 0x42::nested_map_native_arg_gc::pack_fill --args 3, 2716 --heap-size 32768
// CHECK-V2: results: 675104872
// CHECK-GC-COUNT: 0

// RUN: execute 0x42::nested_map_native_arg_gc::add_only --args 3, 2716 --heap-size 32768
// CHECK-V2: results:
// CHECK-GC-COUNT: 1

// RUN: execute 0x42::nested_map_native_arg_gc::add_gc --args 3, 2716, 4000 --heap-size 32768
// CHECK-V2: results: 675104872
// CHECK-GC-COUNT: 3

// RUN: execute 0x42::nested_map_native_arg_gc::add_gc --args 3, 2716, 4000 --heap-size 32768 --perturb poison,gc
// CHECK-V2: results: 675104872

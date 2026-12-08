// RUN: publish
module 0x42::generic_entry_type_args {
    struct Marker has drop {}

    public fun id<T>(value: T): T { value }

    public fun first<A, B: drop>(first: A, _second: B): A { first }

    public fun twice<T: copy>(value: T): vector<T> { vector[value, value] }

    public fun count<T>(value: u64): u64 { value }
}

// RUN: execute 0x42::generic_entry_type_args::id --type-args u64 --args 7
// CHECK: results: 7

// RUN: execute 0x42::generic_entry_type_args::id --type-args i16 --args -300
// CHECK: results: -300

// RUN: execute 0x42::generic_entry_type_args::id --type-args address --args 0xcafe
// CHECK: results: 0xcafe

// RUN: execute 0x42::generic_entry_type_args::first --type-args u8, bool --args 3, true
// CHECK: results: 3

// RUN: execute 0x42::generic_entry_type_args::twice --type-args u64 --args 5
// CHECK: results: [5, 5]

// RUN: execute 0x42::generic_entry_type_args::count --type-args 0x42::generic_entry_type_args::Marker --args 9
// CHECK: results: 9

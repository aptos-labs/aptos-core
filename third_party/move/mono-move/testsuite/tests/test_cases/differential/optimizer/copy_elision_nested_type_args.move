// Nested structs use type arguments in stored fields and phantom positions.
// Checks that mutating a scalar field or vector element in a copy leaves the original
// unchanged, including for imported structs and local structs that contain them.

// RUN: publish --print(stackless,micro-ops,frame-layout)
module 0x42::copy_elision_dep {
    use std::vector;

    struct Pair has copy, drop { a: u64, b: u64 }
    struct Bag has copy, drop { items: vector<u64> }

    public fun make(seed: u64): Pair { Pair { a: seed, b: 2 } }

    public fun bump(pair: Pair): u64 {
        pair.a = pair.a + 1;
        pair.a
    }

    public fun first(pair: &Pair): u64 { pair.a }

    public fun make_bag(seed: u64): Bag { Bag { items: vector[seed] } }

    public fun set_bag(bag: Bag): u64 {
        *vector::borrow_mut(&mut bag.items, 0) = 9;
        *vector::borrow(&bag.items, 0)
    }

    public fun first_item(bag: &Bag): u64 { *vector::borrow(&bag.items, 0) }
}

module 0x42::copy_elision_nested_type_args {
    use std::vector;
    use 0x42::copy_elision_dep::{Self, Bag as DepBag, Pair as DepPair};

    struct Mid<U> has copy, drop { value: U }
    struct Outer<T> has copy, drop { inner: Mid<Tip<T>> }
    struct Marker<phantom T> has copy, drop { count: u64 }
    struct Tagged<A, B> has copy, drop { tag: Marker<Tip<A>>, inner: Mid<Tip<B>> }
    struct Both<A, B> has copy, drop { first: A, second: Mid<B> }
    struct Tip<V> has copy, drop { value: V }
    // Checking the imported `Pair` by name alone would use this local definition.
    struct Pair has copy, drop { a: u64, b: u64 }
    // Resolving the imported `Bag` by name alone would make this struct appear to contain itself.
    struct Bag has copy, drop { inner: DepBag }

    fun bump(outer: Outer<u64>): u64 {
        outer.inner.value.value = outer.inner.value.value + 1;
        outer.inner.value.value
    }

    fun set(outer: Outer<vector<u64>>): u64 {
        *vector::borrow_mut(&mut outer.inner.value.value, 0) = 9;
        *vector::borrow(&outer.inner.value.value, 0)
    }

    fun bump_tagged(tagged: Tagged<vector<u64>, u64>): u64 {
        tagged.inner.value.value = tagged.inner.value.value + 1;
        tagged.inner.value.value + tagged.tag.count
    }

    fun set_tagged(tagged: Tagged<u64, vector<u64>>): u64 {
        *vector::borrow_mut(&mut tagged.inner.value.value, 0) = 9;
        *vector::borrow(&tagged.inner.value.value, 0)
    }

    fun set_both(both: Both<u64, vector<u64>>): u64 {
        *vector::borrow_mut(&mut both.second.value, 0) = 9;
        *vector::borrow(&both.second.value, 0)
    }

    fun set_both_first(both: Both<vector<u64>, u64>): u64 {
        *vector::borrow_mut(&mut both.first, 0) = 9;
        *vector::borrow(&both.first, 0)
    }

    fun set_bag(bag: Bag): u64 {
        let Bag { inner } = bag;
        copy_elision_dep::set_bag(inner)
    }

    fun count<T>(marker: Marker<T>): u64 {
        marker.count = marker.count + 1;
        marker.count
    }

    fun twice<T: copy + drop>(outer: Outer<T>): (Outer<T>, Outer<T>) { (copy outer, outer) }

    public fun scalar_arg(seed: u64): u64 {
        let outer = Outer<u64> { inner: Mid { value: Tip { value: seed } } };
        bump(copy outer) * 10 + outer.inner.value.value
    }

    public fun vector_arg(seed: u64): u64 {
        let outer = Outer<vector<u64>> { inner: Mid { value: Tip { value: vector[seed] } } };
        set(copy outer) * 10 + *vector::borrow(&outer.inner.value.value, 0)
    }

    public fun unstored_vector_arg(seed: u64): u64 {
        let tagged = Tagged<vector<u64>, u64> {
            tag: Marker { count: 100 },
            inner: Mid { value: Tip { value: seed } },
        };
        bump_tagged(copy tagged) * 10 + tagged.inner.value.value
    }

    public fun stored_vector_arg(seed: u64): u64 {
        let tagged = Tagged<u64, vector<u64>> {
            tag: Marker { count: 100 },
            inner: Mid { value: Tip { value: vector[seed] } },
        };
        set_tagged(copy tagged) * 10 + *vector::borrow(&tagged.inner.value.value, 0)
    }

    public fun both_stored_arg(seed: u64): u64 {
        let both = Both<u64, vector<u64>> {
            first: seed,
            second: Mid { value: vector[seed] },
        };
        set_both(copy both) * 10 + *vector::borrow(&both.second.value, 0)
    }

    public fun both_stored_first_arg(seed: u64): u64 {
        let both = Both<vector<u64>, u64> {
            first: vector[seed],
            second: Mid { value: seed },
        };
        set_both_first(copy both) * 10 + *vector::borrow(&both.first, 0)
    }

    public fun type_param_arg(seed: u64): u64 {
        let outer = Outer<vector<u64>> { inner: Mid { value: Tip { value: vector[seed] } } };
        let (first, second) = twice(outer);
        set(first) * 10 + *vector::borrow(&second.inner.value.value, 0)
    }

    public fun unstored_type_param_arg<T>(seed: u64): u64 {
        let marker = Marker<T> { count: seed };
        count(copy marker) * 10 + marker.count
    }

    public fun unstored_type_param_arg_u8(seed: u64): u64 { unstored_type_param_arg<u8>(seed) }

    public fun imported_arg(seed: u64): u64 {
        let pair: DepPair = copy_elision_dep::make(seed);
        copy_elision_dep::bump(copy pair) * 10 + copy_elision_dep::first(&pair)
    }

    public fun nested_imported_arg(seed: u64): u64 {
        let bag = Bag { inner: copy_elision_dep::make_bag(seed) };
        set_bag(copy bag) * 10 + copy_elision_dep::first_item(&bag.inner)
    }
}

// RUN: execute 0x42::copy_elision_nested_type_args::scalar_arg --args 5
// CHECK: results: 65

// RUN: execute 0x42::copy_elision_nested_type_args::vector_arg --args 5
// CHECK: results: 95

// RUN: execute 0x42::copy_elision_nested_type_args::unstored_vector_arg --args 5
// CHECK: results: 1065

// RUN: execute 0x42::copy_elision_nested_type_args::stored_vector_arg --args 5
// CHECK: results: 95

// RUN: execute 0x42::copy_elision_nested_type_args::both_stored_arg --args 5
// CHECK: results: 95

// RUN: execute 0x42::copy_elision_nested_type_args::both_stored_first_arg --args 5
// CHECK: results: 95

// RUN: execute 0x42::copy_elision_nested_type_args::type_param_arg --args 5
// CHECK: results: 95

// RUN: execute 0x42::copy_elision_nested_type_args::unstored_type_param_arg_u8 --args 5
// CHECK: results: 65

// RUN: execute 0x42::copy_elision_nested_type_args::imported_arg --args 5
// CHECK: results: 65

// RUN: execute 0x42::copy_elision_nested_type_args::nested_imported_arg --args 5
// CHECK: results: 95

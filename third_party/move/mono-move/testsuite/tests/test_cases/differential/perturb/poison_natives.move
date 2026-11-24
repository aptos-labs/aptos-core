// `type_name` takes no argument bytes, and `from_bytes` can return a `u128`
// or a struct larger than its vector argument. Frame poisoning exposes a
// native that leaves return bytes beyond its arguments unwritten. Other calls
// allocate, read padded structs, or alternate with Move calls in a loop.
// The expected values hold for both poison seeds, forced GC, and their combination.

// RUN: publish
module 0x1::type_info {
    use std::string::String;
    public native fun type_name<T>(): String;
}
module 0x1::from_bcs {
    public native fun from_bytes<T>(bytes: vector<u8>): T;
}
module 0x1::test_natives {
    native public fun u64_add(lhs: u64, rhs: u64): u64;
    native public fun u64_identity(value: u64): u64;
}
module 0x1::main {
    use std::bcs;
    use std::hash;
    use std::string::{Self, String};
    use std::vector;

    struct Mixed has copy, drop {
        flag: bool,
        small: u8,
        wide: u128,
        mid: u32,
    }

    struct Wrapper<T> has drop {
        value: T,
    }

    public fun names(): String {
        let name = 0x1::type_info::type_name<Wrapper<Mixed>>();
        string::append(&mut name, 0x1::type_info::type_name<u128>());
        string::append(&mut name, 0x1::type_info::type_name<vector<bool>>());
        name
    }

    public fun round_trip(seed: u64): u128 {
        let mixed = Mixed {
            flag: seed % 2 == 1,
            small: (seed % 256) as u8,
            wide: (seed as u128) << 80,
            mid: (seed % 100000) as u32,
        };
        let bytes = bcs::to_bytes(&mixed);
        let back: Mixed = 0x1::from_bcs::from_bytes<Mixed>(bytes);
        let wide = 0x1::from_bcs::from_bytes<u128>(bcs::to_bytes(&back.wide));
        let mid = 0x1::from_bcs::from_bytes<u32>(bcs::to_bytes(&back.mid));
        let digest = hash::sha3_256(bcs::to_bytes(&back));
        let acc = wide + (mid as u128) + (*vector::borrow(&digest, 0) as u128);
        if (back == mixed) acc = acc + 1;
        acc + (vector::length(&bytes) as u128)
    }

    fun helper(value: u64): u64 {
        value * 3 + 1
    }

    public fun mixed_loop(iterations: u64): u64 {
        let acc = 0;
        let index = 0;
        let names = vector::empty<String>();
        while (index < iterations) {
            let value = 0x1::test_natives::u64_identity(index);
            acc = 0x1::test_natives::u64_add(acc, helper(value));
            let text = string::utf8(b"perturbation");
            let part = string::sub_string(&text, index % 6, 6 + index % 6);
            acc = acc + string::index_of(&text, &part);
            vector::push_back(&mut names, part);
            index = index + 1;
        };
        acc + vector::length(&names)
    }
}

// RUN: execute 0x1::main::names
// CHECK: results: "0x1::main::Wrapper<0x1::main::Mixed>u128vector<bool>"
// RUN: execute 0x1::main::names --perturb poison
// CHECK: results: "0x1::main::Wrapper<0x1::main::Mixed>u128vector<bool>"
// RUN: execute 0x1::main::names --perturb poison=7
// CHECK: results: "0x1::main::Wrapper<0x1::main::Mixed>u128vector<bool>"
// RUN: execute 0x1::main::names --perturb gc
// CHECK: results: "0x1::main::Wrapper<0x1::main::Mixed>u128vector<bool>"
// RUN: execute 0x1::main::names --perturb poison,gc
// CHECK: results: "0x1::main::Wrapper<0x1::main::Mixed>u128vector<bool>"

// RUN: execute 0x1::main::round_trip --args 1234567
// CHECK: results: 1492499922344173896329479620599
// RUN: execute 0x1::main::round_trip --args 1234567 --perturb poison
// CHECK: results: 1492499922344173896329479620599
// RUN: execute 0x1::main::round_trip --args 1234567 --perturb poison=7
// CHECK: results: 1492499922344173896329479620599
// RUN: execute 0x1::main::round_trip --args 1234567 --perturb gc
// CHECK: results: 1492499922344173896329479620599
// RUN: execute 0x1::main::round_trip --args 1234567 --perturb poison,gc
// CHECK: results: 1492499922344173896329479620599

// RUN: execute 0x1::main::mixed_loop --args 12
// CHECK: results: 252
// RUN: execute 0x1::main::mixed_loop --args 12 --perturb poison
// CHECK: results: 252
// RUN: execute 0x1::main::mixed_loop --args 12 --perturb poison=7
// CHECK: results: 252
// RUN: execute 0x1::main::mixed_loop --args 12 --perturb gc
// CHECK: results: 252
// RUN: execute 0x1::main::mixed_loop --args 12 --perturb poison,gc
// CHECK: results: 252

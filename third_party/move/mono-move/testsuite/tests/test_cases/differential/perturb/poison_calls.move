// Callees pass and return mixed-width values, compare padded structs,
// recurse, and invoke closures while other values remain live in the caller.
// Reading an unwritten frame byte can make the result depend on the poison
// pattern. The checks expect the same values with either poison seed, with
// forced GC, and with both kinds of perturbation enabled.

// RUN: publish
module 0x42::poison_calls {
    use std::vector;

    struct Mixed has copy, drop {
        flag: bool,
        small: u8,
        wide: u128,
        mid: u32,
        word: u64,
    }

    // Returns more bytes than it takes, in a different order.
    fun shuffle(
        narrow: u8,
        word: u64,
        flag: bool,
        wide: u128,
        half: u16,
    ): (u128, bool, u8, u16, u64, u32) {
        (wide + 1, !flag, narrow / 2, half + 1, word + 1, (word % 1000) as u32)
    }

    fun nothing_in(): (u64, bool, u128, u8) {
        (7, true, 1 << 100, 3)
    }

    public fun mixed_returns(seed: u64): u128 {
        let (wide, flag, narrow, half, word, residue) = shuffle(
            (seed % 200) as u8,
            seed,
            seed % 2 == 0,
            (seed as u128) << 64,
            (seed % 60000) as u16,
        );
        let (wide2, flag2, narrow2, half2, word2, residue2) =
            shuffle(narrow, word, flag, wide, half);
        let (constant_word, constant_flag, constant_wide, constant_narrow) = nothing_in();
        let acc = wide2 + (word2 as u128) + (narrow2 as u128) + (half2 as u128);
        acc = acc + (residue as u128) + (residue2 as u128);
        acc = acc + (constant_word as u128) + constant_wide + (constant_narrow as u128);
        if (flag2) acc = acc + 1;
        if (constant_flag) acc = acc + 2;
        acc
    }

    fun bump(mixed: Mixed): Mixed {
        Mixed {
            flag: !mixed.flag,
            small: mixed.small + 1,
            wide: mixed.wide * 2,
            mid: mixed.mid + 3,
            word: mixed.word + 4,
        }
    }

    fun digest(mixed: &Mixed): u128 {
        let flag = if (mixed.flag) 1 else 0;
        mixed.wide + (mixed.word as u128) * 3 + (mixed.mid as u128) * 5
            + (mixed.small as u128) * 7 + flag
    }

    public fun struct_round_trip(steps: u64): u128 {
        let current = Mixed { flag: false, small: 1, wide: 1000, mid: 2, word: 3 };
        let step = 0;
        let acc = 0;
        while (step < steps) {
            let next = bump(current);
            if (next == bump(current)) acc = acc + 1;
            if (next != current) acc = acc + 10;
            current = next;
            acc = acc + digest(&current);
            step = step + 1;
        };
        acc
    }

    fun fib(index: u64): u64 {
        if (index < 2) index else fib(index - 1) + fib(index - 2)
    }

    fun walk(depth: u64, salt: u8, wide: u128): (u128, u64) {
        if (depth == 0) return (wide, (salt as u64));
        let (left, left_count) = walk(depth - 1, salt + 1, wide + 3);
        let (right, right_count) = walk(depth - 1, salt + 2, wide * 2);
        (left + right + (salt as u128), left_count + right_count + depth)
    }

    public fun recursion(depth: u64): u128 {
        let (sum, count) = walk(depth, 1, 5);
        sum + (count as u128) + (fib(depth + 5) as u128)
    }

    fun build(len: u64, salt: u64): (vector<u64>, u8, vector<u128>) {
        let small = vector::empty<u64>();
        let wide = vector::empty<u128>();
        let index = 0;
        while (index < len) {
            vector::push_back(&mut small, index * salt);
            vector::push_back(&mut wide, ((index + salt) as u128) << 70);
            index = index + 1;
        };
        (small, (len % 256) as u8, wide)
    }

    public fun vectors(len: u64): u128 {
        let (small, tag, wide) = build(len, 3);
        let (other, other_tag, _) = build(len + 1, 5);
        let acc = (tag as u128) + (other_tag as u128);
        let index = 0;
        while (index < len) {
            acc = acc + (*vector::borrow(&small, index) as u128);
            acc = acc + (*vector::borrow(&wide, index) >> 70);
            acc = acc + (*vector::borrow(&other, index) as u128);
            index = index + 1;
        };
        acc + (vector::length(&other) as u128)
    }

    fun apply(func: |u64, u8| u128 has copy + drop, first: u64, second: u8): u128 {
        func(first, second) + func(first + 1, second)
    }

    public fun closures(seed: u64): u128 {
        let shifted = (seed as u128) << 64;
        let flag = seed % 2 == 1;
        let add_shifted = |first: u64, second: u8| {
            if (flag) shifted + (first as u128) + (second as u128) else (first as u128) * 2
        };
        let add = |first: u64, second: u8| (first as u128) + (second as u128);
        apply(add_shifted, seed, 9) + apply(add, 1, 2)
    }
}

// RUN: execute 0x42::poison_calls::mixed_returns --args 12345
// CHECK: results: 1267650827953284991441117930331
// RUN: execute 0x42::poison_calls::mixed_returns --args 12345 --perturb poison
// CHECK: results: 1267650827953284991441117930331
// RUN: execute 0x42::poison_calls::mixed_returns --args 12345 --perturb poison=7
// CHECK: results: 1267650827953284991441117930331
// RUN: execute 0x42::poison_calls::mixed_returns --args 12345 --perturb gc
// CHECK: results: 1267650827953284991441117930331
// RUN: execute 0x42::poison_calls::mixed_returns --args 12345 --perturb poison,gc
// CHECK: results: 1267650827953284991441117930331

// RUN: execute 0x42::poison_calls::struct_round_trip --args 20
// CHECK: results: 2097157890
// RUN: execute 0x42::poison_calls::struct_round_trip --args 20 --perturb poison
// CHECK: results: 2097157890
// RUN: execute 0x42::poison_calls::struct_round_trip --args 20 --perturb poison=7
// CHECK: results: 2097157890
// RUN: execute 0x42::poison_calls::struct_round_trip --args 20 --perturb gc
// CHECK: results: 2097157890
// RUN: execute 0x42::poison_calls::struct_round_trip --args 20 --perturb poison,gc
// CHECK: results: 2097157890

// RUN: execute 0x42::poison_calls::recursion --args 8
// CHECK: results: 58345
// RUN: execute 0x42::poison_calls::recursion --args 8 --perturb poison
// CHECK: results: 58345
// RUN: execute 0x42::poison_calls::recursion --args 8 --perturb poison=7
// CHECK: results: 58345
// RUN: execute 0x42::poison_calls::recursion --args 8 --perturb gc
// CHECK: results: 58345
// RUN: execute 0x42::poison_calls::recursion --args 8 --perturb poison,gc
// CHECK: results: 58345

// RUN: execute 0x42::poison_calls::vectors --args 10
// CHECK: results: 467
// RUN: execute 0x42::poison_calls::vectors --args 10 --perturb poison
// CHECK: results: 467
// RUN: execute 0x42::poison_calls::vectors --args 10 --perturb poison=7
// CHECK: results: 467
// RUN: execute 0x42::poison_calls::vectors --args 10 --perturb gc
// CHECK: results: 467
// RUN: execute 0x42::poison_calls::vectors --args 10 --perturb poison,gc
// CHECK: results: 467

// RUN: execute 0x42::poison_calls::closures --args 5
// CHECK: results: 184467440737095516196
// RUN: execute 0x42::poison_calls::closures --args 5 --perturb poison
// CHECK: results: 184467440737095516196
// RUN: execute 0x42::poison_calls::closures --args 5 --perturb poison=7
// CHECK: results: 184467440737095516196
// RUN: execute 0x42::poison_calls::closures --args 5 --perturb gc
// CHECK: results: 184467440737095516196
// RUN: execute 0x42::poison_calls::closures --args 5 --perturb poison,gc
// CHECK: results: 184467440737095516196

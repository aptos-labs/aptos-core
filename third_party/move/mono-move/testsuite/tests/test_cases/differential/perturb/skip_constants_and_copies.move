// Arithmetic and branch comparisons use constants on either side. Other cases
// copy, move, and swap locals, pass them to calls, and reuse slots for values
// of the same type. A copied vector is compared element by element.
// These operations must give the same results across randomized layouts
// and with specializer passes skipped individually or in groups.

// RUN: publish
module 0x7a::skip_constants_and_copies {
    use std::vector;

    const LIMIT: u64 = 1000;

    fun classify(value: u64): u64 {
        let score = 0;
        if (value < 10) score = score + 1;
        if (10 <= value) score = score + 2;
        if (value == 42) score = score + 4;
        if (value != 7) score = score + 8;
        if (value > LIMIT) score = score + 16;
        if (value >= 500 && value % 2 == 0) score = score + 32;
        if (100 > value) score = score + 64;
        score + (value * 3 + 5) / 2 - (value & 255) + (value | 1) % 17 + (value << 2)
            - (value >> 1)
    }

    fun narrow(small: u8, wide: u128): u128 {
        let scaled = small / 3 + 7;
        let distance = if (scaled > 50) scaled - 50 else 50 - scaled;
        let widened = wide * 1000 + 999;
        if (widened % 7 == 3) widened = widened + 1;
        if (widened >= 1 << 100) widened = widened - 1;
        (distance as u128) + widened
    }

    fun add3(first: u64, second: u64, third: u64): u64 {
        first + second * 2 + third * 3
    }

    fun split(value: u64): (u64, u64, u64) {
        (value % 10, value / 10 % 10, value / 100)
    }

    fun shuffle_locals(start: u64): u64 {
        let current = start;
        let copied = current;
        let bumped = copied + 1;
        current = bumped;
        let stored = current;
        let moved = move stored;
        let duplicate = copy moved;
        copied = duplicate + bumped;
        let (low, mid, high) = split(copied);
        let total = add3(low, mid, high);
        let again = add3(move low, current, move high);
        total * 1000 + again + moved + mid
    }

    fun add_into(amount: u64, target: &mut u64) {
        *target = *target + amount;
    }

    // Passes `duplicate` by value and by mutable reference in one call, so
    // `copy-prop` can make the value argument read `original` instead.
    public fun copy_and_borrow(original: u64): u64 {
        let duplicate = original;
        add_into(duplicate, &mut duplicate);
        duplicate * 1000 + original
    }

    fun loop_swaps(rounds: u64): u64 {
        let round = 0;
        let previous = 1;
        let current = 2;
        let acc = 0;
        while (round < rounds) {
            let older = previous;
            previous = current;
            current = older + previous;
            if (current > 1000000) current = current % 1000;
            if (round % 3 == 0) acc = acc + previous else acc = acc + 1;
            round = round + 1;
        };
        acc + previous + current
    }

    fun many_temps(value: u64): u64 {
        let incremented = value + 1;
        let doubled = incremented * 2;
        let sum = doubled + incremented;
        let scaled = sum * 3 + 1;
        let difference = scaled - doubled;
        let mixed = difference / 2 + sum;
        let total = mixed + scaled;
        let bits = (total ^ incremented) + (doubled & sum) + (scaled | difference);
        bits + mixed
    }

    fun vector_compare(count: u64): u64 {
        let values = vector[];
        let index = 0;
        while (index < count) {
            vector::push_back(&mut values, index * 7 % 13);
            index = index + 1;
        };
        let reversed = copy values;
        vector::reverse(&mut reversed);
        let matches = 0;
        let position = 0;
        while (position < count) {
            if (*vector::borrow(&values, position)
                == *vector::borrow(&reversed, count - 1 - position)) matches = matches + 1;
            if (*vector::borrow(&values, position) > 6) matches = matches + 10;
            position = position + 1;
        };
        let last = vector::pop_back(&mut values);
        matches + last + vector::length(&reversed)
    }

    public fun run(seed: u64): (u64, u128, u64, u64, u64, u64) {
        let first = classify(seed) + classify(seed * 11) + classify(42) + classify(7);
        let second = narrow(((seed % 256) as u8), (seed as u128));
        let third = shuffle_locals(seed);
        let fourth = loop_swaps(seed % 40 + 3);
        let fifth = many_temps(seed);
        let sixth = vector_compare(seed % 20 + 2);
        (first, second, third, fourth, fifth, sixth)
    }
}

// RUN: execute 0x7a::skip_constants_and_copies::run --args 37
// CHECK: results: 2501, 38031, 20127, 5265125, 1278, 137

// RUN: execute 0x7a::skip_constants_and_copies::run --args 37 --perturb layout=1
// CHECK: results: 2501, 38031, 20127, 5265125, 1278, 137
// RUN: execute 0x7a::skip_constants_and_copies::run --args 37 --perturb layout=2
// CHECK: results: 2501, 38031, 20127, 5265125, 1278, 137
// RUN: execute 0x7a::skip_constants_and_copies::run --args 37 --perturb layout=3
// CHECK: results: 2501, 38031, 20127, 5265125, 1278, 137
// RUN: execute 0x7a::skip_constants_and_copies::run --args 37 --perturb layout=4
// CHECK: results: 2501, 38031, 20127, 5265125, 1278, 137
// RUN: execute 0x7a::skip_constants_and_copies::run --args 37 --perturb layout=5
// CHECK: results: 2501, 38031, 20127, 5265125, 1278, 137
// RUN: execute 0x7a::skip_constants_and_copies::run --args 37 --perturb layout=6
// CHECK: results: 2501, 38031, 20127, 5265125, 1278, 137

// RUN: execute 0x7a::skip_constants_and_copies::run --args 37 --perturb skip=identity-moves
// CHECK: results: 2501, 38031, 20127, 5265125, 1278, 137
// RUN: execute 0x7a::skip_constants_and_copies::run --args 37 --perturb skip=copy-prop
// CHECK: results: 2501, 38031, 20127, 5265125, 1278, 137
// RUN: execute 0x7a::skip_constants_and_copies::run --args 37 --perturb skip=dce
// CHECK: results: 2501, 38031, 20127, 5265125, 1278, 137
// RUN: execute 0x7a::skip_constants_and_copies::run --args 37 --perturb skip=renumber
// CHECK: results: 2501, 38031, 20127, 5265125, 1278, 137
// RUN: execute 0x7a::skip_constants_and_copies::run --args 37 --perturb skip=fuse-field-chain
// CHECK: results: 2501, 38031, 20127, 5265125, 1278, 137
// RUN: execute 0x7a::skip_constants_and_copies::run --args 37 --perturb skip=fuse-field
// CHECK: results: 2501, 38031, 20127, 5265125, 1278, 137
// RUN: execute 0x7a::skip_constants_and_copies::run --args 37 --perturb skip=fuse-local-field
// CHECK: results: 2501, 38031, 20127, 5265125, 1278, 137
// RUN: execute 0x7a::skip_constants_and_copies::run --args 37 --perturb skip=fuse-imm
// CHECK: results: 2501, 38031, 20127, 5265125, 1278, 137
// RUN: execute 0x7a::skip_constants_and_copies::run --args 37 --perturb skip=fuse-cmp-branch
// CHECK: results: 2501, 38031, 20127, 5265125, 1278, 137
// RUN: execute 0x7a::skip_constants_and_copies::run --args 37 --perturb skip=slot-reuse
// CHECK: results: 2501, 38031, 20127, 5265125, 1278, 137
// RUN: execute 0x7a::skip_constants_and_copies::run --args 37 --perturb skip=stloc-coalesce
// CHECK: results: 2501, 38031, 20127, 5265125, 1278, 137
// RUN: execute 0x7a::skip_constants_and_copies::run --args 37 --perturb skip=local-coalesce
// CHECK: results: 2501, 38031, 20127, 5265125, 1278, 137

// RUN: execute 0x7a::skip_constants_and_copies::run --args 37 --perturb skip=identity-moves+copy-prop+dce+renumber
// CHECK: results: 2501, 38031, 20127, 5265125, 1278, 137
// RUN: execute 0x7a::skip_constants_and_copies::run --args 37 --perturb skip=fuse-field-chain+fuse-field+fuse-local-field
// CHECK: results: 2501, 38031, 20127, 5265125, 1278, 137
// RUN: execute 0x7a::skip_constants_and_copies::run --args 37 --perturb skip=fuse-imm+fuse-cmp-branch
// CHECK: results: 2501, 38031, 20127, 5265125, 1278, 137
// RUN: execute 0x7a::skip_constants_and_copies::run --args 37 --perturb skip=slot-reuse+stloc-coalesce+local-coalesce
// CHECK: results: 2501, 38031, 20127, 5265125, 1278, 137
// RUN: execute 0x7a::skip_constants_and_copies::run --args 37 --perturb skip=identity-moves+copy-prop+dce+renumber+fuse-field-chain+fuse-field+fuse-local-field+fuse-imm+fuse-cmp-branch+slot-reuse+stloc-coalesce+local-coalesce
// CHECK: results: 2501, 38031, 20127, 5265125, 1278, 137
// RUN: execute 0x7a::skip_constants_and_copies::run --args 37 --perturb layout=7,skip=identity-moves+copy-prop+dce+renumber+fuse-field-chain+fuse-field+fuse-local-field+fuse-imm+fuse-cmp-branch+slot-reuse+stloc-coalesce+local-coalesce
// CHECK: results: 2501, 38031, 20127, 5265125, 1278, 137
// RUN: execute 0x7a::skip_constants_and_copies::run --args 37 --perturb layout=8,skip=slot-reuse+stloc-coalesce+local-coalesce
// CHECK: results: 2501, 38031, 20127, 5265125, 1278, 137

// Copy propagation lets `add_into` read its value argument from `original`.
// Even with `skip=dce`, the resulting unread Transfer copy must be removed.
// RUN: execute 0x7a::skip_constants_and_copies::copy_and_borrow --args 21
// CHECK: results: 42021
// RUN: execute 0x7a::skip_constants_and_copies::copy_and_borrow --args 21 --perturb skip=dce
// CHECK: results: 42021
// RUN: execute 0x7a::skip_constants_and_copies::copy_and_borrow --args 21 --perturb layout=9,skip=dce
// CHECK: results: 42021

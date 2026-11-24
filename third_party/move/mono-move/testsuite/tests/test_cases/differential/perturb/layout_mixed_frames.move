// Calls pass mixed-width arguments and return them in a different order.
// The caller keeps integers, structs, references, and vectors live across
// calls and loop iterations. Randomizing slot offsets and padding must
// preserve both the returned values and the caller's live locals.
// The steps vary the layout seed, add forced GC and frame poisoning, and
// skip specializer passes individually and in groups.

// RUN: publish
module 0x77::layout_mixed_frames {
    use std::vector;

    struct Pair has copy, drop {
        lo: u32,
        hi: u128,
    }

    struct Wide has copy, drop {
        tag: u8,
        big: u256,
        flag: bool,
        owner: address,
        pair: Pair,
    }

    fun rotate(small: u8, word: u64, wide: u128): (u128, u8, u64) {
        (wide, small, word)
    }

    fun permute(
        small: u8,
        word: u64,
        flag: bool,
        wide: u128,
        half: u16,
        huge: u256,
    ): (u256, u8, u16, bool, u64, u128) {
        (huge, small, half, flag, word, wide)
    }

    fun swap(first: u64, second: u64): (u64, u64) {
        (second, first)
    }

    fun make_wide(seed: u64): Wide {
        Wide {
            tag: ((seed % 251) as u8),
            big: (seed as u256) * 1000000007,
            flag: seed % 2 == 0,
            owner: @0xcafe,
            pair: Pair { lo: ((seed % 65536) as u32), hi: (seed as u128) << 64 },
        }
    }

    fun halve(target: &mut u8) {
        *target = *target / 2 + 1;
    }

    fun mixed_locals(rounds: u64): u256 {
        let a8: u8 = 1;
        let a16: u16 = 2;
        let a32: u32 = 3;
        let a64: u64 = 4;
        let a128: u128 = 5;
        let a256: u256 = 6;
        let flag = false;
        let left = 10;
        let right = 20;
        let round = 0;
        while (round < rounds) {
            let (rotated_wide, rotated_small, rotated_word) = rotate(a8, a64, a128);
            a128 = rotated_wide + (round as u128);
            a8 = rotated_small ^ ((round % 256) as u8);
            a64 = rotated_word + 7;
            (left, right) = swap(left + 1, right);
            a16 = a16 + ((round % 3) as u16);
            a32 = a32 * 3 % 100003;
            a256 = a256 * 31 + (a64 as u256);
            flag = !flag;
            round = round + 1;
        };
        let flag_bit = if (flag) 1 else 0;
        a256 + (a128 as u256) * 3 + (a64 as u256) * 5 + (a32 as u256) * 7 + (a16 as u256) * 11
            + (a8 as u256) * 13 + ((left * 100 + right) as u256) + flag_bit
    }

    fun permutations(seed: u64): u256 {
        let (huge, small, half, flag, word, wide) = permute(
            ((seed % 200) as u8),
            seed * 3,
            seed % 2 == 1,
            (seed as u128) * 5,
            ((seed % 60000) as u16),
            (seed as u256) + 9,
        );
        let (huge2, small2, half2, flag2, word2, wide2) =
            permute(small / 2 + 1, word + 1, !flag, wide + 2, half / 2 + 3, huge * 2);
        let flag_bit = if (flag2) 1 else 0;
        huge2 + (small2 as u256) + (half2 as u256) * 10 + (word2 as u256) * 100
            + (wide2 as u256) * 1000 + flag_bit
    }

    fun wide_fields(seed: u64): u256 {
        let first = make_wide(seed);
        let second = make_wide(seed + 1);
        first.pair.lo = first.pair.lo + second.pair.lo;
        let second_ref = &mut second;
        second_ref.big = second_ref.big + first.big;
        second_ref.pair.hi = second_ref.pair.hi + 1;
        halve(&mut first.tag);
        let same_owner = if (first.owner == second.owner) 1 else 0;
        let flags = if (first.flag != second.flag) 2 else 0;
        second.big + ((second.pair.hi + first.pair.hi) as u256) + (first.pair.lo as u256)
            + (first.tag as u256) + same_owner + flags
    }

    fun vector_fold(count: u64): u256 {
        let built = vector::empty<u64>();
        let index = 0;
        while (index < count) {
            vector::push_back(&mut built, index * index % 97);
            index = index + 1;
        };
        let values = built;
        let snapshot = copy values;
        vector::push_back(&mut values, 1000);
        let sum = 0;
        let max = 0;
        let weighted: u128 = 0;
        let position = 0;
        let len = vector::length(&values);
        while (position < len) {
            let value = *vector::borrow(&values, position);
            sum = sum + value;
            if (value > max) max = value;
            weighted = weighted + (value as u128) * ((position + 1) as u128);
            position = position + 1;
        };
        (sum as u256) + (max as u256) * 1000 + (weighted as u256) * 1000000
            + (vector::length(&snapshot) as u256)
    }

    // The `keep` locals, of mixed widths, stay live across the four calls.
    public fun run(seed: u64): (u256, u256, u256, u256, u64, u8, bool, address) {
        let keep8: u8 = ((seed % 7) as u8);
        let keep_flag = seed % 3 == 0;
        let keep_addr = @0xbeef;
        let keep64 = seed + 1;
        let first = mixed_locals(seed % 20 + 5);
        let second = permutations(seed);
        let third = wide_fields(seed);
        let fourth = vector_fold(seed % 30 + 3);
        (first, second, third, fourth, keep64, keep8, keep_flag, keep_addr)
    }
}

// RUN: execute 0x77::layout_mixed_frames::run --args 17
// CHECK: results: 4115282039495007916679708279580563, 92371, 645636042614834306853, 30568001744, 18, 3, false, 0xbeef

// RUN: execute 0x77::layout_mixed_frames::run --args 17 --perturb layout=1
// CHECK: results: 4115282039495007916679708279580563, 92371, 645636042614834306853, 30568001744, 18, 3, false, 0xbeef
// RUN: execute 0x77::layout_mixed_frames::run --args 17 --perturb layout=2
// CHECK: results: 4115282039495007916679708279580563, 92371, 645636042614834306853, 30568001744, 18, 3, false, 0xbeef
// RUN: execute 0x77::layout_mixed_frames::run --args 17 --perturb layout=3
// CHECK: results: 4115282039495007916679708279580563, 92371, 645636042614834306853, 30568001744, 18, 3, false, 0xbeef
// RUN: execute 0x77::layout_mixed_frames::run --args 17 --perturb layout=4
// CHECK: results: 4115282039495007916679708279580563, 92371, 645636042614834306853, 30568001744, 18, 3, false, 0xbeef
// RUN: execute 0x77::layout_mixed_frames::run --args 17 --perturb layout=5
// CHECK: results: 4115282039495007916679708279580563, 92371, 645636042614834306853, 30568001744, 18, 3, false, 0xbeef
// RUN: execute 0x77::layout_mixed_frames::run --args 17 --perturb layout=6
// CHECK: results: 4115282039495007916679708279580563, 92371, 645636042614834306853, 30568001744, 18, 3, false, 0xbeef

// RUN: execute 0x77::layout_mixed_frames::run --args 17 --perturb skip=identity-moves
// CHECK: results: 4115282039495007916679708279580563, 92371, 645636042614834306853, 30568001744, 18, 3, false, 0xbeef
// RUN: execute 0x77::layout_mixed_frames::run --args 17 --perturb skip=copy-prop
// CHECK: results: 4115282039495007916679708279580563, 92371, 645636042614834306853, 30568001744, 18, 3, false, 0xbeef
// RUN: execute 0x77::layout_mixed_frames::run --args 17 --perturb skip=dce
// CHECK: results: 4115282039495007916679708279580563, 92371, 645636042614834306853, 30568001744, 18, 3, false, 0xbeef
// RUN: execute 0x77::layout_mixed_frames::run --args 17 --perturb skip=renumber
// CHECK: results: 4115282039495007916679708279580563, 92371, 645636042614834306853, 30568001744, 18, 3, false, 0xbeef
// RUN: execute 0x77::layout_mixed_frames::run --args 17 --perturb skip=fuse-field-chain
// CHECK: results: 4115282039495007916679708279580563, 92371, 645636042614834306853, 30568001744, 18, 3, false, 0xbeef
// RUN: execute 0x77::layout_mixed_frames::run --args 17 --perturb skip=fuse-field
// CHECK: results: 4115282039495007916679708279580563, 92371, 645636042614834306853, 30568001744, 18, 3, false, 0xbeef
// RUN: execute 0x77::layout_mixed_frames::run --args 17 --perturb skip=fuse-local-field
// CHECK: results: 4115282039495007916679708279580563, 92371, 645636042614834306853, 30568001744, 18, 3, false, 0xbeef
// RUN: execute 0x77::layout_mixed_frames::run --args 17 --perturb skip=fuse-imm
// CHECK: results: 4115282039495007916679708279580563, 92371, 645636042614834306853, 30568001744, 18, 3, false, 0xbeef
// RUN: execute 0x77::layout_mixed_frames::run --args 17 --perturb skip=fuse-cmp-branch
// CHECK: results: 4115282039495007916679708279580563, 92371, 645636042614834306853, 30568001744, 18, 3, false, 0xbeef
// RUN: execute 0x77::layout_mixed_frames::run --args 17 --perturb skip=slot-reuse
// CHECK: results: 4115282039495007916679708279580563, 92371, 645636042614834306853, 30568001744, 18, 3, false, 0xbeef
// RUN: execute 0x77::layout_mixed_frames::run --args 17 --perturb skip=stloc-coalesce
// CHECK: results: 4115282039495007916679708279580563, 92371, 645636042614834306853, 30568001744, 18, 3, false, 0xbeef
// RUN: execute 0x77::layout_mixed_frames::run --args 17 --perturb skip=local-coalesce
// CHECK: results: 4115282039495007916679708279580563, 92371, 645636042614834306853, 30568001744, 18, 3, false, 0xbeef

// RUN: execute 0x77::layout_mixed_frames::run --args 17 --perturb skip=identity-moves+copy-prop+dce+renumber
// CHECK: results: 4115282039495007916679708279580563, 92371, 645636042614834306853, 30568001744, 18, 3, false, 0xbeef
// RUN: execute 0x77::layout_mixed_frames::run --args 17 --perturb skip=fuse-field-chain+fuse-field+fuse-local-field
// CHECK: results: 4115282039495007916679708279580563, 92371, 645636042614834306853, 30568001744, 18, 3, false, 0xbeef
// RUN: execute 0x77::layout_mixed_frames::run --args 17 --perturb skip=fuse-imm+fuse-cmp-branch
// CHECK: results: 4115282039495007916679708279580563, 92371, 645636042614834306853, 30568001744, 18, 3, false, 0xbeef
// RUN: execute 0x77::layout_mixed_frames::run --args 17 --perturb skip=slot-reuse+stloc-coalesce+local-coalesce
// CHECK: results: 4115282039495007916679708279580563, 92371, 645636042614834306853, 30568001744, 18, 3, false, 0xbeef
// RUN: execute 0x77::layout_mixed_frames::run --args 17 --perturb skip=identity-moves+copy-prop+dce+renumber+fuse-field-chain+fuse-field+fuse-local-field+fuse-imm+fuse-cmp-branch+slot-reuse+stloc-coalesce+local-coalesce
// CHECK: results: 4115282039495007916679708279580563, 92371, 645636042614834306853, 30568001744, 18, 3, false, 0xbeef
// RUN: execute 0x77::layout_mixed_frames::run --args 17 --perturb layout=7,skip=identity-moves+copy-prop+dce+renumber+fuse-field-chain+fuse-field+fuse-local-field+fuse-imm+fuse-cmp-branch+slot-reuse+stloc-coalesce+local-coalesce
// CHECK: results: 4115282039495007916679708279580563, 92371, 645636042614834306853, 30568001744, 18, 3, false, 0xbeef
// RUN: execute 0x77::layout_mixed_frames::run --args 17 --perturb layout=8,skip=slot-reuse+stloc-coalesce+local-coalesce
// CHECK: results: 4115282039495007916679708279580563, 92371, 645636042614834306853, 30568001744, 18, 3, false, 0xbeef

// RUN: execute 0x77::layout_mixed_frames::run --args 17 --perturb layout=10,gc
// CHECK: results: 4115282039495007916679708279580563, 92371, 645636042614834306853, 30568001744, 18, 3, false, 0xbeef
// RUN: execute 0x77::layout_mixed_frames::run --args 17 --perturb layout=11,gc
// CHECK: results: 4115282039495007916679708279580563, 92371, 645636042614834306853, 30568001744, 18, 3, false, 0xbeef
// RUN: execute 0x77::layout_mixed_frames::run --args 17 --perturb poison,layout=12,gc
// CHECK: results: 4115282039495007916679708279580563, 92371, 645636042614834306853, 30568001744, 18, 3, false, 0xbeef
// RUN: execute 0x77::layout_mixed_frames::run --args 17 --perturb poison,layout=13,gc
// CHECK: results: 4115282039495007916679708279580563, 92371, 645636042614834306853, 30568001744, 18, 3, false, 0xbeef

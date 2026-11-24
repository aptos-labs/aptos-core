// Callees write through references to mixed-width fields, return a borrowed
// argument, and return values in reverse order. Each reference must still
// point to the intended local or field when the frame layout changes.
//
// Copies of structs with vector fields are mutated through references. Vectors
// also stay live across allocating calls. The steps vary layout seeds, combine
// layout with GC and poisoning, and skip passes individually and in groups.

// RUN: publish
module 0x78::layout_references {
    use std::vector;

    struct Inner has copy, drop {
        small: u8,
        word: u64,
        half: u16,
    }

    struct Outer has copy, drop {
        flag: bool,
        inner: Inner,
        wide: u128,
        items: vector<u32>,
    }

    fun write_all(x8: &mut u8, x16: &mut u16, x64: &mut u64, x128: &mut u128, flag: &mut bool) {
        *x8 = *x8 + 1;
        *x16 = *x16 * 2;
        *x64 = *x64 + (*x8 as u64);
        *x128 = *x128 + (*x64 as u128);
        *flag = !*flag;
    }

    fun reverse5(small: u8, half: u16, word: u64, wide: u128, flag: bool): (bool, u128, u64, u16, u8) {
        (flag, wide, word, half, small)
    }

    fun pick(first: bool, left: &u64, right: &u64): &u64 {
        if (first) left else right
    }

    fun bump_inner(inner: &mut Inner, by: u64) {
        inner.small = inner.small / 2 + 1;
        inner.word = inner.word + by;
        inner.half = inner.half + 1;
    }

    fun sum_items(items: &vector<u32>): u64 {
        let total = 0;
        let index = 0;
        let len = vector::length(items);
        while (index < len) {
            total = total + (*vector::borrow(items, index) as u64);
            index = index + 1;
        };
        total
    }

    fun fill(count: u64, value: u32): vector<u32> {
        let items = vector[];
        let index = 0;
        while (index < count) {
            vector::push_back(&mut items, value);
            index = index + 1;
        };
        items
    }

    public fun run(seed: u64): (u8, u16, u64, u128, bool, u64, u64, u128, u64) {
        let x8: u8 = ((seed % 100) as u8);
        let x16: u16 = 3;
        let x64 = seed;
        let x128: u128 = 1 << 70;
        let flag = false;
        let round = 0;
        while (round < 4) {
            write_all(&mut x8, &mut x16, &mut x64, &mut x128, &mut flag);
            let (new_flag, new_wide, new_word, new_half, new_small) =
                reverse5(x8, x16, x64, x128, flag);
            x8 = new_small;
            x16 = new_half;
            x64 = new_word + 1;
            x128 = new_wide;
            flag = new_flag;
            round = round + 1;
        };
        let outer = Outer {
            flag,
            inner: Inner { small: x8, word: x64, half: x16 },
            wide: x128,
            items: vector[1, 2, 3],
        };
        bump_inner(&mut outer.inner, 5);
        vector::push_back(&mut outer.items, ((seed % 1000) as u32));
        let total = sum_items(&outer.items);
        let picked = *pick(seed % 2 == 0, &outer.inner.word, &total);
        let changed = outer;
        changed.inner.word = 0;
        vector::push_back(&mut changed.items, 7);
        (
            outer.inner.small,
            outer.inner.half,
            outer.inner.word,
            outer.wide,
            outer.flag,
            total,
            picked,
            (changed.inner.word as u128) + changed.wide,
            sum_items(&changed.items) + vector::length(&outer.items),
        )
    }

    public fun live_across_allocation(seed: u64): (u64, u64, u64) {
        let kept = vector[1, 2, 3];
        let holder = Outer {
            flag: false,
            inner: Inner { small: 1, word: seed, half: 2 },
            wide: 7,
            items: vector[10, 20],
        };
        let total = 0;
        let round = 0;
        while (round < 6) {
            let fresh = fill(round + 3, ((round + seed) as u32));
            total = total + sum_items(&fresh);
            vector::push_back(&mut holder.items, ((seed + round) as u32));
            round = round + 1;
        };
        (sum_items(&kept), sum_items(&holder.items), total + holder.inner.word)
    }
}

// RUN: execute 0x78::layout_references::run --args 23
// CHECK: results: 14, 49, 134, 1180591620717411303772, false, 29, 29, 1180591620717411303772, 40

// RUN: execute 0x78::layout_references::run --args 23 --perturb layout=1
// CHECK: results: 14, 49, 134, 1180591620717411303772, false, 29, 29, 1180591620717411303772, 40
// RUN: execute 0x78::layout_references::run --args 23 --perturb layout=2
// CHECK: results: 14, 49, 134, 1180591620717411303772, false, 29, 29, 1180591620717411303772, 40
// RUN: execute 0x78::layout_references::run --args 23 --perturb layout=3
// CHECK: results: 14, 49, 134, 1180591620717411303772, false, 29, 29, 1180591620717411303772, 40
// RUN: execute 0x78::layout_references::run --args 23 --perturb layout=4
// CHECK: results: 14, 49, 134, 1180591620717411303772, false, 29, 29, 1180591620717411303772, 40
// RUN: execute 0x78::layout_references::run --args 23 --perturb layout=5
// CHECK: results: 14, 49, 134, 1180591620717411303772, false, 29, 29, 1180591620717411303772, 40
// RUN: execute 0x78::layout_references::run --args 23 --perturb layout=6
// CHECK: results: 14, 49, 134, 1180591620717411303772, false, 29, 29, 1180591620717411303772, 40

// RUN: execute 0x78::layout_references::run --args 23 --perturb skip=identity-moves
// CHECK: results: 14, 49, 134, 1180591620717411303772, false, 29, 29, 1180591620717411303772, 40
// RUN: execute 0x78::layout_references::run --args 23 --perturb skip=copy-prop
// CHECK: results: 14, 49, 134, 1180591620717411303772, false, 29, 29, 1180591620717411303772, 40
// RUN: execute 0x78::layout_references::run --args 23 --perturb skip=dce
// CHECK: results: 14, 49, 134, 1180591620717411303772, false, 29, 29, 1180591620717411303772, 40
// RUN: execute 0x78::layout_references::run --args 23 --perturb skip=renumber
// CHECK: results: 14, 49, 134, 1180591620717411303772, false, 29, 29, 1180591620717411303772, 40
// RUN: execute 0x78::layout_references::run --args 23 --perturb skip=fuse-field-chain
// CHECK: results: 14, 49, 134, 1180591620717411303772, false, 29, 29, 1180591620717411303772, 40
// RUN: execute 0x78::layout_references::run --args 23 --perturb skip=fuse-field
// CHECK: results: 14, 49, 134, 1180591620717411303772, false, 29, 29, 1180591620717411303772, 40
// RUN: execute 0x78::layout_references::run --args 23 --perturb skip=fuse-local-field
// CHECK: results: 14, 49, 134, 1180591620717411303772, false, 29, 29, 1180591620717411303772, 40
// RUN: execute 0x78::layout_references::run --args 23 --perturb skip=fuse-imm
// CHECK: results: 14, 49, 134, 1180591620717411303772, false, 29, 29, 1180591620717411303772, 40
// RUN: execute 0x78::layout_references::run --args 23 --perturb skip=fuse-cmp-branch
// CHECK: results: 14, 49, 134, 1180591620717411303772, false, 29, 29, 1180591620717411303772, 40
// RUN: execute 0x78::layout_references::run --args 23 --perturb skip=slot-reuse
// CHECK: results: 14, 49, 134, 1180591620717411303772, false, 29, 29, 1180591620717411303772, 40
// RUN: execute 0x78::layout_references::run --args 23 --perturb skip=stloc-coalesce
// CHECK: results: 14, 49, 134, 1180591620717411303772, false, 29, 29, 1180591620717411303772, 40
// RUN: execute 0x78::layout_references::run --args 23 --perturb skip=local-coalesce
// CHECK: results: 14, 49, 134, 1180591620717411303772, false, 29, 29, 1180591620717411303772, 40

// RUN: execute 0x78::layout_references::run --args 23 --perturb skip=identity-moves+copy-prop+dce+renumber
// CHECK: results: 14, 49, 134, 1180591620717411303772, false, 29, 29, 1180591620717411303772, 40
// RUN: execute 0x78::layout_references::run --args 23 --perturb skip=fuse-field-chain+fuse-field+fuse-local-field
// CHECK: results: 14, 49, 134, 1180591620717411303772, false, 29, 29, 1180591620717411303772, 40
// RUN: execute 0x78::layout_references::run --args 23 --perturb skip=fuse-imm+fuse-cmp-branch
// CHECK: results: 14, 49, 134, 1180591620717411303772, false, 29, 29, 1180591620717411303772, 40
// RUN: execute 0x78::layout_references::run --args 23 --perturb skip=slot-reuse+stloc-coalesce+local-coalesce
// CHECK: results: 14, 49, 134, 1180591620717411303772, false, 29, 29, 1180591620717411303772, 40
// RUN: execute 0x78::layout_references::run --args 23 --perturb skip=identity-moves+copy-prop+dce+renumber+fuse-field-chain+fuse-field+fuse-local-field+fuse-imm+fuse-cmp-branch+slot-reuse+stloc-coalesce+local-coalesce
// CHECK: results: 14, 49, 134, 1180591620717411303772, false, 29, 29, 1180591620717411303772, 40
// RUN: execute 0x78::layout_references::run --args 23 --perturb layout=7,skip=identity-moves+copy-prop+dce+renumber+fuse-field-chain+fuse-field+fuse-local-field+fuse-imm+fuse-cmp-branch+slot-reuse+stloc-coalesce+local-coalesce
// CHECK: results: 14, 49, 134, 1180591620717411303772, false, 29, 29, 1180591620717411303772, 40
// RUN: execute 0x78::layout_references::run --args 23 --perturb layout=8,skip=slot-reuse+stloc-coalesce+local-coalesce
// CHECK: results: 14, 49, 134, 1180591620717411303772, false, 29, 29, 1180591620717411303772, 40

// RUN: execute 0x78::layout_references::run --args 23 --perturb layout=10,gc
// CHECK: results: 14, 49, 134, 1180591620717411303772, false, 29, 29, 1180591620717411303772, 40
// RUN: execute 0x78::layout_references::run --args 23 --perturb layout=11,gc
// CHECK: results: 14, 49, 134, 1180591620717411303772, false, 29, 29, 1180591620717411303772, 40
// RUN: execute 0x78::layout_references::run --args 23 --perturb poison,layout=12,gc
// CHECK: results: 14, 49, 134, 1180591620717411303772, false, 29, 29, 1180591620717411303772, 40
// RUN: execute 0x78::layout_references::run --args 23 --perturb poison,layout=13,gc
// CHECK: results: 14, 49, 134, 1180591620717411303772, false, 29, 29, 1180591620717411303772, 40

// RUN: execute 0x78::layout_references::live_across_allocation --args 23
// CHECK: results: 6, 183, 882
// RUN: execute 0x78::layout_references::live_across_allocation --args 23 --perturb layout=1,gc
// CHECK: results: 6, 183, 882
// RUN: execute 0x78::layout_references::live_across_allocation --args 23 --perturb layout=2,gc
// CHECK: results: 6, 183, 882
// RUN: execute 0x78::layout_references::live_across_allocation --args 23 --perturb poison,layout=3,gc
// CHECK: results: 6, 183, 882
// RUN: execute 0x78::layout_references::live_across_allocation --args 23 --perturb poison,layout=4,gc
// CHECK: results: 6, 183, 882

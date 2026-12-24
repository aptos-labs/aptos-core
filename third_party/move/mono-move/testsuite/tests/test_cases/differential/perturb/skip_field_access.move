// Field accesses traverse up to three levels of nested structs and enums.
// References to fields are used immediately, stored in locals, or passed to
// a callee that writes through them. Reads and writes must select the same
// fields under a randomized layout and with specializer passes skipped
// individually or in groups.

// RUN: publish
module 0x79::skip_field_access {
    struct Leaf has copy, drop {
        pad: u8,
        value: u64,
        small: u16,
    }

    struct Mid has copy, drop {
        leaf: Leaf,
        count: u32,
    }

    struct Top has copy, drop {
        flag: bool,
        mid: Mid,
        total: u128,
    }

    enum Shape has copy, drop {
        Circle { radius: u64 },
        Rect { width: u64, height: u64 },
    }

    fun make(seed: u64): Top {
        Top {
            flag: seed % 2 == 0,
            mid: Mid { leaf: Leaf { pad: 1, value: seed, small: 2 }, count: 3 },
            total: 4,
        }
    }

    fun add_to(target: &mut u64, by: u64) {
        *target = *target + by;
    }

    fun read(source: &u64): u64 {
        *source
    }

    fun local_chains(seed: u64): u128 {
        let top = make(seed);
        top.total = top.total + 1;
        top.mid.count = top.mid.count + 2;
        top.mid.leaf.value = top.mid.leaf.value * 3;
        top.mid.leaf.small = top.mid.leaf.small + (top.mid.count as u16);
        add_to(&mut top.mid.leaf.value, 7);
        let leaf = &top.mid.leaf;
        let sum = leaf.value + (leaf.pad as u64);
        (sum as u128) + top.total + (top.mid.count as u128) + (top.mid.leaf.small as u128)
            + (read(&top.mid.leaf.value) as u128)
    }

    fun ref_chains(top: &mut Top, by: u64): u64 {
        top.mid.leaf.value = top.mid.leaf.value + by;
        let count = &mut top.mid.count;
        *count = *count * 2;
        let leaf = &mut top.mid.leaf;
        leaf.pad = leaf.pad + 1;
        top.flag = !top.flag;
        top.mid.leaf.value + (top.mid.count as u64)
    }

    fun area(shape: &Shape): u64 {
        match (shape) {
            Shape::Circle { radius } => *radius * *radius * 3,
            Shape::Rect { width, height } => *width * *height,
        }
    }

    fun grow(shape: &mut Shape, by: u64) {
        match (shape) {
            Shape::Circle { radius } => *radius = *radius + by,
            Shape::Rect { width, height: _ } => *width = *width + by,
        }
    }

    fun shapes(seed: u64): u64 {
        let circle = Shape::Circle { radius: seed % 10 + 1 };
        let rect = Shape::Rect { width: seed % 7 + 2, height: 3 };
        grow(&mut circle, 2);
        grow(&mut rect, 1);
        area(&circle) + area(&rect) * 100
    }

    public fun run(seed: u64): (u128, u64, bool, u8, u32, u64) {
        let first = local_chains(seed);
        let top = make(seed + 1);
        let second = ref_chains(&mut top, 5);
        let third = shapes(seed);
        (first, second, top.flag, top.mid.leaf.pad, top.mid.count, third)
    }
}

// RUN: execute 0x79::skip_field_access::run --args 9
// CHECK: results: 86, 21, false, 2, 6, 1932

// RUN: execute 0x79::skip_field_access::run --args 9 --perturb layout=1
// CHECK: results: 86, 21, false, 2, 6, 1932
// RUN: execute 0x79::skip_field_access::run --args 9 --perturb layout=2
// CHECK: results: 86, 21, false, 2, 6, 1932
// RUN: execute 0x79::skip_field_access::run --args 9 --perturb layout=3
// CHECK: results: 86, 21, false, 2, 6, 1932
// RUN: execute 0x79::skip_field_access::run --args 9 --perturb layout=4
// CHECK: results: 86, 21, false, 2, 6, 1932
// RUN: execute 0x79::skip_field_access::run --args 9 --perturb layout=5
// CHECK: results: 86, 21, false, 2, 6, 1932
// RUN: execute 0x79::skip_field_access::run --args 9 --perturb layout=6
// CHECK: results: 86, 21, false, 2, 6, 1932

// RUN: execute 0x79::skip_field_access::run --args 9 --perturb skip=identity-moves
// CHECK: results: 86, 21, false, 2, 6, 1932
// RUN: execute 0x79::skip_field_access::run --args 9 --perturb skip=copy-prop
// CHECK: results: 86, 21, false, 2, 6, 1932
// RUN: execute 0x79::skip_field_access::run --args 9 --perturb skip=dce
// CHECK: results: 86, 21, false, 2, 6, 1932
// RUN: execute 0x79::skip_field_access::run --args 9 --perturb skip=renumber
// CHECK: results: 86, 21, false, 2, 6, 1932
// RUN: execute 0x79::skip_field_access::run --args 9 --perturb skip=fuse-field-chain
// CHECK: results: 86, 21, false, 2, 6, 1932
// RUN: execute 0x79::skip_field_access::run --args 9 --perturb skip=fuse-field
// CHECK: results: 86, 21, false, 2, 6, 1932
// RUN: execute 0x79::skip_field_access::run --args 9 --perturb skip=fuse-local-field
// CHECK: results: 86, 21, false, 2, 6, 1932
// RUN: execute 0x79::skip_field_access::run --args 9 --perturb skip=fuse-imm
// CHECK: results: 86, 21, false, 2, 6, 1932
// RUN: execute 0x79::skip_field_access::run --args 9 --perturb skip=fuse-cmp-branch
// CHECK: results: 86, 21, false, 2, 6, 1932
// RUN: execute 0x79::skip_field_access::run --args 9 --perturb skip=slot-reuse
// CHECK: results: 86, 21, false, 2, 6, 1932
// RUN: execute 0x79::skip_field_access::run --args 9 --perturb skip=stloc-coalesce
// CHECK: results: 86, 21, false, 2, 6, 1932
// RUN: execute 0x79::skip_field_access::run --args 9 --perturb skip=local-coalesce
// CHECK: results: 86, 21, false, 2, 6, 1932

// RUN: execute 0x79::skip_field_access::run --args 9 --perturb skip=identity-moves+copy-prop+dce+renumber
// CHECK: results: 86, 21, false, 2, 6, 1932
// RUN: execute 0x79::skip_field_access::run --args 9 --perturb skip=fuse-field-chain+fuse-field+fuse-local-field
// CHECK: results: 86, 21, false, 2, 6, 1932
// RUN: execute 0x79::skip_field_access::run --args 9 --perturb skip=fuse-imm+fuse-cmp-branch
// CHECK: results: 86, 21, false, 2, 6, 1932
// RUN: execute 0x79::skip_field_access::run --args 9 --perturb skip=slot-reuse+stloc-coalesce+local-coalesce
// CHECK: results: 86, 21, false, 2, 6, 1932
// RUN: execute 0x79::skip_field_access::run --args 9 --perturb skip=identity-moves+copy-prop+dce+renumber+fuse-field-chain+fuse-field+fuse-local-field+fuse-imm+fuse-cmp-branch+slot-reuse+stloc-coalesce+local-coalesce
// CHECK: results: 86, 21, false, 2, 6, 1932
// RUN: execute 0x79::skip_field_access::run --args 9 --perturb layout=7,skip=identity-moves+copy-prop+dce+renumber+fuse-field-chain+fuse-field+fuse-local-field+fuse-imm+fuse-cmp-branch+slot-reuse+stloc-coalesce+local-coalesce
// CHECK: results: 86, 21, false, 2, 6, 1932
// RUN: execute 0x79::skip_field_access::run --args 9 --perturb layout=8,skip=slot-reuse+stloc-coalesce+local-coalesce
// CHECK: results: 86, 21, false, 2, 6, 1932

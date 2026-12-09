// An uncalled function copies `Top`, whose `u8` field count doubles at each level.
// Checks that the module loads and that a write to a copy of `S1` leaves the original field unchanged.

// RUN: publish --print(stackless,micro-ops,frame-layout)
module 0x42::deep_chain_scalar_copy {
    struct S0 has copy, drop { a: u8, b: u8 }
    struct S1 has copy, drop { a: S0, b: S0 }
    struct S2 has copy, drop { a: S1, b: S1 }
    struct S3 has copy, drop { a: S2, b: S2 }
    struct S4 has copy, drop { a: S3, b: S3 }
    struct S5 has copy, drop { a: S4, b: S4 }
    struct S6 has copy, drop { a: S5, b: S5 }
    struct S7 has copy, drop { a: S6, b: S6 }
    struct S8 has copy, drop { a: S7, b: S7 }
    struct S9 has copy, drop { a: S8, b: S8 }
    struct S10 has copy, drop { a: S9, b: S9 }
    struct S11 has copy, drop { a: S10, b: S10 }
    struct S12 has copy, drop { a: S11, b: S11 }
    struct S13 has copy, drop { a: S12, b: S12 }
    struct S14 has copy, drop { a: S13, b: S13 }
    struct S15 has copy, drop { a: S14, b: S14 }
    struct S16 has copy, drop { a: S15, b: S15 }
    struct S17 has copy, drop { a: S16, b: S16 }
    struct S18 has copy, drop { a: S17, b: S17 }
    struct S19 has copy, drop { a: S18, b: S18 }
    struct S20 has copy, drop { a: S19, b: S19 }
    struct S21 has copy, drop { a: S20, b: S20 }
    struct S22 has copy, drop { a: S21, b: S21 }
    struct S23 has copy, drop { a: S22, b: S22 }
    struct S24 has copy, drop { a: S23, b: S23 }
    struct S25 has copy, drop { a: S24, b: S24 }
    struct S26 has copy, drop { a: S25, b: S25 }
    struct S27 has copy, drop { a: S26, b: S26 }
    struct S28 has copy, drop { a: S27, b: S27 }
    struct S29 has copy, drop { a: S28, b: S28 }
    struct S30 has copy, drop { a: S29, b: S29 }
    struct S31 has copy, drop { a: S30, b: S30 }
    struct S32 has copy, drop { a: S31, b: S31 }
    struct S33 has copy, drop { a: S32, b: S32 }
    struct S34 has copy, drop { a: S33, b: S33 }
    struct S35 has copy, drop { a: S34, b: S34 }
    struct S36 has copy, drop { a: S35, b: S35 }
    struct S37 has copy, drop { a: S36, b: S36 }
    struct S38 has copy, drop { a: S37, b: S37 }
    struct Top has copy, drop { a: S38, b: S38 }

    fun twice(value: Top): (Top, Top) { (copy value, value) }

    public fun probe(seed: u8): u64 {
        let low = S0 { a: seed, b: 2 };
        let original = S1 { a: copy low, b: low };
        let changed = copy original;
        changed.a.a = 9;
        (original.a.a as u64) * 100 + (changed.a.a as u64) * 10 + (changed.b.b as u64)
    }
}

// RUN: execute 0x42::deep_chain_scalar_copy::probe --args 5
// CHECK: results: 592

// A branch that is not taken holds `Top`, a huge struct of nested structs, in a local. Checks
// that V1 returns false while MonoMove, which reserves space for every local when the function
// is called, reports a stack overflow.

// RUN: publish
module 0x42::deep_chain_local {
    struct S0 has store, drop, copy { a: vector<u8>, b: vector<u8> }
    struct S1 has store, drop, copy { a: S0, b: S0 }
    struct S2 has store, drop, copy { a: S1, b: S1 }
    struct S3 has store, drop, copy { a: S2, b: S2 }
    struct S4 has store, drop, copy { a: S3, b: S3 }
    struct S5 has store, drop, copy { a: S4, b: S4 }
    struct S6 has store, drop, copy { a: S5, b: S5 }
    struct S7 has store, drop, copy { a: S6, b: S6 }
    struct S8 has store, drop, copy { a: S7, b: S7 }
    struct S9 has store, drop, copy { a: S8, b: S8 }
    struct S10 has store, drop, copy { a: S9, b: S9 }
    struct S11 has store, drop, copy { a: S10, b: S10 }
    struct S12 has store, drop, copy { a: S11, b: S11 }
    struct S13 has store, drop, copy { a: S12, b: S12 }
    struct S14 has store, drop, copy { a: S13, b: S13 }
    struct S15 has store, drop, copy { a: S14, b: S14 }
    struct S16 has store, drop, copy { a: S15, b: S15 }
    struct S17 has store, drop, copy { a: S16, b: S16 }
    struct S18 has store, drop, copy { a: S17, b: S17 }
    struct S19 has store, drop, copy { a: S18, b: S18 }
    struct S20 has store, drop, copy { a: S19, b: S19 }
    struct S21 has store, drop, copy { a: S20, b: S20 }
    struct S22 has store, drop, copy { a: S21, b: S21 }
    struct S23 has store, drop, copy { a: S22, b: S22 }
    struct S24 has store, drop, copy { a: S23, b: S23 }
    struct S25 has store, drop, copy { a: S24, b: S24 }
    struct S26 has store, drop, copy { a: S25, b: S25 }
    struct Top has key, store, drop, copy { a: S26, b: S26 }

    fun touch(_top: &Top) {}

    public fun probe(addr: address): bool acquires Top {
        if (addr == @0x1) {
            let top = move_from<Top>(addr);
            touch(&top);
        };
        false
    }
}

// RUN: execute 0x42::deep_chain_local::probe --args 0x42
// CHECK-V1: results: false
// CHECK-V2: error: stack overflow

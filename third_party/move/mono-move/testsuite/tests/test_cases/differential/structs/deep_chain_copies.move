// A branch that is not taken copies `Top`, a large struct of nested structs, many times.
// Checks that both VMs return false.

// RUN: publish
module 0x42::deep_chain_copies {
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
    struct Top has key, store, drop, copy { a: S13, b: S13 }

    fun eat(_top: Top) {}

    public fun probe(addr: address): bool acquires Top {
        if (addr == @0x1) {
            let top = move_from<Top>(addr);
            eat(copy top);
            eat(copy top);
            eat(copy top);
            eat(copy top);
            eat(copy top);
            eat(copy top);
            eat(copy top);
            eat(copy top);
            eat(copy top);
            eat(copy top);
            eat(copy top);
            eat(copy top);
            eat(copy top);
            eat(copy top);
            eat(copy top);
            eat(copy top);
            eat(copy top);
            eat(copy top);
            eat(copy top);
            eat(copy top);
            eat(copy top);
            eat(copy top);
            eat(copy top);
            eat(copy top);
            eat(copy top);
            eat(copy top);
            eat(copy top);
            eat(copy top);
            eat(copy top);
            eat(copy top);
            eat(copy top);
            eat(copy top);
            eat(copy top);
            eat(copy top);
            eat(copy top);
            eat(copy top);
            eat(copy top);
            eat(copy top);
            eat(copy top);
            eat(copy top);
            eat(copy top);
            eat(copy top);
            eat(copy top);
            eat(copy top);
            eat(copy top);
            eat(copy top);
            eat(copy top);
            eat(copy top);
            eat(copy top);
            eat(copy top);
        };
        false
    }
}

// Skipping optimizations can make `probe` exceed MonoMove's stack limit before returning `false`.
// RUN: execute 0x42::deep_chain_copies::probe --args 0x42 --perturb none
// CHECK: results: false

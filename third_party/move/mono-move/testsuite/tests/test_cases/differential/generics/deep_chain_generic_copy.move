// The uncalled functions copy `Top<u8>`, `Top<vector<u8>>`, and `Top<T>`.
// Checks that the module loads with all three forms and that writing to a copy of `S1<u8>`
// leaves the original field unchanged.

// RUN: publish --print(stackless,micro-ops,frame-layout)
module 0x42::deep_chain_generic_copy {
    struct S0<T> has copy, drop { a: T, b: T }
    struct S1<T> has copy, drop { a: S0<T>, b: S0<T> }
    struct S2<T> has copy, drop { a: S1<T>, b: S1<T> }
    struct S3<T> has copy, drop { a: S2<T>, b: S2<T> }
    struct S4<T> has copy, drop { a: S3<T>, b: S3<T> }
    struct S5<T> has copy, drop { a: S4<T>, b: S4<T> }
    struct S6<T> has copy, drop { a: S5<T>, b: S5<T> }
    struct S7<T> has copy, drop { a: S6<T>, b: S6<T> }
    struct S8<T> has copy, drop { a: S7<T>, b: S7<T> }
    struct S9<T> has copy, drop { a: S8<T>, b: S8<T> }
    struct S10<T> has copy, drop { a: S9<T>, b: S9<T> }
    struct S11<T> has copy, drop { a: S10<T>, b: S10<T> }
    struct S12<T> has copy, drop { a: S11<T>, b: S11<T> }
    struct S13<T> has copy, drop { a: S12<T>, b: S12<T> }
    struct S14<T> has copy, drop { a: S13<T>, b: S13<T> }
    struct S15<T> has copy, drop { a: S14<T>, b: S14<T> }
    struct S16<T> has copy, drop { a: S15<T>, b: S15<T> }
    struct S17<T> has copy, drop { a: S16<T>, b: S16<T> }
    struct S18<T> has copy, drop { a: S17<T>, b: S17<T> }
    struct S19<T> has copy, drop { a: S18<T>, b: S18<T> }
    struct S20<T> has copy, drop { a: S19<T>, b: S19<T> }
    struct S21<T> has copy, drop { a: S20<T>, b: S20<T> }
    struct S22<T> has copy, drop { a: S21<T>, b: S21<T> }
    struct S23<T> has copy, drop { a: S22<T>, b: S22<T> }
    struct S24<T> has copy, drop { a: S23<T>, b: S23<T> }
    struct S25<T> has copy, drop { a: S24<T>, b: S24<T> }
    struct S26<T> has copy, drop { a: S25<T>, b: S25<T> }
    struct S27<T> has copy, drop { a: S26<T>, b: S26<T> }
    struct S28<T> has copy, drop { a: S27<T>, b: S27<T> }
    struct S29<T> has copy, drop { a: S28<T>, b: S28<T> }
    struct S30<T> has copy, drop { a: S29<T>, b: S29<T> }
    struct S31<T> has copy, drop { a: S30<T>, b: S30<T> }
    struct S32<T> has copy, drop { a: S31<T>, b: S31<T> }
    struct S33<T> has copy, drop { a: S32<T>, b: S32<T> }
    struct S34<T> has copy, drop { a: S33<T>, b: S33<T> }
    struct S35<T> has copy, drop { a: S34<T>, b: S34<T> }
    struct S36<T> has copy, drop { a: S35<T>, b: S35<T> }
    struct S37<T> has copy, drop { a: S36<T>, b: S36<T> }
    struct S38<T> has copy, drop { a: S37<T>, b: S37<T> }
    struct Top<T> has copy, drop { a: S38<T>, b: S38<T> }

    fun twice_scalar(value: Top<u8>): (Top<u8>, Top<u8>) { (copy value, value) }

    fun twice_vector(value: Top<vector<u8>>): (Top<vector<u8>>, Top<vector<u8>>) {
        (copy value, value)
    }

    fun twice_generic<T: copy + drop>(value: Top<T>): (Top<T>, Top<T>) { (copy value, value) }

    public fun probe(seed: u8): u64 {
        let low = S0<u8> { a: seed, b: 2 };
        let original = S1<u8> { a: copy low, b: low };
        let changed = copy original;
        changed.a.a = 9;
        (original.a.a as u64) * 100 + (changed.a.a as u64) * 10 + (changed.b.b as u64)
    }
}

// RUN: execute 0x42::deep_chain_generic_copy::probe --args 5
// CHECK: results: 592

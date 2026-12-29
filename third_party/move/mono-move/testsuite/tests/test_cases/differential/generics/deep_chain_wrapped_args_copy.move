// Each path from `Top<T>` to `S0` wraps `T` in a distinct sequence of `Left` and `Right` types.
// Checks that the module loads with functions that copy `Top<u8>` and `Top<vector<u8>>` and
// that writing to a copy of `S1<u8>` leaves the original field unchanged.

// RUN: publish --print(stackless)
module 0x42::deep_chain_wrapped_args_copy {
    struct Left<T> has copy, drop { value: T }
    struct Right<T> has copy, drop { value: T }
    struct S0<T> has copy, drop { a: T, b: T }
    struct S1<T> has copy, drop { a: S0<Left<T>>, b: S0<Right<T>> }
    struct S2<T> has copy, drop { a: S1<Left<T>>, b: S1<Right<T>> }
    struct S3<T> has copy, drop { a: S2<Left<T>>, b: S2<Right<T>> }
    struct S4<T> has copy, drop { a: S3<Left<T>>, b: S3<Right<T>> }
    struct S5<T> has copy, drop { a: S4<Left<T>>, b: S4<Right<T>> }
    struct S6<T> has copy, drop { a: S5<Left<T>>, b: S5<Right<T>> }
    struct S7<T> has copy, drop { a: S6<Left<T>>, b: S6<Right<T>> }
    struct S8<T> has copy, drop { a: S7<Left<T>>, b: S7<Right<T>> }
    struct S9<T> has copy, drop { a: S8<Left<T>>, b: S8<Right<T>> }
    struct S10<T> has copy, drop { a: S9<Left<T>>, b: S9<Right<T>> }
    struct S11<T> has copy, drop { a: S10<Left<T>>, b: S10<Right<T>> }
    struct S12<T> has copy, drop { a: S11<Left<T>>, b: S11<Right<T>> }
    struct S13<T> has copy, drop { a: S12<Left<T>>, b: S12<Right<T>> }
    struct S14<T> has copy, drop { a: S13<Left<T>>, b: S13<Right<T>> }
    struct S15<T> has copy, drop { a: S14<Left<T>>, b: S14<Right<T>> }
    struct S16<T> has copy, drop { a: S15<Left<T>>, b: S15<Right<T>> }
    struct S17<T> has copy, drop { a: S16<Left<T>>, b: S16<Right<T>> }
    struct S18<T> has copy, drop { a: S17<Left<T>>, b: S17<Right<T>> }
    struct S19<T> has copy, drop { a: S18<Left<T>>, b: S18<Right<T>> }
    struct S20<T> has copy, drop { a: S19<Left<T>>, b: S19<Right<T>> }
    struct S21<T> has copy, drop { a: S20<Left<T>>, b: S20<Right<T>> }
    struct S22<T> has copy, drop { a: S21<Left<T>>, b: S21<Right<T>> }
    struct S23<T> has copy, drop { a: S22<Left<T>>, b: S22<Right<T>> }
    struct S24<T> has copy, drop { a: S23<Left<T>>, b: S23<Right<T>> }
    struct S25<T> has copy, drop { a: S24<Left<T>>, b: S24<Right<T>> }
    struct S26<T> has copy, drop { a: S25<Left<T>>, b: S25<Right<T>> }
    struct S27<T> has copy, drop { a: S26<Left<T>>, b: S26<Right<T>> }
    struct S28<T> has copy, drop { a: S27<Left<T>>, b: S27<Right<T>> }
    struct S29<T> has copy, drop { a: S28<Left<T>>, b: S28<Right<T>> }
    struct S30<T> has copy, drop { a: S29<Left<T>>, b: S29<Right<T>> }
    struct S31<T> has copy, drop { a: S30<Left<T>>, b: S30<Right<T>> }
    struct S32<T> has copy, drop { a: S31<Left<T>>, b: S31<Right<T>> }
    struct S33<T> has copy, drop { a: S32<Left<T>>, b: S32<Right<T>> }
    struct S34<T> has copy, drop { a: S33<Left<T>>, b: S33<Right<T>> }
    struct S35<T> has copy, drop { a: S34<Left<T>>, b: S34<Right<T>> }
    struct S36<T> has copy, drop { a: S35<Left<T>>, b: S35<Right<T>> }
    struct S37<T> has copy, drop { a: S36<Left<T>>, b: S36<Right<T>> }
    struct S38<T> has copy, drop { a: S37<Left<T>>, b: S37<Right<T>> }
    struct Top<T> has copy, drop { a: S38<Left<T>>, b: S38<Right<T>> }

    fun twice_scalar(value: Top<u8>): (Top<u8>, Top<u8>) { (copy value, value) }

    fun twice_vector(value: Top<vector<u8>>): (Top<vector<u8>>, Top<vector<u8>>) {
        (copy value, value)
    }

    public fun probe(seed: u8): u64 {
        let original = S1<u8> {
            a: S0 { a: Left { value: seed }, b: Left { value: 2 } },
            b: S0 { a: Right { value: 3 }, b: Right { value: 4 } },
        };
        let changed = copy original;
        changed.a.a.value = 9;
        (original.a.a.value as u64) * 100 + (changed.a.a.value as u64) * 10
            + (changed.b.b.value as u64)
    }
}

// RUN: execute 0x42::deep_chain_wrapped_args_copy::probe --args 5
// CHECK: results: 594

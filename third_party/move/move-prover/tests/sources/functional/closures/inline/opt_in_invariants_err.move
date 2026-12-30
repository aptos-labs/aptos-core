// Misuse of the `[opt_in]` property and of `pragma inline_opt_in_invariants`.
module 0x42::opt_in_invariants_err {
    // Not in an inline function.
    fun regular(n: u64): u64 {
        let i = 0;
        while (i < n) {
            i = i + 1;
        } spec {
            invariant [opt_in] i <= n;
        };
        i
    }

    inline fun walk(n: u64): u64 {
        let i = 0;
        while (i < n) {
            i = i + 1;
        } spec {
            // The value must be a boolean.
            invariant [opt_in = 3] i <= n;
        };
        spec {
            // Not a loop invariant.
            assert [opt_in] i == n;
        };
        i
    }
    spec walk {
        // Not a loop invariant.
        ensures [opt_in] result == n;
    }

    fun caller(n: u64): u64 {
        walk(n)
    }
    spec caller {
        // The value must be a boolean.
        pragma inline_opt_in_invariants = 1;
    }

    struct S has drop { x: u64 }
    spec S {
        invariant [opt_in] x > 0;
    }
}

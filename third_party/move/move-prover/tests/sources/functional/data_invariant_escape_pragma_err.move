// The pragma `unpacked_mut_params` cannot be used where the exit check of the function does
// not cover the invariant: the type of the parameter contains a type parameter.
module 0x42::data_invariant_escape_pragma_err {
    struct P has copy, drop { n: u64 }
    spec P { invariant n == 0; }

    fun keep<T>(_x: &mut T) {}
    spec keep {
        pragma opaque;
        pragma unpacked_mut_params; // error
        aborts_if false;
        ensures _x == old(_x);
    }

    // Would verify otherwise, although the result is 1 when `p.n == 1` on entry.
    fun classify(p: &mut P): u64 {
        if (p.n == 0) { return 0 };
        keep(p);
        p.n = 0;
        1
    }
    spec classify {
        pragma unpacked_mut_params;
        aborts_if false;
        ensures result == 0;
    }
}

// Nor on a native function, which has no body at whose exit the invariant would be checked.
module 0x42::data_invariant_escape_native_err {
    struct P has copy, drop { n: u64 }
    spec P { invariant n == 0; }

    native fun keep(x: &mut P);
    spec keep {
        pragma opaque;
        pragma unpacked_mut_params; // error
        aborts_if false;
        ensures x == old(x);
    }
}

// Nor on a function with a loop: the loop head assumes the invariant of what the loop writes
// through, so the exit check would pass on a struct that was broken on entry.
module 0x42::data_invariant_escape_loop_err {
    struct S has drop { x: u64 }
    spec S { invariant x > 0; }

    fun spin(s: &mut S, n: u64) {
        let i = 0;
        while (i < n) {
            s.x = s.x + 0;
            i = i + 1;
        }
    }
    spec spin {
        pragma unpacked_mut_params; // error
    }

    // Would verify otherwise, although `s.x` is 0 on return.
    fun call(s: &mut S) {
        s.x = 0;
        spin(s, 0);
    }
    spec call {
        ensures s.x > 0;
    }
}

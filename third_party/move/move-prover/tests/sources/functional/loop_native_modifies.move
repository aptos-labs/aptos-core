// Tests that a loop calling a native function havocs, at the loop header, the
// memory the native's contract allows it to modify: its `modifies` frame and
// the `modifies_of` frames of its function-typed parameters. Without that
// havoc, the false frame claims below verify.
module 0x42::loop_native_modifies {
    struct Book has key { n: u64 }
    struct Shelf has key { n: u64 }

    native fun nat_bump(a: address);
    spec nat_bump {
        pragma opaque;
        modifies global<Book>(a);
        ensures exists<Book>(a);
        ensures global<Book>(a).n == old(global<Book>(a).n) + 1;
    }

    // Each iteration increments Book: the false frame claim must fail.
    fun loop_native_fails(a: address) {
        let i = 0;
        while (i < 2) {
            nat_bump(a);
            i = i + 1;
        }
    }
    spec loop_native_fails {
        pragma aborts_if_is_partial = true;
        ensures global<Book>(a).n == old(global<Book>(a).n);
    }

    // Control: the same call once, without a loop.
    fun native_once_fails(a: address) {
        nat_bump(a);
    }
    spec native_once_fails {
        pragma aborts_if_is_partial = true;
        ensures global<Book>(a).n == old(global<Book>(a).n);
    }

    // Memory outside the native's frame stays framed across the loop.
    fun loop_native_untouched_framed(a: address) {
        let i = 0;
        while (i < 2) {
            nat_bump(a);
            i = i + 1;
        }
    }
    spec loop_native_untouched_framed {
        pragma aborts_if_is_partial = true;
        ensures global<Shelf>(a) == old(global<Shelf>(a));
    }

    // Loop invariants recover the exact final value.
    fun loop_native_with_invariant(a: address) {
        let i = 0;
        while ({
            spec {
                invariant i <= 2;
                invariant exists<Book>(a);
                invariant global<Book>(a).n == old(global<Book>(a).n) + i;
            };
            i < 2
        }) {
            nat_bump(a);
            i = i + 1;
        }
    }
    spec loop_native_with_invariant {
        pragma aborts_if_is_partial = true;
        requires exists<Book>(a);
        ensures global<Book>(a).n == old(global<Book>(a).n) + 2;
    }

    // A native that may invoke its function-typed parameter, declared to
    // modify Book.
    native fun nat_apply(f: |address| has copy + drop, a: address);
    spec nat_apply {
        pragma opaque;
        modifies_of<f>(x: address) Book[x];
    }

    fun bump(a: address) {
        if (exists<Book>(a) && Book[a].n < 18446744073709551615) {
            Book[a].n = Book[a].n + 1;
        }
    }
    spec bump {
        pragma opaque;
        modifies Book[a];
        aborts_if false;
    }

    // The closure passed to the native writes Book in each iteration: the
    // false frame claim must fail.
    fun loop_native_fun_param_fails(a: address) {
        let i = 0;
        while (i < 2) {
            nat_apply(|x| bump(x), a);
            i = i + 1;
        }
    }
    spec loop_native_fun_param_fails {
        pragma aborts_if_is_partial = true;
        ensures global<Book>(a).n == old(global<Book>(a).n);
    }

    // Control: the same call once, without a loop.
    fun native_fun_param_once_fails(a: address) {
        nat_apply(|x| bump(x), a);
    }
    spec native_fun_param_once_fails {
        pragma aborts_if_is_partial = true;
        ensures global<Book>(a).n == old(global<Book>(a).n);
    }

    // No other function value of this type writes Book.
    native fun nat_add(a: address, k: u64);
    spec nat_add {
        pragma opaque;
        modifies global<Book>(a);
    }

    // The native is invoked through a function value: the false frame claim
    // must fail.
    fun loop_native_closure_fails(a: address) {
        let f: |address, u64| has copy + drop = nat_add;
        let i = 0;
        while (i < 2) {
            f(a, 1);
            i = i + 1;
        }
    }
    spec loop_native_closure_fails {
        pragma aborts_if_is_partial = true;
        ensures global<Book>(a).n == old(global<Book>(a).n);
    }
}

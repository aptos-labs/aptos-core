// exclude_for: lean
// The expected output of this test is specific to the Boogie backend.
//
// A callback stored in a field of an enum variant, with a frame that names the
// resource it may write. Names: `t_` holds and must be proved,
// `f_` does not hold and must be rejected.
module 0x42::fun_field_frame_enum_variant {
    struct Book has key { n: u64 }
    struct Side has key { m: u64 }

    enum Callbacks has copy, drop {
        V1 {
            on_fill: |address| has copy + drop,
        }
    }
    spec Callbacks {
        modifies_of<on_fill>(x: address) Book[x];
    }

    fun bump(a: address) acquires Book {
        Book[a].n = Book[a].n + 1;
    }
    spec bump {
        pragma opaque;
        modifies Book[a];
        aborts_if !exists<Book>(a);
        aborts_if Book[a].n + 1 > MAX_U64;
        ensures exists<Book>(a);
        ensures Book[a].n == old(Book[a].n) + 1;
    }

    fun new(on_fill: |address| has copy + drop): Callbacks {
        Callbacks::V1 { on_fill }
    }
    spec new {
        modifies_of<on_fill>(x: address) Book[x];
    }

    // Opaque.
    fun run(cb: &Callbacks, a: address) {
        (cb.on_fill)(a)
    }
    spec run {
        pragma opaque;
        pragma aborts_if_is_partial = true;
    }

    // Not opaque.
    fun run_open(cb: &Callbacks, a: address) {
        (cb.on_fill)(a)
    }

    // Not opaque, with a loop around a call that is not opaque either.
    fun run_loop(cb: &Callbacks, a: address, k: u64) {
        let i = 0;
        while (i < k) {
            run_open(cb, a);
            i = i + 1;
        }
    }

    // Not opaque, one level above the opaque call.
    fun mid(cb: &Callbacks, a: address) {
        run(cb, a)
    }

    fun f_opaque_keeps(a: address) acquires Book {
        let cb = new(|x| bump(x));
        run(&cb, a);
    }
    spec f_opaque_keeps {
        pragma aborts_if_is_partial = true;
        ensures Book[a].n == old(Book[a].n);
    }

    fun f_mid_keeps(a: address) acquires Book {
        let cb = new(|x| bump(x));
        mid(&cb, a);
    }
    spec f_mid_keeps {
        pragma aborts_if_is_partial = true;
        ensures Book[a].n == old(Book[a].n);
    }

    fun f_loop_keeps(a: address, k: u64) acquires Book {
        let cb = new(|x| bump(x));
        run_loop(&cb, a, k);
    }
    spec f_loop_keeps {
        pragma aborts_if_is_partial = true;
        requires k == 2;
        ensures Book[a].n == old(Book[a].n);
    }

    fun f_twice_no_abort(a: address) acquires Book {
        let cb = new(|x| bump(x));
        run(&cb, a);
        run(&cb, a);
    }
    spec f_twice_no_abort {
        pragma aborts_if_is_partial = true;
        ensures false;
    }

    // The frame names Book only: another resource is kept.
    fun t_side_kept(a: address) acquires Book {
        let cb = new(|x| bump(x));
        run(&cb, a);
        mid(&cb, a);
    }
    spec t_side_kept {
        pragma aborts_if_is_partial = true;
        ensures Side[a].m == old(Side[a].m);
    }

    // Seen through the function that is not opaque, the effect is exact.
    fun t_open_adds(a: address) acquires Book {
        let cb = new(|x| bump(x));
        run_open(&cb, a);
    }
    spec t_open_adds {
        pragma aborts_if_is_partial = true;
        ensures Book[a].n == old(Book[a].n) + 1;
    }
}

// exclude_for: lean
// The expected output of this test is specific to the Boogie backend.
//
// A loop runs a closure of one function type whose target runs a callback field, of another
// function type, framed `modifies_of<f> *`. The loop must havoc what the field may write, for
// a variant field of an enum as for a struct field. Names: `t_` holds and must be proved,
// `f_` does not hold and must be rejected.
module 0x42::fun_field_frame_wildcard_loop {
    struct Book has key { n: u64 }

    enum Cbs has copy, drop {
        V1 { on_fill: |address| has copy + drop }
    }
    spec Cbs {
        modifies_of<on_fill> *;
    }

    struct SCbs has copy, drop {
        on_fill: |address| has copy + drop,
    }
    spec SCbs {
        modifies_of<on_fill> *;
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

    fun go(cb: &Cbs, a: address) {
        (cb.on_fill)(a)
    }
    spec go {
        pragma aborts_if_is_partial = true;
    }

    fun step(cb: Cbs, a: address, _i: u64) {
        go(&cb, a)
    }
    spec step {
        pragma aborts_if_is_partial = true;
    }

    fun s_go(cb: &SCbs, a: address) {
        (cb.on_fill)(a)
    }
    spec s_go {
        pragma aborts_if_is_partial = true;
    }

    fun s_step(cb: SCbs, a: address, _i: u64) {
        s_go(&cb, a)
    }
    spec s_step {
        pragma aborts_if_is_partial = true;
    }

    // Two iterations each run `bump`: Book changes.
    fun f_loop_enum(a: address, k: u64) acquires Book {
        let cb = Cbs::V1 { on_fill: |x| bump(x) };
        let w: |u64| has copy + drop = |i| step(cb, a, i);
        let i = 0;
        while (i < k) {
            w(i);
            i = i + 1;
        }
    }
    spec f_loop_enum {
        pragma aborts_if_is_partial = true;
        requires k == 2;
        ensures Book[a].n == old(Book[a].n);
    }

    fun f_loop_struct(a: address, k: u64) acquires Book {
        let cb = SCbs { on_fill: |x| bump(x) };
        let w: |u64| has copy + drop = |i| s_step(cb, a, i);
        let i = 0;
        while (i < k) {
            w(i);
            i = i + 1;
        }
    }
    spec f_loop_struct {
        pragma aborts_if_is_partial = true;
        requires k == 2;
        ensures Book[a].n == old(Book[a].n);
    }

    // A loop that runs no such closure keeps Book.
    fun t_loop_keeps(a: address, k: u64) acquires Book {
        let i = 0;
        while (i < k) {
            i = i + 1;
        };
        let _ = Book[a].n;
    }
    spec t_loop_keeps {
        pragma aborts_if_is_partial = true;
        ensures Book[a].n == old(Book[a].n);
    }
}

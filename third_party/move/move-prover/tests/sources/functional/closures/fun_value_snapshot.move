// exclude_for: lean
// The expected output of this test is specific to the Boogie backend.
//
// The state saved at a call must hold every resource a predicate over a
// function value reads there, also one that only an unknown value reads.
// Names: `t_` holds and must be proved, `f_` does not hold and must be rejected.
module 0x42::fun_value_snapshot {
    struct C has key { n: u64 }
    struct Other has key { m: u64 }

    fun bump_c(a: address) acquires C {
        C[a].n = C[a].n + 1;
    }
    spec bump_c {
        pragma opaque;
        modifies C[a];
        aborts_if !exists<C>(a);
        aborts_if C[a].n + 1 > MAX_U64;
        ensures exists<C>(a);
        ensures C[a].n == old(C[a].n) + 1;
    }

    fun set_other(a: address) acquires Other {
        Other[a].m = 5;
    }
    spec set_other {
        pragma opaque;
        modifies Other[a];
        aborts_if !exists<Other>(a);
        ensures exists<Other>(a);
        ensures Other[a].m == 5;
    }

    // Runs g, which only reads, then f.
    fun t_check_then_run(
        g: |address| bool has copy + drop, f: |address| has copy + drop, a: address
    ): bool {
        let ok = g(a);
        f(a);
        ok
    }
    spec t_check_then_run {
        pragma opaque;
        reads_of<g> Other;
        modifies_of<f>(x: address) C[x];
        aborts_if aborts_of<g>(a);
        aborts_if aborts_of<f>(a);
        ensures result == result_of<g>(a);
        ensures ensures_of<f>(a);
    }

    // The unknown g is evaluated on the state at the call, which is the entry
    // state here.
    fun t_unknown_reader(g: |address| bool has copy + drop, a: address): bool acquires C {
        t_check_then_run(g, |x| bump_c(x), a)
    }
    spec t_unknown_reader {
        reads_of<g> Other;
        aborts_if aborts_of<g>(a);
        aborts_if !exists<C>(a);
        aborts_if C[a].n + 1 > MAX_U64;
        ensures result == result_of<g>(a);
        ensures C[a].n == old(C[a].n) + 1;
    }

    fun f_unknown_reader_after_write_aborts(
        g: |address| bool has copy + drop, a: address
    ): bool acquires C, Other {
        set_other(a);
        t_check_then_run(g, |x| bump_c(x), a)
    }
    spec f_unknown_reader_after_write_aborts {
        reads_of<g> Other;
        aborts_if !exists<Other>(a);
        aborts_if aborts_of<g>(a);
        aborts_if !exists<C>(a);
        aborts_if C[a].n + 1 > MAX_U64;
    }

    // C is written before the call, which g does not read: g still runs on a
    // state that agrees with the entry state on what it reads.
    fun t_unknown_reader_after_other_write(
        g: |address| bool has copy + drop, a: address
    ): bool acquires C {
        bump_c(a);
        t_check_then_run(g, |x| bump_c(x), a)
    }
    spec t_unknown_reader_after_other_write {
        pragma aborts_if_is_partial = true;
        reads_of<g> Other;
        ensures result == result_of<g>(a);
        ensures C[a].n == old(C[a].n) + 2;
    }

    fun is_five(a: address): bool acquires Other {
        Other[a].m == 5
    }
    spec is_five {
        pragma opaque;
        aborts_if !exists<Other>(a);
        ensures result == (Other[a].m == 5);
    }

    // Runs a reader, then a writer with a result.
    fun t_run_after_check(
        g: |address| bool has copy + drop, f: |address| u64 has copy + drop, a: address
    ): u64 {
        g(a);
        f(a)
    }
    spec t_run_after_check {
        pragma opaque;
        pragma aborts_if_is_partial = true;
        reads_of<g> Other;
        modifies_of<f>(x: address) C[x];
        ensures result == result_of<f>(a);
    }

    // Forwards its own writer, which may write C. Its result is that of a run
    // from the entry state, which is the state at the call.
    fun t_forward_writer(f: |address| u64 has copy + drop, a: address): u64 acquires Other {
        t_run_after_check(|x| is_five(x), f, a)
    }
    spec t_forward_writer {
        pragma aborts_if_is_partial = true;
        modifies_of<f>(x: address) C[x];
        ensures result == result_of<f>(a);
    }

    // C is written before the call: the run no longer starts from the entry state.
    fun f_forward_writer_after_write(f: |address| u64 has copy + drop, a: address): u64 acquires C, Other {
        bump_c(a);
        t_run_after_check(|x| is_five(x), f, a)
    }
    spec f_forward_writer_after_write {
        pragma aborts_if_is_partial = true;
        modifies_of<f>(x: address) C[x];
        ensures result == result_of<f>(a);
    }
}

// exclude_for: lean
// The expected output of this test is specific to the Boogie backend.
//
// A label defined in the body of a state quantifier (`S..S2 |~ update<Other>(..)`) reads the
// memory it does not write (`C`) from the quantified state `S`. The quantifier must bind that
// memory at `S` too; a variable outside the quantifier would be shared by every binding of `S`.
// Names: `t_` holds and must be proved, `f_` does not hold and must be rejected.
module 0x42::state_quant_chained_labels {
    struct C has key { n: u64 }
    struct Other has key { m: u64 }

    // True: C at S2 is C at S, as the update only writes Other.
    fun t_forall_chain(a: address) {}
    spec t_forall_chain {
        ensures forall S in *: (S..S2 |~ update<Other>(a, Other { m: 1 })) ==>
            ((S2 |~ global<C>(a).n) == (S |~ global<C>(a).n));
    }

    // False: C at S2 need not be the current C.
    fun f_forall_chain(a: address) {}
    spec f_forall_chain {
        ensures forall S in *: (S..S2 |~ update<Other>(a, Other { m: 1 })) ==>
            (S2 |~ global<C>(a).n) == global<C>(a).n;
    }

    // False: one state with C.n == 1 does not make every state have it.
    fun f_self_exists(a: address) {}
    spec f_self_exists {
        ensures (exists S in *: (S..S2 |~ update<Other>(a, Other { m: 1 })) && (S2 |~ global<C>(a).n == 1))
            ==> (forall S in *: (S..S2 |~ update<Other>(a, Other { m: 1 })) ==> (S2 |~ global<C>(a).n == 1));
    }

    // False: as above, with the existential as a precondition.
    fun f_exists_forall(a: address) {}
    spec f_exists_forall {
        requires exists S in *: (S..S2 |~ update<Other>(a, Other { m: 1 })) && (S2 |~ global<C>(a).n == 1);
        ensures forall S in *: (S..S2 |~ update<Other>(a, Other { m: 1 })) ==> (S2 |~ global<C>(a).n == 1);
    }

    // False: two satisfiable existential preconditions with the same bound name.
    fun f_same_name(a: address) {}
    spec f_same_name {
        requires exists S in *: (S..S2 |~ update<Other>(a, Other { m: 1 })) && (S2 |~ global<C>(a).n == 1);
        requires exists S in *: (S..S3 |~ update<Other>(a, Other { m: 1 })) && (S3 |~ global<C>(a).n == 2);
        ensures false;
    }

    // False: an existential precondition is about some state, not the current one.
    fun f_exists_is_current(a: address) acquires C {
        let _ = C[a].n;
    }
    spec f_exists_is_current {
        pragma aborts_if_is_partial = true;
        requires exists S in *: (S..S2 |~ update<Other>(a, Other { m: 1 })) && (S2 |~ global<C>(a).n == 1);
        ensures global<C>(a).n == 1;
    }
}

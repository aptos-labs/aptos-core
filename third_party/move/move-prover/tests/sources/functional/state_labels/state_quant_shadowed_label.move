// exclude_for: lean
// A state label is one per name in a spec block, so a nested state quantifier that binds the
// same name as an enclosing one would also bind the enclosing state; both are rejected.
module 0x42::state_quant_shadowed_label {
    struct C has key { n: u64 }
    struct Other has key { m: u64 }

    // False if the inner `S` were the outer one: every state would share the outer C.
    fun shadow_direct(a: address) {}
    spec shadow_direct {
        ensures forall S in *: (S..S2 |~ update<Other>(a, Other { m: 1 })) ==>
            (forall S in *: (S2 |~ global<C>(a).n) == (S |~ global<C>(a).n));
    }

    fun shadow_exists(a: address) {}
    spec shadow_exists {
        ensures forall S in *: (S..S2 |~ update<Other>(a, Other { m: 1 })) ==>
            ((S |~ global<C>(a).n) == 0 ==>
                (exists S in *: (S |~ global<Other>(a).m) == (S |~ global<Other>(a).m)
                    && (S2 |~ global<C>(a).n) == global<C>(a).n));
    }

    // The same name bound again in the `where` condition.
    fun shadow_where(a: address) {}
    spec shadow_where {
        ensures forall S in * where (exists S in *: (S |~ global<C>(a).n) == 0):
            (S |~ global<C>(a).n) == 0;
    }
}

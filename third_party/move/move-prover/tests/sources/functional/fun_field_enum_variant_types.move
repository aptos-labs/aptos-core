// Two variants of an enum can declare a function-typed field of the same
// name but of different types. The field constructors (and behavioral
// predicate functions) of the two fields live in two function type
// datatypes, but they must not share one Boogie name.
module 0x42::fun_field_enum_variant_types {
    enum Two has copy, drop {
        A { f: |address| has copy + drop },
        B { f: |u64| has copy + drop },
        C { f: u64 },
    }

    fun noop_a(_a: address) {}
    spec noop_a {
        aborts_if false;
    }

    fun noop_b(_x: u64) {}
    spec noop_b {
        aborts_if false;
    }

    fun t_build(a: address) {
        let t = Two::A { f: noop_a };
        match (t) {
            Two::A { f } => f(a),
            Two::B { f: _ } => {},
            Two::C { f: _ } => {},
        }
    }
    spec t_build {
        pragma aborts_if_is_partial = true;
    }

    fun call_both(t: Two, a: address, x: u64) {
        match (t) {
            Two::A { f } => f(a),
            Two::B { f } => f(x),
            Two::C { f: _ } => {},
        }
    }
    spec call_both {
        pragma aborts_if_is_partial = true;
    }

    fun call_b(): u64 {
        let t = Two::B { f: noop_b };
        match (t) {
            Two::A { f: _ } => 0,
            Two::C { f: _ } => 0,
            Two::B { f } => {
                f(1);
                1
            },
        }
    }
    spec call_b {
        aborts_if false;
        ensures result == 1;
    }

    // The same field name with one type in all variants keeps a single
    // field constructor.
    enum Same has copy, drop {
        C { g: |u64| u64 has copy + drop },
        D { g: |u64| u64 has copy + drop, x: u64 },
    }

    fun inc(x: u64): u64 {
        x + 1
    }
    spec inc {
        aborts_if x + 1 > MAX_U64;
        ensures result == x + 1;
    }

    fun call_same(s: Same): u64 {
        match (s) {
            Same::C { g } => g(1),
            Same::D { g, x } => g(x),
        }
    }
    spec call_same {
        pragma aborts_if_is_partial = true;
    }

    fun call_same_known(): u64 {
        call_same(Same::D { g: inc, x: 2 })
    }
    spec call_same_known {
        pragma aborts_if_is_partial = true;
    }
}

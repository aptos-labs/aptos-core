// exclude_for: lean
// (Lean: reports the same five false claims; its baseline is kept outside this repository.)
// A scoping test for specializations of lambdas which are equal up to the
// names of their free variables. A name which is free in one lambda is bound
// in another, by a lambda parameter, a `let` or a quantifier. Each false
// claim would verify if a bound variable were taken for the free variable of
// that name, or if two variables were taken for one. The true claims hold
// with or without sharing; that these lambdas share is shown by the unit
// test `renaming_follows_binders_types_and_places`.
module 0x42::specialize_renamed_binders {
    spec fun spec_fold(f: |u64, u64| u64, v: vector<u64>, init: u64, end: u64): u64 {
        if (end == 0) init
        else result_of<f>(spec_fold(f, v, init, end - 1), v[end - 1])
    }

    // ===== lambda parameters =====

    fun param_free(v: vector<u64>, a: u64): u64 {
        let _ = v;
        a
    }
    spec param_free {
        ensures len(v) > 0 ==> spec_fold(|acc, x| acc + 2 * x + a, v, 0, 1) == 2 * v[0] + a;
    }

    /// The same function: the parameters are called `a` and `acc`, the free
    /// variable `x`.
    fun param_exchanged(x: u64, v: vector<u64>): u64 {
        let _ = v;
        x
    }
    spec param_exchanged {
        ensures len(v) > 0 ==> spec_fold(|a, acc| a + 2 * acc + x, v, 0, 1) == 2 * v[0] + x;
    }

    fun param_exchanged_wrong(x: u64, v: vector<u64>): u64 {
        let _ = v;
        x
    }
    spec param_exchanged_wrong {
        ensures len(v) > 0 ==>
            spec_fold(|a, acc| a + 2 * acc + x, v, 0, 1) == 2 * x + v[0]; // error: the element is doubled
    }

    /// Another function: `a` is the accumulator in both places.
    fun param_bound(v: vector<u64>, a: u64): u64 {
        let _ = v;
        a
    }
    spec param_bound {
        ensures len(v) > 0 ==> spec_fold(|a, x| a + 2 * x + a, v, 0, 1) == 2 * v[0];
    }

    fun param_bound_wrong(v: vector<u64>, a: u64): u64 {
        let _ = v;
        a
    }
    spec param_bound_wrong {
        ensures len(v) > 0 ==>
            spec_fold(|a, x| a + 2 * x + a, v, 0, 1) == 2 * v[0] + a; // error: the parameter `a` is not read
    }

    // ===== let =====

    fun let_free(v: vector<u64>, a: u64): u64 {
        let _ = v;
        a
    }
    spec let_free {
        ensures len(v) > 0 ==>
            spec_fold(|acc, e| { let t = 3 * e; acc + t + a }, v, 0, 1) == 3 * v[0] + a;
    }

    fun let_exchanged(t: u64, v: vector<u64>): u64 {
        let _ = v;
        t
    }
    spec let_exchanged {
        ensures len(v) > 0 ==>
            spec_fold(|acc, e| { let a = 3 * e; acc + a + t }, v, 0, 1) == 3 * v[0] + t;
    }

    fun let_bound_wrong(v: vector<u64>, a: u64): u64 {
        let _ = v;
        a
    }
    spec let_bound_wrong {
        ensures len(v) > 0 ==>
            spec_fold(|acc, e| { let a = 3 * e; acc + a + a }, v, 0, 1) == 3 * v[0] + a; // error: the parameter `a` is not read
    }

    // ===== quantifier =====

    fun quant_free(v: vector<u64>, a: u64): u64 {
        let _ = v;
        a
    }
    spec quant_free {
        ensures len(v) > 0 && v[0] > a ==>
            spec_fold(|acc, e| if (exists i in 0..e: i == a) acc + 5 else acc, v, 0, 1) == 5;
    }

    fun quant_exchanged(i: u64, v: vector<u64>): u64 {
        let _ = v;
        i
    }
    spec quant_exchanged {
        ensures len(v) > 0 && v[0] > i ==>
            spec_fold(|acc, e| if (exists a in 0..e: a == i) acc + 5 else acc, v, 0, 1) == 5;
    }

    fun quant_bound_wrong(v: vector<u64>, a: u64): u64 {
        let _ = v;
        a
    }
    spec quant_bound_wrong {
        ensures len(v) > 0 && v[0] <= a ==>
            spec_fold(|acc, e| if (exists a in 0..e: a == a) acc + 5 else acc, v, 0, 1) == 0; // error: the parameter `a` is not read
    }

    // ===== one variable in two lambdas =====

    spec fun both(f: |u64| u64, g: |u64| u64, x: u64): u64 {
        result_of<g>(result_of<f>(x))
    }

    fun two_places_one(a: u64): u64 {
        a
    }
    spec two_places_one {
        ensures both(|x| x + a, |y| y + 2 * a, 3) == 3 + 3 * a;
    }

    fun two_places_other_one(pad: u64, b: u64): u64 {
        pad + b
    }
    spec two_places_other_one {
        pragma aborts_if_is_partial;
        ensures both(|x| x + b, |y| y + 2 * b, 3) == 3 + 3 * b;
    }

    /// Two variables where the lambdas above read one.
    fun two_places_two(b: u64, c: u64): u64 {
        b + c
    }
    spec two_places_two {
        pragma aborts_if_is_partial;
        ensures both(|x| x + b, |y| y + 2 * c, 3) == 3 + b + 2 * c;
    }

    fun two_places_two_wrong(b: u64, c: u64): u64 {
        b + c
    }
    spec two_places_two_wrong {
        pragma aborts_if_is_partial;
        ensures both(|x| x + b, |y| y + 2 * c, 3) == 3 + 3 * b; // error: the second lambda reads `c`
    }
}

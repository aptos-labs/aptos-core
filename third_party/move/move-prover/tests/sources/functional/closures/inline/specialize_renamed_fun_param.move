// exclude_for: lean
// (Lean: the true claims `doubled`, `tripled` and `fold_second` are not established automatically.)
// The two wrappers below forward their function parameter to the same fold
// through lambdas which differ only in what that parameter is called and
// where it stands, and each caller's fold must be the fold of the function
// that caller passes. The results are the same whether or not a free
// variable of function type may be renamed.
module 0x42::specialize_renamed_fun_param {
    use std::vector;

    spec fun spec_fold(f: |u64, u64| u64, v: vector<u64>, init: u64, end: u64): u64 {
        if (end == 0) init
        else result_of<f>(spec_fold(f, v, init, end - 1), v[end - 1])
    }

    inline fun fold(v: &vector<u64>, init: u64, f: |u64, u64| u64): u64 {
        let acc = init;
        let i = 0;
        let n = vector::length(v);
        while (i < n) {
            acc = f(acc, *vector::borrow(v, i));
            i = i + 1;
        } spec {
            invariant i <= n;
            invariant n == len(v);
            invariant acc == spec_fold(f, v, init, i);
        };
        acc
    }

    /// Forwards its function parameter `g`, the second parameter.
    inline fun fold_with(v: &vector<u64>, g: |u64| u64): u64 {
        fold(v, 0, |acc, e| acc + g(e))
    }

    /// The same wrapper with the function parameter called `h`, in the first
    /// place.
    inline fun fold_using(h: |u64| u64, v: &vector<u64>): u64 {
        fold(v, 0, |acc, e| acc + h(e))
    }

    fun doubled(v: &vector<u64>): u64 {
        fold_with(v, |x| x * 2)
    }
    spec doubled {
        pragma aborts_if_is_partial;
        ensures len(v) == 1 ==> result == v[0] * 2;
    }

    fun tripled(v: &vector<u64>): u64 {
        fold_using(|x| x * 3, v)
    }
    spec tripled {
        pragma aborts_if_is_partial;
        ensures len(v) == 1 ==> result == v[0] * 3;
    }

    fun tripled_wrong(v: &vector<u64>): u64 {
        fold_using(|x| x * 3, v)
    }
    spec tripled_wrong {
        pragma aborts_if_is_partial;
        ensures len(v) == 1 ==> result == v[0] * 2; // error: the forwarded function triples
    }
}

// Function values as parameters of functions which are not inline: the
// parameters are called differently and stand in the same place or in
// another, and the lambdas differ in a second free variable as well.
module 0x42::specialize_renamed_fun_value {
    use std::vector;

    spec fun spec_fold(f: |u64, u64| u64, v: vector<u64>, init: u64, end: u64): u64 {
        if (end == 0) init
        else result_of<f>(spec_fold(f, v, init, end - 1), v[end - 1])
    }

    inline fun fold(v: &vector<u64>, init: u64, f: |u64, u64| u64): u64 {
        let acc = init;
        let i = 0;
        let n = vector::length(v);
        while (i < n) {
            acc = f(acc, *vector::borrow(v, i));
            i = i + 1;
        } spec {
            invariant i <= n;
            invariant n == len(v);
            invariant acc == spec_fold(f, v, init, i);
        };
        acc
    }

    fun fold_with(g: |u64| u64 has copy + drop, v: &vector<u64>, k: u64): u64 {
        fold(v, 0, |acc, e| acc + g(e) + k)
    }
    spec fold_with {
        pragma aborts_if_is_partial;
    }

    fun fold_using_wrong(h: |u64| u64 has copy + drop, v: &vector<u64>, pad: u64, m: u64): u64 {
        fold(v, pad, |acc, e| acc + h(e) + m)
    }
    spec fold_using_wrong {
        pragma aborts_if_is_partial;
        ensures len(v) == 1 ==> result == pad + result_of<h>(v[0]) + pad; // error: `m` is added
    }

    /// The fold applies the second function value.
    fun fold_second(
        h1: |u64| u64 has copy + drop,
        h2: |u64| u64 has copy + drop,
        v: &vector<u64>,
        m: u64
    ): u64 {
        let _ = h1;
        fold(v, 0, |acc, e| acc + h2(e) + m)
    }
    spec fold_second {
        pragma aborts_if_is_partial;
        ensures len(v) == 1 ==> result == result_of<h2>(v[0]) + m;
    }

    fun fold_second_wrong(
        h1: |u64| u64 has copy + drop,
        h2: |u64| u64 has copy + drop,
        v: &vector<u64>,
        m: u64
    ): u64 {
        let _ = h1;
        fold(v, 0, |acc, e| acc + h2(e) + m)
    }
    spec fold_second_wrong {
        pragma aborts_if_is_partial;
        ensures len(v) == 1 ==> result == result_of<h1>(v[0]) + m; // error: the fold applies `h2`
    }
}

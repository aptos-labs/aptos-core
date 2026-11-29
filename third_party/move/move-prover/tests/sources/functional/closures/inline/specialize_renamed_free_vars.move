// exclude_for: lean
// (Lean: the lemmas and the true claims which apply them are not established automatically.)
// A lambda's free variables become context parameters of its specialization,
// so a restatement may call them what it likes. What must hold is that each
// variable of the restatement reaches the parameter in the same place: the
// false claims below would verify if two variables were exchanged, or if one
// variable stood in for two.
module 0x42::specialize_renamed_free_vars {
    use std::vector;

    inline fun each_ref<T>(v: &vector<T>, f: |&T|) {
        let i = 0;
        let n = vector::length(v);
        while (i < n) {
            f(vector::borrow(v, i));
            i = i + 1;
        } spec {
            invariant i <= n;
            invariant n == len(v);
            invariant folds_of<f>(v, i);
        };
    }

    spec fun spec_fold<T, Acc>(f: |Acc, &T| Acc, v: vector<T>, init: Acc, end: u64): Acc {
        if (end == 0) init
        else result_of<f>(spec_fold(f, v, init, end - 1), v[end - 1])
    }

    // ===== two free values in two roles =====

    /// The lemma names the threshold `q` and the replacement `p`, and takes
    /// them in the other order than `mark` does.
    spec lemma mark_fold(p: u64, v: vector<u64>, q: u64, init: u64, n: u64) {
        ensures spec_fold<u64, u64>(|acc, e| if (e >= q) p else acc, v, init, n) == init
            || spec_fold<u64, u64>(|acc, e| if (e >= q) p else acc, v, init, n) == p;
    } proof {
        if (n > 0) {
            apply mark_fold(p, v, q, init, n - 1);
        }
    }

    /// `a` is the threshold, `b` the replacement.
    fun mark(v: &vector<u64>, a: u64, b: u64): u64 {
        let s = 0;
        each_ref(v, |e| if (*e >= a) { s = b; });
        s
    }
    spec mark {
        ensures result == 0 || result == b;
    } proof {
        forall p: u64, q: u64, n: u64
            {spec_fold<u64, u64>(|acc, e| if (e >= q) p else acc, v, 0, n)}
            apply mark_fold(p, v, q, 0, n);
    }

    /// The same loop and lemma. The claim exchanges the two roles.
    fun mark_exchanged(v: &vector<u64>, a: u64, b: u64): u64 {
        let s = 0;
        each_ref(v, |e| if (*e >= a) { s = b; });
        s
    }
    spec mark_exchanged {
        ensures result == 0 || result == a; // error: the replacement is `b`
    } proof {
        forall p: u64, q: u64, n: u64
            {spec_fold<u64, u64>(|acc, e| if (e >= q) p else acc, v, 0, n)}
            apply mark_fold(p, v, q, 0, n);
    }

    // ===== one variable in both roles is another fold =====

    /// With the threshold as the replacement, a replaced value is at most the
    /// element that caused it.
    spec lemma clamp_fold(v: vector<u64>, t: u64, init: u64, n: u64) {
        ensures spec_fold<u64, u64>(|acc, e| if (e >= t) t else acc, v, init, n) == init
            || (exists j in 0..n:
                spec_fold<u64, u64>(|acc, e| if (e >= t) t else acc, v, init, n) <= v[j]);
    } proof {
        if (n > 0) {
            apply clamp_fold(v, t, init, n - 1);
        }
    }

    fun clamp(v: &vector<u64>, limit: u64): u64 {
        let s = 0;
        each_ref(v, |e| if (*e >= limit) { s = limit; });
        s
    }
    spec clamp {
        ensures result == 0 || (exists j in 0..len(v): result <= v[j]);
    } proof {
        forall t: u64, n: u64
            {spec_fold<u64, u64>(|acc, e| if (e >= t) t else acc, v, 0, n)}
            apply clamp_fold(v, t, 0, n);
    }

    /// Two distinct values: `clamp_fold` is not about this loop's fold.
    fun mark_not_clamp(v: &vector<u64>, a: u64, b: u64): u64 {
        let s = 0;
        each_ref(v, |e| if (*e >= a) { s = b; });
        s
    }
    spec mark_not_clamp {
        ensures result == 0 || (exists j in 0..len(v): result <= v[j]); // error: `b` may exceed every element
    } proof {
        forall t: u64, n: u64
            {spec_fold<u64, u64>(|acc, e| if (e >= t) t else acc, v, 0, n)}
            apply clamp_fold(v, t, 0, n);
    }

    // ===== a free variable of vector type =====

    // The lambda of `narrow_with_lemma` takes the length in code, with
    // `vector::length`, which reads as the builtin `len` in the fold: that
    // is what the lemma writes.

    spec lemma narrow_fold(v: vector<u64>, w: vector<u64>, init: u64, n: u64) {
        ensures spec_fold<u64, u64>(|acc, e| if (e >= len(w)) e else acc, v, init, n) == init
            || (exists j in 0..n:
                spec_fold<u64, u64>(|acc, e| if (e >= len(w)) e else acc, v, init, n) == v[j]);
    } proof {
        if (n > 0) {
            apply narrow_fold(v, w, init, n - 1);
        }
    }

    fun narrow_with_lemma(v: &vector<u64>, u: &vector<u64>): u64 {
        let s = 0;
        each_ref(v, |e| if (*e >= vector::length(u)) { s = *e; });
        s
    }
    spec narrow_with_lemma {
        ensures result == 0 || (exists j in 0..len(v): result == v[j]);
    } proof {
        forall w: vector<u64>, n: u64
            {spec_fold<u64, u64>(|acc, e| if (e >= len(w)) e else acc, v, 0, n)}
            apply narrow_fold(v, w, 0, n);
    }

    // ===== a generic context =====

    spec lemma mark_fold_generic<T>(p: T, v: vector<T>, q: T, init: T, n: u64) {
        ensures spec_fold<T, T>(|acc, e| if (e == q) p else acc, v, init, n) == init
            || spec_fold<T, T>(|acc, e| if (e == q) p else acc, v, init, n) == p;
    } proof {
        if (n > 0) {
            apply mark_fold_generic(p, v, q, init, n - 1);
        }
    }

    fun mark_generic<T: copy + drop>(v: &vector<T>, a: T, b: T, init: T): T {
        let s = init;
        each_ref(v, |e| if (*e == a) { s = b; });
        s
    }
    spec mark_generic {
        ensures result == init || result == b;
    } proof {
        forall p: T, q: T, n: u64
            {spec_fold<T, T>(|acc, e| if (e == q) p else acc, v, init, n)}
            apply mark_fold_generic(p, v, q, init, n);
    }

    fun mark_generic_exchanged<T: copy + drop>(v: &vector<T>, a: T, b: T, init: T): T {
        let s = init;
        each_ref(v, |e| if (*e == a) { s = b; });
        s
    }
    spec mark_generic_exchanged {
        ensures result == init || result == a; // error: the replacement is `b`
    } proof {
        forall p: T, q: T, n: u64
            {spec_fold<T, T>(|acc, e| if (e == q) p else acc, v, init, n)}
            apply mark_fold_generic(p, v, q, init, n);
    }
}

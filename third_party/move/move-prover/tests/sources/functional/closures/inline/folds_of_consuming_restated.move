// exclude_for: lean
// (Lean: the loop invariant of the true claim `sum_all` is not established automatically.)
// Restating the fold of a consuming loop. The transformer of a consuming
// `folds_of` reads the consumed vector through an expansion-entry anchor,
// which the fold recursion takes as a generated context parameter. A lemma
// cannot write that name: it restates the transformer over a vector of its
// own, and the two resolve to the same specialized function.
module 0x42::folds_of_consuming_restated {
    use std::vector;

    spec fun spec_fold_idx<Acc>(
        f: |Acc, u64| Acc,
        init: Acc,
        end: u64,
    ): Acc {
        if (end == 0) init
        else result_of<f>(spec_fold_idx(f, init, end - 1), end - 1)
    }

    inline fun each_reverse<T>(v: vector<T>, f: |T|) {
        let remaining = vector::length(&v);
        while (remaining > 0) {
            f(vector::pop_back(&mut v));
            remaining = remaining - 1;
        } spec {
            invariant remaining <= len(old(v));
            invariant remaining == len(v);
            invariant forall j in 0..remaining: v[j] == old(v)[j];
            invariant folds_of<f>(
                |j| old(v)[len(old(v)) - 1 - j],
                len(old(v)) - remaining
            );
        };
        vector::destroy_empty(v)
    }

    /// The sum of the last `n` elements.
    spec fun spec_sum_back(v: vector<u64>, n: num): num {
        if (n == 0) 0 else spec_sum_back(v, n - 1) + v[len(v) - n]
    }

    /// Bridging lemma over a vector of its own: `rev` stands where the
    /// loop's fold reads the anchored input.
    spec lemma back_fold_is_sum(rev: vector<u64>, n: u64) {
        ensures spec_fold_idx<u64>(|acc, j| acc + rev[len(rev) - 1 - j], 0, n)
            == spec_sum_back(rev, n);
    } proof {
        if (n > 0) {
            apply back_fold_is_sum(rev, n - 1);
        }
    }

    /// A symbolic fact about a consuming accumulation, through the lemma.
    fun sum_all(v: vector<u64>): u64 {
        let sum = 0;
        each_reverse(v, |x| sum = sum + x);
        sum
    }
    spec sum_all {
        pragma aborts_if_is_partial;
        ensures result == spec_sum_back(v, len(v));
    } proof {
        forall rev: vector<u64>, n: u64
            {spec_fold_idx<u64>(|acc, j| acc + rev[len(rev) - 1 - j], 0, n)}
            apply back_fold_is_sum(rev, n);
    }

    /// The lemma holds for every vector, and so for `w`; the loop's fold is
    /// over the consumed `v`, and the two must not be taken for each other.
    fun sum_all_other(v: vector<u64>, w: vector<u64>): u64 {
        let sum = 0;
        each_reverse(v, |x| sum = sum + x);
        sum
    }
    spec sum_all_other {
        pragma aborts_if_is_partial;
        ensures len(w) == len(v) ==> result == spec_sum_back(w, len(w)); // error: the loop sums `v`
    } proof {
        forall rev: vector<u64>, n: u64
            {spec_fold_idx<u64>(|acc, j| acc + rev[len(rev) - 1 - j], 0, n)}
            apply back_fold_is_sum(rev, n);
    }

    /// A true lemma about a different fold: front to back over `rev`.
    spec lemma front_fold_two(rev: vector<u64>, b: u64) {
        ensures spec_fold_idx<u64>(|acc, j| acc * 10 + rev[j], b, 2)
            == (b * 10 + rev[0]) * 10 + rev[1];
    }

    /// The loop folds back to front, so the lemma above is not about its
    /// fold and must not be taken for it: the result is
    /// `v[1] * 10 + v[0]`, not what the lemma would give.
    fun digits_other_fold(v: vector<u64>): u64 {
        let digits = 0;
        each_reverse(v, |x| digits = digits * 10 + x);
        digits
    }
    spec digits_other_fold {
        pragma aborts_if_is_partial;
        ensures len(v) == 2 ==> result == v[0] * 10 + v[1]; // error expected
    } proof {
        forall rev: vector<u64>, b: u64
            {spec_fold_idx<u64>(|acc, j| acc * 10 + rev[j], b, 2)}
            apply front_fold_two(rev, b);
    }
}

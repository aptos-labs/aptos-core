// exclude_for: lean
// (Lean: the loop invariants of the true claims are not established automatically.)
// Folds over consumed input whose transformers differ only in where their
// vectors come from: an anchored (consumed) parameter of the loop, or a
// parameter of the enclosing function. They share one specialization, and
// each loop must pass its own vectors to it, in its own order. The sharing
// is what `count_bounded` shows: one lemma, stated over vectors of its own,
// is applied by a loop of either kind, which needs the lemma's fold to be
// that loop's fold.
module 0x42::folds_of_consuming_renamed {
    use std::vector;

    spec fun spec_fold_idx<Acc>(f: |Acc, u64| Acc, init: Acc, end: u64): Acc {
        if (end == 0) init
        else result_of<f>(spec_fold_idx(f, init, end - 1), end - 1)
    }

    /// Consumes both vectors back to front.
    inline fun zip_reverse(v1: vector<u64>, v2: vector<u64>, f: |u64, u64|) {
        let remaining = vector::length(&v1);
        assert!(remaining == vector::length(&v2), 1);
        while (remaining > 0) {
            f(vector::pop_back(&mut v1), vector::pop_back(&mut v2));
            remaining = remaining - 1;
        } spec {
            invariant remaining <= len(old(v1));
            invariant remaining == len(v1) && remaining == len(v2);
            invariant len(old(v1)) == len(old(v2));
            invariant forall j in 0..remaining: v1[j] == old(v1)[j] && v2[j] == old(v2)[j];
            invariant folds_of<f>(
                |j| (old(v1)[len(old(v1)) - 1 - j], old(v2)[len(old(v2)) - 1 - j]),
                len(old(v1)) - remaining
            );
        };
        vector::destroy_empty(v1);
        vector::destroy_empty(v2)
    }

    /// Reads `w` and consumes `v`, both back to front.
    inline fun reverse_with(w: &vector<u64>, v: vector<u64>, f: |u64, u64|) {
        let remaining = vector::length(&v);
        assert!(remaining == vector::length(w), 1);
        while (remaining > 0) {
            f(*vector::borrow(w, remaining - 1), vector::pop_back(&mut v));
            remaining = remaining - 1;
        } spec {
            invariant remaining <= len(old(v));
            invariant remaining == len(v);
            invariant len(w) == len(old(v));
            invariant forall j in 0..remaining: v[j] == old(v)[j];
            invariant folds_of<f>(
                |j| (w[len(w) - 1 - j], old(v)[len(old(v)) - 1 - j]),
                len(old(v)) - remaining
            );
        };
        vector::destroy_empty(v)
    }

    // ===== the loop with two anchored vectors comes first =====

    fun both_consumed(v1: vector<u64>, v2: vector<u64>): u64 {
        let s = 0;
        zip_reverse(v1, v2, |x, y| s = s + x * 2 + y);
        s
    }
    spec both_consumed {
        pragma aborts_if_is_partial;
        ensures len(v1) == 1 ==> result == v1[0] * 2 + v2[0];
    }

    fun one_read(w: &vector<u64>, v: vector<u64>): u64 {
        let s = 0;
        reverse_with(w, v, |x, y| s = s + x * 2 + y);
        s
    }
    spec one_read {
        pragma aborts_if_is_partial;
        ensures len(v) == 1 ==> result == w[0] * 2 + v[0];
    }

    fun one_read_exchanged(w: &vector<u64>, v: vector<u64>): u64 {
        let s = 0;
        reverse_with(w, v, |x, y| s = s + x * 2 + y);
        s
    }
    spec one_read_exchanged {
        pragma aborts_if_is_partial;
        ensures len(v) == 1 ==> result == v[0] * 2 + w[0]; // error: `w` is doubled
    }

    // ===== one lemma for the loops of both kinds =====

    /// The number of places, back to front, where `a` is at least `b`.
    spec lemma count_bounded(a: vector<u64>, b: vector<u64>, n: u64) {
        ensures spec_fold_idx<u64>(
            |acc, j| if (a[len(a) - 1 - j] >= b[len(b) - 1 - j]) acc + 1 else acc, 0, n) <= n;
    } proof {
        if (n > 0) {
            apply count_bounded(a, b, n - 1);
        }
    }

    fun both_consumed_count(v1: vector<u64>, v2: vector<u64>): u64 {
        let s = 0;
        zip_reverse(v1, v2, |x: u64, y: u64| if (x >= y) { s = s + 1; });
        s
    }
    spec both_consumed_count {
        pragma aborts_if_is_partial;
        ensures result <= len(v1);
    } proof {
        forall a: vector<u64>, b: vector<u64>, n: u64
            {spec_fold_idx<u64>(
                |acc, j| if (a[len(a) - 1 - j] >= b[len(b) - 1 - j]) acc + 1 else acc, 0, n)}
            apply count_bounded(a, b, n);
    }

    fun one_read_count(w: &vector<u64>, v: vector<u64>): u64 {
        let s = 0;
        reverse_with(w, v, |x: u64, y: u64| if (x >= y) { s = s + 1; });
        s
    }
    spec one_read_count {
        pragma aborts_if_is_partial;
        ensures result <= len(v);
    } proof {
        forall a: vector<u64>, b: vector<u64>, n: u64
            {spec_fold_idx<u64>(
                |acc, j| if (a[len(a) - 1 - j] >= b[len(b) - 1 - j]) acc + 1 else acc, 0, n)}
            apply count_bounded(a, b, n);
    }

    // ===== a caller condition naming the consumed parameter =====

    inline fun each_reverse(v: vector<u64>, f: |u64|) {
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

    /// The postcondition is the loop-exit fact, with the function's own
    /// parameter where the fold reads the anchored input.
    fun sum_restated(v: vector<u64>): u64 {
        let s = 0;
        each_reverse(v, |x| s = s + x);
        s
    }
    spec sum_restated {
        pragma aborts_if_is_partial;
        ensures result == spec_fold_idx<u64>(|acc, j| acc + v[len(v) - 1 - j], 0, len(v));
    }

    /// The restatement reads another parameter: it is the fold of that
    /// vector, not of the consumed one, whose place it takes.
    fun sum_restated_other(v: vector<u64>, w: vector<u64>): u64 {
        let s = 0;
        each_reverse(v, |x| s = s + x);
        s
    }
    spec sum_restated_other {
        pragma aborts_if_is_partial;
        ensures len(w) == len(v) ==>
            result == spec_fold_idx<u64>(|acc, j| acc + w[len(w) - 1 - j], 0, len(v)); // error: the loop sums `v`
    }
}

// The same two loops with the declarations in the other order, so that the
// loop reading a parameter of the enclosing function comes first.
module 0x42::folds_of_consuming_renamed_other_order {
    use std::vector;

    spec fun spec_fold_idx<Acc>(f: |Acc, u64| Acc, init: Acc, end: u64): Acc {
        if (end == 0) init
        else result_of<f>(spec_fold_idx(f, init, end - 1), end - 1)
    }

    inline fun reverse_with(w: &vector<u64>, v: vector<u64>, f: |u64, u64|) {
        let remaining = vector::length(&v);
        assert!(remaining == vector::length(w), 1);
        while (remaining > 0) {
            f(*vector::borrow(w, remaining - 1), vector::pop_back(&mut v));
            remaining = remaining - 1;
        } spec {
            invariant remaining <= len(old(v));
            invariant remaining == len(v);
            invariant len(w) == len(old(v));
            invariant forall j in 0..remaining: v[j] == old(v)[j];
            invariant folds_of<f>(
                |j| (w[len(w) - 1 - j], old(v)[len(old(v)) - 1 - j]),
                len(old(v)) - remaining
            );
        };
        vector::destroy_empty(v)
    }

    inline fun zip_reverse(v1: vector<u64>, v2: vector<u64>, f: |u64, u64|) {
        let remaining = vector::length(&v1);
        assert!(remaining == vector::length(&v2), 1);
        while (remaining > 0) {
            f(vector::pop_back(&mut v1), vector::pop_back(&mut v2));
            remaining = remaining - 1;
        } spec {
            invariant remaining <= len(old(v1));
            invariant remaining == len(v1) && remaining == len(v2);
            invariant len(old(v1)) == len(old(v2));
            invariant forall j in 0..remaining: v1[j] == old(v1)[j] && v2[j] == old(v2)[j];
            invariant folds_of<f>(
                |j| (old(v1)[len(old(v1)) - 1 - j], old(v2)[len(old(v2)) - 1 - j]),
                len(old(v1)) - remaining
            );
        };
        vector::destroy_empty(v1);
        vector::destroy_empty(v2)
    }

    fun a_one_read(w: &vector<u64>, v: vector<u64>): u64 {
        let s = 0;
        reverse_with(w, v, |x, y| s = s + x * 2 + y);
        s
    }
    spec a_one_read {
        pragma aborts_if_is_partial;
        ensures len(v) == 1 ==> result == w[0] * 2 + v[0];
    }

    fun b_both_consumed(v1: vector<u64>, v2: vector<u64>): u64 {
        let s = 0;
        zip_reverse(v1, v2, |x, y| s = s + x * 2 + y);
        s
    }
    spec b_both_consumed {
        pragma aborts_if_is_partial;
        ensures len(v1) == 1 ==> result == v1[0] * 2 + v2[0];
    }

    fun b_both_consumed_exchanged(v1: vector<u64>, v2: vector<u64>): u64 {
        let s = 0;
        zip_reverse(v1, v2, |x, y| s = s + x * 2 + y);
        s
    }
    spec b_both_consumed_exchanged {
        pragma aborts_if_is_partial;
        ensures len(v1) == 1 ==> result == v2[0] * 2 + v1[0]; // error: `v1` is doubled
    }
}

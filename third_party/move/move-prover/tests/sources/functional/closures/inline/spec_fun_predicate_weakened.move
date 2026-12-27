// A behavioral predicate in the body of a spec function which cannot be
// resolved for the caller's lambda. A loop invariant which calls the spec
// function loses the top-level condition holding the call, with a warning:
// the condition is neither checked nor assumed. No false property becomes
// provable through it.
module 0x42::spec_fun_predicate_weakened {
    use std::vector;

    /// Whether `f` aborts on one of the first `end` elements.
    spec fun any_abort(f: |&u64|, v: vector<u64>, end: u64): bool {
        end > 0 && (any_abort(f, v, end - 1) || aborts_of<f>(v[end - 1]))
    }

    /// The predicate under a negation.
    inline fun each_neg(v: &vector<u64>, f: |&u64|) {
        let i = 0;
        let n = vector::length(v);
        while (i < n) {
            f(vector::borrow(v, i));
            i = i + 1;
        } spec {
            invariant i <= n;
            invariant !any_abort(f, v, i);
        };
    }

    /// The predicate on the left of an implication.
    inline fun each_impl(v: &vector<u64>, f: |&u64|) {
        let i = 0;
        let n = vector::length(v);
        while (i < n) {
            f(vector::borrow(v, i));
            i = i + 1;
        } spec {
            invariant i <= n;
            invariant any_abort(f, v, i) ==> i > n;
        };
    }

    /// The predicate in a positive position and under a quantifier.
    inline fun each_pos(v: &vector<u64>, f: |&u64|) {
        let i = 0;
        let n = vector::length(v);
        while (i < n) {
            f(vector::borrow(v, i));
            i = i + 1;
        } spec {
            invariant i <= n;
            invariant i > n || (forall j in 0..i + 1: !any_abort(f, v, j));
            invariant any_abort(f, v, i) || i <= n;
        };
    }

    /// One invariant, two conditions: only the second is dropped.
    inline fun each_both(v: &vector<u64>, f: |&u64|) {
        let i = 0;
        let n = vector::length(v);
        while (i < n) {
            f(vector::borrow(v, i));
            i = i + 1;
        } spec {
            invariant i <= n && !any_abort(f, v, i);
        };
    }

    // ---- resolved: the lambda's abort condition is derived

    fun resolved(v: &vector<u64>) {
        each_neg(v, |x| assert!(*x != 3, 7));
    }
    spec resolved {
        requires forall j in 0..len(v): v[j] != 3;
        aborts_if false;
    }

    fun resolved_false(v: &vector<u64>) {
        each_neg(v, |x| assert!(*x != 3, 7));
    }
    spec resolved_false {
        aborts_if false; // error
    }

    // ---- not resolved: the lambda writes a captured variable

    fun neg_true(v: &vector<u64>): u64 {
        let count = 0;
        each_neg(v, |x| { assert!(*x != 3, 7); count = count + 1; });
        count
    }
    spec neg_true {
        pragma aborts_if_is_partial = true;
    }

    fun neg_false(v: &vector<u64>): u64 {
        let count = 0;
        each_neg(v, |x| { assert!(*x != 3, 7); count = count + 1; });
        count
    }
    spec neg_false {
        aborts_if false; // error
    }

    fun neg_vacuous(v: &vector<u64>): u64 {
        let count = 0;
        each_neg(v, |x| { assert!(*x != 3, 7); count = count + 1; });
        count
    }
    spec neg_vacuous {
        pragma aborts_if_is_partial = true;
        ensures false; // error: the code behind the loop is reachable
    }

    fun impl_false(v: &vector<u64>): u64 {
        let count = 0;
        each_impl(v, |x| { assert!(*x != 3, 7); count = count + 1; });
        count
    }
    spec impl_false {
        aborts_if false; // error
    }

    fun impl_vacuous(v: &vector<u64>): u64 {
        let count = 0;
        each_impl(v, |x| { assert!(*x != 3, 7); count = count + 1; });
        count
    }
    spec impl_vacuous {
        pragma aborts_if_is_partial = true;
        ensures false; // error
    }

    fun pos_false(v: &vector<u64>): u64 {
        let count = 0;
        each_pos(v, |x| { assert!(*x != 3, 7); count = count + 1; });
        count
    }
    spec pos_false {
        aborts_if false; // error
    }

    fun pos_vacuous(v: &vector<u64>): u64 {
        let count = 0;
        each_pos(v, |x| { assert!(*x != 3, 7); count = count + 1; });
        count
    }
    spec pos_vacuous {
        pragma aborts_if_is_partial = true;
        ensures false; // error
    }

    fun both_false(v: &vector<u64>): u64 {
        let count = 0;
        each_both(v, |x| { assert!(*x != 3, 7); count = count + 1; });
        count
    }
    spec both_false {
        aborts_if false; // error
    }

    fun both_wrong_list(v: &vector<u64>): u64 {
        let count = 0;
        each_both(v, |x| { assert!(*x != 3, 7); count = count + 1; });
        count
    }
    spec both_wrong_list {
        aborts_if exists j in 0..len(v): v[j] == 4; // error
    }
}

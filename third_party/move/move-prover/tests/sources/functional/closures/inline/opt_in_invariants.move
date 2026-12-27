// Loop invariants marked `[opt_in]` in an inline function. They are part of
// the loop only in a function which sets `pragma inline_opt_in_invariants`.
module 0x42::opt_in_invariants {
    use std::vector;

    inline fun each(v: &mut vector<u64>, f: |&mut u64|) {
        let i = 0;
        let n = vector::length(v);
        while (i < n) {
            f(vector::borrow_mut(v, i));
            i = i + 1;
        } spec {
            invariant i <= n;
            invariant n == len(v);
            invariant [opt_in] forall j in 0..i: !aborts_of<f>(old(v)[j]);
            invariant [opt_in] forall j in i..n: v[j] == old(v)[j];
        };
    }

    // With the pragma the exact abort list proves.
    fun check_all(v: &mut vector<u64>) {
        each(v, |x| assert!(*x <= 10, 7));
    }
    spec check_all {
        pragma inline_opt_in_invariants = true;
        aborts_if exists j in 0..len(v): v[j] > 10;
    }

    // With the pragma a wrong list is rejected.
    fun check_all_wrong(v: &mut vector<u64>) {
        each(v, |x| assert!(*x <= 10, 7));
    }
    spec check_all_wrong {
        pragma inline_opt_in_invariants = true;
        aborts_if exists j in 0..len(v): v[j] > 11;
    }

    // Without the pragma the marked invariants are not there: the list is
    // true but cannot be proved.
    fun check_all_off(v: &mut vector<u64>) {
        each(v, |x| assert!(*x <= 10, 7));
    }
    spec check_all_off {
        aborts_if exists j in 0..len(v): v[j] > 10;
    }

    // Without the pragma a closure for which `aborts_of` cannot be resolved
    // gives no diagnostic at all.
    fun count_off(v: &mut vector<u64>): u64 {
        let c = 0;
        each(v, |x| { *x = 0; c = c + 1; });
        c
    }
    spec count_off {
        pragma aborts_if_is_partial = true;
        ensures len(v) == len(old(v));
    }

    // A marked invariant which does not hold. With the pragma it is checked
    // and fails, without the pragma it is removed and proves nothing.
    inline fun each_wrong(v: &mut vector<u64>, f: |&mut u64|) {
        let i = 0;
        let n = vector::length(v);
        while (i < n) {
            f(vector::borrow_mut(v, i));
            i = i + 1;
        } spec {
            invariant i <= n;
            invariant n == len(v);
            invariant [opt_in] i == 0;
        };
    }

    fun wrong_on(v: &mut vector<u64>) {
        each_wrong(v, |x| *x = 0);
    }
    spec wrong_on {
        pragma inline_opt_in_invariants = true;
        aborts_if false;
    }

    fun wrong_off(v: &mut vector<u64>) {
        each_wrong(v, |x| *x = 0);
    }
    spec wrong_off {
        aborts_if false;
    }

    fun wrong_off_false(v: &mut vector<u64>) {
        each_wrong(v, |x| *x = 0);
    }
    spec wrong_off_false {
        ensures false;
    }

    // The pragma on a function which no marked invariant reaches: a warning.
    fun unused(x: u64): u64 {
        x
    }
    spec unused {
        pragma inline_opt_in_invariants = true;
    }

    // An inline function which is verified on its own. Its pragma decides
    // about the marked invariants of its own loop.
    inline fun own_on(v: &vector<u64>): u64 {
        let i = 0;
        while (i < vector::length(v)) {
            i = i + 1;
        } spec {
            invariant [opt_in] i <= len(v);
        };
        i
    }
    spec own_on {
        pragma inline_opt_in_invariants = true;
        ensures result == len(v);
    }

    inline fun own_off(v: &vector<u64>): u64 {
        let i = 0;
        while (i < vector::length(v)) {
            i = i + 1;
        } spec {
            invariant [opt_in] i <= len(v);
        };
        i
    }
    // Without the pragma the invariant is removed, so this true
    // postcondition cannot be proved.
    spec own_off {
        ensures result == len(v);
    }
}

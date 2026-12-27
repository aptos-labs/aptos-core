// `[opt_in]` loop invariants which reach a function through inline wrappers.
// Each function on the way must set the pragma.
module 0x42::opt_in_wrapper_lib {
    use std::vector;

    public inline fun each(v: &mut vector<u64>, f: |&mut u64|) {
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
}

// A module whose wrappers opt in.
module 0x42::opt_in_wrapper_on {
    use 0x42::opt_in_wrapper_lib::each;

    spec module {
        pragma inline_opt_in_invariants = true;
    }

    public inline fun w1(v: &mut vector<u64>, f: |&mut u64|) {
        each(v, |x| f(x));
    }

    public inline fun w2(v: &mut vector<u64>, g: |&mut u64|) {
        w1(v, |x| g(x));
    }

    // The lambda is forwarded twice: the exact list proves.
    fun check_all(v: &mut vector<u64>) {
        w2(v, |x| assert!(*x <= 10, 7));
    }
    spec check_all {
        aborts_if exists j in 0..len(v): v[j] > 10;
    }

    fun check_all_wrong(v: &mut vector<u64>) {
        w2(v, |x| assert!(*x <= 10, 7));
    }
    spec check_all_wrong {
        aborts_if exists j in 0..len(v): v[j] > 11;
    }

    // A function of the module switches the invariants off again: the list
    // is true but cannot be proved.
    fun check_all_off(v: &mut vector<u64>) {
        w2(v, |x| assert!(*x <= 10, 7));
    }
    spec check_all_off {
        pragma inline_opt_in_invariants = false;
        aborts_if exists j in 0..len(v): v[j] > 10;
    }
}

// A module whose wrapper does not opt in.
module 0x42::opt_in_wrapper_off {
    use 0x42::opt_in_wrapper_lib::each;

    public inline fun w(v: &mut vector<u64>, f: |&mut u64|) {
        each(v, |x| f(x));
    }
}

module 0x42::opt_in_wrapper_user {
    use 0x42::opt_in_wrapper_on;
    use 0x42::opt_in_wrapper_off;

    // The wrapper opts in and the caller does not: no marked invariant.
    fun on_then_off(v: &mut vector<u64>) {
        opt_in_wrapper_on::w2(v, |x| assert!(*x <= 10, 7));
    }
    spec on_then_off {
        aborts_if exists j in 0..len(v): v[j] > 10;
    }

    // The wrapper opts in and the caller opts in: the list proves.
    fun on_then_on(v: &mut vector<u64>) {
        opt_in_wrapper_on::w2(v, |x| assert!(*x <= 10, 7));
    }
    spec on_then_on {
        pragma inline_opt_in_invariants = true;
        aborts_if exists j in 0..len(v): v[j] > 10;
    }

    // The caller opts in and the wrapper does not: no marked invariant, and
    // a warning that the pragma has no effect.
    fun off_then_on(v: &mut vector<u64>) {
        opt_in_wrapper_off::w(v, |x| assert!(*x <= 10, 7));
    }
    spec off_then_on {
        pragma inline_opt_in_invariants = true;
        aborts_if exists j in 0..len(v): v[j] > 10;
    }

    // A false list is rejected in each of the three.
    fun on_then_on_wrong(v: &mut vector<u64>) {
        opt_in_wrapper_on::w2(v, |x| assert!(*x <= 10, 7));
    }
    spec on_then_on_wrong {
        pragma inline_opt_in_invariants = true;
        aborts_if false;
    }
}

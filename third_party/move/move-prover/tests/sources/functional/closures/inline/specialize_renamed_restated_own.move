// exclude_for: lean
// (Lean: reports the same false claim; its baseline is kept outside this repository.)
// A postcondition which restates its own loop's fold literally must reach
// that loop's fold, also when another function has a fold with the same
// transformer up to the name of a free variable, and whatever the two loops
// ask of the solver's unfolding. `counted` updates two captured locals, so
// each folds on its own under a throttle; `plain` updates one, whose fold is
// not throttled. The two folds are one function, which is left unthrottled
// because the induction step of `plain` needs that: were they kept apart,
// the postcondition of `plain` would be bound to whichever fold was
// specialized first. Both orders of declaration are covered.
module 0x42::specialize_renamed_restated_own {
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

    fun counted(v: &vector<u64>, k: u64): (u64, u64) {
        let a = 0;
        let b = 0;
        each_ref(v, |e| {
            a = a + *e + k;
            b = b + 1;
        });
        (a, b)
    }
    spec counted {
        pragma aborts_if_is_partial;
        ensures result_1 == spec_fold<u64, u64>(|acc, e| acc + e + k, v, 0, len(v));
    }

    fun plain(m: u64, v: &vector<u64>): u64 {
        let s = 0;
        each_ref(v, |e| s = s + *e + m);
        s
    }
    spec plain {
        pragma aborts_if_is_partial;
        ensures result == spec_fold<u64, u64>(|acc, e| acc + e + m, v, 0, len(v));
    }

    fun plain_wrong(m: u64, v: &vector<u64>): u64 {
        let s = 0;
        each_ref(v, |e| s = s + *e + m);
        s
    }
    spec plain_wrong {
        pragma aborts_if_is_partial;
        ensures result == spec_fold<u64, u64>(|acc, e| acc + e + m, v, 1, len(v)); // error: starts at 0
    }
}

module 0x42::specialize_renamed_restated_own_other_order {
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

    fun a_plain(m: u64, v: &vector<u64>): u64 {
        let s = 0;
        each_ref(v, |e| s = s + *e + m);
        s
    }
    spec a_plain {
        pragma aborts_if_is_partial;
        ensures result == spec_fold<u64, u64>(|acc, e| acc + e + m, v, 0, len(v));
    }

    fun b_counted(v: &vector<u64>, k: u64): (u64, u64) {
        let a = 0;
        let b = 0;
        each_ref(v, |e| {
            a = a + *e + k;
            b = b + 1;
        });
        (a, b)
    }
    spec b_counted {
        pragma aborts_if_is_partial;
        ensures result_1 == spec_fold<u64, u64>(|acc, e| acc + e + k, v, 0, len(v));
    }
}

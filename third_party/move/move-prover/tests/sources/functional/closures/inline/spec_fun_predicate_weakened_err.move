// A behavioral predicate in the body of a spec function which cannot be
// resolved for the caller's lambda is dropped only with a loop invariant
// condition. Every other use of the spec function remains an error.
module 0x42::spec_fun_predicate_weakened_err {
    use std::vector;

    spec fun any_abort(f: |&u64|, v: vector<u64>, end: u64): bool {
        end > 0 && (any_abort(f, v, end - 1) || aborts_of<f>(v[end - 1]))
    }

    spec fun none_abort(f: |&u64|, v: vector<u64>, end: u64): bool {
        !any_abort(f, v, end)
    }

    /// The spec function in an assertion.
    inline fun each_assert(v: &vector<u64>, f: |&u64|) {
        let i = 0;
        let n = vector::length(v);
        while (i < n) {
            f(vector::borrow(v, i));
            i = i + 1;
        } spec {
            invariant i <= n;
        };
        spec {
            assert !any_abort(f, v, 0); // error
        };
    }

    fun in_assert(v: &vector<u64>): u64 {
        let count = 0;
        each_assert(v, |x| { assert!(*x != 3, 7); count = count + 1; });
        count
    }

    /// In a loop invariant, which is dropped, and through another spec
    /// function in an assertion behind the loop.
    inline fun each_both(v: &vector<u64>, f: |&u64|) {
        let i = 0;
        let n = vector::length(v);
        while (i < n) {
            f(vector::borrow(v, i));
            i = i + 1;
        } spec {
            invariant i <= n;
            invariant !any_abort(f, v, i); // warning
        };
        spec {
            assert none_abort(f, v, n); // error
        };
    }

    fun in_both(v: &vector<u64>): u64 {
        let total = 0;
        each_both(v, |x| { assert!(*x != 3, 7); total = total + 1; });
        total
    }
}

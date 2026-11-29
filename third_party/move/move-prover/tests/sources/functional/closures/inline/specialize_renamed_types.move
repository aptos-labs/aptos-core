// As `specialize_ctx_arg_types.move`, for captures which differ in name and
// place as well as in type. Lambdas which are equal up to the names of their
// free variables share a specialization only if the variables in the same
// place have the same type. For the first two pairs the comparison of the
// lambdas sees the types where the variables are read. The last pair reads
// its variable only in an inline spec block, which is compared by names: it
// is the per-variable type check which keeps `ff_flag`'s boolean from being
// passed for `ee_number`'s u64 context parameter (a Boogie type error).
module 0x42::specialize_renamed_types {
    use std::vector;

    /// Recursive fold over the prefix `v[0..end]`.
    spec fun spec_fold(f: |u64, u64| u64, v: vector<u64>, init: u64, end: u64): u64 {
        if (end == 0) init
        else result_of<f>(spec_fold(f, v, init, end - 1), v[end - 1])
    }

    // ===== u64 vs u128 =====

    fun aa_count(v: vector<u64>, k: u64): u64 {
        let _ = v;
        let _ = k;
        0
    }
    spec aa_count {
        ensures result == spec_fold(|acc, e| if (e >= k) acc else acc + e, v, 0, 0);
    }

    fun bb_count(m: u128, v: vector<u64>): u64 {
        let _ = v;
        let _ = m;
        0
    }
    spec bb_count {
        ensures result == spec_fold(|acc, e| if (e >= m) acc else acc + e, v, 0, 0);
    }

    // ===== bool vs u64 (different Boogie types) =====

    fun cc_flag(v: vector<u64>, p: bool, q: bool): u64 {
        let _ = v;
        let _ = p;
        let _ = q;
        0
    }
    spec cc_flag {
        ensures result == spec_fold(|acc, e| if (p == q) acc + e else acc, v, 0, 0);
    }

    fun dd_flag(s: u64, v: vector<u64>, t: u64): u64 {
        let _ = v;
        let _ = s;
        let _ = t;
        0
    }
    spec dd_flag {
        ensures result == spec_fold(|acc, e| if (s == t) acc + e else acc, v, 0, 0);
    }

    // ===== a variable read only in an inline spec block =====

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

    fun ee_number(v: &vector<u64>, k: u64): u64 {
        fold(v, 0, |acc, e| {
            spec { assert k == k; };
            acc + e
        })
    }
    spec ee_number {
        pragma aborts_if_is_partial;
        ensures len(v) == 0 ==> result == 0;
    }

    fun ff_flag(b: bool, v: &vector<u64>): u64 {
        fold(v, 0, |acc, e| {
            spec { assert b == b; };
            acc + e
        })
    }
    spec ff_flag {
        pragma aborts_if_is_partial;
        ensures len(v) == 0 ==> result == 0;
    }
}

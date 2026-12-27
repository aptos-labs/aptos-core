// The abort list is exact: with the pragma the loop invariant keeps the closure's
// abort condition, read at the entry state, and both directions prove.
module 0x42::keep_entry_state_exact {
    use std::vector;
    struct Limit has key { max: u64 }

    inline fun each(v: &vector<u64>, f: |u64|) {
        let i = 0;
        let n = vector::length(v);
        while (i < n) {
            f(v[i]);
            i = i + 1;
        } spec {
            invariant i <= n;
            invariant n == len(v);
            invariant forall j in 0..i: !aborts_of<f>(v[j]);
        };
    }

    fun check_all(v: &vector<u64>) acquires Limit {
        each(v, |x| assert!(x <= Limit[@0x1].max, 7));
    }
    spec check_all {
        pragma inline_keep_entry_state_aborts = true;
        aborts_if exists j in 0..len(v): (!exists<Limit>(@0x1) || v[j] > global<Limit>(@0x1).max);
    }
}

// The same with the condition attached to the closure and stated through a
// spec function which reads the resource.
module 0x42::keep_entry_state_exact_spec_fun {
    use std::vector;
    struct Limit has key { max: u64 }

    spec fun over(x: u64): bool { !exists<Limit>(@0x1) || x > global<Limit>(@0x1).max }
    inline fun each(v: &vector<u64>, f: |u64|) {
        let i = 0;
        let n = vector::length(v);
        while (i < n) {
            f(v[i]);
            i = i + 1;
        } spec {
            invariant i <= n;
            invariant n == len(v);
            invariant forall j in 0..i: !aborts_of<f>(v[j]);
        };
    }

    fun check_all(v: &vector<u64>) acquires Limit {
        each(v, |x| { assert!(x <= Limit[@0x1].max, 7) } spec { aborts_if over(x); });
    }
    spec check_all {
        pragma inline_keep_entry_state_aborts = true;
        aborts_if exists j in 0..len(v): over(v[j]);
    }
}

// The closure calls an opaque function whose abort condition reads the resource.
module 0x42::keep_entry_state_exact_opaque_callee {
    use std::vector;
    struct Limit has key { max: u64 }
    struct Acc has copy, drop, store { n: u64 }
    fun step(x: u64, acc: &mut Acc) acquires Limit {
        assert!(x <= Limit[@0x1].max, 7);
        acc.n = acc.n + x;
    }
    spec step {
        pragma opaque;
        aborts_if step_aborts(x, acc);
        ensures acc.n == old(acc).n + x;
    }
    spec fun step_aborts(x: u64, acc: Acc): bool {
        !exists<Limit>(@0x1) || x > global<Limit>(@0x1).max || acc.n + x > MAX_U64
    }
    inline fun each_mut(v: &mut vector<Acc>, f: |u64, &mut Acc|) {
        let i = 0;
        let n = vector::length(v);
        while (i < n) {
            f(i, &mut v[i]);
            i = i + 1;
        } spec {
            invariant i <= n;
            invariant n == len(v);
            invariant len(v) == len(old(v));
            invariant forall j in i..n: v[j] == old(v)[j];
            invariant forall j in 0..i: !aborts_of<f>(j, old(v)[j]);
        };
    }
    fun walk(v: &mut vector<Acc>) acquires Limit {
        each_mut(v, |i, a| step(i, a));
    }
    spec walk {
        pragma inline_keep_entry_state_aborts = true;
        aborts_if exists j in 0..len(v): step_aborts(j, v[j]) ;
    }
}

// Without the pragma nothing changes: the invariant is weakened and the exact
// list is not provable.
module 0x42::keep_entry_state_no_pragma {
    use std::vector;
    struct Limit has key { max: u64 }

    inline fun each(v: &vector<u64>, f: |u64|) {
        let i = 0;
        let n = vector::length(v);
        while (i < n) {
            f(v[i]);
            i = i + 1;
        } spec {
            invariant i <= n;
            invariant n == len(v);
            invariant forall j in 0..i: !aborts_of<f>(v[j]);
        };
    }

    fun check_all(v: &vector<u64>) acquires Limit {
        each(v, |x| assert!(x <= Limit[@0x1].max, 7));
    }
    spec check_all {
        aborts_if exists j in 0..len(v): (!exists<Limit>(@0x1) || v[j] > global<Limit>(@0x1).max);
    }
}

// A false abort list is rejected.
module 0x42::keep_entry_state_false_list {
    use std::vector;
    struct Limit has key { max: u64 }

    inline fun each(v: &vector<u64>, f: |u64|) {
        let i = 0;
        let n = vector::length(v);
        while (i < n) {
            f(v[i]);
            i = i + 1;
        } spec {
            invariant i <= n;
            invariant n == len(v);
            invariant forall j in 0..i: !aborts_of<f>(v[j]);
        };
    }

    fun check_all(v: &vector<u64>) acquires Limit {
        each(v, |x| assert!(x <= Limit[@0x1].max, 7));
    }
    spec check_all {
        pragma inline_keep_entry_state_aborts = true;
        aborts_if exists j in 0..len(v): (!exists<Limit>(@0x1) || v[j] >= global<Limit>(@0x1).max);
    }
}

// The loop writes the resource the condition reads: the kept invariant does not
// hold and the proof fails.
module 0x42::keep_entry_state_loop_writes {
    use std::vector;
    struct Limit has key { max: u64 }

    inline fun each(v: &vector<u64>, f: |u64|) {
        let i = 0;
        let n = vector::length(v);
        while (i < n) {
            if (exists<Limit>(@0x1)) { let l = &mut Limit[@0x1]; if (l.max < 1000) { l.max = l.max + 1; } };
            f(v[i]);
            i = i + 1;
        } spec {
            invariant i <= n;
            invariant n == len(v);
            invariant forall j in 0..i: !aborts_of<f>(v[j]);
        };
    }

    fun check_all(v: &vector<u64>) acquires Limit {
        each(v, |x| assert!(x <= Limit[@0x1].max, 7));
    }
    spec check_all {
        pragma inline_keep_entry_state_aborts = true;
        aborts_if exists j in 0..len(v): (!exists<Limit>(@0x1) || v[j] > global<Limit>(@0x1).max);
    }
}

// The closure itself writes the resource: the proof fails.
module 0x42::keep_entry_state_closure_writes {
    use std::vector;
    struct Limit has key { max: u64 }

    fun check_lower(x: u64) acquires Limit {
        let l = &mut Limit[@0x1];
        assert!(x <= l.max, 7);
        if (l.max > 0) { l.max = l.max - 1; };
    }
    spec check_lower {
        aborts_if !exists<Limit>(@0x1);
        aborts_if x > global<Limit>(@0x1).max;
        modifies global<Limit>(@0x1);
    }
    inline fun each(v: &vector<u64>, f: |u64|) {
        let i = 0;
        let n = vector::length(v);
        while (i < n) {
            f(v[i]);
            i = i + 1;
        } spec {
            invariant i <= n;
            invariant n == len(v);
            invariant forall j in 0..i: !aborts_of<f>(v[j]);
        };
    }

    fun check_all(v: &vector<u64>) acquires Limit {
        each(v, |x| check_lower(x));
    }
    spec check_all {
        pragma inline_keep_entry_state_aborts = true;
        aborts_if exists j in 0..len(v): (!exists<Limit>(@0x1) || v[j] > global<Limit>(@0x1).max);
    }
}

// The resource is written before the loop and the list uses the value at entry,
// not the halved value the closure checks against. The list is false, and it is
// rejected whatever state the kept invariant reads.
module 0x42::keep_entry_state_write_before_loop {
    use std::vector;
    struct Limit has key { max: u64 }
    inline fun each(v: &vector<u64>, f: |u64|) {
        let i = 0;
        let n = vector::length(v);
        while (i < n) {
            f(v[i]);
            i = i + 1;
        } spec {
            invariant i <= n;
            invariant n == len(v);
            invariant forall j in 0..i: !aborts_of<f>(v[j]);
        };
    }
    fun check_all(v: &vector<u64>) acquires Limit {
        let l = &mut Limit[@0x1];
        l.max = l.max / 2;
        each(v, |x| assert!(x <= Limit[@0x1].max, 7));
    }
    spec check_all {
        pragma inline_keep_entry_state_aborts = true;
        aborts_if !exists<Limit>(@0x1);
        aborts_if exists j in 0..len(v): v[j] > global<Limit>(@0x1).max;
    }
}

// The resource is written before the loop and the list is true, in terms of the
// value the closure checks against. The kept invariant reads the limit at
// function entry, `v[j] <= old(max)`, which is not inductive after the write:
// the proof fails. This is the documented limit for state written before the
// loop.
module 0x42::keep_entry_state_write_before_loop_true_list {
    use std::vector;
    struct Limit has key { max: u64 }
    inline fun each(v: &vector<u64>, f: |u64|) {
        let i = 0;
        let n = vector::length(v);
        while (i < n) {
            f(v[i]);
            i = i + 1;
        } spec {
            invariant i <= n;
            invariant n == len(v);
            invariant forall j in 0..i: !aborts_of<f>(v[j]);
        };
    }
    fun check_all(v: &vector<u64>) acquires Limit {
        let l = &mut Limit[@0x1];
        l.max = 10;
        each(v, |x| assert!(x <= Limit[@0x1].max, 7));
    }
    spec check_all {
        pragma inline_keep_entry_state_aborts = true;
        aborts_if !exists<Limit>(@0x1);
        aborts_if exists j in 0..len(v): v[j] > 10;
    }
}

// The loop relaxes the limit after each call: a list in entry-state terms is rejected.
module 0x42::keep_entry_state_loop_writes_after_call {
    use std::vector;
    struct Limit has key { max: u64 }
    inline fun each(v: &vector<u64>, f: |u64|) {
        let i = 0;
        let n = vector::length(v);
        while (i < n) {
            f(v[i]);
            if (exists<Limit>(@0x1)) { let l = &mut Limit[@0x1]; if (l.max < 1000) { l.max = l.max + 100; } };
            i = i + 1;
        } spec {
            invariant i <= n;
            invariant n == len(v);
            invariant forall j in 0..i: !aborts_of<f>(v[j]);
        };
    }
    fun check_all(v: &vector<u64>) acquires Limit {
        each(v, |x| assert!(x <= Limit[@0x1].max, 7));
    }
    spec check_all {
        pragma inline_keep_entry_state_aborts = true;
        pragma aborts_if_is_partial = true;
        aborts_if exists<Limit>(@0x1) && (exists j in 0..len(v): v[j] > global<Limit>(@0x1).max);
    }
}

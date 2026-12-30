// Tests of the precondition of `pragma inline_keep_entry_state_aborts` (no call
// through a function value with an unknown target is reachable), of the
// arguments of a kept state read, and of the placement of the pragma.

module 0x42::keep_entry_state_lib {
    use std::vector;
    public inline fun each(v: &vector<u64>, f: |u64|) {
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
}

module 0x42::keep_entry_state_lim {
    struct Limit has key { max: u64 }
    public fun check(x: u64) acquires Limit { assert!(x <= Limit[@0x1].max, 7); }
    spec check {
        aborts_if over(x);
    }
    spec fun over(x: u64): bool { !exists<Limit>(@0x1) || x > global<Limit>(@0x1).max }
    #[persistent]
    public fun raise(_x: u64) acquires Limit {
        if (exists<Limit>(@0x1)) {
            let l = &mut Limit[@0x1];
            if (l.max < 1000) { l.max = l.max + 100; }
        };
    }
}

// The closure calls an opaque, verified function which calls a function value
// stored in a resource. The stored function may raise the limit, so the list is
// false. The pragma is not applied: the invariant is weakened with the warning
// and the list is rejected, as without the pragma.
module 0x42::keep_entry_state_fv_opaque_runner {
    use 0x42::keep_entry_state_lib::each;
    use 0x42::keep_entry_state_lim as lim;
    struct R has key { f: |u64| has copy + drop + store }
    fun install(s: &signer) { move_to(s, R { f: lim::raise }); }
    fun run(x: u64) acquires R {
        let f = R[@0x1].f;
        f(x)
    }
    spec run {
        pragma opaque;
        pragma aborts_if_is_partial = true;
    }
    fun check_all(v: &vector<u64>) acquires R {
        each(v, |x| { lim::check(x); run(x); } spec { aborts_if lim::over(x); });
    }
    spec check_all {
        pragma inline_keep_entry_state_aborts = true;
        pragma aborts_if_is_partial = true;
        aborts_if exists j in 0..len(v): lim::over(v[j]);
    }
}

// The same with a runner which is not opaque.
module 0x42::keep_entry_state_fv_runner {
    use 0x42::keep_entry_state_lib::each;
    use 0x42::keep_entry_state_lim as lim;
    struct R has key { f: |u64| has copy + drop + store }
    fun run(x: u64) acquires R {
        let f = R[@0x1].f;
        f(x)
    }
    fun check_all(v: &vector<u64>) acquires R {
        each(v, |x| { lim::check(x); run(x); } spec { aborts_if lim::over(x); });
    }
    spec check_all {
        pragma inline_keep_entry_state_aborts = true;
        pragma aborts_if_is_partial = true;
        aborts_if exists j in 0..len(v): lim::over(v[j]);
    }
}

// The same within one module, with a verified opaque runner.
module 0x42::keep_entry_state_fv_same_module {
    use 0x42::keep_entry_state_lib::each;
    struct Limit has key { max: u64 }
    struct R has key { f: |u64| has copy + drop + store }
    #[persistent]
    fun raise(_x: u64) acquires Limit {
        if (exists<Limit>(@0x1)) {
            let l = &mut Limit[@0x1];
            if (l.max < 1000) { l.max = l.max + 100; }
        };
    }
    fun install(s: &signer) { move_to(s, R { f: raise }); }
    fun run(x: u64) acquires R {
        let f = R[@0x1].f;
        f(x)
    }
    spec run {
        pragma opaque;
        pragma aborts_if_is_partial = true;
    }
    fun check_all(v: &vector<u64>) acquires Limit, R {
        each(v, |x| { assert!(x <= Limit[@0x1].max, 7); run(x); }
            spec { aborts_if !exists<Limit>(@0x1) || x > global<Limit>(@0x1).max; });
    }
    spec check_all {
        pragma inline_keep_entry_state_aborts = true;
        pragma aborts_if_is_partial = true;
        aborts_if exists j in 0..len(v): (!exists<Limit>(@0x1) || v[j] > global<Limit>(@0x1).max);
    }
}

// The same with an opaque runner which is not verified and has a complete abort list.
module 0x42::keep_entry_state_fv_trusted_runner {
    use 0x42::keep_entry_state_lib::each;
    struct Limit has key { max: u64 }
    struct R has key { f: |u64| has copy + drop + store }
    fun run(x: u64) acquires R {
        let f = R[@0x1].f;
        f(x)
    }
    spec run {
        pragma opaque;
        pragma verify = false;
        aborts_if !exists<R>(@0x1);
    }
    fun check_all(v: &vector<u64>) acquires Limit, R {
        each(v, |x| { assert!(x <= Limit[@0x1].max, 7); run(x); });
    }
    spec check_all {
        pragma inline_keep_entry_state_aborts = true;
        pragma aborts_if_is_partial = true;
        aborts_if exists j in 0..len(v): (!exists<Limit>(@0x1) || v[j] > global<Limit>(@0x1).max);
    }
}

// The stored function value is called before the loop, in the function which
// carries the pragma: the state at function entry is not the state of the walk.
module 0x42::keep_entry_state_fv_before_loop {
    use 0x42::keep_entry_state_lib::each;
    use 0x42::keep_entry_state_lim as lim;
    struct R has key { f: |u64| has copy + drop + store }
    fun check_all(v: &vector<u64>) acquires R {
        let f = R[@0x1].f;
        f(0);
        each(v, |x| lim::check(x));
    }
    spec check_all {
        pragma inline_keep_entry_state_aborts = true;
        pragma aborts_if_is_partial = true;
        aborts_if exists j in 0..len(v): lim::over(v[j]);
    }
}

// The pragma is on an intermediate inline function, and the caller of that
// function calls the stored function value before the walk.
module 0x42::keep_entry_state_fv_inline_caller {
    use 0x42::keep_entry_state_lib::each;
    use 0x42::keep_entry_state_lim as lim;
    struct R has key { f: |u64| has copy + drop + store }
    inline fun walk(v: &vector<u64>) {
        each(v, |x| lim::check(x));
    }
    spec walk {
        pragma inline_keep_entry_state_aborts = true;
    }
    fun check_all(v: &vector<u64>) acquires R {
        let f = R[@0x1].f;
        f(0);
        walk(v);
    }
    spec check_all {
        pragma aborts_if_is_partial = true;
        aborts_if exists j in 0..len(v): lim::over(v[j]);
    }
}

// The closure calls a function-typed parameter of the enclosing function. Its
// target is unknown here, so the pragma is not applied and this list, which is
// true, is not provable.
module 0x42::keep_entry_state_fv_param {
    use 0x42::keep_entry_state_lib::each;
    use 0x42::keep_entry_state_lim as lim;
    fun check_all(v: &vector<u64>, g: |u64| has copy + drop) {
        each(v, |x| { lim::check(x); g(x); });
    }
    spec check_all {
        pragma inline_keep_entry_state_aborts = true;
        pragma aborts_if_is_partial = true;
        aborts_if exists j in 0..len(v): lim::over(v[j]);
    }
}

// The only function value called is the closure parameter of the loop function,
// also when it is forwarded by an inline wrapper: the invariant is kept and the
// exact list proves.
module 0x42::keep_entry_state_closure_param_only {
    use 0x42::keep_entry_state_lib::each;
    use 0x42::keep_entry_state_lim as lim;
    inline fun each_forwarded(v: &vector<u64>, f: |u64|) {
        each(v, |x| f(x));
    }
    fun check_all(v: &vector<u64>) {
        each_forwarded(v, |x| lim::check(x));
    }
    spec check_all {
        pragma inline_keep_entry_state_aborts = true;
        aborts_if exists j in 0..len(v): lim::over(v[j]);
    }
}

// A native function has unknown effects unless it is known to call no function
// value and to write no global memory; this one stands for a native which
// dispatches to a function chosen at run time. The pragma is not applied.
module 0x42::keep_entry_state_dispatch_native {
    use 0x42::keep_entry_state_lib::each;
    use 0x42::keep_entry_state_lim as lim;
    native fun dispatchable_hook(x: u64);
    spec dispatchable_hook {
        pragma opaque;
        aborts_if false;
    }
    fun check_all(v: &vector<u64>) {
        each(v, |x| { lim::check(x); dispatchable_hook(x); });
    }
    spec check_all {
        pragma inline_keep_entry_state_aborts = true;
        aborts_if exists j in 0..len(v): lim::over(v[j]);
    }
}

// The argument of the kept state read is the current element of a `&mut`
// vector which the loop overwrites. Only the read is taken at function entry,
// not its argument: the exact list proves.
module 0x42::keep_entry_state_arg_mut_param {
    use std::vector;
    struct Flag has key { on: bool }
    inline fun each_shifted(v: &mut vector<address>, f: |address|) {
        let i = 0;
        let n = vector::length(v);
        while (i < n) {
            *vector::borrow_mut(v, i) = @0x7;
            f(v[i]);
            i = i + 1;
        } spec {
            invariant i <= n;
            invariant n == len(v);
            invariant i > 0 ==> v[0] == @0x7;
            invariant i > 0 ==> !aborts_of<f>(v[0]);
        };
    }
    fun check_all(v: &mut vector<address>) {
        each_shifted(v, |a| assert!(exists<Flag>(a), 7));
    }
    spec check_all {
        pragma inline_keep_entry_state_aborts = true;
        aborts_if len(v) > 0 && !exists<Flag>(@0x7);
    }
    // A false list for the same function is rejected.
    fun check_all_false(v: &mut vector<address>) {
        each_shifted(v, |a| assert!(exists<Flag>(a), 7));
    }
    spec check_all_false {
        pragma inline_keep_entry_state_aborts = true;
        aborts_if len(v) > 0 && !exists<Flag>(v[0]);
    }
}

// The same loop with a closure which calls a function without a specification
// whose abort condition is not derived (it has a loop): the kept condition is
// `old(aborts_of<check>(v[0]))`, which takes `v` at function entry as well and
// which nothing constrains. The invariant is dropped with a warning which names
// `check`; the true list is not proved, nor is the list over the entry element.
module 0x42::keep_entry_state_arg_behavior {
    use std::vector;
    struct Flag has key { on: bool }
    fun check(a: address) {
        let k = 0;
        while (k < 1) { k = k + 1; };
        assert!(exists<Flag>(a), 7);
    }
    inline fun each_shifted(v: &mut vector<address>, f: |address|) {
        let i = 0;
        let n = vector::length(v);
        while (i < n) {
            *vector::borrow_mut(v, i) = @0x7;
            f(v[i]);
            i = i + 1;
        } spec {
            invariant i <= n;
            invariant n == len(v);
            invariant i > 0 ==> v[0] == @0x7;
            invariant i > 0 ==> !aborts_of<f>(v[0]);
        };
    }
    fun check_all(v: &mut vector<address>) {
        each_shifted(v, |a| check(a));
    }
    spec check_all {
        pragma inline_keep_entry_state_aborts = true;
        aborts_if len(v) > 0 && !exists<Flag>(@0x7);
    }
    fun check_all_entry_elem(v: &mut vector<address>) {
        each_shifted(v, |a| check(a));
    }
    spec check_all_entry_elem {
        pragma inline_keep_entry_state_aborts = true;
        aborts_if len(v) > 0 && !exists<Flag>(v[0]);
    }
}

// Control: the same loop with a closure which reads no state.
module 0x42::keep_entry_state_arg_pure_control {
    use std::vector;
    inline fun each_shifted(v: &mut vector<address>, f: |address|) {
        let i = 0;
        let n = vector::length(v);
        while (i < n) {
            *vector::borrow_mut(v, i) = @0x7;
            f(v[i]);
            i = i + 1;
        } spec {
            invariant i <= n;
            invariant n == len(v);
            invariant i > 0 ==> v[0] == @0x7;
            invariant i > 0 ==> !aborts_of<f>(v[0]);
        };
    }
    fun check_all(v: &mut vector<address>, bad: address) {
        each_shifted(v, |a| assert!(a != bad, 7));
    }
    spec check_all {
        aborts_if len(v) > 0 && bad == @0x7;
    }
}

// Control: the same loop where the argument is not inside the state read.
module 0x42::keep_entry_state_arg_outside_read {
    use std::vector;
    struct Flag has key { on: bool }
    inline fun each_shifted(v: &mut vector<address>, f: |address|) {
        let i = 0;
        let n = vector::length(v);
        while (i < n) {
            *vector::borrow_mut(v, i) = @0x7;
            f(v[i]);
            i = i + 1;
        } spec {
            invariant i <= n;
            invariant n == len(v);
            invariant i > 0 ==> v[0] == @0x7;
            invariant i > 0 ==> !aborts_of<f>(v[0]);
        };
    }
    fun check_all(v: &mut vector<address>) {
        each_shifted(v, |a| assert!(exists<Flag>(@0x7) && a == @0x7, 7));
    }
    spec check_all {
        pragma inline_keep_entry_state_aborts = true;
        aborts_if len(v) > 0 && !exists<Flag>(@0x7);
    }
}

// The closure calls an opaque function which declares, with `modifies`, the
// state the abort condition reads: the write is known, the invariant is kept
// and fails, and the false list is rejected.
module 0x42::keep_entry_state_opaque_modifies_read_state {
    use 0x42::keep_entry_state_lib::each;
    struct Limit has key { max: u64 }
    fun raise() acquires Limit {
        if (exists<Limit>(@0x1)) {
            let l = &mut Limit[@0x1];
            if (l.max < 1000) { l.max = l.max + 100; }
        };
    }
    spec raise {
        pragma opaque;
        modifies global<Limit>(@0x1);
        aborts_if false;
    }
    fun check_all(v: &vector<u64>) acquires Limit {
        each(v, |x| { assert!(x <= Limit[@0x1].max, 7); raise(); });
    }
    spec check_all {
        pragma inline_keep_entry_state_aborts = true;
        aborts_if exists j in 0..len(v): (!exists<Limit>(@0x1) || v[j] > global<Limit>(@0x1).max);
    }
}

// The opaque function declares another resource: the exact list proves.
module 0x42::keep_entry_state_opaque_modifies_other_state {
    use 0x42::keep_entry_state_lib::each;
    struct Limit has key { max: u64 }
    struct Count has key { n: u64 }
    fun count() acquires Count {
        if (exists<Count>(@0x1)) {
            let c = &mut Count[@0x1];
            if (c.n < 1000) { c.n = c.n + 1; }
        };
    }
    spec count {
        pragma opaque;
        modifies global<Count>(@0x1);
        aborts_if false;
    }
    fun check_all(v: &vector<u64>) acquires Limit, Count {
        each(v, |x| { assert!(x <= Limit[@0x1].max, 7); count(); });
    }
    spec check_all {
        pragma inline_keep_entry_state_aborts = true;
        aborts_if exists j in 0..len(v): (!exists<Limit>(@0x1) || v[j] > global<Limit>(@0x1).max);
    }
}

// Placement. The loop is expanded into the inline function `walk`. The pragma
// on the verified function has no effect, which is reported.
module 0x42::keep_entry_state_placement_outer {
    use 0x42::keep_entry_state_lib::each;
    use 0x42::keep_entry_state_lim as lim;
    inline fun walk(v: &vector<u64>) {
        each(v, |x| lim::check(x));
    }
    fun check_all(v: &vector<u64>) {
        walk(v);
    }
    spec check_all {
        pragma inline_keep_entry_state_aborts = true;
        aborts_if exists j in 0..len(v): lim::over(v[j]);
    }
}

// The pragma on the intermediate inline function is applied.
module 0x42::keep_entry_state_placement_inner {
    use 0x42::keep_entry_state_lib::each;
    use 0x42::keep_entry_state_lim as lim;
    inline fun walk(v: &vector<u64>) {
        each(v, |x| lim::check(x));
    }
    spec walk {
        pragma inline_keep_entry_state_aborts = true;
    }
    fun check_all(v: &vector<u64>) {
        walk(v);
    }
    spec check_all {
        aborts_if exists j in 0..len(v): lim::over(v[j]);
    }
}

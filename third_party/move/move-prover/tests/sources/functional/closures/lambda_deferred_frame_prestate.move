// exclude_for: lean
// The expected output of this test is specific to the Boogie backend.
//
// An opaque function that declares no frame for its function parameter leaves the frame to
// the call site. The behavioral predicates of its specification are then stated over the
// memory of the closure built at the call site, and their pre-state is the state at the
// call. Each claim below is about the global state after such a call; the comment on each
// says whether it holds.
module 0x42::lambda_deferred_frame_prestate {
    struct Counter has key { n: u64 }
    struct Other has key { n: u64 }

    fun bump(k: u64) acquires Counter {
        Counter[@0x42].n = Counter[@0x42].n + k;
    }
    spec bump {
        pragma opaque;
        modifies Counter[@0x42];
        aborts_if !exists<Counter>(@0x42);
        aborts_if Counter[@0x42].n + k > MAX_U64;
        ensures Counter[@0x42].n == old(Counter[@0x42].n) + k;
    }

    fun apply(x: &mut u64, f: |&mut u64| has drop) {
        f(x)
    }
    spec apply {
        pragma opaque;
        pragma verify = false;
        aborts_if aborts_of<f>(x);
        ensures ensures_of<f>(old(x), x);
    }

    fun bump_one(v: &mut u64) acquires Counter {
        bump(1);
        *v = *v + 1;
    }
    spec bump_one {
        pragma opaque;
        modifies Counter[@0x42];
        aborts_if !exists<Counter>(@0x42);
        aborts_if Counter[@0x42].n + 1 > MAX_U64;
        aborts_if v + 1 > MAX_U64;
        ensures Counter[@0x42].n == old(Counter[@0x42].n) + 1;
        ensures v == old(v) + 1;
    }

    // Holds: the closure adds 1.
    fun once(x: &mut u64) acquires Counter {
        apply(x, |v| bump_one(v))
    }
    spec once {
        pragma aborts_if_is_partial = true;
        ensures Counter[@0x42].n == old(Counter[@0x42].n) + 1;
        ensures x == old(x) + 1;
    }

    // Does not hold: the counter grows by 1, not 2.
    fun once_wrong_amount(x: &mut u64) acquires Counter {
        apply(x, |v| bump_one(v))
    }
    spec once_wrong_amount {
        pragma aborts_if_is_partial = true;
        ensures Counter[@0x42].n == old(Counter[@0x42].n) + 2;
    }

    // Does not hold: the counter changes.
    fun once_unchanged(x: &mut u64) acquires Counter {
        apply(x, |v| bump_one(v))
    }
    spec once_unchanged {
        pragma aborts_if_is_partial = true;
        ensures Counter[@0x42].n == old(Counter[@0x42].n);
    }

    // Holds: the pre-state of the closure is the state at the call, after the write of 5.
    fun write_before(x: &mut u64) acquires Counter {
        bump(5);
        apply(x, |v| bump_one(v))
    }
    spec write_before {
        pragma aborts_if_is_partial = true;
        ensures Counter[@0x42].n == old(Counter[@0x42].n) + 6;
    }

    // Does not hold: the write before the call counts.
    fun write_before_ignored(x: &mut u64) acquires Counter {
        bump(5);
        apply(x, |v| bump_one(v))
    }
    spec write_before_ignored {
        pragma aborts_if_is_partial = true;
        ensures Counter[@0x42].n == old(Counter[@0x42].n) + 1;
    }

    // Holds: two calls add 2.
    fun twice(x: &mut u64) acquires Counter {
        apply(x, |v| bump_one(v));
        apply(x, |v| bump_one(v))
    }
    spec twice {
        pragma aborts_if_is_partial = true;
        ensures Counter[@0x42].n == old(Counter[@0x42].n) + 2;
    }

    // Does not hold: two calls add 2, not 1.
    fun twice_as_once(x: &mut u64) acquires Counter {
        apply(x, |v| bump_one(v));
        apply(x, |v| bump_one(v))
    }
    spec twice_as_once {
        pragma aborts_if_is_partial = true;
        ensures Counter[@0x42].n == old(Counter[@0x42].n) + 1;
    }

    // Holds: memory the closure does not touch is unchanged.
    fun other_kept(x: &mut u64) acquires Counter {
        apply(x, |v| bump_one(v))
    }
    spec other_kept {
        pragma aborts_if_is_partial = true;
        ensures exists<Other>(@0x42) ==> Other[@0x42].n == old(Other[@0x42].n);
    }
}

// The same through a generic function over a container, as a map modifier has it.
module 0x42::lambda_deferred_frame_prestate_generic {
    struct P has copy, drop, store { n: u64 }
    struct Cell<V> has key { v: V }
    struct Log has key { count: u64 }

    fun apply_gen<V, R>(c: &mut Cell<V>, f: |&mut V| R): R {
        f(&mut c.v)
    }
    spec apply_gen {
        pragma opaque;
        pragma verify = false;
        requires requires_of<f>(c.v);
        aborts_if aborts_of<f>(c.v);
        ensures ensures_of<f>(old(c).v, result, c.v);
    }

    fun bump(p: &mut P) acquires Log {
        p.n = p.n + 1;
        let log = borrow_global_mut<Log>(@0x42);
        log.count = log.count + 1;
    }
    spec bump {
        pragma opaque;
        aborts_if !exists<Log>(@0x42);
        aborts_if p.n + 1 > MAX_U64;
        aborts_if global<Log>(@0x42).count + 1 > MAX_U64;
        modifies global<Log>(@0x42);
        ensures p.n == old(p).n + 1;
        ensures global<Log>(@0x42).count == old(global<Log>(@0x42).count) + 1;
    }

    // Holds.
    fun outer_gen(c: &mut Cell<P>): u64 acquires Log {
        apply_gen(c, |q| { bump(q); q.n })
    }
    spec outer_gen {
        pragma aborts_if_is_partial = true;
        ensures global<Log>(@0x42).count == old(global<Log>(@0x42).count) + 1;
    }

    // Does not hold.
    fun outer_gen_unchanged(c: &mut Cell<P>): u64 acquires Log {
        apply_gen(c, |q| { bump(q); q.n })
    }
    spec outer_gen_unchanged {
        pragma aborts_if_is_partial = true;
        ensures global<Log>(@0x42).count == old(global<Log>(@0x42).count);
    }
}

// Specifications naming an intermediate state S between two runs of the closure. The run
// into S starts at the state at the call; a state named by the specification is never tied
// to it.
module 0x42::lambda_deferred_frame_prestate_labels {
    struct Counter has key { n: u64 }

    fun bump(k: u64) acquires Counter {
        Counter[@0x42].n = Counter[@0x42].n + k;
    }
    spec bump {
        pragma opaque;
        modifies Counter[@0x42];
        aborts_if !exists<Counter>(@0x42);
        aborts_if Counter[@0x42].n + k > MAX_U64;
        ensures Counter[@0x42].n == old(Counter[@0x42].n) + k;
    }

    fun bump_one(v: &mut u64) acquires Counter {
        bump(1);
        *v = *v + 1;
    }
    spec bump_one {
        pragma opaque;
        modifies Counter[@0x42];
        aborts_if !exists<Counter>(@0x42);
        aborts_if Counter[@0x42].n + 1 > MAX_U64;
        aborts_if v + 1 > MAX_U64;
        ensures Counter[@0x42].n == old(Counter[@0x42].n) + 1;
        ensures v == old(v) + 1;
    }

    fun twice(x: &mut u64, f: |&mut u64| has copy + drop) {
        f(x);
        f(x)
    }
    spec twice {
        pragma opaque;
        pragma verify = false;
        pragma aborts_if_is_partial = true;
        ensures ..S |~ ensures_of<f>(x);
        ensures S.. |~ ensures_of<f>(x);
    }

    fun twice_exists(x: &mut u64, f: |&mut u64| has copy + drop) {
        f(x);
        f(x)
    }
    spec twice_exists {
        pragma opaque;
        pragma verify = false;
        pragma aborts_if_is_partial = true;
        ensures exists S in *: (..S |~ ensures_of<f>(x)) && (S.. |~ ensures_of<f>(x));
    }

    // The body writes before it runs the closure, so the run starts at some state S other
    // than the state at the call.
    fun late(x: &mut u64, f: |&mut u64| has drop) acquires Counter {
        bump(5);
        f(x)
    }
    spec late {
        pragma opaque;
        pragma verify = false;
        pragma aborts_if_is_partial = true;
        ensures exists S in *: S.. |~ ensures_of<f>(old(x), x);
    }

    // Holds: two runs add 2.
    fun two(x: &mut u64) acquires Counter {
        twice(x, |v| bump_one(v))
    }
    spec two {
        pragma aborts_if_is_partial = true;
        ensures Counter[@0x42].n == old(Counter[@0x42].n) + 2;
    }

    // Does not hold: two runs add 2, not 1.
    fun two_as_one(x: &mut u64) acquires Counter {
        twice(x, |v| bump_one(v))
    }
    spec two_as_one {
        pragma aborts_if_is_partial = true;
        ensures Counter[@0x42].n == old(Counter[@0x42].n) + 1;
    }

    // Does not hold: nothing after the call is contradictory.
    fun two_false(x: &mut u64) acquires Counter {
        twice(x, |v| bump_one(v))
    }
    spec two_false {
        pragma aborts_if_is_partial = true;
        ensures false;
    }

    // Holds: two runs add 2.
    fun exists_two(x: &mut u64) acquires Counter {
        twice_exists(x, |v| bump_one(v))
    }
    spec exists_two {
        pragma aborts_if_is_partial = true;
        ensures Counter[@0x42].n == old(Counter[@0x42].n) + 2;
    }

    // Does not hold: two runs add 2, not 1.
    fun exists_as_one(x: &mut u64) acquires Counter {
        twice_exists(x, |v| bump_one(v))
    }
    spec exists_as_one {
        pragma aborts_if_is_partial = true;
        ensures Counter[@0x42].n == old(Counter[@0x42].n) + 1;
    }

    // Does not hold: nothing after the call is contradictory.
    fun exists_false(x: &mut u64) acquires Counter {
        twice_exists(x, |v| bump_one(v))
    }
    spec exists_false {
        pragma aborts_if_is_partial = true;
        ensures false;
    }

    // Does not hold: the call adds 6, 5 in the body and 1 in the closure.
    fun late_as_one(x: &mut u64) acquires Counter {
        late(x, |v| bump_one(v))
    }
    spec late_as_one {
        pragma aborts_if_is_partial = true;
        ensures Counter[@0x42].n == old(Counter[@0x42].n) + 1;
    }

    // Does not hold: nothing after the call is contradictory.
    fun late_false(x: &mut u64) acquires Counter {
        late(x, |v| bump_one(v))
    }
    spec late_false {
        pragma aborts_if_is_partial = true;
        ensures false;
    }
}

// A target that writes without a `modifies`, a callee that never returns, a predicate in a
// pre-state `let`, a `requires_of` precondition, and two parameters over different memory.
module 0x42::lambda_deferred_frame_prestate_shapes {
    struct C has key { n: u64 }
    struct R has key { v: u64 }
    struct Other has key { m: u64 }

    // Writes C without a `modifies` for it.
    fun inc(v: &mut u64) acquires C {
        C[@0x42].n = C[@0x42].n + 1;
        *v = *v + 1;
    }
    spec inc {
        pragma opaque;
        aborts_if !exists<C>(@0x42);
        aborts_if C[@0x42].n + 1 > MAX_U64;
        aborts_if v + 1 > MAX_U64;
        ensures C[@0x42].n == old(C[@0x42].n) + 1;
        ensures v == old(v) + 1;
    }

    fun bump_get(a: address): u64 acquires R {
        R[a].v = R[a].v + 1;
        R[a].v
    }
    spec bump_get {
        pragma opaque;
        modifies R[a];
        aborts_if !exists<R>(a);
        aborts_if R[a].v + 1 > MAX_U64;
        ensures R[a].v == old(R[a].v) + 1;
        ensures result == old(R[a].v) + 1;
    }

    fun bump_r(a: address) acquires R {
        R[a].v = R[a].v + 1;
    }
    spec bump_r {
        pragma opaque;
        modifies R[a];
        aborts_if !exists<R>(a);
        aborts_if R[a].v + 1 > MAX_U64;
        ensures R[a].v == old(R[a].v) + 1;
    }

    fun set_r(a: address, k: u64) acquires R {
        R[a].v = k;
    }
    spec set_r {
        pragma opaque;
        modifies R[a];
        aborts_if !exists<R>(a);
        ensures exists<R>(a);
        ensures R[a].v == k;
    }

    fun check_small(a: address) acquires R {
        assert!(R[a].v < 10, 1);
    }
    spec check_small {
        pragma opaque;
        requires R[a].v < 10;
        aborts_if !exists<R>(a);
    }

    fun add_other(a: address, k: u64) acquires Other {
        Other[a].m = Other[a].m + k;
    }
    spec add_other {
        pragma opaque;
        modifies Other[a];
        aborts_if !exists<Other>(a);
        aborts_if Other[a].m + k > MAX_U64;
        ensures Other[a].m == old(Other[a].m) + k;
    }

    fun twice(x: &mut u64, f: |&mut u64| has copy + drop) {
        f(x);
        f(x)
    }
    spec twice {
        pragma opaque;
        pragma verify = false;
        pragma aborts_if_is_partial = true;
        ensures ..S |~ ensures_of<f>(x);
        ensures S.. |~ ensures_of<f>(x);
    }

    fun apply_let(f: |address| u64 has drop, a: address): u64 {
        f(a)
    }
    spec apply_let {
        pragma opaque;
        pragma verify = false;
        pragma aborts_if_is_partial = true;
        let r = result_of<f>(a);
        ensures result == r;
    }

    fun apply_req(f: |address| has drop, a: address) {
        f(a)
    }
    spec apply_req {
        pragma opaque;
        pragma verify = false;
        pragma aborts_if_is_partial = true;
        requires requires_of<f>(a);
    }

    // Never returns.
    fun run_then_abort(f: |address| has drop, a: address) {
        f(a);
        abort 7
    }
    spec run_then_abort {
        pragma opaque;
        pragma verify = false;
        aborts_if true;
        ensures old(ensures_of<f>(a));
    }

    fun both(f: |address| has drop, g: |address, u64| has drop, a: address, k: u64) {
        f(a);
        g(a, k)
    }
    spec both {
        pragma opaque;
        pragma verify = false;
        pragma aborts_if_is_partial = true;
        ensures ..S |~ ensures_of<f>(a);
        ensures S.. |~ ensures_of<g>(a, k);
    }

    // Holds: two runs add 2.
    fun nomod_two(x: &mut u64) acquires C {
        twice(x, |v| inc(v))
    }
    spec nomod_two {
        pragma aborts_if_is_partial = true;
        ensures C[@0x42].n == old(C[@0x42].n) + 2;
    }

    // Does not hold: two runs add 2, not 1.
    fun nomod_as_one(x: &mut u64) acquires C {
        twice(x, |v| inc(v))
    }
    spec nomod_as_one {
        pragma aborts_if_is_partial = true;
        ensures C[@0x42].n == old(C[@0x42].n) + 1;
    }

    // Does not hold: nothing after the call is contradictory.
    fun nomod_false(x: &mut u64) acquires C {
        twice(x, |v| inc(v))
    }
    spec nomod_false {
        pragma aborts_if_is_partial = true;
        ensures false;
    }

    // Holds: the closure runs on 7 and returns 8.
    fun let_eight(a: address): u64 acquires R {
        set_r(a, 7);
        apply_let(|x| bump_get(x), a)
    }
    spec let_eight {
        pragma aborts_if_is_partial = true;
        ensures result == 8;
    }

    // Does not hold: the result is 8.
    fun let_nine(a: address): u64 acquires R {
        set_r(a, 7);
        apply_let(|x| bump_get(x), a)
    }
    spec let_nine {
        pragma aborts_if_is_partial = true;
        ensures result == 9;
    }

    // Does not hold: nothing after the call is contradictory.
    fun let_false(a: address): u64 acquires R {
        set_r(a, 7);
        apply_let(|x| bump_get(x), a)
    }
    spec let_false {
        pragma aborts_if_is_partial = true;
        ensures false;
    }

    // Holds: the value at the call is 1, below 10.
    fun req_small(a: address) acquires R {
        set_r(a, 1);
        apply_req(|x| check_small(x), a)
    }
    spec req_small {
        pragma aborts_if_is_partial = true;
    }

    // Does not hold: the value at the call is 20, so the call's precondition fails.
    fun req_large(a: address) acquires R {
        set_r(a, 20);
        apply_req(|x| check_small(x), a)
    }
    spec req_large {
        pragma aborts_if_is_partial = true;
        requires exists<R>(a);
        requires R[a].v == 0;
    }

    // Holds: the call always aborts.
    fun abort_always(a: address) acquires R {
        run_then_abort(|x| bump_r(x), a)
    }
    spec abort_always {
        requires exists<R>(a);
        requires R[a].v == 0;
        aborts_if true;
    }

    // Does not hold: the call always aborts.
    fun abort_never(a: address) acquires R {
        run_then_abort(|x| bump_r(x), a)
    }
    spec abort_never {
        requires exists<R>(a);
        requires R[a].v == 0;
        aborts_if false;
    }

    // Holds: g adds k to Other after f.
    fun seq_other(a: address, k: u64) acquires R, Other {
        both(|x| bump_r(x), |x, j| add_other(x, j), a, k)
    }
    spec seq_other {
        pragma aborts_if_is_partial = true;
        ensures Other[a].m == old(Other[a].m) + k;
    }

    // Does not hold: f adds 1 to R.
    fun seq_r_unchanged(a: address, k: u64) acquires R, Other {
        both(|x| bump_r(x), |x, j| add_other(x, j), a, k)
    }
    spec seq_r_unchanged {
        pragma aborts_if_is_partial = true;
        ensures R[a].v == old(R[a].v);
    }

    // Does not hold: g adds k, not k + 1.
    fun seq_other_wrong(a: address, k: u64) acquires R, Other {
        both(|x| bump_r(x), |x, j| add_other(x, j), a, k)
    }
    spec seq_other_wrong {
        pragma aborts_if_is_partial = true;
        ensures Other[a].m == old(Other[a].m) + k + 1;
    }

    // Does not hold: nothing after the call is contradictory.
    fun seq_false(a: address, k: u64) acquires R, Other {
        both(|x| bump_r(x), |x, j| add_other(x, j), a, k)
    }
    spec seq_false {
        pragma aborts_if_is_partial = true;
        ensures false;
    }
}

// A parameter declaring `modifies_of<f> *` adds no memory to the specification either, alone
// or next to a parameter whose frame is left to the call site.
module 0x42::lambda_deferred_frame_prestate_star {
    struct C has key { n: u64 }
    struct R has key { v: u64 }
    struct Other has key { m: u64 }

    fun inc(v: &mut u64) acquires C {
        C[@0x42].n = C[@0x42].n + 1;
        *v = *v + 1;
    }
    spec inc {
        pragma opaque;
        modifies C[@0x42];
        aborts_if !exists<C>(@0x42);
        aborts_if C[@0x42].n + 1 > MAX_U64;
        aborts_if v + 1 > MAX_U64;
        ensures C[@0x42].n == old(C[@0x42].n) + 1;
        ensures v == old(v) + 1;
    }

    fun bump_r(a: address) acquires R {
        R[a].v = R[a].v + 1;
    }
    spec bump_r {
        pragma opaque;
        modifies R[a];
        aborts_if !exists<R>(a);
        aborts_if R[a].v + 1 > MAX_U64;
        ensures R[a].v == old(R[a].v) + 1;
    }

    fun add_other(a: address, k: u64) acquires Other {
        Other[a].m = Other[a].m + k;
    }
    spec add_other {
        pragma opaque;
        modifies Other[a];
        aborts_if !exists<Other>(a);
        aborts_if Other[a].m + k > MAX_U64;
        ensures Other[a].m == old(Other[a].m) + k;
    }

    fun twice_star(x: &mut u64, f: |&mut u64| has copy + drop) {
        f(x);
        f(x)
    }
    spec twice_star {
        pragma opaque;
        pragma verify = false;
        pragma aborts_if_is_partial = true;
        modifies_of<f> *;
        ensures ..S |~ ensures_of<f>(x);
        ensures S.. |~ ensures_of<f>(x);
    }

    // f is left to the call site, g declares `*`.
    fun mix(f: |address| has drop, g: |address, u64| has drop, a: address, k: u64) {
        f(a);
        g(a, k)
    }
    spec mix {
        pragma opaque;
        pragma verify = false;
        pragma aborts_if_is_partial = true;
        modifies_of<g> *;
        ensures ..S |~ ensures_of<f>(a);
        ensures S.. |~ ensures_of<g>(a, k);
    }

    // Holds: two runs add 2.
    fun star_two(x: &mut u64) acquires C {
        twice_star(x, |v| inc(v))
    }
    spec star_two {
        pragma aborts_if_is_partial = true;
        ensures C[@0x42].n == old(C[@0x42].n) + 2;
    }

    // Does not hold: two runs add 2, not 1.
    fun star_as_one(x: &mut u64) acquires C {
        twice_star(x, |v| inc(v))
    }
    spec star_as_one {
        pragma aborts_if_is_partial = true;
        ensures C[@0x42].n == old(C[@0x42].n) + 1;
    }

    // Does not hold: nothing after the call is contradictory.
    fun star_false(x: &mut u64) acquires C {
        twice_star(x, |v| inc(v))
    }
    spec star_false {
        pragma aborts_if_is_partial = true;
        ensures false;
    }

    // Holds: g adds k to Other after f.
    fun mix_other(a: address, k: u64) acquires R, Other {
        mix(|x| bump_r(x), |x, j| add_other(x, j), a, k)
    }
    spec mix_other {
        pragma aborts_if_is_partial = true;
        ensures Other[a].m == old(Other[a].m) + k;
    }

    // Does not hold: f adds 1 to R.
    fun mix_r_unchanged(a: address, k: u64) acquires R, Other {
        mix(|x| bump_r(x), |x, j| add_other(x, j), a, k)
    }
    spec mix_r_unchanged {
        pragma aborts_if_is_partial = true;
        ensures R[a].v == old(R[a].v);
    }

    // Does not hold: nothing after the call is contradictory.
    fun mix_false(a: address, k: u64) acquires R, Other {
        mix(|x| bump_r(x), |x, j| add_other(x, j), a, k)
    }
    spec mix_false {
        pragma aborts_if_is_partial = true;
        ensures false;
    }

    // The specification names the parameter through a `let`.
    fun twice_let(x: &mut u64, f: |&mut u64| has copy + drop) {
        f(x);
        f(x)
    }
    spec twice_let {
        pragma opaque;
        pragma verify = false;
        pragma aborts_if_is_partial = true;
        modifies_of<f> *;
        let g = f;
        ensures ..S |~ ensures_of<g>(x);
        ensures S.. |~ ensures_of<g>(x);
    }

    // Holds: two runs add 2.
    fun let_two(x: &mut u64) acquires C {
        twice_let(x, |v| inc(v))
    }
    spec let_two {
        pragma aborts_if_is_partial = true;
        ensures C[@0x42].n == old(C[@0x42].n) + 2;
    }

    // Does not hold: two runs add 2, not 1.
    fun let_as_one(x: &mut u64) acquires C {
        twice_let(x, |v| inc(v))
    }
    spec let_as_one {
        pragma aborts_if_is_partial = true;
        ensures C[@0x42].n == old(C[@0x42].n) + 1;
    }

    // Does not hold: nothing after the call is contradictory.
    fun let_alias_false(x: &mut u64) acquires C {
        twice_let(x, |v| inc(v))
    }
    spec let_alias_false {
        pragma aborts_if_is_partial = true;
        ensures false;
    }
}

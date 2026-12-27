// Tests of what `pragma inline_keep_entry_state_aborts` takes for code whose
// writes are unknown (natives, contracts with `modifies`), of what it does not
// (specification code), and of where the precondition is decided for an inline
// function which carries the pragma (each function it is expanded into).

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

// Two callers of an inline function which carries the pragma. `check_all` calls
// no function value: the invariant is kept there and the exact list proves.
// `check_all_after_call` calls a stored function value before the walk: there,
// and only there, the pragma is not applied and the false list is rejected.
module 0x42::keep_entry_state_two_callers {
    use 0x42::keep_entry_state_lib::each;
    use 0x42::keep_entry_state_lim as lim;
    struct R has key { f: |u64| has copy + drop + store }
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
    fun check_all_after_call(v: &vector<u64>) acquires R {
        let f = R[@0x1].f;
        f(0);
        walk(v);
    }
    spec check_all_after_call {
        pragma aborts_if_is_partial = true;
        aborts_if exists j in 0..len(v): lim::over(v[j]);
    }
}

// Module pragma, with an inline function which applies its own function
// parameter in the closure, through two inline levels. The lambda bound by
// `unknown` calls a stored function value: not applied, the false list is
// rejected. The lambda bound by `known` writes the limit through known code:
// the invariant is kept and its induction step fails. The lambda bound by
// `harmless` writes nothing: the exact list proves.
module 0x42::keep_entry_state_own_param {
    use 0x42::keep_entry_state_lib::each;
    use 0x42::keep_entry_state_lim as lim;
    struct R has key { f: |u64| has copy + drop + store }
    fun run(x: u64) acquires R {
        let f = R[@0x1].f;
        f(x)
    }
    spec run {
        pragma aborts_if_is_partial = true;
    }
    inline fun walk(v: &vector<u64>, g: |u64|) {
        each(v, |x| { lim::check(x); g(x); } spec { aborts_if lim::over(x); });
    }
    inline fun outer(v: &vector<u64>, h: |u64|) {
        walk(v, |y| h(y));
    }
    spec module {
        pragma inline_keep_entry_state_aborts = true;
    }
    fun unknown(v: &vector<u64>) acquires R {
        outer(v, |y| run(y));
    }
    spec unknown {
        pragma aborts_if_is_partial = true;
        aborts_if exists j in 0..len(v): lim::over(v[j]);
    }
    fun known(v: &vector<u64>) {
        outer(v, |y| lim::raise(y));
    }
    spec known {
        pragma aborts_if_is_partial = true;
        aborts_if exists j in 0..len(v): lim::over(v[j]);
    }
    fun harmless(v: &vector<u64>) {
        outer(v, |_y| {});
    }
    spec harmless {
        aborts_if exists j in 0..len(v): lim::over(v[j]);
    }
}

// The inline function shadows its own function parameter with a stored
// function value, which the closure then calls: not applied, the false list is
// rejected.
module 0x42::keep_entry_state_shadowed_param {
    use 0x42::keep_entry_state_lib::each;
    use 0x42::keep_entry_state_lim as lim;
    struct R has key { f: |u64| has copy + drop + store }
    inline fun walk(v: &vector<u64>, f: |u64|) {
        f(0);
        let f = R[@0x1].f;
        each(v, |x| { lim::check(x); f(x); } spec { aborts_if lim::over(x); });
    }
    spec module {
        pragma inline_keep_entry_state_aborts = true;
    }
    fun check_all(v: &vector<u64>) acquires R {
        walk(v, |_y| {});
    }
    spec check_all {
        pragma aborts_if_is_partial = true;
        aborts_if exists j in 0..len(v): lim::over(v[j]);
    }
}

// A lambda which is applied in a specification block only runs nothing: the
// invariant is kept and the exact list proves.
module 0x42::keep_entry_state_spec_lambda {
    use 0x42::keep_entry_state_lib::each;
    use 0x42::keep_entry_state_lim as lim;
    fun check_all(v: &vector<u64>) {
        spec {
            assert forall y: u64: (|z: u64| z)(y) == y;
        };
        each(v, |x| lim::check(x));
    }
    spec check_all {
        pragma inline_keep_entry_state_aborts = true;
        aborts_if exists j in 0..len(v): lim::over(v[j]);
    }
}

// Placement. The loop is expanded into the inline function `walk`, which has a
// function-typed parameter and therefore cannot have a specification block. The
// warning about the pragma on the verified function names the module pragma.
module 0x42::keep_entry_state_placement_fun_param {
    use 0x42::keep_entry_state_lib::each;
    use 0x42::keep_entry_state_lim as lim;
    inline fun walk(v: &vector<u64>, pre: |u64|) {
        pre(0);
        each(v, |x| lim::check(x));
    }
    fun check_all(v: &vector<u64>, k: u64) {
        walk(v, |y| assert!(y != k, 9));
    }
    spec check_all {
        pragma inline_keep_entry_state_aborts = true;
        aborts_if k == 0;
        aborts_if exists j in 0..len(v): lim::over(v[j]);
    }
}

// The same with the module pragma: the exact list proves.
module 0x42::keep_entry_state_placement_module {
    use 0x42::keep_entry_state_lib::each;
    use 0x42::keep_entry_state_lim as lim;
    inline fun walk(v: &vector<u64>, pre: |u64|) {
        pre(0);
        each(v, |x| lim::check(x));
    }
    spec module {
        pragma inline_keep_entry_state_aborts = true;
    }
    fun check_all(v: &vector<u64>, k: u64) {
        walk(v, |y| assert!(y != k, 9));
    }
    spec check_all {
        aborts_if k == 0;
        aborts_if exists j in 0..len(v): lim::over(v[j]);
    }
}

// A native which is not known to call no function value and to write no global
// memory: not applied, the list is rejected.
module 0x42::keep_entry_state_native {
    use 0x42::keep_entry_state_lib::each;
    use 0x42::keep_entry_state_lim as lim;
    native fun poke(x: u64);
    spec poke {
        pragma opaque;
        aborts_if false;
    }
    fun check_all(v: &vector<u64>) {
        each(v, |x| { lim::check(x); poke(x); } spec { aborts_if lim::over(x); });
    }
    spec check_all {
        pragma inline_keep_entry_state_aborts = true;
        pragma aborts_if_is_partial = true;
        aborts_if exists j in 0..len(v): lim::over(v[j]);
    }
}

// Natives which are handed a function value inside of a vector, and through a
// type parameter: not applied, the lists are rejected.
module 0x42::keep_entry_state_native_fun_value {
    use 0x42::keep_entry_state_lib::each;
    use 0x42::keep_entry_state_lim as lim;
    native fun call_all(fs: &vector<|u64| has copy + drop + store>, x: u64);
    spec call_all {
        pragma opaque;
        aborts_if false;
    }
    native fun call_gen<F: copy + drop>(f: F, x: u64);
    spec call_gen {
        pragma opaque;
        aborts_if false;
    }
    fun check_all(v: &vector<u64>) {
        let fs = vector[lim::raise];
        each(v, |x| { lim::check(x); call_all(&fs, x); } spec { aborts_if lim::over(x); });
    }
    spec check_all {
        pragma inline_keep_entry_state_aborts = true;
        pragma aborts_if_is_partial = true;
        aborts_if exists j in 0..len(v): lim::over(v[j]);
    }
    fun check_all_gen(v: &vector<u64>) {
        each(v, |x| {
            lim::check(x);
            call_gen<|u64| has copy + drop + store>(lim::raise, x);
        } spec { aborts_if lim::over(x); });
    }
    spec check_all_gen {
        pragma inline_keep_entry_state_aborts = true;
        pragma aborts_if_is_partial = true;
        aborts_if exists j in 0..len(v): lim::over(v[j]);
    }
}

// A native which declares, with `modifies`, the state the abort condition
// reads, called directly and through a function which is not opaque. A loop
// does not account for the frame of such a callee, so the pragma is not
// applied and the lists are rejected.
module 0x42::keep_entry_state_native_modifies {
    use 0x42::keep_entry_state_lib::each;
    struct Limit has key { max: u64 }
    native fun poke(x: u64);
    spec poke {
        pragma opaque;
        modifies global<Limit>(@0x1);
        aborts_if false;
    }
    fun poke_wrapped(x: u64) {
        poke(x)
    }
    fun check_all(v: &vector<u64>) acquires Limit {
        each(v, |x| { assert!(x <= Limit[@0x1].max, 7); poke(x); });
    }
    spec check_all {
        pragma inline_keep_entry_state_aborts = true;
        pragma aborts_if_is_partial = true;
        aborts_if exists j in 0..len(v): (!exists<Limit>(@0x1) || v[j] > global<Limit>(@0x1).max);
    }
    fun check_all_wrapped(v: &vector<u64>) acquires Limit {
        each(v, |x| { assert!(x <= Limit[@0x1].max, 7); poke_wrapped(x); });
    }
    spec check_all_wrapped {
        pragma inline_keep_entry_state_aborts = true;
        pragma aborts_if_is_partial = true;
        aborts_if exists j in 0..len(v): (!exists<Limit>(@0x1) || v[j] > global<Limit>(@0x1).max);
    }
}

// The same with an opaque function which is not verified: its call is encoded
// from the contract, which declares the write, although its body writes
// nothing. Not applied, the list is rejected.
module 0x42::keep_entry_state_trusted_modifies {
    use 0x42::keep_entry_state_lib::each;
    struct Limit has key { max: u64 }
    fun poke(_x: u64) {}
    spec poke {
        pragma opaque;
        pragma verify = false;
        modifies global<Limit>(@0x1);
        aborts_if false;
    }
    fun check_all(v: &vector<u64>) acquires Limit {
        each(v, |x| { assert!(x <= Limit[@0x1].max, 7); poke(x); });
    }
    spec check_all {
        pragma inline_keep_entry_state_aborts = true;
        pragma aborts_if_is_partial = true;
        aborts_if exists j in 0..len(v): (!exists<Limit>(@0x1) || v[j] > global<Limit>(@0x1).max);
    }
}

// A function with an intrinsic model is encoded from the model, not from its
// body, and nothing relates the two for an intrinsic declared outside of the
// standard libraries: such a function has unknown effects. Here the body of
// `add` raises the limit, which the model does not say: the pragma is not
// applied and the false list is rejected.
module 0x42::keep_entry_state_intrinsic_map {
    use 0x42::keep_entry_state_lim as lim;
    struct Map<phantom K: copy + drop, phantom V> has store, drop, copy {}
    spec Map {
        pragma intrinsic = map,
            map_new = new,
            map_add_no_override = add,
            map_spec_get = spec_get,
            map_spec_len = spec_len,
            map_spec_has_key = spec_contains;
    }
    public fun new<K: copy + drop, V: store>(): Map<K, V> { Map {} }
    public fun add<K: copy + drop, V: drop>(_m: &mut Map<K, V>, _key: K, _val: V) { lim::raise(0); }
    spec native fun spec_len<K, V>(m: Map<K, V>): num;
    spec native fun spec_contains<K, V>(m: Map<K, V>, k: K): bool;
    spec native fun spec_get<K, V>(m: Map<K, V>, k: K): V;
}
module 0x42::keep_entry_state_intrinsic_body {
    use 0x42::keep_entry_state_lib::each;
    use 0x42::keep_entry_state_lim as lim;
    use 0x42::keep_entry_state_intrinsic_map as imap;
    fun check_all(v: &vector<u64>) {
        let m = imap::new<u64, u64>();
        imap::add(&mut m, 0, 0);
        each(v, |x| lim::check(x));
    }
    spec check_all {
        pragma inline_keep_entry_state_aborts = true;
        pragma aborts_if_is_partial = true;
        aborts_if exists j in 0..len(v): lim::over(v[j]);
    }
}

// The same with an intrinsic function whose body is empty: the pragma is not
// applied either, whatever the body is, and the list, which is true here, is
// not provable.
module 0x42::keep_entry_state_intrinsic_map_pure {
    struct Map<phantom K: copy + drop, phantom V> has store, drop, copy {}
    spec Map {
        pragma intrinsic = map,
            map_new = new,
            map_add_no_override = add,
            map_spec_get = spec_get,
            map_spec_len = spec_len,
            map_spec_has_key = spec_contains;
    }
    public fun new<K: copy + drop, V: store>(): Map<K, V> { Map {} }
    public fun add<K: copy + drop, V: drop>(_m: &mut Map<K, V>, _key: K, _val: V) {}
    spec native fun spec_len<K, V>(m: Map<K, V>): num;
    spec native fun spec_contains<K, V>(m: Map<K, V>, k: K): bool;
    spec native fun spec_get<K, V>(m: Map<K, V>, k: K): V;
}
module 0x42::keep_entry_state_intrinsic_body_pure {
    use 0x42::keep_entry_state_lib::each;
    use 0x42::keep_entry_state_lim as lim;
    use 0x42::keep_entry_state_intrinsic_map_pure as imap;
    fun check_all(v: &vector<u64>) {
        let m = imap::new<u64, u64>();
        imap::add(&mut m, 0, 0);
        each(v, |x| lim::check(x));
    }
    spec check_all {
        pragma inline_keep_entry_state_aborts = true;
        pragma aborts_if_is_partial = true;
        aborts_if exists j in 0..len(v): lim::over(v[j]);
    }
}

// The kept predicate travels through three inline functions in two modules and
// inside lambda arguments of another inline function; the decision is made in
// the last function only. `clean`: the exact list proves. `dirty`: not applied,
// the false list is rejected.
module 0x42::keep_entry_state_levels_lib {
    use 0x42::keep_entry_state_lib::each;
    use 0x42::keep_entry_state_lim as lim;
    public inline fun walk(v: &vector<u64>) { each(v, |x| lim::check(x)); }
    spec walk {
        pragma inline_keep_entry_state_aborts = true;
    }
    public inline fun app(g: ||) { g() }
    public inline fun mid(v: &vector<u64>) { app(|| walk(v)); }
}
module 0x42::keep_entry_state_levels {
    use 0x42::keep_entry_state_lim as lim;
    use 0x42::keep_entry_state_levels_lib::{app, mid};
    struct R has key { f: |u64| has copy + drop + store }
    inline fun top(v: &vector<u64>) { app(|| app(|| mid(v))); }
    fun clean(v: &vector<u64>) { top(v); }
    spec clean {
        aborts_if exists j in 0..len(v): lim::over(v[j]);
    }
    fun dirty(v: &vector<u64>) acquires R {
        let f = R[@0x1].f;
        f(0);
        top(v);
    }
    spec dirty {
        pragma aborts_if_is_partial = true;
        aborts_if exists j in 0..len(v): lim::over(v[j]);
    }
}

// A library module sets the pragma for its inline functions. `opted_out` says
// `= false`: the invariant kept in `walk` is weakened in this function, which
// claims nothing about aborts and verifies. `opted_in` does not, so the kept
// invariant is an obligation there, and its loop raises the limit: it fails.
// `opted_out_false` shows that the opted-out copy is dropped and not assumed:
// its false list is rejected. `dirty_through_opted_out` reaches the walk
// through an intermediate inline function which says `= false`, calls a stored
// function value first and says `= true` itself: weakened, false list rejected.
// In `own_lambda` the state-reading abort condition comes from the caller's
// lambda and is substituted in the caller, which has no pragma: weakened, with
// a label which says so, and the list is rejected.
module 0x42::keep_entry_state_library {
    use 0x42::keep_entry_state_lib::each;
    use 0x42::keep_entry_state_lim as lim;
    public inline fun walk_then(v: &vector<u64>, g: |u64|) {
        each(v, |x| { lim::check(x); g(x); } spec { aborts_if lim::over(x); });
    }
    public inline fun walk_with(v: &vector<u64>, g: |u64|) { each(v, |x| g(x)); }
    spec module {
        pragma inline_keep_entry_state_aborts = true;
    }
}
module 0x42::keep_entry_state_library_user {
    use 0x42::keep_entry_state_lim as lim;
    use 0x42::keep_entry_state_library::{walk_then, walk_with};
    fun opted_out(v: &vector<u64>) {
        walk_then(v, |y| lim::raise(y));
    }
    spec opted_out {
        pragma inline_keep_entry_state_aborts = false;
        pragma aborts_if_is_partial = true;
    }
    fun opted_out_false(v: &vector<u64>) {
        walk_then(v, |y| lim::raise(y));
    }
    spec opted_out_false {
        pragma inline_keep_entry_state_aborts = false;
        pragma aborts_if_is_partial = true;
        aborts_if exists j in 0..len(v): lim::over(v[j]);
    }
    struct R has key { f: |u64| has copy + drop + store }
    inline fun walk_opted_out(v: &vector<u64>) {
        walk_then(v, |_y| {});
    }
    spec walk_opted_out {
        pragma inline_keep_entry_state_aborts = false;
    }
    fun dirty_through_opted_out(v: &vector<u64>) acquires R {
        let f = R[@0x1].f;
        f(0);
        walk_opted_out(v);
    }
    spec dirty_through_opted_out {
        pragma inline_keep_entry_state_aborts = true;
        pragma aborts_if_is_partial = true;
        aborts_if exists j in 0..len(v): lim::over(v[j]);
    }
    fun opted_in(v: &vector<u64>) {
        walk_then(v, |y| lim::raise(y));
    }
    spec opted_in {
        pragma aborts_if_is_partial = true;
    }
    fun own_lambda(v: &vector<u64>) {
        walk_with(v, |y| lim::check(y));
    }
    spec own_lambda {
        pragma aborts_if_is_partial = true;
        aborts_if exists j in 0..len(v): lim::over(v[j]);
    }
}

// The module says `= false` and a function says `= true`: the function's
// setting holds. `on`: the exact list proves. `on_after_call`: a stored
// function value is called first, not applied, the false list is rejected.
module 0x42::keep_entry_state_module_off {
    use 0x42::keep_entry_state_lib::each;
    use 0x42::keep_entry_state_lim as lim;
    struct R has key { f: |u64| has copy + drop + store }
    spec module {
        pragma inline_keep_entry_state_aborts = false;
    }
    fun on(v: &vector<u64>) {
        each(v, |x| lim::check(x));
    }
    spec on {
        pragma inline_keep_entry_state_aborts = true;
        aborts_if exists j in 0..len(v): lim::over(v[j]);
    }
    fun on_after_call(v: &vector<u64>) acquires R {
        let f = R[@0x1].f;
        f(0);
        each(v, |x| lim::check(x));
    }
    spec on_after_call {
        pragma inline_keep_entry_state_aborts = true;
        pragma aborts_if_is_partial = true;
        aborts_if exists j in 0..len(v): lim::over(v[j]);
    }
}

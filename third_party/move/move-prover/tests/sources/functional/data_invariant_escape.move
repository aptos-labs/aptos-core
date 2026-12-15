// A struct under mutation must satisfy its data invariant wherever its value leaves the
// function body: as an argument, as a copy which is passed on, stored or returned, or at
// return.
module 0x42::data_invariant_escape {
    use extensions::table::{Self, Table};
    use std::vector;

    struct P has copy, drop, store { n: u64 }
    spec P { invariant n <= 100; }

    struct Pair has copy, drop, store { a: u64, b: u64 }
    spec Pair { invariant a <= b; }

    struct Box has key, drop, store { p: P, q: P }

    struct Outer has drop, store { pr: Pair, k: u64 }
    spec Outer { invariant pr.b <= k; }

    struct Holder has drop, store { v: vector<P> }

    struct Cell has copy, drop, store, key { p: P }

    struct TableHolder has key { t: Table<address, P> }

    struct G has drop, store { x: u64 }
    spec G { ghost g: u64 = 0; }

    struct GOuter has drop, store { inner: G, k: u64 }
    spec GOuter { invariant inner.g == 0; }

    fun get(b: &mut Box): u64 { b.p.n }
    spec get { pragma opaque; aborts_if false; ensures b == old(b); ensures result == b.p.n; }

    fun peek(p: &P): u64 { p.n }
    spec peek { pragma opaque; aborts_if false; ensures result == p.n; }

    fun take(p: P): u64 { p.n }
    spec take { pragma opaque; aborts_if false; ensures result == p.n; }

    fun grow(p: &mut Pair) { if (p.b < 1000) { p.b = p.b + 1 } }
    spec grow { pragma opaque; aborts_if false; ensures p.a == old(p).a; }

    fun inner_mut(b: &mut Box): &mut P { &mut b.p }

    // -------------------------------------------------------------------------------------
    // A copy read out of the reference

    fun copy_field_incorrect(b: &mut Box): P {
        b.p.n = 101;
        let c = b.p;
        b.p.n = 0;
        c // error
    }

    fun copy_whole_incorrect(p: &mut P): P {
        p.n = 101;
        let c = *p;
        p.n = 0;
        c // error
    }

    fun by_value_incorrect(b: &mut Box): u64 {
        b.p.n = 101;
        let x = take(b.p); // error
        b.p.n = 0;
        x
    }

    fun frozen_incorrect(b: &mut Box): u64 {
        b.p.n = 101;
        let x = peek(&b.p); // error
        b.p.n = 0;
        x
    }

    fun global_incorrect(a: address): P acquires Box {
        let b = borrow_global_mut<Box>(a);
        b.p.n = 101;
        let c = b.p;
        b.p.n = 0;
        c // error
    }

    fun element_incorrect(h: &mut Holder): u64 {
        let r = vector::borrow_mut(&mut h.v, 0);
        let keep = r.n;
        r.n = 101;
        let x = peek(vector::borrow(&h.v, 0)); // error
        vector::borrow_mut(&mut h.v, 0).n = keep;
        x
    }

    fun table_element_incorrect(h: &mut TableHolder, k: address): u64 {
        let r = table::borrow_mut(&mut h.t, k);
        let keep = r.n;
        r.n = 101;
        let x = peek(table::borrow(&h.t, k)); // error
        table::borrow_mut(&mut h.t, k).n = keep;
        x
    }
    spec table_element_incorrect { pragma aborts_if_is_partial; }

    // The element is repaired through a second borrow.
    fun element_repair_correct(v: &mut vector<P>) {
        vector::borrow_mut(v, 0).n = 101;
        vector::borrow_mut(v, 0).n = 0;
    }
    spec element_repair_correct { pragma aborts_if_is_partial; }

    // Other elements and the length are read while one element is broken.
    fun element_read_other_correct(v: &mut vector<P>): u64 {
        vector::borrow_mut(v, 0).n = 101;
        let x = vector::borrow(v, 1).n + vector::length(v);
        vector::borrow_mut(v, 0).n = 0;
        x
    }
    spec element_read_other_correct { pragma aborts_if_is_partial; }

    // The broken element itself is copied out.
    fun element_copy_incorrect(v: &mut vector<P>): P {
        vector::borrow_mut(v, 0).n = 101;
        let c = *vector::borrow(v, 0);
        vector::borrow_mut(v, 0).n = 0;
        c // error
    }
    spec element_copy_incorrect { pragma aborts_if_is_partial; }

    // A field of a broken copy is read; the copy itself goes nowhere.
    fun copy_read_field_correct(b: &mut Box): u64 {
        b.p.n = 101;
        let c = b.p;
        b.p.n = 0;
        c.n
    }

    // A broken copy is taken apart; only a number leaves.
    fun copy_unpack_correct(p: &mut Pair) {
        if (p.b >= 1000) return;
        p.a = p.b + 1;
        let Pair { a, b: _ } = *p;
        p.b = a;
    }

    // A broken part of a copy which was taken apart is returned.
    fun copy_unpack_incorrect(c: &mut Cell): P {
        c.p.n = 101;
        let Cell { p } = *c;
        c.p.n = 0;
        p // error
    }

    // A broken copy is written through another reference, and both are repaired.
    fun copy_write_correct(p: &mut Pair, q: &mut Pair) {
        if (p.b >= 1000) return;
        p.a = p.b + 1;
        *q = *p;
        q.b = q.a;
        p.b = p.a;
    }

    // A broken copy is written through another reference and stays there.
    fun copy_write_incorrect(p: &mut P, q: &mut P) {
        p.n = 101;
        *q = *p;
        p.n = 0;
    } // error

    // A broken copy is stored to global memory.
    fun copy_store_incorrect(s: &signer, b: &mut Box) {
        b.p.n = 101;
        let c = b.p;
        b.p.n = 0;
        move_to(s, Cell { p: c }); // error
    }

    // The store aborts, so nothing is stored.
    fun copy_store_aborts_correct(s: &signer, b: &mut Box) {
        b.p.n = 101;
        let c = b.p;
        b.p.n = 0;
        move_to(s, Cell { p: c });
    }
    spec copy_store_aborts_correct {
        requires exists<Cell>(std::signer::address_of(s));
        aborts_if true;
    }

    // A broken copy is packed into a struct which is passed on.
    fun copy_pack_incorrect(b: &mut Box): u64 {
        b.p.n = 101;
        let h = Holder { v: vector[b.p] };
        b.p.n = 0;
        holder_len(&h) // error
    }

    fun holder_len(h: &Holder): u64 { vector::length(&h.v) }
    spec holder_len { pragma opaque; aborts_if false; }

    fun copy_sibling_correct(b: &mut Box): P {
        b.p.n = 101;
        let c = b.q;
        b.p.n = 0;
        c
    }

    fun copy_restored_correct(b: &mut Box): P {
        b.p.n = 101;
        b.p.n = 7;
        b.p
    }

    // -------------------------------------------------------------------------------------
    // Passed to a function

    fun hand_on_incorrect(b: &mut Box): u64 {
        b.p.n = 101;
        let x = get(b); // error
        b.p.n = 0;
        x
    }

    fun hand_on_branch_incorrect(b: &mut Box, c: bool): u64 {
        if (c) { b.p.n = 101 };
        let x = get(b); // error
        b.p.n = 0;
        x
    }

    fun hand_on_pop_incorrect(v: &mut vector<P>): P {
        let r = vector::borrow_mut(v, 0);
        r.n = 101;
        vector::pop_back(v) // error
    }

    fun hand_on_closure_incorrect(b: &mut Box): u64 {
        let f: |&mut Box| u64 = |x| get(x);
        b.p.n = 101;
        let x = f(b); // error
        b.p.n = 0;
        x
    }

    // A callee keeps the nested struct valid but breaks the condition of the enclosing one.
    fun hand_on_outer_incorrect(o: &mut Outer): u64 {
        grow(&mut o.pr);
        let x = outer_k(o); // error
        x
    }
    spec hand_on_outer_incorrect { pragma aborts_if_is_partial; }

    fun outer_k(o: &mut Outer): u64 { o.k }
    spec outer_k { pragma opaque; aborts_if false; ensures o == old(o); ensures result == o.k; }

    // A ghost field of a nested struct is updated, which breaks the enclosing struct.
    fun hand_on_ghost_incorrect(o: &mut GOuter): u64 {
        let r = &mut o.inner;
        spec { update r.g = 7; };
        gouter_k(o) // error
    }

    fun gouter_k(o: &mut GOuter): u64 { o.k }
    spec gouter_k { pragma opaque; aborts_if false; ensures o == old(o); ensures result == o.k; }

    native fun measure(p: &P): u64;
    spec measure { pragma opaque; }

    // A native function is like any other function: its specification is written for
    // arguments which satisfy their invariants.
    fun hand_on_native_incorrect(b: &mut Box): u64 {
        b.p.n = 101;
        let x = measure(&b.p); // error
        b.p.n = 0;
        x
    }

    fun hand_on_sibling_correct(b: &mut Box): u64 {
        b.p.n = 101;
        let x = peek(&b.q);
        b.p.n = 0;
        x
    }

    fun hand_on_restored_correct(b: &mut Box): u64 {
        b.p.n = 101;
        b.p.n = 3;
        get(b)
    }

    fun hand_on_untouched_correct(b: &mut Box): u64 {
        let x = get(b);
        let y = get(b);
        x + y
    }
    spec hand_on_untouched_correct { pragma aborts_if_is_partial; }

    // -------------------------------------------------------------------------------------
    // At return

    fun return_ref_incorrect(b: &mut Box): &mut P {
        b.p.n = 101;
        &mut b.p // error
    }

    fun return_deep_ref_incorrect(b: &mut Box): &mut P {
        let r = &mut b.p;
        r.n = 101;
        r // error
    }

    fun return_via_callee_incorrect(b: &mut Box): &mut P {
        let r = inner_mut(b);
        r.n = 101;
        r // error
    }

    fun return_ref_correct(b: &mut Box): &mut P {
        b.p.n = 101;
        b.p.n = 5;
        &mut b.p
    }

    // The caller mutates through the returned reference; this is its own responsibility.
    fun return_ref_caller_incorrect(b: &mut Box): u64 {
        let r = return_ref_correct(b);
        r.n = 101;
        let x = peek(freeze(r)); // error
        r.n = 0;
        x
    }

    // The reference returned points to a field without an invariant of its own. The write
    // made through it reaches the parameter before the return, so the invariant of the
    // enclosing struct is checked here and the caller need not check it again.
    fun return_written_field_ref_incorrect(p: &mut Pair): &mut u64 {
        let r = &mut p.a;
        *r = 1000;
        r // error
    }

    fun return_written_deep_field_ref_incorrect(o: &mut Outer): &mut u64 {
        let r = &mut o.pr.b;
        *r = 1000;
        r // error
    }

    fun return_written_elem_field_ref_incorrect(v: &mut vector<Pair>): &mut u64 {
        let r = &mut vector::borrow_mut(v, 0).a;
        *r = 1000;
        r // error
    }

    fun return_written_field_ref_correct(p: &mut Pair): &mut u64 {
        let r = &mut p.a;
        *r = 0;
        r
    }

    fun drop_written_field_ref_correct(p: &mut Pair) {
        return_written_field_ref_correct(p);
        grow(p);
    }

    // -------------------------------------------------------------------------------------
    // Calls which do not rely on the invariant

    struct Slot<T> has copy, drop, store { items: vector<T> }

    struct Shelf<T: store> has key { item: T }

    fun slot_mut<T>(s: &mut Slot<T>): &mut T { vector::borrow_mut(&mut s.items, 0) }

    fun slot_is_set<T>(s: &Slot<T>): bool { !vector::is_empty(&s.items) }
    spec slot_is_set { pragma opaque; aborts_if false; ensures result == (len(s.items) > 0); }

    fun slot_get<T: copy>(s: &Slot<T>): T { *vector::borrow(&s.items, 0) }
    spec slot_get { pragma opaque; aborts_if len(s.items) == 0; ensures result == s.items[0]; }

    fun shelve<T: store>(account: &signer, item: T) { move_to(account, Shelf<T> { item }) }

    fun reshelve<T: store + drop>(a: address, item: T) acquires Shelf {
        borrow_global_mut<Shelf<T>>(a).item = item
    }

    fun take_via(p: P): u64 { take(p) }

    fun apply<T>(x: T, f: |T|u64): u64 { f(x) }

    fun restore(p: &mut Pair) { p.b = p.a }

    // The body of a function which is not opaque is all the caller depends on, and it does
    // not let the value leave.
    fun call_generic_twice_correct(s: &mut Slot<Pair>) {
        if (slot_mut(s).b >= 1000) return;
        slot_mut(s).a = slot_mut(s).b + 1;
        slot_mut(s).b = slot_mut(s).a;
    }

    fun call_restore_correct(p: &mut Pair) {
        if (p.b >= 1000) return;
        p.a = p.b + 1;
        restore(p);
    }

    // An opaque function cannot have used an invariant which comes with a type argument.
    fun call_opaque_generic_correct(s: &mut Slot<P>): bool {
        slot_mut(s).n = 101;
        let b = slot_is_set(s);
        slot_mut(s).n = 0;
        b
    }

    // ... but the invariant is assumed for what it returns.
    fun call_opaque_generic_incorrect(s: &mut Slot<P>): P {
        slot_mut(s).n = 101;
        let c = slot_get(s); // error
        slot_mut(s).n = 0;
        c
    }

    // If the generic type has an invariant of its own, that one is relied on, and the
    // invariant which comes with the type argument still is not.
    struct Single<T> has copy, drop, store { items: vector<T> }
    spec Single { invariant len(items) == 1; }

    fun single_mut<T>(s: &mut Single<T>): &mut T { vector::borrow_mut(&mut s.items, 0) }

    fun single_len<T>(s: &Single<T>): u64 { vector::length(&s.items) }
    spec single_len { pragma opaque; aborts_if false; ensures result == 1; }

    fun call_opaque_own_invariant_correct(s: &mut Single<P>): u64 {
        single_mut(s).n = 101;
        let n = single_len(s);
        single_mut(s).n = 0;
        n
    }

    fun call_opaque_own_invariant_incorrect(s: &mut Single<P>): u64 {
        vector::push_back(&mut s.items, P { n: 0 });
        let n = single_len(s); // error
        vector::pop_back(&mut s.items);
        n
    }

    // The function hands the value on to a function which relies on the invariant.
    fun call_hands_on_incorrect(b: &mut Box): u64 {
        b.p.n = 101;
        let x = take_via(b.p); // error
        b.p.n = 0;
        x
    }

    fun call_function_value_incorrect(b: &mut Box): u64 {
        b.p.n = 101;
        let x = apply(b.p, |p| take(p)); // error
        b.p.n = 0;
        x
    }

    // The function builds a struct from the value. Its body is not verified again where it
    // is called, so the new struct counts as broken as well.
    fun rebuild(p: P): u64 { take(P { n: p.n }) }

    fun call_rebuilds_incorrect(b: &mut Box): u64 {
        b.p.n = 101;
        let x = rebuild(b.p); // error
        b.p.n = 0;
        x
    }

    // The function changes its own copy of the value and hands nothing on.
    fun bumped(p: Pair): u64 { p.b = p.b + 1; p.b }

    fun call_changes_copy_correct(p: &mut Pair): u64 {
        if (p.b >= 1000) return 0;
        p.a = p.b + 1;
        let x = bumped(*p);
        p.b = p.a;
        x
    }

    // Only the condition of the outer struct is violated, and the function hands on the
    // nested struct, which is intact.
    fun pair_a(p: Pair): u64 { p.a }
    spec pair_a { pragma opaque; aborts_if false; ensures result == p.a; }

    fun outer_pair_a(o: &Outer): u64 { pair_a(o.pr) }

    fun call_hands_on_nested_correct(o: &mut Outer): u64 {
        let k = o.k;
        if (o.pr.b == 0) return 0;
        o.k = o.pr.b - 1;
        let x = outer_pair_a(o);
        o.k = k;
        x
    }

    // The function stores the value.
    fun call_stores_incorrect(account: &signer, b: &mut Box) {
        b.p.n = 101;
        shelve(account, b.p); // error
        b.p.n = 0;
    }

    fun call_stores_via_borrow_incorrect(a: address, b: &mut Box) acquires Shelf {
        b.p.n = 101;
        reshelve(a, b.p); // error
        b.p.n = 0;
    }

    // The function returns the value, and the caller hands it on.
    fun call_returns_incorrect(s: &mut Slot<P>): u64 {
        slot_mut(s).n = 101;
        let c = *slot_mut(s);
        slot_mut(s).n = 0;
        take(c) // error
    }

    // -------------------------------------------------------------------------------------
    // A function which accepts its parameter under mutation

    fun clamp(p: &mut P) { if (p.n > 100) { p.n = 100 } }
    spec clamp { pragma unpacked_mut_params; }

    fun clamp_caller_correct(b: &mut Box): u64 {
        b.p.n = 101;
        clamp(&mut b.p);
        get(b)
    }

    // Such a function cannot rely on the invariant ...
    fun unpacked_copy_incorrect(p: &mut P): P {
        let c = *p;
        p.n = 0;
        c // error
    }
    spec unpacked_copy_incorrect { pragma unpacked_mut_params; }

    // ... and has to establish it.
    fun unpacked_exit_incorrect(p: &mut P) {
        p.n = p.n + 0; // error
    }
    spec unpacked_exit_incorrect { pragma unpacked_mut_params; pragma aborts_if_is_partial; }
}

// Only a plain function may be called with a value which does not satisfy its invariant.
// A function is not plain if it uses something for which a check is made only where the
// function is verified on its own, with the invariant of its parameters as a premise: a write
// to global memory, an update of specification state, a `modifies` clause, a loop, or a
// pragma which moves a check elsewhere.
module 0x42::data_invariant_escape_global {
    struct S has copy, drop { x: u64 }
    spec S { invariant x > 0; }

    struct Counter has key, drop { v: u64 }
    spec module { invariant exists<Counter>(@0x42) ==> global<Counter>(@0x42).v > 0; }

    struct Plain has key, drop { v: u64 }

    fun read(): u64 acquires Counter { borrow_global<Counter>(@0x42).v }
    spec read {
        pragma opaque;
        aborts_if !exists<Counter>(@0x42);
        ensures result == global<Counter>(@0x42).v;
        ensures result > 0;
    }

    fun through_counter(s: S): u64 acquires Counter {
        *borrow_global_mut<Counter>(@0x42) = Counter { v: s.x };
        let r = read();
        *borrow_global_mut<Counter>(@0x42) = Counter { v: 1 };
        r
    }

    fun call_writes_global_incorrect(s: &mut S): u64 acquires Counter {
        s.x = 0;
        let r = through_counter(*s); // error
        s.x = 1;
        r
    }

    // The rule does not look at which memory is written. This call is rejected although no
    // invariant has to hold for `Plain`.
    fun note(s: &S): u64 acquires Plain { borrow_global_mut<Plain>(@0x42).v = 7; s.x }

    fun call_writes_plain_strict(s: &mut S): u64 acquires Plain {
        s.x = 0;
        let r = note(s); // error
        s.x = 1;
        r
    }

    // A function which only reads global memory is plain.
    fun peek(s: &S): u64 acquires Plain {
        if (exists<Plain>(@0x42)) { borrow_global<Plain>(@0x42).v + s.x } else { s.x }
    }

    fun call_reads_global_correct(s: &mut S): u64 acquires Plain {
        s.x = 0;
        let r = peek(s);
        s.x = 1;
        r
    }

    // The function calls an opaque function which writes the memory. The check of a global
    // invariant for it can be delegated to the caller, so this is not plain either.
    fun reset() acquires Counter {
        if (exists<Counter>(@0x42)) { borrow_global_mut<Counter>(@0x42).v = 1 }
    }
    spec reset { pragma opaque; modifies global<Counter>(@0x42); }

    fun reset_and_get(s: S): u64 acquires Counter { reset(); s.x }

    fun call_opaque_writer_strict(s: &mut S): u64 acquires Counter {
        s.x = 0;
        let r = reset_and_get(*s); // error
        s.x = 1;
        r
    }

    // That a function stays within the memory it declares to modify is also verified for
    // the function on its own only.
    struct At has copy, drop { a: address }
    spec At { invariant a == @0x1; }

    fun poke(at: At) acquires Plain {
        if (exists<Plain>(at.a)) { borrow_global_mut<Plain>(at.a).v = 7 }
    }
    spec poke { modifies global<Plain>(@0x1); }

    fun call_modifies_incorrect(at: &mut At) acquires Plain {
        at.a = @0x2;
        poke(*at); // error
        at.a = @0x1;
    }

    // A native function has no body, but its specification can say that it writes memory.
    native fun poke_native(a: address);
    spec poke_native { pragma opaque; modifies global<Plain>(a); }

    fun poke_via_native(at: At) { poke_native(at.a) }

    fun call_native_modifies_incorrect(at: &mut At) {
        at.a = @0x2;
        poke_via_native(*at); // error
        at.a = @0x1;
    }

    // The same for an update of a specification variable ...
    spec module {
        global level: num;
        invariant level > 0;
    }

    fun mark(s: S) {
        spec { update level = s.x; };
        spec { update level = 1; };
    }

    fun call_updates_spec_var_incorrect(s: &mut S) {
        s.x = 0;
        mark(*s); // error
        s.x = 1;
    }

    // ... and of a ghost field.
    struct Tagged has copy, drop { y: u64 }
    spec Tagged {
        ghost tag: num = 1;
        invariant tag > 0;
    }

    fun tag(s: S, t: Tagged): Tagged {
        spec { update t.tag = s.x; };
        t
    }

    fun call_updates_ghost_incorrect(s: &mut S): u64 {
        s.x = 0;
        let t = tag(*s, Tagged { y: 1 }); // error
        s.x = 1;
        t.y
    }

    // A loop head assumes the invariant of what the loop modifies.
    fun spin(s: &mut S, n: u64) {
        let i = 0;
        while (i < n) { s.x = s.x + 0; i = i + 1; };
    }

    fun call_loop_incorrect(s: &mut S, n: u64) {
        s.x = 0;
        spin(s, n); // error
        s.x = 1;
    }

    // With the pragma, the check of the accepted parameter before `get` is made only where
    // `settle` is verified on its own. There the invariant of `other` is a premise.
    fun get(s: &S): u64 { s.x }
    spec get { pragma opaque; aborts_if false; ensures result == s.x; ensures result > 0; }

    fun settle(s: &mut S, other: S): u64 {
        s.x = other.x;
        get(s)
    }
    spec settle { pragma unpacked_mut_params; }

    fun call_pragma_other_param_incorrect(s: &mut S, other: &mut S): u64 {
        other.x = 0;
        let r = settle(s, *other); // error
        other.x = 1;
        r
    }
}

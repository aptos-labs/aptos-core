// flag: --language-version=2.4
// exclude_for: lean
// The expected output of this test is specific to the Boogie backend.
// A call of an opaque function forgets the spec variables its body may write, directly or
// through the functions it calls; the caller keeps only what the callee's spec states about
// them. Functions named `*_invalid` state a false claim, which must be rejected.
module 0x42::m {
    spec module {
        global g: num;
        global h: num;
        global supply<T>: num;
    }

    // The declared update is the whole effect of a call: callers see it exactly.
    fun bump() {}
    spec bump {
        pragma opaque;
        aborts_if false;
        update g = g + 1;
    }

    fun call_bump() { bump() }
    spec call_bump { ensures g == old(g) + 1; }

    fun call_bump_invalid() { bump() }
    spec call_bump_invalid { ensures g == old(g); }

    // The body writes g by calling `bump`.
    fun wrapper() { bump() }
    spec wrapper {
        pragma opaque;
        aborts_if false;
        ensures g == old(g) + 1;
    }

    fun call_wrapper() { wrapper() }
    spec call_wrapper { ensures g == old(g) + 1; }

    fun call_wrapper_invalid() { wrapper() }
    spec call_wrapper_invalid { ensures false; }

    // The spec says nothing about g, which the body changes.
    fun run() { bump() }
    spec run {
        pragma opaque;
        aborts_if false;
    }

    fun call_run_invalid() { run() }
    spec call_run_invalid { ensures g == old(g); }

    // A spec variable the body does not write is unchanged.
    fun call_run_keeps_h() { run() }
    spec call_run_keeps_h { ensures h == old(h); }

    // The body writes g in an inline spec block.
    fun inline_inc() {
        spec { update g = g + 1; };
    }
    spec inline_inc {
        pragma opaque;
        aborts_if false;
        ensures g == old(g) + 1;
    }

    fun call_inline_inc() { inline_inc() }
    spec call_inline_inc { ensures g == old(g) + 1; }

    fun inline_silent() {
        spec { update g = g + 1; };
    }
    spec inline_silent {
        pragma opaque;
        aborts_if false;
    }

    fun call_inline_silent_invalid() { inline_silent() }
    spec call_inline_silent_invalid { ensures g == old(g); }

    // Two levels: the write is in a non-opaque function the body calls.
    fun middle() { bump() }

    fun two_level() { middle() }
    spec two_level {
        pragma opaque;
        aborts_if false;
    }

    fun call_two_level_invalid() { two_level() }
    spec call_two_level_invalid { ensures g == old(g); }

    fun two_level_pinned() { middle() }
    spec two_level_pinned {
        pragma opaque;
        aborts_if false;
        ensures g == old(g) + 1;
    }

    fun call_two_level_pinned() { two_level_pinned() }
    spec call_two_level_pinned { ensures g == old(g) + 1; }

    // An opaque function calling an opaque function whose body writes g.
    fun inner() {
        spec { update g = g + 1; };
    }
    spec inner {
        pragma opaque;
        aborts_if false;
        ensures g == old(g) + 1;
    }

    fun outer() { inner() }
    spec outer {
        pragma opaque;
        aborts_if false;
        ensures g == old(g) + 1;
    }

    fun outer_invalid() { inner() }
    spec outer_invalid {
        aborts_if false;
        ensures g == old(g) + 2;
    }

    fun call_outer() { outer() }
    spec call_outer { ensures g == old(g) + 1; }

    fun call_outer_invalid() { outer() }
    spec call_outer_invalid { ensures g == old(g); }

    // The body writes g and the spec declares an update of g as well: the call applies the
    // update to an unknown value, and the postcondition gives the total change.
    fun both() {
        spec { update g = g + 1; };
    }
    spec both {
        pragma opaque;
        aborts_if false;
        update g = g + 1;
        ensures g == old(g) + 2;
    }

    fun call_both() { both() }
    spec call_both { ensures g == old(g) + 2; }

    fun call_both_invalid() { both() }
    spec call_both_invalid { ensures g == old(g) + 1; }

    fun both_silent() {
        spec { update g = g + 1; };
    }
    spec both_silent {
        pragma opaque;
        aborts_if false;
        update g = g + 1;
    }

    fun call_both_silent_invalid() { both_silent() }
    spec call_both_silent_invalid { ensures g == old(g) + 1; }

    // A declared update that does not read the variable gives its final value whatever the
    // body did: the call applies it.
    fun reset_silent() {
        spec { update g = g + 1; };
    }
    spec reset_silent {
        pragma opaque;
        aborts_if false;
        update g = 0;
    }

    fun call_reset_silent() { reset_silent() }
    spec call_reset_silent { ensures g == 0; }

    // The second update reads the value the first one set: both are applied.
    fun reset_bump() {
        spec { update g = g + 1; };
    }
    spec reset_bump {
        pragma opaque;
        aborts_if false;
        update g = 0;
        update g = g + 1;
    }

    fun call_reset_bump() { reset_bump() }
    spec call_reset_bump { ensures g == 1; }

    fun call_reset_bump_invalid() { reset_bump() }
    spec call_reset_bump_invalid { ensures g == 0; }

    // The update of g reads h, which the body writes and which has no declared update: the
    // havocked h is its final value, and the update of g is applied to it.
    fun copy_h() {
        spec {
            update g = g + 1;
            update h = h + 1;
        };
    }
    spec copy_h {
        pragma opaque;
        aborts_if false;
        update g = h;
        ensures h == old(h) + 1;
    }

    fun call_copy_h() { copy_h() }
    spec call_copy_h { ensures g == old(h) + 1; }

    fun call_copy_h_invalid() { copy_h() }
    spec call_copy_h_invalid { ensures g == old(h); }

    // The update of g reads h before h's own update, i.e. the value the body left; the
    // postcondition on h determines that value for the caller.
    fun order_body() {
        spec { update h = h + 1; };
    }
    spec order_body {
        pragma opaque;
        aborts_if false;
        update g = h;
        update h = h + 1;
        ensures h == old(h) + 2;
        ensures g == old(h) + 1;
    }

    fun call_order() { order_body() }
    spec call_order { ensures g == old(h) + 1; }

    fun call_order_invalid() { order_body() }
    spec call_order_invalid { ensures g == old(h) + 2; }

    fun order_silent() {
        spec { update h = h + 1; };
    }
    spec order_silent {
        pragma opaque;
        aborts_if false;
        update g = h;
        update h = h + 1;
        ensures h == old(h) + 2;
    }

    fun call_order_silent() { order_silent() }
    spec call_order_silent { ensures g == old(h) + 1; }

    fun call_order_silent_invalid() { order_silent() }
    spec call_order_silent_invalid { ensures g == old(h) + 2; }

    // `let post` is bound before the declared updates, in the proof of the body and at a call.
    fun post_let_before() {
        spec { update g = g + 1; };
    }
    spec post_let_before {
        pragma opaque;
        aborts_if false;
        update g = g + 1;
        let post p = g;
        ensures p == old(g) + 1;
    }

    fun post_let_after_invalid() {
        spec { update g = g + 1; };
    }
    spec post_let_after_invalid {
        aborts_if false;
        update g = g + 1;
        let post p = g;
        ensures p == old(g) + 2;
    }

    fun call_post_let_before() { post_let_before() }
    spec call_post_let_before { ensures g == old(g) + 2; }

    fun post_let_trusted() {
        spec { update g = g + 1; };
    }
    spec post_let_trusted {
        pragma opaque;
        pragma verify = false;
        aborts_if false;
        update g = g + 1;
        let post p = g;
        ensures p == 5;
    }

    fun call_post_let_trusted() { post_let_trusted() }
    spec call_post_let_trusted { ensures g == 6; }

    fun call_post_let_trusted_invalid() { post_let_trusted() }
    spec call_post_let_trusted_invalid { ensures g == 5; }

    fun post_let_untouched() {}
    spec post_let_untouched {
        pragma opaque;
        pragma verify = false;
        aborts_if false;
        update g = g + 1;
        let post p = g;
        ensures p == 5;
    }

    fun call_post_let_untouched() { post_let_untouched() }
    spec call_post_let_untouched { ensures g == 6; }

    fun call_post_let_untouched_invalid() { post_let_untouched() }
    spec call_post_let_untouched_invalid { ensures g == 5; }

    fun reset() {
        spec { update g = g + 1; };
    }
    spec reset {
        pragma opaque;
        aborts_if false;
        update g = 0;
        ensures g == 0;
    }

    fun call_reset() { reset() }
    spec call_reset { ensures g == 0; }

    // A generic spec variable: only the instance the call writes is forgotten.
    fun mint<T>() {
        spec { update supply<T> = supply<T> + 1; };
    }
    spec mint {
        pragma opaque;
        aborts_if false;
    }

    fun call_mint_keeps_other() { mint<u64>() }
    spec call_mint_keeps_other { ensures supply<u8> == old(supply<u8>); }

    fun call_mint_invalid() { mint<u64>() }
    spec call_mint_invalid { ensures supply<u64> == old(supply<u64>); }

    // A recursive opaque function writing g in its body.
    fun count(n: u64) {
        if (n > 0) {
            spec { update g = g + 1; };
            count(n - 1);
        }
    }
    spec count {
        pragma opaque;
        aborts_if false;
        ensures g == old(g) + n;
    }

    fun count_invalid(n: u64) {
        if (n > 0) {
            spec { update g = g + 1; };
            count(n - 1);
        }
    }
    spec count_invalid {
        requires n > 0;
        aborts_if false;
        ensures g == old(g) + 1;
    }

    fun call_count() { count(3) }
    spec call_count { ensures g == old(g) + 3; }

    fun call_count_invalid() { count(3) }
    spec call_count_invalid { ensures g == old(g); }

    // `old(g)` in a caller across two calls.
    fun step(x: u64) {
        assert!(x > 0, 1);
        spec { update g = g + x; };
    }
    spec step {
        pragma opaque;
        aborts_if x == 0;
        ensures g == old(g) + x;
    }

    fun twice(x: u64) { step(x); step(x); }
    spec twice {
        aborts_if x == 0;
        ensures g == old(g) + 2 * x;
    }

    fun twice_invalid(x: u64) { step(x); step(x); }
    spec twice_invalid {
        aborts_if x == 0;
        ensures g == old(g) + x;
    }

    // An unverified opaque function is trusted to change nothing its specification does not
    // state: a call does not forget what its body writes.
    fun unverified() {
        spec { update g = g + 1; };
    }
    spec unverified {
        pragma opaque;
        pragma verify = false;
        aborts_if false;
    }

    fun call_unverified_trusted() { unverified() }
    spec call_unverified_trusted { ensures g == old(g); }

    fun unverified_pinned() {
        spec { update g = g + 1; };
    }
    spec unverified_pinned {
        pragma opaque;
        pragma verify = false;
        aborts_if false;
        ensures g == old(g) + 1;
    }

    fun call_unverified_pinned() { unverified_pinned() }
    spec call_unverified_pinned { ensures g == old(g) + 1; }

    // The abort condition of the callee reads g before the call: g is forgotten only on the
    // path where the call returns.
    fun capped(x: u64) {
        assert!(x < 10, 1);
        spec { update g = g + 1; };
    }
    spec capped {
        pragma opaque;
        requires g == x;
        aborts_if g >= 10;
        ensures g == old(g) + 1;
    }

    fun call_capped(x: u64) { capped(x) }
    spec call_capped {
        requires g == x;
        aborts_if g >= 10;
        ensures g == old(g) + 1;
    }

    fun call_capped_invalid(x: u64) { capped(x) }
    spec call_capped_invalid {
        requires g == x;
        aborts_if g >= 11;
        ensures g == old(g) + 1;
    }

    // A declared update of a ghost field reads g as the body left it, before g's update.
    struct S has drop { x: u64 }
    spec S {
        ghost gf: num;
    }

    fun tag(s: &mut S) {
        spec { update g = g + 1; };
        s.x = 1;
    }
    spec tag {
        pragma opaque;
        aborts_if false;
        update s.gf = g;
        update g = g + 1;
        ensures s.x == 1;
        ensures g == old(g) + 2;
    }

    fun call_tag(): S {
        let s = S { x: 0 };
        tag(&mut s);
        s
    }
    spec call_tag { ensures result.gf == old(g) + 1; }

    fun call_tag_invalid(): S {
        let s = S { x: 0 };
        tag(&mut s);
        s
    }
    spec call_tag_invalid { ensures result.gf == old(g); }
}

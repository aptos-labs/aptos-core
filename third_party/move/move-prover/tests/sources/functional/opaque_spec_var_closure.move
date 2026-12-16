// flag: --language-version=2.4
// exclude_for: lean
// The expected output of this test is specific to the Boogie backend.
// An opaque higher-order function invoking a closure of a function that writes a spec
// variable. The write happens through a function value, which the havoc of an opaque call's
// spec variables does not cover; this records the current verdict.
module 0x42::m {
    spec module {
        global g: num;
    }

    fun bump(x: u64): u64 {
        spec { update g = g + 1; };
        x
    }
    spec bump {
        pragma opaque;
        aborts_if false;
        ensures result == x;
        ensures g == old(g) + 1;
    }

    fun apply(f: |u64| u64 has drop, x: u64): u64 { f(x) }
    spec apply {
        pragma opaque;
    }

    fun call_apply_invalid(): u64 { apply(|x| bump(x), 1) }
    spec call_apply_invalid { ensures g == old(g); }
}

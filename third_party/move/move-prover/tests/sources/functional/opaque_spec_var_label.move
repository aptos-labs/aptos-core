// flag: --language-version=2.4
// exclude_for: lean
// The expected output of this test is specific to the Boogie backend.
// An opaque function changes a spec variable and then runs a function value. Its
// specification names the state in which the function value runs with a state label. At a
// call, the spec variable has to count as changed at that label: a function value which
// reads it must not see the value from before the call.
module 0x42::m {
    spec module {
        global g: num;
    }

    native fun is_zero(): bool;
    spec is_zero {
        pragma opaque;
        aborts_if false;
        ensures result == (g == 0);
    }

    native fun bump();
    spec bump {
        pragma opaque;
        aborts_if false;
        update g = g + 1;
    }

    // The update comes from a native function.
    fun bump_then(f: || bool has drop): bool {
        bump();
        f()
    }
    spec bump_then {
        pragma opaque;
        pragma aborts_if_is_partial;
        reads_of<f> *;
        ensures ..S |~ ensures_of<f>(result);
        ensures (S.. |~ requires_of<f>()) || true;
    }

    // The update is written in the body.
    fun update_then(f: || bool has drop): bool {
        spec { update g = g + 1; };
        f()
    }
    spec update_then {
        pragma opaque;
        pragma aborts_if_is_partial;
        reads_of<f> *;
        ensures ..S |~ ensures_of<f>(result);
        ensures (S.. |~ requires_of<f>()) || true;
    }

    // `is_zero` runs with g == 1, so nothing follows for the result from g == 0 before the call.
    fun call_native_update_invalid(): bool { bump_then(|| is_zero()) }
    spec call_native_update_invalid {
        requires g == 0;
        ensures result;
    }

    fun call_body_update_invalid(): bool { update_then(|| is_zero()) }
    spec call_body_update_invalid {
        requires g == 0;
        ensures result;
    }
}

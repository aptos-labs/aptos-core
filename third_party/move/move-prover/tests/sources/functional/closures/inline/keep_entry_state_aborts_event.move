// use-aptos-stdlib
// flag: --aptos
// `pragma inline_keep_entry_state_aborts` with events emitted before, after
// and inside the walk. The natives behind `event::emit` and
// `event::emit_event` write the event store, which is not Move global memory,
// and call no Move code: the pragma is applied.
//
// The framework's `event` module cannot be loaded here (its friends pull in
// most of the framework). This module has its name, address and natives, which
// is what the list of known natives is keyed on.
module 0x1::event {
    use std::bcs;

    struct EventHandle<phantom T: drop + store> has store {
        counter: u64,
        guid: vector<u8>,
    }

    public fun emit<T: store + drop>(msg: T) {
        write_module_event_to_store<T>(msg);
    }
    spec emit {
        pragma opaque;
        aborts_if false;
    }

    native fun write_module_event_to_store<T: drop + store>(msg: T);
    spec write_module_event_to_store {
        pragma opaque;
        aborts_if false;
    }

    public fun emit_event<T: drop + store>(handle_ref: &mut EventHandle<T>, msg: T) {
        write_to_event_store<T>(bcs::to_bytes(&handle_ref.guid), handle_ref.counter, msg);
        spec {
            assume handle_ref.counter + 1 <= MAX_U64;
        };
        handle_ref.counter += 1;
    }
    spec emit_event {
        pragma opaque;
        aborts_if [abstract] false;
        ensures [concrete] handle_ref.counter == old(handle_ref.counter) + 1;
        ensures [concrete] handle_ref.guid == old(handle_ref.guid);
    }

    native fun write_to_event_store<T: drop + store>(guid: vector<u8>, count: u64, msg: T);
    spec write_to_event_store {
        pragma opaque;
        aborts_if false;
    }
}

module 0x42::keep_entry_state_event {
    use std::vector;
    use 0x1::event::{Self, EventHandle};

    struct Limit has key { max: u64 }

    #[event]
    struct Checked has drop, store { n: u64 }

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

    // A module event before and after the walk: the exact list proves.
    fun check_all(v: &vector<u64>) acquires Limit {
        event::emit(Checked { n: 0 });
        each(v, |x| assert!(x <= Limit[@0x1].max, 7));
        event::emit(Checked { n: vector::length(v) });
    }
    spec check_all {
        pragma inline_keep_entry_state_aborts = true;
        aborts_if exists j in 0..len(v): (!exists<Limit>(@0x1) || v[j] > global<Limit>(@0x1).max);
    }

    // A module event for each element, emitted by the closure.
    fun check_all_emit_each(v: &vector<u64>) acquires Limit {
        each(v, |x| {
            assert!(x <= Limit[@0x1].max, 7);
            event::emit(Checked { n: x });
        });
    }
    spec check_all_emit_each {
        pragma inline_keep_entry_state_aborts = true;
        aborts_if exists j in 0..len(v): (!exists<Limit>(@0x1) || v[j] > global<Limit>(@0x1).max);
    }

    // An event emitted to a handle before the walk.
    fun check_all_handle(h: &mut EventHandle<Checked>, v: &vector<u64>) acquires Limit {
        event::emit_event(h, Checked { n: 0 });
        each(v, |x| assert!(x <= Limit[@0x1].max, 7));
    }
    spec check_all_handle {
        pragma inline_keep_entry_state_aborts = true;
        aborts_if exists j in 0..len(v): (!exists<Limit>(@0x1) || v[j] > global<Limit>(@0x1).max);
    }

    // A false list on the handle path is rejected.
    fun check_all_handle_false(h: &mut EventHandle<Checked>, v: &vector<u64>) acquires Limit {
        event::emit_event(h, Checked { n: 0 });
        each(v, |x| assert!(x <= Limit[@0x1].max, 7));
    }
    spec check_all_handle_false {
        pragma inline_keep_entry_state_aborts = true;
        aborts_if exists j in 0..len(v): (!exists<Limit>(@0x1) || v[j] >= global<Limit>(@0x1).max);
    }

    // A false list is rejected.
    fun check_all_false(v: &vector<u64>) acquires Limit {
        event::emit(Checked { n: 0 });
        each(v, |x| assert!(x <= Limit[@0x1].max, 7));
    }
    spec check_all_false {
        pragma inline_keep_entry_state_aborts = true;
        aborts_if exists j in 0..len(v): (!exists<Limit>(@0x1) || v[j] >= global<Limit>(@0x1).max);
    }

    // Without the pragma the invariant is weakened and the exact list is rejected.
    fun check_all_no_pragma(v: &vector<u64>) acquires Limit {
        event::emit(Checked { n: 0 });
        each(v, |x| assert!(x <= Limit[@0x1].max, 7));
    }
    spec check_all_no_pragma {
        aborts_if exists j in 0..len(v): (!exists<Limit>(@0x1) || v[j] > global<Limit>(@0x1).max);
    }
}

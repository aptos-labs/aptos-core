/// Events emitted to an `EventHandle` of the framework are visible to `emits` specifications,
/// and so is the counter of the handle. The functions ending in `_incorrect` have a false
/// specification which the prover must reject.
module event_model::event_model {
    use aptos_framework::event::{Self, EventHandle};

    struct Ping has copy, drop, store { n: u64 }

    struct Pong has copy, drop, store { n: u64 }

    public fun simple(handle: &mut EventHandle<Ping>) {
        event::emit_event(handle, Ping { n: 0 });
    }
    spec simple {
        emits Ping { n: 0 } to handle;
    }

    public fun wrong_msg_incorrect(handle: &mut EventHandle<Ping>) {
        event::emit_event(handle, Ping { n: 0 });
    }
    spec wrong_msg_incorrect {
        emits Ping { n: 1 } to handle;
    }

    public fun wrong_handle_incorrect(
        handle: &mut EventHandle<Ping>, _other: &mut EventHandle<Ping>
    ) {
        event::emit_event(handle, Ping { n: 0 });
    }
    spec wrong_handle_incorrect {
        emits Ping { n: 0 } to _other;
    }

    public fun twice(handle: &mut EventHandle<Ping>) {
        event::emit_event(handle, Ping { n: 0 });
        event::emit_event(handle, Ping { n: 1 });
    }
    spec twice {
        emits Ping { n: 0 } to handle;
        emits Ping { n: 1 } to handle;
    }

    public fun missing_emits_incorrect(handle: &mut EventHandle<Ping>) {
        event::emit_event(handle, Ping { n: 0 });
        event::emit_event(handle, Ping { n: 1 });
    }
    spec missing_emits_incorrect {
        emits Ping { n: 0 } to handle;
    }

    public fun partial(handle: &mut EventHandle<Ping>) {
        event::emit_event(handle, Ping { n: 0 });
        event::emit_event(handle, Ping { n: 1 });
    }
    spec partial {
        pragma emits_is_partial;
        emits Ping { n: 0 } to handle;
    }

    public fun conditional(handle: &mut EventHandle<Ping>, n: u64) {
        if (n > 7) {
            event::emit_event(handle, Ping { n });
        }
    }
    spec conditional {
        emits Ping { n } to handle if n > 7;
    }

    public fun conditional_incorrect(handle: &mut EventHandle<Ping>, n: u64) {
        if (n > 7) {
            event::emit_event(handle, Ping { n });
        }
    }
    spec conditional_incorrect {
        emits Ping { n } to handle if n > 0;
    }

    public fun two_types(pings: &mut EventHandle<Ping>, pongs: &mut EventHandle<Pong>) {
        event::emit_event(pings, Ping { n: 0 });
        event::emit_event(pongs, Pong { n: 1 });
    }
    spec two_types {
        emits Ping { n: 0 } to pings;
        emits Pong { n: 1 } to pongs;
    }

    public fun nothing() {}
    spec nothing {
        pragma emits_is_strict;
    }

    public fun strict_incorrect(handle: &mut EventHandle<Ping>) {
        event::emit_event(handle, Ping { n: 0 });
    }
    spec strict_incorrect {
        pragma emits_is_strict;
    }

    public fun opaque_callee(handle: &mut EventHandle<Ping>, n: u64) {
        event::emit_event(handle, Ping { n });
    }
    spec opaque_callee {
        pragma opaque;
        aborts_if false;
        ensures event::counter(handle) == old(event::counter(handle)) + 1;
        ensures event::guid(handle) == old(event::guid(handle));
        emits Ping { n } to handle;
    }

    public fun opaque_caller(handle: &mut EventHandle<Ping>) {
        opaque_callee(handle, 1);
        opaque_callee(handle, 2);
    }
    spec opaque_caller {
        emits Ping { n: 1 } to handle;
        emits Ping { n: 2 } to handle;
    }

    public fun opaque_caller_without_events(handle: &mut EventHandle<Ping>): u64 {
        opaque_callee(handle, 1);
        event::counter(handle)
    }
    spec opaque_caller_without_events {
        ensures result == old(event::counter(handle)) + 1;
    }

    public fun opaque_caller_incorrect(handle: &mut EventHandle<Ping>) {
        opaque_callee(handle, 1);
    }
    spec opaque_caller_incorrect {
        emits Ping { n: 2 } to handle;
    }

    public fun counter_advances(handle: &mut EventHandle<Ping>): u64 {
        event::emit_event(handle, Ping { n: 0 });
        event::emit_event(handle, Ping { n: 1 });
        event::counter(handle)
    }
    spec counter_advances {
        ensures result == old(event::counter(handle)) + 2;
        ensures event::guid(handle) == old(event::guid(handle));
    }

    public fun counter_unchanged_incorrect(handle: &mut EventHandle<Ping>): u64 {
        event::emit_event(handle, Ping { n: 0 });
        event::counter(handle)
    }
    spec counter_unchanged_incorrect {
        ensures result == old(event::counter(handle));
    }

    public fun generic<T: copy + drop + store>(handle: &mut EventHandle<T>, msg: T) {
        event::emit_event(handle, msg);
    }
    spec generic {
        emits msg to handle;
    }

    public fun generic_incorrect<T: copy + drop + store>(
        handle: &mut EventHandle<T>, msg: T, _other: T
    ) {
        event::emit_event(handle, msg);
    }
    spec generic_incorrect {
        emits _other to handle;
    }

    public fun generic_caller(handle: &mut EventHandle<Ping>) {
        generic(handle, Ping { n: 3 });
    }
    spec generic_caller {
        emits Ping { n: 3 } to handle;
    }

    public fun primitive(handle: &mut EventHandle<u64>) {
        event::emit_event(handle, 7);
    }
    spec primitive {
        emits 7 to handle;
    }

    public fun primitive_incorrect(handle: &mut EventHandle<u64>) {
        event::emit_event(handle, 7);
    }
    spec primitive_incorrect {
        emits 8 to handle;
    }

    public fun bytes(handle: &mut EventHandle<vector<u8>>) {
        event::emit_event(handle, b"ab");
    }
    spec bytes {
        emits b"ab" to handle;
    }

    public fun loop_incorrect(handle: &mut EventHandle<Ping>, n: u64) {
        let i = 0;
        while (i < n) {
            event::emit_event(handle, Ping { n: i });
            i = i + 1;
        }
    }
    spec loop_incorrect {
        pragma emits_is_strict;
    }

    public fun loop_partial(handle: &mut EventHandle<Ping>, n: u64) {
        event::emit_event(handle, Ping { n: 0 });
        let i = 0;
        while ({
            spec {
                invariant event::guid(handle) == event::guid(old(handle));
            };
            i < n
        }) {
            event::emit_event(handle, Ping { n: i });
            i = i + 1;
        }
    }
    spec loop_partial {
        pragma emits_is_partial;
        emits Ping { n: 0 } to handle;
    }

    public fun loop_without_events(handle: &mut EventHandle<Ping>, n: u64): u64 {
        event::emit_event(handle, Ping { n: 0 });
        let sum = 0;
        let i = 0;
        while (i < n) {
            sum = sum + 1;
            i = i + 1;
        };
        sum
    }
    spec loop_without_events {
        emits Ping { n: 0 } to handle;
    }

    public fun function_value_incorrect(handle: &mut EventHandle<Ping>) {
        let emit = |h: &mut EventHandle<Ping>| event::emit_event(h, Ping { n: 0 });
        emit(handle);
    }
    spec function_value_incorrect {
        pragma emits_is_strict;
    }

    public fun bitwise(handle: &mut EventHandle<u64>, x: u64) {
        event::emit_event(handle, x & 1);
    }
    spec bitwise {
        pragma emits_is_partial;
        emits 0 to handle if x == 0;
    }

    public fun bitwise_spec(handle: &mut EventHandle<u64>, x: u64) {
        event::emit_event(handle, x & 1);
    }
    spec bitwise_spec {
        emits x & 1 to handle;
    }

    public fun bitwise_spec_incorrect(handle: &mut EventHandle<u64>, x: u64) {
        event::emit_event(handle, x & 1);
    }
    spec bitwise_spec_incorrect {
        emits x & 3 to handle;
    }

    /// The specification leaves out the event, which is not checked for this function.
    public fun opaque_unspecified(handle: &mut EventHandle<Ping>) {
        event::emit_event(handle, Ping { n: 0 });
    }
    spec opaque_unspecified {
        pragma opaque;
        aborts_if false;
        ensures event::guid(handle) == old(event::guid(handle));
    }

    public fun opaque_unspecified_strict_incorrect(handle: &mut EventHandle<Ping>) {
        opaque_unspecified(handle);
    }
    spec opaque_unspecified_strict_incorrect {
        pragma emits_is_strict;
    }

    public fun opaque_unspecified_incorrect(handle: &mut EventHandle<Ping>) {
        event::emit_event(handle, Ping { n: 1 });
        opaque_unspecified(handle);
    }
    spec opaque_unspecified_incorrect {
        emits Ping { n: 1 } to handle;
    }

    public fun opaque_unspecified_partial(handle: &mut EventHandle<Ping>) {
        event::emit_event(handle, Ping { n: 1 });
        opaque_unspecified(handle);
    }
    spec opaque_unspecified_partial {
        pragma emits_is_partial;
        emits Ping { n: 1 } to handle;
    }

    public fun opaque_without_events(n: u64): u64 {
        n
    }
    spec opaque_without_events {
        pragma opaque;
        ensures result == n;
    }

    public fun opaque_without_events_caller(handle: &mut EventHandle<Ping>) {
        event::emit_event(handle, Ping { n: opaque_without_events(1) });
    }
    spec opaque_without_events_caller {
        emits Ping { n: 1 } to handle;
    }

    /// A clause which only holds for the function itself does not hide the event from callers.
    public fun opaque_concrete(handle: &mut EventHandle<Ping>) {
        event::emit_event(handle, Ping { n: 0 });
    }
    spec opaque_concrete {
        pragma opaque;
        pragma emits_is_strict;
        aborts_if false;
        ensures event::guid(handle) == old(event::guid(handle));
        emits [concrete] Ping { n: 0 } to handle;
    }

    public fun opaque_concrete_caller_incorrect(handle: &mut EventHandle<Ping>) {
        opaque_concrete(handle);
    }
    spec opaque_concrete_caller_incorrect {
        pragma emits_is_strict;
    }

    public fun opaque_partly_concrete(handle: &mut EventHandle<Ping>) {
        event::emit_event(handle, Ping { n: 0 });
        event::emit_event(handle, Ping { n: 1 });
    }
    spec opaque_partly_concrete {
        pragma opaque;
        aborts_if false;
        ensures event::guid(handle) == old(event::guid(handle));
        emits Ping { n: 0 } to handle;
        emits [concrete] Ping { n: 1 } to handle;
    }

    public fun opaque_partly_concrete_caller_incorrect(handle: &mut EventHandle<Ping>) {
        opaque_partly_concrete(handle);
    }
    spec opaque_partly_concrete_caller_incorrect {
        emits Ping { n: 0 } to handle;
    }

    /// The prover has no implementation for this function, so its code counts.
    public fun opaque_intrinsic(handle: &mut EventHandle<Ping>) {
        event::emit_event(handle, Ping { n: 0 });
    }
    spec opaque_intrinsic {
        pragma opaque;
        pragma intrinsic;
        aborts_if false;
    }

    public fun opaque_intrinsic_caller_incorrect(handle: &mut EventHandle<Ping>) {
        opaque_intrinsic(handle);
    }
    spec opaque_intrinsic_caller_incorrect {
        pragma emits_is_strict;
    }

    public fun opaque_strict(n: u64): u64 {
        n
    }
    spec opaque_strict {
        pragma opaque;
        pragma emits_is_strict;
        ensures result == n;
    }

    public fun opaque_strict_caller(handle: &mut EventHandle<Ping>) {
        event::emit_event(handle, Ping { n: opaque_strict(1) });
    }
    spec opaque_strict_caller {
        emits Ping { n: 1 } to handle;
    }

    public fun reference_msg(handle: &mut EventHandle<Ping>, msg: &mut Ping) {
        msg.n = 1;
        event::emit_event(handle, *msg);
    }
    spec reference_msg {
        pragma opaque;
        aborts_if false;
        ensures msg.n == 1;
        ensures event::guid(handle) == old(event::guid(handle));
        emits msg to handle;
    }

    public fun reference_msg_caller(handle: &mut EventHandle<Ping>) {
        let msg = Ping { n: 0 };
        reference_msg(handle, &mut msg);
    }
    spec reference_msg_caller {
        emits Ping { n: 1 } to handle;
    }
}

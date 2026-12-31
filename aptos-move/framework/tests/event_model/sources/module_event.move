/// Module events emitted by `event::emit` are visible to `emits` specifications without a
/// handle. The functions ending in `_incorrect` have a false specification which the prover
/// must reject.
module event_model::module_event {
    use aptos_framework::event::{Self, EventHandle};

    #[event]
    struct Ping has copy, drop, store { n: u64 }

    #[event]
    struct Pong has copy, drop, store { n: u64 }

    #[event]
    struct Wrap<T: copy + drop + store> has copy, drop, store { value: T }

    struct Total has key { n: u64 }

    public fun simple(n: u64) {
        event::emit(Ping { n });
    }
    spec simple {
        emits Ping { n };
    }

    public fun wrong_msg_incorrect() {
        event::emit(Ping { n: 0 });
    }
    spec wrong_msg_incorrect {
        emits Ping { n: 1 };
    }

    /// Events of different types are different even if their fields are equal.
    public fun wrong_type_incorrect() {
        event::emit(Ping { n: 0 });
    }
    spec wrong_type_incorrect {
        emits Pong { n: 0 };
    }

    public fun strict_incorrect() {
        event::emit(Ping { n: 0 });
    }
    spec strict_incorrect {
        pragma emits_is_strict;
    }

    public fun two_types() {
        event::emit(Ping { n: 0 });
        event::emit(Pong { n: 0 });
    }
    spec two_types {
        emits Pong { n: 0 };
        emits Ping { n: 0 };
    }

    public fun missing_emits_incorrect() {
        event::emit(Ping { n: 0 });
        event::emit(Pong { n: 0 });
    }
    spec missing_emits_incorrect {
        emits Ping { n: 0 };
    }

    /// Equal events are counted.
    public fun twice_incorrect() {
        event::emit(Ping { n: 0 });
    }
    spec twice_incorrect {
        emits Ping { n: 0 };
        emits Ping { n: 0 };
    }

    public fun conditional(n: u64) {
        if (n > 7) {
            event::emit(Ping { n });
        }
    }
    spec conditional {
        emits Ping { n } if n > 7;
    }

    public fun conditional_incorrect(n: u64) {
        if (n > 7) {
            event::emit(Ping { n });
        }
    }
    spec conditional_incorrect {
        emits Ping { n } if n > 0;
    }

    /// The event is emitted unless the function aborts.
    public fun aborts_or_emits(addr: address, n: u64) acquires Total {
        let total = &mut Total[addr];
        total.n += n;
        event::emit(Ping { n: total.n });
    }
    spec aborts_or_emits {
        aborts_if !exists<Total>(addr);
        aborts_if global<Total>(addr).n + n > MAX_U64;
        emits Ping { n: global<Total>(addr).n };
    }

    public fun generic<T: copy + drop + store>(value: T) {
        event::emit(Wrap<T> { value });
    }
    spec generic {
        emits Wrap<T> { value };
    }

    public fun generic_caller() {
        generic(true);
    }
    spec generic_caller {
        emits Wrap<bool> { value: true };
    }

    public fun opaque_callee(n: u64) {
        event::emit(Ping { n });
    }
    spec opaque_callee {
        pragma opaque;
        aborts_if false;
        emits Ping { n };
    }

    public fun opaque_caller() {
        opaque_callee(1);
        opaque_callee(2);
    }
    spec opaque_caller {
        emits Ping { n: 1 };
        emits Ping { n: 2 };
    }

    public fun opaque_caller_incorrect() {
        opaque_callee(1);
    }
    spec opaque_caller_incorrect {
        emits Ping { n: 2 };
    }

    /// The specification leaves out the event, which is not checked for this function.
    public fun opaque_unspecified() {
        event::emit(Ping { n: 0 });
    }
    spec opaque_unspecified {
        pragma opaque;
        aborts_if false;
    }

    public fun opaque_unspecified_caller_incorrect() {
        event::emit(Ping { n: 1 });
        opaque_unspecified();
    }
    spec opaque_unspecified_caller_incorrect {
        emits Ping { n: 1 };
    }

    public fun opaque_unspecified_caller_partial() {
        event::emit(Ping { n: 1 });
        opaque_unspecified();
    }
    spec opaque_unspecified_caller_partial {
        pragma emits_is_partial;
        emits Ping { n: 1 };
    }

    public fun opaque_without_events(n: u64): u64 {
        n
    }
    spec opaque_without_events {
        pragma opaque;
        ensures result == n;
    }

    public fun opaque_without_events_caller() {
        event::emit(Ping { n: opaque_without_events(1) });
    }
    spec opaque_without_events_caller {
        emits Ping { n: 1 };
    }

    /// Events of a handle and module events are in different streams.
    public fun mixed(handle: &mut EventHandle<Ping>) {
        event::emit(Ping { n: 0 });
        event::emit_event(handle, Ping { n: 1 });
    }
    spec mixed {
        emits Ping { n: 0 };
        emits Ping { n: 1 } to handle;
    }

    public fun mixed_missing_module_incorrect(handle: &mut EventHandle<Ping>) {
        event::emit(Ping { n: 0 });
        event::emit_event(handle, Ping { n: 1 });
    }
    spec mixed_missing_module_incorrect {
        emits Ping { n: 1 } to handle;
    }

    public fun handle_is_not_module_incorrect(handle: &mut EventHandle<Ping>) {
        event::emit_event(handle, Ping { n: 0 });
    }
    spec handle_is_not_module_incorrect {
        emits Ping { n: 0 };
    }

    public fun module_is_not_handle_incorrect(_handle: &mut EventHandle<Ping>) {
        event::emit(Ping { n: 0 });
    }
    spec module_is_not_handle_incorrect {
        emits Ping { n: 0 } to _handle;
    }

    public fun loop_incorrect(n: u64) {
        let i = 0;
        while (i < n) {
            event::emit(Ping { n: i });
            i = i + 1;
        }
    }
    spec loop_incorrect {
        pragma emits_is_strict;
    }

    public fun loop_partial(n: u64) {
        event::emit(Ping { n: 0 });
        let i = 0;
        while (i < n) {
            event::emit(Ping { n: i });
            i = i + 1;
        }
    }
    spec loop_partial {
        pragma emits_is_partial;
        emits Ping { n: 0 };
    }

    public fun function_value_incorrect() {
        let emit = |n| event::emit(Ping { n });
        emit(0);
    }
    spec function_value_incorrect {
        pragma emits_is_strict;
    }

    spec schema EmitsPing {
        n: u64;
        emits Ping { n };
    }

    public fun with_schema(flag: bool) {
        if (flag) {
            event::emit(Ping { n: 3 });
        }
    }
    spec with_schema {
        include flag ==> EmitsPing { n: 3 };
    }

    /// A clause which only holds for the function itself does not hide the event from callers.
    public fun opaque_concrete() {
        event::emit(Ping { n: 0 });
    }
    spec opaque_concrete {
        pragma opaque;
        pragma emits_is_strict;
        aborts_if false;
        emits [concrete] Ping { n: 0 };
    }

    public fun opaque_concrete_caller_incorrect() {
        opaque_concrete();
    }
    spec opaque_concrete_caller_incorrect {
        pragma emits_is_strict;
    }

    public fun reference_msg(msg: &mut Ping) {
        msg.n = 1;
        event::emit(*msg);
    }
    spec reference_msg {
        pragma opaque;
        aborts_if false;
        ensures msg.n == 1;
        emits msg;
    }

    public fun reference_msg_caller() {
        let msg = Ping { n: 0 };
        reference_msg(&mut msg);
    }
    spec reference_msg_caller {
        emits Ping { n: 1 };
    }

    public fun number_type_argument(n: u64) {
        event::emit(Wrap { value: n / 2 });
    }
    spec number_type_argument {
        emits Wrap<u64> { value: n / 2 };
    }

    /// An event can report what the function returns.
    public fun returned(n: u64): (u64, bool) {
        event::emit(Ping { n: n / 2 });
        (n / 2, n > 7)
    }
    spec returned {
        pragma opaque;
        aborts_if false;
        ensures result_1 == n / 2;
        emits Ping { n: result_1 };
    }

    public fun returned_caller(): u64 {
        let (half, _) = returned(6);
        half
    }
    spec returned_caller {
        emits Ping { n: result } if result > 0;
    }

    public fun returned_incorrect(n: u64): u64 {
        event::emit(Ping { n });
        n / 2
    }
    spec returned_incorrect {
        emits Ping { n: result };
    }

    public fun returned_by_lambda(n: u64): u64 {
        let f = |x| {
            event::emit(Ping { n: x });
            x
        } spec {
            ensures result == x;
            emits Ping { n: result };
        };
        f(n)
    }

    public fun returned_by_lambda_incorrect(n: u64): u64 {
        let f = |x| {
            event::emit(Ping { n: x });
            x / 2
        } spec {
            ensures result == x / 2;
            emits Ping { n: result };
        };
        f(n)
    }
}

// The message of an `emits` clause must have the type of the events of the handle.
module 0x42::TestEmitsHandleType {
    use std::event::{Self, EventHandle};

    struct Ping has copy, drop, store { n: u64 }

    struct Pong has copy, drop, store { n: u64 }

    public fun emit(handle: &mut EventHandle<Ping>) {
        event::emit_event(handle, Ping { n: 0 });
    }
    spec emit {
        emits Ping { n: 0 } to handle;
    }

    public fun other_message_type(handle: &mut EventHandle<Ping>) {
        event::emit_event(handle, Ping { n: 0 });
    }
    spec other_message_type {
        emits Pong { n: 0 } to handle;
    }
}

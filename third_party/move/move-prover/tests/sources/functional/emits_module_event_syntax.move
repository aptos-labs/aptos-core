// An `emits` clause without `to` specifies a module event. The mock event module used here has
// no function to emit one, so nothing can satisfy such a clause.
module 0x42::TestEmitsModuleEvent {
    use std::event::{Self, EventHandle};

    struct Ping has copy, drop, store { n: u64 }

    public fun handle_event_incorrect(handle: &mut EventHandle<Ping>) {
        event::emit_event(handle, Ping { n: 0 });
    }
    spec handle_event_incorrect {
        emits Ping { n: 0 };
    }

    public fun never_emitted(handle: &mut EventHandle<Ping>, n: u64) {
        event::emit_event(handle, Ping { n });
    }
    spec never_emitted {
        emits Ping { n } to handle;
        emits Ping { n } if false;
    }
}

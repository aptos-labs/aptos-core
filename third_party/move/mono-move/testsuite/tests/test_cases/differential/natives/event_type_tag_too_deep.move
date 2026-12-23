// Checks that emitting a nested `Box` succeeds. With one more `Box`, V1
// aborts and MonoMove reports an event error.

// RUN: publish
module 0x1::event {
    struct Box<T> has drop, store { inner: T }
    native fun write_module_event_to_store<T: drop + store>(msg: T);
    fun wrap<T>(inner: T): Box<T> { Box { inner } }
    fun emit8() { write_module_event_to_store(wrap(wrap(wrap(wrap(wrap(wrap(wrap(wrap(1u64))))))))); }
    fun emit9() { write_module_event_to_store(wrap(wrap(wrap(wrap(wrap(wrap(wrap(wrap(wrap(1u64)))))))))); }
    public fun nest8(): u64 { emit8(); 8 }
    public fun nest9(): u64 { emit9(); 9 }
}

// RUN: execute 0x1::event::nest8
// CHECK: results: 8 | events: module 0x1::event::Box<0x1::event::Box<0x1::event::Box<0x1::event::Box<0x1::event::Box<0x1::event::Box<0x1::event::Box<0x1::event::Box<u64>>>>>>>> 0x0100000000000000

// RUN: execute 0x1::event::nest9
// CHECK-V1: aborted: code 1 (Event v2 size is not computable: type tag may be invalid or too complex) in 0x1::event
// CHECK-V2: error: failed to build contract event: type tag nesting exceeded during serialization

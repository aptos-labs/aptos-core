// RUN: publish
module 0x1::event {
    use std::bcs;

    struct ID has copy, drop, store { creation_num: u64, addr: address }
    struct GUID has copy, drop, store { id: ID }
    struct EventHandle<phantom T: drop + store> has drop, store { counter: u64, guid: GUID }

    native fun write_to_event_store<T: drop + store>(guid: vector<u8>, count: u64, msg: T);

    public fun new_handle<T: drop + store>(creation_num: u64, addr: address): EventHandle<T> {
        EventHandle<T> { counter: 0, guid: GUID { id: ID { creation_num, addr } } }
    }

    public fun emit_event<T: drop + store>(handle_ref: &mut EventHandle<T>, msg: T) {
        write_to_event_store<T>(bcs::to_bytes(&handle_ref.guid), handle_ref.counter, msg);
        handle_ref.counter = handle_ref.counter + 1;
    }
}

module 0x42::event_payload {
    use std::vector;

    struct S0 has store, drop { f0: u256, f1: u256, f2: u256, f3: u256, f4: u256, f5: u256, f6: u256, f7: u256 }
    struct S1 has store, drop { f0: S0, f1: S0, f2: S0, f3: S0, f4: S0, f5: S0, f6: S0, f7: S0 }
    struct S2 has store, drop { f0: S1, f1: S1, f2: S1, f3: S1, f4: S1, f5: S1, f6: S1, f7: S1 }
    struct S3 has store, drop { f0: S2, f1: S2, f2: S2, f3: S2, f4: S2, f5: S2, f6: S2, f7: S2 }
    struct S4 has store, drop { f0: S3, f1: S3, f2: S3, f3: S3, f4: S3, f5: S3, f6: S3, f7: S3 }
    struct S5 has store, drop { f0: S4, f1: S4, f2: S4, f3: S4, f4: S4, f5: S4, f6: S4, f7: S4 }
    struct S6 has store, drop { f0: S5, f1: S5, f2: S5, f3: S5, f4: S5, f5: S5, f6: S5, f7: S5 }
    struct S7 has store, drop { f0: S6, f1: S6, f2: S6, f3: S6, f4: S6, f5: S6, f6: S6, f7: S6 }
    struct S8 has store, drop { f0: S7, f1: S7, f2: S7, f3: S7, f4: S7, f5: S7, f6: S7, f7: S7 }

    public fun emit_empty(): u64 {
        let handle = 0x1::event::new_handle<vector<S8>>(1, @0x42);
        0x1::event::emit_event(&mut handle, vector::empty<S8>());
        7
    }
}

// RUN: execute 0x42::event_payload::emit_empty
// CHECK-V1: results: 7 | events: handle creator=0x42 seq=0 vector<0x42::event_payload::S8> 0x00
// CHECK-V2: error: type is too large

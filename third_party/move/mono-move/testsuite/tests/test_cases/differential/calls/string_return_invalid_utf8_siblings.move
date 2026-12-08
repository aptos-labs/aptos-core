// Checks that a string decoding error appears alongside the other return value
// and the emitted event. A call returning the same invalid string also reports
// its resource write, which the next call reads after commit.

// RUN: publish
module 0x1::from_bcs {
    public native fun from_bytes<T>(bytes: vector<u8>): T;
}
module 0x1::event {
    native fun write_module_event_to_store<T: drop + store>(msg: T);

    public fun emit<T: drop + store>(msg: T) {
        write_module_event_to_store(msg);
    }
}
module 0x42::invalid_siblings {
    use std::string::String;

    struct Holder has key { value: u64 }

    struct Note has drop, store { data: vector<u8> }

    fun invalid(): String {
        0x1::from_bcs::from_bytes<String>(x"01ff")
    }

    public fun with_number(number: u64): (String, u64) {
        0x1::event::emit(Note { data: b"hi" });
        (invalid(), number)
    }

    public fun store(account: &signer): String {
        move_to(account, Holder { value: 7 });
        invalid()
    }

    public fun read(addr: address): u64 acquires Holder {
        borrow_global<Holder>(addr).value
    }
}

// RUN: execute 0x42::invalid_siblings::with_number --args 9
// CHECK: results: <0x01ff does not decode as Utf8String: malformed utf8>, 9 | events: module 0x42::invalid_siblings::Note 0x026869

// RUN: execute 0x42::invalid_siblings::store --args 0x7 --commit
// CHECK: results: <0x01ff does not decode as Utf8String: malformed utf8> | writes: create 0x42::invalid_siblings::Holder at 0x7 0x0700000000000000

// RUN: execute 0x42::invalid_siblings::read --args 0x7
// CHECK: results: 7

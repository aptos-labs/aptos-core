// The test makes the friend-only `from_bytes` public to decode a `String` without validating UTF-8.
// Checks that both VMs return `1` for valid UTF-8 and fail with "Every string must be UTF-8" for `0xff`.

// RUN: publish
module 0x1::from_bcs {
    public native fun from_bytes<T>(bytes: vector<u8>): T;
}
module 0x1::debug {
    use std::string::String;

    native fun native_print(text: String);

    // Prints the String BCS-encoded as `bytes`, then returns its byte length.
    public fun print_encoded(bytes: vector<u8>): u64 {
        let text = 0x1::from_bcs::from_bytes<String>(bytes);
        native_print(text);
        text.length()
    }

    public fun print_valid(): u64 {
        print_encoded(x"0161")
    }

    public fun print_invalid(): u64 {
        print_encoded(x"01ff")
    }
}

// RUN: execute 0x1::debug::print_valid
// CHECK: results: 1

// RUN: execute 0x1::debug::print_invalid
// CHECK-SUBSTR: Every string must be UTF-8

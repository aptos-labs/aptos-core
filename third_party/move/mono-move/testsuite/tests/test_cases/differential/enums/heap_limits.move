// Both empty variants encode to one BCS tag byte. MonoMove sizes each enum object for that
// type's largest variant, whether it constructs the value in Move or decodes it from BCS.
// The test heap limit applies only to MonoMove.

// RUN: publish
module 0x1::from_bcs {
    public native fun from_bytes<T>(bytes: vector<u8>): T;
}
module 0x1::heap_limits {
    enum Narrow has drop { Empty, Full { value: u64 } }

    enum Wide has drop { Empty, Full { first: u256, second: u256, third: u256, fourth: u256 } }

    public fun narrow_len(count: u64): u64 {
        let values = vector[];
        let index = 0;
        while (index < count) {
            values.push_back(Narrow::Empty);
            index += 1;
        };
        values.length()
    }

    public fun wide_len(count: u64): u64 {
        let values = vector[];
        let index = 0;
        while (index < count) {
            values.push_back(Wide::Empty);
            index += 1;
        };
        values.length()
    }

    // Requires `count < 128` so the length fits in one ULEB128 byte.
    fun encoded_empties(count: u8): vector<u8> {
        let bytes = vector[count];
        let index = 0;
        while (index < count) {
            bytes.push_back(0);
            index += 1;
        };
        bytes
    }

    public fun decoded_narrow_len(count: u8): u64 {
        0x1::from_bcs::from_bytes<vector<Narrow>>(encoded_empties(count)).length()
    }

    public fun decoded_wide_len(count: u8): u64 {
        0x1::from_bcs::from_bytes<vector<Wide>>(encoded_empties(count)).length()
    }
}

// Forty 24-byte enum objects use 960 bytes in addition to the vector.
// RUN: execute 0x1::heap_limits::narrow_len --args 40 --heap-size 4096
// CHECK: results: 40

// Forty 144-byte enum objects exceed the 4 KiB heap even before counting the vector.
// RUN: execute 0x1::heap_limits::wide_len --args 40 --heap-size 4096
// CHECK-V1: results: 40
// CHECK-V2: error: out of heap memory after GC (requested 144 bytes)

// RUN: execute 0x1::heap_limits::wide_len --args 40 --heap-size 8192
// CHECK: results: 40

// Both enum types use the same 41-byte input, one length byte followed by 40 empty-variant tags.
// RUN: execute 0x1::heap_limits::decoded_narrow_len --args 40 --heap-size 4096
// CHECK: results: 40

// RUN: execute 0x1::heap_limits::decoded_wide_len --args 40 --heap-size 4096
// CHECK-V1: results: 40
// CHECK-V2: error: out of heap memory after GC (requested 144 bytes)

// MonoMove allocates while decoding and reports unrecoverable allocation failures before
// reaching later malformed input. V1 reaches the trailing byte or truncated vector and
// aborts with code 65537.
//
// On the 1024-byte heap, the live input leaves too little space for the decoded byte vector,
// with or without the trailing byte. The nested vector exceeds the single-allocation limit.

// RUN: publish
module 0x1::from_bcs {
    public native fun from_bytes<T>(bytes: vector<u8>): T;
}
module 0x1::main {
    // The final 0xff follows all 600 declared elements.
    const WITH_STRAY_BYTE: vector<u8> = x"d804000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000ff";

    public fun with_stray_byte(): u64 {
        0x1::from_bcs::from_bytes<vector<u8>>(WITH_STRAY_BYTE).length()
    }

    public fun complete(): u64 {
        let bytes = WITH_STRAY_BYTE;
        bytes.pop_back();
        0x1::from_bcs::from_bytes<vector<u8>>(bytes).length()
    }

    // The payload meets the one-byte lower bound per inner vector. These inner vectors
    // need two bytes each, so the payload ends halfway through the outer vector.
    public fun len_past_cap_nested(): u64 {
        let payload = vector[1u8];
        let round = 0;
        while (round < 19) {
            let half = copy payload;
            payload.append(half);
            round += 1;
        };
        let bytes = x"808020";
        bytes.append(payload);
        0x1::from_bcs::from_bytes<vector<vector<u8>>>(bytes).length()
    }
}

// RUN: execute 0x1::main::with_stray_byte
// CHECK: aborted: code 65537 in 0x1::from_bcs

// RUN: execute 0x1::main::complete --heap-size 1024
// CHECK-V1: results: 600
// CHECK-V2: error: out of heap memory after GC (requested 616 bytes)

// RUN: execute 0x1::main::with_stray_byte --heap-size 1024
// CHECK-V1: aborted: code 65537 in 0x1::from_bcs
// CHECK-V2: error: out of heap memory after GC (requested 616 bytes)

// RUN: execute 0x1::main::len_past_cap_nested
// CHECK-V1: aborted: code 65537 in 0x1::from_bcs
// CHECK-V2: error: heap_alloc: size 4194320 exceeds maximum single allocation size

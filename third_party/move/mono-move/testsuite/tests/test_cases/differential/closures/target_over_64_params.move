// One closure captures a0 and a63 of a 65-parameter function. The other captures nothing.
// Checks that both calls use the supplied a64 and that reloading the stored
// closure preserves the values and positions of both captures.

// RUN: publish
module 0x99::wide_target {
    struct Holder has key, drop { closure: |u8, u8, u8, u8, u8, u8, u8, u8, u8, u8, u8, u8, u8, u8, u8, u8, u8, u8, u8, u8, u8, u8, u8, u8, u8, u8, u8, u8, u8, u8, u8, u8, u8, u8, u8, u8, u8, u8, u8, u8, u8, u8, u8, u8, u8, u8, u8, u8, u8, u8, u8, u8, u8, u8, u8, u8, u8, u8, u8, u8, u8, u8, u8|u64 has copy + drop + store }

    #[persistent]
    fun wide(a0: u8, a1: u8, a2: u8, a3: u8, a4: u8, a5: u8, a6: u8, a7: u8, a8: u8, a9: u8, a10: u8, a11: u8, a12: u8, a13: u8, a14: u8, a15: u8, a16: u8, a17: u8, a18: u8, a19: u8, a20: u8, a21: u8, a22: u8, a23: u8, a24: u8, a25: u8, a26: u8, a27: u8, a28: u8, a29: u8, a30: u8, a31: u8, a32: u8, a33: u8, a34: u8, a35: u8, a36: u8, a37: u8, a38: u8, a39: u8, a40: u8, a41: u8, a42: u8, a43: u8, a44: u8, a45: u8, a46: u8, a47: u8, a48: u8, a49: u8, a50: u8, a51: u8, a52: u8, a53: u8, a54: u8, a55: u8, a56: u8, a57: u8, a58: u8, a59: u8, a60: u8, a61: u8, a62: u8, a63: u8, a64: u8): u64 {
        (a0 as u64) + 10 * (a1 as u64) + 100 * (a63 as u64) + 1000 * (a64 as u64)
    }

    fun capture_ends(): Holder {
        Holder { closure: |a1, a2, a3, a4, a5, a6, a7, a8, a9, a10, a11, a12, a13, a14, a15, a16, a17, a18, a19, a20, a21, a22, a23, a24, a25, a26, a27, a28, a29, a30, a31, a32, a33, a34, a35, a36, a37, a38, a39, a40, a41, a42, a43, a44, a45, a46, a47, a48, a49, a50, a51, a52, a53, a54, a55, a56, a57, a58, a59, a60, a61, a62, a64| wide(7, a1, a2, a3, a4, a5, a6, a7, a8, a9, a10, a11, a12, a13, a14, a15, a16, a17, a18, a19, a20, a21, a22, a23, a24, a25, a26, a27, a28, a29, a30, a31, a32, a33, a34, a35, a36, a37, a38, a39, a40, a41, a42, a43, a44, a45, a46, a47, a48, a49, a50, a51, a52, a53, a54, a55, a56, a57, a58, a59, a60, a61, a62, 9, a64) }
    }

    fun call(holder: &Holder): u64 {
        (holder.closure)(2, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 3)
    }

    public fun call_capture_ends(): u64 {
        call(&capture_ends())
    }

    public fun call_no_capture(): u64 {
        let wide_closure = wide;
        wide_closure(2, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 3)
    }

    public fun store(account: signer) {
        move_to(&account, capture_ends())
    }

    public fun load(): u64 acquires Holder {
        call(borrow_global<Holder>(@0x99))
    }
}

// RUN: execute 0x99::wide_target::call_capture_ends
// CHECK: results: 3927

// RUN: execute 0x99::wide_target::call_no_capture
// CHECK: results: 3112

// RUN: execute 0x99::wide_target::store --args 0x99 --commit
// CHECK: writes: create 0x99::wide_target::Holder at 0x99 0x09010000000000000000000000000000000000000000000000000000000000000000990b776964655f746172676574047769646500010000000000008001070109

// RUN: execute 0x99::wide_target::load
// CHECK: results: 3927

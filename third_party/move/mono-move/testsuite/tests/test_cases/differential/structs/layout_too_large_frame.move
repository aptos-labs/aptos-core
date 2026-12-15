// The large structs appear in untaken branches or unused variants.
// Checks that size limits can apply even when no large struct is constructed.

// RUN: publish
module 0x42::frame {
    use std::option;

    struct S0 has drop { f0: u256, f1: u256, f2: u256, f3: u256, f4: u256, f5: u256, f6: u256, f7: u256 }
    struct S1 has drop { f0: S0, f1: S0, f2: S0, f3: S0, f4: S0, f5: S0, f6: S0, f7: S0 }
    struct S2 has drop { f0: S1, f1: S1, f2: S1, f3: S1, f4: S1, f5: S1, f6: S1, f7: S1 }
    struct S3 has drop { f0: S2, f1: S2, f2: S2, f3: S2, f4: S2, f5: S2, f6: S2, f7: S2 }
    struct S4 has drop { f0: S3, f1: S3, f2: S3, f3: S3, f4: S3, f5: S3, f6: S3, f7: S3 }
    struct S5 has drop { f0: S4, f1: S4, f2: S4, f3: S4, f4: S4, f5: S4, f6: S4, f7: S4 }
    struct S6 has drop { f0: S5, f1: S5, f2: S5, f3: S5, f4: S5, f5: S5, f6: S5, f7: S5 }
    struct S7 has drop { f0: S6, f1: S6, f2: S6, f3: S6, f4: S6, f5: S6, f6: S6, f7: S6 }
    struct S8 has drop { f0: S7, f1: S7, f2: S7, f3: S7, f4: S7, f5: S7, f6: S7, f7: S7 }
    struct H has drop { f0: S7, f1: S7, f2: S7, f3: S7 }

    enum Choice has drop { Small, Big { value: S8 } }

    fun make_s5(): S5 { abort 1 }
    fun make_h(): H { abort 1 }
    fun make_s8(): S8 { abort 1 }

    fun touch_one(_value: &S5) {}
    fun touch_two(_first: &H, _second: &H) {}
    fun consume_two(_first: H, _second: H) {}
    fun combine(_first: H, _second: H, extra: u64): u64 { extra }

    public fun one_s5_local(take: bool): u64 {
        if (take) {
            let value = make_s5();
            touch_one(&value);
        };
        7
    }

    public fun two_h_locals(take: bool): u64 {
        if (take) {
            let first = make_h();
            let second = make_h();
            touch_two(&first, &second);
        };
        7
    }

    public fun pass_two_h(take: bool): u64 {
        if (take) consume_two(make_h(), make_h());
        7
    }

    public fun reach_two_h_locals(): u64 { two_h_locals(false) }

    public fun capture_two_h(take: bool): u64 {
        if (take) {
            let first = make_h();
            let second = make_h();
            let func: |u64|u64 has drop = |extra| combine(first, second, extra);
            func(1)
        } else { 7 }
    }

    public fun unpack_s8(take: bool): u64 {
        if (take) {
            let S8 { f0: _, f1: _, f2: _, f3: _, f4: _, f5: _, f6: _, f7: _ } = make_s8();
        };
        7
    }

    public fun none_s8_is_none(): bool {
        let empty = option::none<S8>();
        option::is_none(&empty)
    }

    public fun small_choice(): u64 {
        let choice = Choice::Small;
        match (choice) {
            Choice::Small => 7,
            Choice::Big { value: _ } => 8,
        }
    }
}

// RUN: execute 0x42::frame::one_s5_local --args false
// CHECK-V1: results: 7
// CHECK-V2: error: stack overflow

// RUN: execute 0x42::frame::two_h_locals --args false
// CHECK-V1: results: 7
// CHECK-V2: error: failed to load function: function frame is too large

// RUN: execute 0x42::frame::pass_two_h --args false
// CHECK-V1: results: 7
// CHECK-V2: error: failed to load function: function frame is too large

// RUN: execute 0x42::frame::reach_two_h_locals
// CHECK-V1: results: 7
// CHECK-V2: error: function frame is too large

// RUN: execute 0x42::frame::capture_two_h --args false
// CHECK-V1: results: 7
// CHECK-V2: error: failed to load function: function frame is too large

// RUN: execute 0x42::frame::unpack_s8 --args false
// CHECK-V1: results: 7
// CHECK-V2: error: failed to load function: function frame is too large

// RUN: execute 0x42::frame::none_s8_is_none
// CHECK-V1: results: true
// CHECK-V2: error: failed to load function: type is too large

// RUN: execute 0x42::frame::small_choice
// CHECK-V1: results: 7
// CHECK-V2: error: failed to load function: type is too large

// An `emits` clause must emit to an event handle. The error is reported once, however
// often the specification is used.
module 0x42::TestEmitsNotAHandle {
    public fun not_a_handle(n: u64): u64 {
        n
    }
    spec not_a_handle {
        pragma opaque;
        emits n to n;
    }

    public fun caller(n: u64): u64 {
        not_a_handle(n)
    }

    public fun other_caller(n: u64): u64 {
        not_a_handle(n) + 0
    }
}

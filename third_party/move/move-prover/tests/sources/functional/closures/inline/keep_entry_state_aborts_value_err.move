// The value of `pragma inline_keep_entry_state_aborts` must be `true` or `false`.
module 0x42::keep_entry_state_value_err {
    fun f(x: u64): u64 { x }
    spec f {
        pragma inline_keep_entry_state_aborts = 3;
        ensures result == x;
    }
}

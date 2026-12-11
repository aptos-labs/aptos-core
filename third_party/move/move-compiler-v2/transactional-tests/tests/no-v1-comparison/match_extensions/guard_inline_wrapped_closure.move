// An inline function wraps a guard lambda in a closure and passes or returns that closure.
// Checks that the wrapper cannot capture a non-copyable pattern binding or a bound mutable
// reference. It can take ownership of a matched local at its last use.

//# publish
module 0xc0ffee::non_copyable {
    struct Coin has drop { v: u64 }
    enum E has drop { V(Coin), N }
    fun peek_coin(coin: &Coin): bool { coin.v > 3 }
    fun run_fv(pred: || bool has drop): bool { pred() }
    inline fun run_later(pred: || bool): bool { run_fv(|| pred()) }
    inline fun defer(pred: || bool): || bool has drop { || pred() }
    public fun wrapped_payload(num: u64): u64 {
        match (E::V(Coin { v: num })) {
            E::V(coin) if (run_later(|| peek_coin(&coin))) => coin.v,
            _ => 0,
        }
    }
    public fun deferred_payload(num: u64): u64 {
        match (E::V(Coin { v: num })) {
            E::V(coin) if ({ let check = defer(|| peek_coin(&coin)); check() }) => coin.v,
            _ => 0,
        }
    }
    public fun wrapped_matched_param(coin: Coin): u64 {
        match (&coin) {
            Coin { v: 5 } if (run_later(|| peek_coin(&coin))) => 1,
            _ => 0,
        }
    }
}

//# publish
module 0xc0ffee::wrapped_mut_binding {
    enum W has copy, drop { W1(u64), W2(u64) }
    fun run_fv(pred: || bool has drop): bool { pred() }
    inline fun run_later(pred: || bool): bool { run_fv(|| pred()) }
    fun mut_binding_impl(wref: &mut W): u64 {
        match (wref) {
            W::W1(ptr) if (run_later(|| *ptr > 10)) => 0,
            _ => 1,
        }
    }
    public fun mut_binding(num: u64): u64 { let val = W::W1(num); mut_binding_impl(&mut val) }
}

//# publish
module 0xc0ffee::moved_matched {
    // The wrapper takes ownership of `coin` even though the guard lambda only borrows it.
    // The fallback pattern `Coin { v: _ }` ignores the field, and its arm returns a constant.
    // In `wrapped_matched_param`, the final `_` still uses the matched reference.
    // Checks that `coin` can move into the wrapper here and that a false guard
    // still selects the fallback arm.
    struct Coin has drop { v: u64 }
    fun peek_coin(coin: &Coin): bool { coin.v > 3 }
    fun run_fv(pred: || bool has drop): bool { pred() }
    inline fun run_later(pred: || bool): bool { run_fv(|| pred()) }
    public fun wrapped_matched_unused(num: u64): u64 {
        let coin = Coin { v: num };
        match (&coin) {
            Coin { v: _ } if (run_later(|| peek_coin(&coin))) => 1,
            Coin { v: _ } => 0,
        }
    }
}

//# run 0xc0ffee::moved_matched::wrapped_matched_unused --args 5u64

//# run 0xc0ffee::moved_matched::wrapped_matched_unused --args 1u64

//# publish
module 0xc0ffee::moved_matched_read {
    // The guard moves `coin` into a closure, and the last arm reads `coin.v`.
    // Checks that using `coin` after the move is rejected.
    struct Coin has drop { v: u64 }
    fun peek_coin(coin: &Coin): bool { coin.v > 3 }
    fun run_fv(pred: || bool has drop): bool { pred() }
    inline fun run_later(pred: || bool): bool { run_fv(|| pred()) }
    public fun wrapped_matched_read_later(num: u64): u64 {
        let coin = Coin { v: num };
        match (&coin) {
            Coin { v: _ } if (run_later(|| peek_coin(&coin))) => 1,
            Coin { v: _ } => coin.v,
        }
    }
}

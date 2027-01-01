// The compiler refuses `m` written while its frozen reference `r` is live, on every route
// of the prover. The program returns 7, so the `ensures` is false.
module 0x42::write_while_frozen_err {
    public fun read_after_write(m: &mut u64): u64 {
        let r: &u64 = freeze(m);
        *m = 7;
        *r
    }
    spec read_after_write {
        ensures result == old(m); // error: the program returns 7
    }
}

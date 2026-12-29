// exclude_for: lean
// The expected output of this test is specific to the Boogie backend.
module 0x42::loop_unroll_too_large {
    // The copies of the inner loop are copied again with the outer loop, which
    // needs more labels than a function can have.
    fun nested(): u64 {
        let i = 0;
        let x = 0;
        while (i < 2) {
            let j = 0;
            while (j < 2) {
                x = x + 1;
                j = j + 1;
            };
            i = i + 1;
        };
        x
    }
    spec nested {
        pragma unroll = 256;
        ensures result == 4;
    }
}

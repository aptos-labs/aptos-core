// Loop-head evidence for a loop inside a loop which is unrolled by an explicit mark.
// flag: --inference
// flag: --loop-invariant-evidence=3
// flag: -T=20
module 0x42::loop_evidence_nested_unroll {
    // The inner loop runs once in every pass of the outer loop, with `x` 0 and then 2 at its entry.
    fun inner_of_unrolled(): u64 {
        let i = 0;
        let x = 0;
        while ({
            spec { invariant [unroll = 3] true; };
            i < 2
        }) {
            let j = 0;
            while (j < 2) {
                x = x + 1;
                j = j + 1;
            };
            i = i + 1;
        };
        x
    }
}

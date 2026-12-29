// Loop-head evidence for loop bodies whose blocks are not laid out in the order of their ids.
// flag: --inference
// flag: --loop-invariant-evidence=3
// flag: -T=20
module 0x42::loop_evidence_shapes {
    // The inner block continues in the block which increments `i`.
    fun nested_if(a: bool, b: bool): u64 {
        let i = 0;
        let x = 0;
        while (i < 2) {
            if (a) {
                if (b) {
                    x = x + 1;
                };
            };
            i = i + 1;
        };
        x
    }

    // `continue` gives the loop a second back edge.
    fun continue_loop(a: bool): u64 {
        let i = 0;
        let x = 0;
        while (i < 3) {
            i = i + 1;
            if (a) continue;
            x = x + 1;
        };
        x
    }

    // The back edge is one arm of the branch which ends the body.
    fun break_loop(n: u64): u64 {
        let i = 0;
        loop {
            i = i + 1;
            if (i >= n) break;
        };
        i
    }
}

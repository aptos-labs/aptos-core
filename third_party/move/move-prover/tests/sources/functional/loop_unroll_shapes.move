// exclude_for: lean
// The expected output of this test is specific to the Boogie backend.
// Loop shapes under unrolling. Every shape appears twice: `_ok` states what the function
// computes and must verify, `_incorrect` states something false and must be rejected.
module 0x42::loop_unroll_shapes {
    fun inc(x: u64): u64 {
        x + 1
    }

    fun below_two(i: u64) {
        assert!(i < 2, 1);
    }

    // The inner block does not end in a branch: it continues in the block which increments `i`.
    fun nested_if_ok(a: bool, b: bool): u64 {
        let i = 0;
        let x = 0;
        while ({
            spec { invariant [unroll = 4] true; };
            i < 2
        }) {
            if (a) {
                if (b) {
                    x = x + 1;
                };
            };
            i = i + 1;
        };
        x
    }
    spec nested_if_ok {
        ensures a && b ==> result == 2;
        ensures !(a && b) ==> result == 0;
    }

    fun nested_if_incorrect(a: bool, b: bool): u64 {
        let i = 0;
        let x = 0;
        while ({
            spec { invariant [unroll = 4] true; };
            i < 2
        }) {
            if (a) {
                if (b) {
                    x = x + 1;
                };
            };
            i = i + 1;
        };
        x
    }
    spec nested_if_incorrect {
        ensures a && b ==> result == 3;
    }

    // The inner block does not end in a branch: it continues in the block which increments `i`.
    fun nested_if_pragma_ok(a: bool, b: bool): u64 {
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
    spec nested_if_pragma_ok {
        pragma unroll = 4;
        ensures a && b ==> result == 2;
        ensures !(a && b) ==> result == 0;
    }

    fun nested_if_pragma_incorrect(a: bool, b: bool): u64 {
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
    spec nested_if_pragma_incorrect {
        pragma unroll = 4;
        ensures a && b ==> result == 3;
    }

    // As `nested_if`, with calls in the blocks.
    fun nested_if_call_ok(a: bool, b: bool): u64 {
        let i = 0;
        let x = 0;
        while ({
            spec { invariant [unroll = 4] true; };
            i < 2
        }) {
            if (a) {
                if (b) {
                    x = inc(x);
                };
            };
            i = inc(i);
        };
        x
    }
    spec nested_if_call_ok {
        ensures a && b ==> result == 2;
        ensures !(a && b) ==> result == 0;
    }

    fun nested_if_call_incorrect(a: bool, b: bool): u64 {
        let i = 0;
        let x = 0;
        while ({
            spec { invariant [unroll = 4] true; };
            i < 2
        }) {
            if (a) {
                if (b) {
                    x = inc(x);
                };
            };
            i = inc(i);
        };
        x
    }
    spec nested_if_call_incorrect {
        ensures a && b ==> result == 3;
    }

    // One conditional block.
    fun single_if_ok(a: bool): u64 {
        let i = 0;
        let x = 0;
        while ({
            spec { invariant [unroll = 4] true; };
            i < 2
        }) {
            if (a) {
                x = x + 1;
            };
            i = i + 1;
        };
        x
    }
    spec single_if_ok {
        ensures a ==> result == 2;
        ensures !a ==> result == 0;
    }

    fun single_if_incorrect(a: bool): u64 {
        let i = 0;
        let x = 0;
        while ({
            spec { invariant [unroll = 4] true; };
            i < 2
        }) {
            if (a) {
                x = x + 1;
            };
            i = i + 1;
        };
        x
    }
    spec single_if_incorrect {
        ensures a ==> result == 3;
    }

    // Both arms of a conditional.
    fun if_else_ok(a: bool): u64 {
        let i = 0;
        let x = 0;
        while ({
            spec { invariant [unroll = 4] true; };
            i < 2
        }) {
            if (a) { x = x + 1 } else { x = x + 2 };
            i = i + 1;
        };
        x
    }
    spec if_else_ok {
        ensures a ==> result == 2;
        ensures !a ==> result == 4;
    }

    fun if_else_incorrect(a: bool): u64 {
        let i = 0;
        let x = 0;
        while ({
            spec { invariant [unroll = 4] true; };
            i < 2
        }) {
            if (a) { x = x + 1 } else { x = x + 2 };
            i = i + 1;
        };
        x
    }
    spec if_else_incorrect {
        ensures !a ==> result == 3;
    }

    // The back edge is one arm of the branch which ends the body.
    fun break_loop_ok(n: u64): u64 {
        let i = 0;
        loop {
            spec { invariant [unroll = 5] true; };
            i = i + 1;
            if (i >= n) break;
        };
        i
    }
    spec break_loop_ok {
        ensures n == 3 ==> result == 3;
        ensures n == 0 ==> result == 1;
    }

    fun break_loop_incorrect(n: u64): u64 {
        let i = 0;
        loop {
            spec { invariant [unroll = 5] true; };
            i = i + 1;
            if (i >= n) break;
        };
        i
    }
    spec break_loop_incorrect {
        ensures n == 3 ==> result == 4;
    }

    // `continue` gives the loop a second back edge.
    fun continue_loop_ok(a: bool): u64 {
        let i = 0;
        let x = 0;
        while ({
            spec { invariant [unroll = 5] true; };
            i < 3
        }) {
            i = i + 1;
            if (a) continue;
            x = x + 1;
        };
        x
    }
    spec continue_loop_ok {
        ensures a ==> result == 0;
        ensures !a ==> result == 3;
    }

    fun continue_loop_incorrect(a: bool): u64 {
        let i = 0;
        let x = 0;
        while ({
            spec { invariant [unroll = 5] true; };
            i < 3
        }) {
            i = i + 1;
            if (a) continue;
            x = x + 1;
        };
        x
    }
    spec continue_loop_incorrect {
        ensures !a ==> result == 4;
    }

    // Two loops in sequence.
    fun two_loops_ok(): u64 {
        let i = 0;
        let x = 0;
        while ({
            spec { invariant [unroll = 3] true; };
            i < 2
        }) {
            x = x + 1;
            i = i + 1;
        };
        let j = 0;
        while ({
            spec { invariant [unroll = 3] true; };
            j < 2
        }) {
            x = x + 10;
            j = j + 1;
        };
        x
    }
    spec two_loops_ok {
        ensures result == 22;
    }

    fun two_loops_incorrect(): u64 {
        let i = 0;
        let x = 0;
        while ({
            spec { invariant [unroll = 3] true; };
            i < 2
        }) {
            x = x + 1;
            i = i + 1;
        };
        let j = 0;
        while ({
            spec { invariant [unroll = 3] true; };
            j < 2
        }) {
            x = x + 10;
            j = j + 1;
        };
        x
    }
    spec two_loops_incorrect {
        ensures result == 23;
    }

    // A loop in a loop.
    fun nested_loops_ok(): u64 {
        let i = 0;
        let x = 0;
        while ({
            spec { invariant [unroll = 3] true; };
            i < 2
        }) {
            let j = 0;
            while ({
                spec { invariant [unroll = 3] true; };
                j < 2
            }) {
                x = x + 1;
                j = j + 1;
            };
            i = i + 1;
        };
        x
    }
    spec nested_loops_ok {
        ensures result == 4;
    }

    fun nested_loops_incorrect(): u64 {
        let i = 0;
        let x = 0;
        while ({
            spec { invariant [unroll = 3] true; };
            i < 2
        }) {
            let j = 0;
            while ({
                spec { invariant [unroll = 3] true; };
                j < 2
            }) {
                x = x + 1;
                j = j + 1;
            };
            i = i + 1;
        };
        x
    }
    spec nested_loops_incorrect {
        ensures result == 5;
    }

    // A loop with an invariant in an unrolled loop.
    fun unroll_around_invariant_ok(): u64 {
        let i = 0;
        let x = 0;
        while ({
            spec { invariant [unroll = 3] true; };
            i < 2
        }) {
            let j = 0;
            while ({
                spec {
                    invariant j <= 2;
                    invariant x == 2 * i + j;
                };
                j < 2
            }) {
                x = x + 1;
                j = j + 1;
            };
            i = i + 1;
        };
        x
    }
    spec unroll_around_invariant_ok {
        ensures result == 4;
    }

    // The last invariant is preserved only while `i == 0`, so only the induction check in the
    // second pass of the outer loop fails. Without that check the false `result == 6` follows.
    fun unroll_around_invariant_incorrect(): u64 {
        let i = 0;
        let x = 0;
        while ({
            spec { invariant [unroll = 3] true; };
            i < 2
        }) {
            let j = 0;
            while ({
                spec {
                    invariant j <= 2;
                    invariant i == 0 ==> x == j;
                    invariant i >= 1 ==> x == 2 + 2 * j;
                };
                j < 2
            }) {
                x = x + 1;
                j = j + 1;
            };
            i = i + 1;
        };
        x
    }
    spec unroll_around_invariant_incorrect {
        ensures result == 6;
    }

    // An unrolled loop in a loop with an invariant.
    fun invariant_around_unroll_ok(): u64 {
        let i = 0;
        let x = 0;
        while ({
            spec {
                invariant i <= 2;
                invariant x == 2 * i;
            };
            i < 2
        }) {
            let j = 0;
            while ({
                spec { invariant [unroll = 3] true; };
                j < 2
            }) {
                x = x + 1;
                j = j + 1;
            };
            i = i + 1;
        };
        x
    }
    spec invariant_around_unroll_ok {
        ensures result == 4;
    }

    fun invariant_around_unroll_incorrect(): u64 {
        let i = 0;
        let x = 0;
        while ({
            spec {
                invariant i <= 2;
                invariant x == 2 * i;
            };
            i < 2
        }) {
            let j = 0;
            while ({
                spec { invariant [unroll = 3] true; };
                j < 2
            }) {
                x = x + 1;
                j = j + 1;
            };
            i = i + 1;
        };
        x
    }
    spec invariant_around_unroll_incorrect {
        ensures result == 5;
    }

    // A loop in a loop, the inner one left through `break` or through its condition.
    fun nested_break_ok(n: u64): u64 {
        let i = 0;
        let x = 0;
        while ({
            spec { invariant [unroll = 3] true; };
            i < 2
        }) {
            let j = 0;
            while ({
                spec { invariant [unroll = 3] true; };
                j < 2
            }) {
                if (j == n) break;
                x = x + 1;
                j = j + 1;
            };
            i = i + 1;
        };
        x
    }
    spec nested_break_ok {
        ensures n == 0 ==> result == 0;
        ensures n == 1 ==> result == 2;
        ensures n >= 2 ==> result == 4;
    }

    fun nested_break_incorrect(n: u64): u64 {
        let i = 0;
        let x = 0;
        while ({
            spec { invariant [unroll = 3] true; };
            i < 2
        }) {
            let j = 0;
            while ({
                spec { invariant [unroll = 3] true; };
                j < 2
            }) {
                if (j == n) break;
                x = x + 1;
                j = j + 1;
            };
            i = i + 1;
        };
        x
    }
    spec nested_break_incorrect {
        ensures n == 1 ==> result == 4;
    }

    // The back edge is one arm of the branch which ends the body.
    fun break_loop_pragma_ok(n: u64): u64 {
        let i = 0;
        loop {
            i = i + 1;
            if (i >= n) break;
        };
        i
    }
    spec break_loop_pragma_ok {
        pragma unroll = 5;
        ensures n == 3 ==> result == 3;
        ensures n == 0 ==> result == 1;
    }

    fun break_loop_pragma_incorrect(n: u64): u64 {
        let i = 0;
        loop {
            i = i + 1;
            if (i >= n) break;
        };
        i
    }
    spec break_loop_pragma_incorrect {
        pragma unroll = 5;
        ensures n == 3 ==> result == 4;
    }

    // `continue` gives the loop a second back edge.
    fun continue_loop_pragma_ok(a: bool): u64 {
        let i = 0;
        let x = 0;
        while (i < 3) {
            i = i + 1;
            if (a) continue;
            x = x + 1;
        };
        x
    }
    spec continue_loop_pragma_ok {
        pragma unroll = 5;
        ensures a ==> result == 0;
        ensures !a ==> result == 3;
    }

    fun continue_loop_pragma_incorrect(a: bool): u64 {
        let i = 0;
        let x = 0;
        while (i < 3) {
            i = i + 1;
            if (a) continue;
            x = x + 1;
        };
        x
    }
    spec continue_loop_pragma_incorrect {
        pragma unroll = 5;
        ensures !a ==> result == 4;
    }

    // Two loops in sequence.
    fun two_loops_pragma_ok(): u64 {
        let i = 0;
        let x = 0;
        while (i < 2) {
            x = x + 1;
            i = i + 1;
        };
        let j = 0;
        while (j < 2) {
            x = x + 10;
            j = j + 1;
        };
        x
    }
    spec two_loops_pragma_ok {
        pragma unroll = 3;
        ensures result == 22;
    }

    fun two_loops_pragma_incorrect(): u64 {
        let i = 0;
        let x = 0;
        while (i < 2) {
            x = x + 1;
            i = i + 1;
        };
        let j = 0;
        while (j < 2) {
            x = x + 10;
            j = j + 1;
        };
        x
    }
    spec two_loops_pragma_incorrect {
        pragma unroll = 3;
        ensures result == 23;
    }

    // A loop in a loop.
    fun nested_loops_pragma_ok(): u64 {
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
    spec nested_loops_pragma_ok {
        pragma unroll = 3;
        ensures result == 4;
    }

    fun nested_loops_pragma_incorrect(): u64 {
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
    spec nested_loops_pragma_incorrect {
        pragma unroll = 3;
        ensures result == 5;
    }

    // A loop with an invariant before an unrolled loop.
    fun invariant_then_unroll_ok(): u64 {
        let i = 0;
        let x = 0;
        while ({
            spec {
                invariant i <= 2;
                invariant x == i;
            };
            i < 2
        }) {
            x = x + 1;
            i = i + 1;
        };
        let j = 0;
        while ({
            spec { invariant [unroll = 3] true; };
            j < 2
        }) {
            x = x + 10;
            j = j + 1;
        };
        x
    }
    spec invariant_then_unroll_ok {
        ensures result == 22;
    }

    fun invariant_then_unroll_incorrect(): u64 {
        let i = 0;
        let x = 0;
        while ({
            spec {
                invariant i <= 2;
                invariant x == i;
            };
            i < 2
        }) {
            x = x + 1;
            i = i + 1;
        };
        let j = 0;
        while ({
            spec { invariant [unroll = 3] true; };
            j < 2
        }) {
            x = x + 10;
            j = j + 1;
        };
        x
    }
    spec invariant_then_unroll_incorrect {
        ensures result == 23;
    }

    // An unrolled loop before a loop with an invariant.
    fun unroll_then_invariant_ok(): u64 {
        let j = 0;
        let x = 0;
        while ({
            spec { invariant [unroll = 3] true; };
            j < 2
        }) {
            x = x + 10;
            j = j + 1;
        };
        let i = 0;
        while ({
            spec {
                invariant i <= 2;
                invariant x == 20 + i;
            };
            i < 2
        }) {
            x = x + 1;
            i = i + 1;
        };
        x
    }
    spec unroll_then_invariant_ok {
        ensures result == 22;
    }

    fun unroll_then_invariant_incorrect(): u64 {
        let j = 0;
        let x = 0;
        while ({
            spec { invariant [unroll = 3] true; };
            j < 2
        }) {
            x = x + 10;
            j = j + 1;
        };
        let i = 0;
        while ({
            spec {
                invariant i <= 2;
                invariant x == 20 + i;
            };
            i < 2
        }) {
            x = x + 1;
            i = i + 1;
        };
        x
    }
    spec unroll_then_invariant_incorrect {
        ensures result == 23;
    }

    // A call in the body aborts on the third iteration.
    fun abort_in_loop_ok(n: u64): u64 {
        let i = 0;
        while ({
            spec { invariant [unroll = 4] true; };
            i < n
        }) {
            below_two(i);
            i = i + 1;
        };
        i
    }
    spec abort_in_loop_ok {
        aborts_if n > 2;
        ensures result == n;
    }

    fun abort_in_loop_incorrect(n: u64): u64 {
        let i = 0;
        while ({
            spec { invariant [unroll = 4] true; };
            i < n
        }) {
            below_two(i);
            i = i + 1;
        };
        i
    }
    spec abort_in_loop_incorrect {
        aborts_if false;
    }
}

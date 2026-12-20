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
    spec nested_if(a: bool, b: bool): u64 {
        pragma opaque = true, aborts_if_is_partial = true;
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
    spec continue_loop(a: bool): u64 {
        pragma opaque = true, aborts_if_is_partial = true;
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
    spec break_loop(n: u64): u64 {
        pragma opaque = true, aborts_if_is_partial = true;
    }

}
/*
Inference diagnostics:
warning: WP inferred `vacuous` conditions after this loop without an invariant. The loop havoc left part of the inferred condition unconstrained. Add a loop invariant before relying on the inferred specification.
   ┌─ tests/inference/loop_evidence_shapes.move:10:16
   │
10 │         while (i < 2) {
   │                ^
   │
   = loop-invariant evidence (bounded to 3 completed back-edge traversal(s); diagnostic only)
   = source-visible loop-carried state: i, x
   = bounded WP status: exact within the displayed bound
   = bounded loop-head facts (for paths reaching each head):
       head[0]: head[0].i == 0
                head[0].x == 0
       head[1]: head[1].i == 1
                head[1].x == (if (!a || !b) 0 else 1)
       head[2]: head[2].i == 2
                head[2].x == (if (!a || !b) 0 else 2)
       head[3]: no source-level fact retained
   = seek a predicate which includes the entry facts and is preserved by one back-edge; bounded observations are not an invariant or a proof

warning: WP could not characterize the aborts of `loop_evidence_shapes::nested_if` exactly, so its emitted `aborts_if` clauses are a lower bound and the specification carries `aborts_if_is_partial`. Complete the abort behavior and remove that pragma before relying on the contract. Reasons:
  = an emitted abort condition is `vacuous` or relies on a `result_of` which is not related to the callee's actual result
   ┌─ tests/inference/loop_evidence_shapes.move:7:5
   │
 7 │ ╭     fun nested_if(a: bool, b: bool): u64 {
 8 │ │         let i = 0;
 9 │ │         let x = 0;
10 │ │         while (i < 2) {
   · │
18 │ │         x
19 │ │     }
   │ ╰─────^

warning: WP inferred `vacuous` conditions after this loop without an invariant. The loop havoc left part of the inferred condition unconstrained. Add a loop invariant before relying on the inferred specification.
   ┌─ tests/inference/loop_evidence_shapes.move:25:16
   │
25 │         while (i < 3) {
   │                ^
   │
   = loop-invariant evidence (bounded to 3 completed back-edge traversal(s); diagnostic only)
   = source-visible loop-carried state: i, x
   = bounded WP status: exact within the displayed bound
   = bounded loop-head facts (for paths reaching each head):
       head[0]: head[0].i == 0
                head[0].x == 0
       head[1]: head[1].i == 1
                head[1].x == (if (a) 0 else 1)
       head[2]: head[2].i == 2
                head[2].x == (if (a) 0 else 2)
       head[3]: head[3].i == 3
                head[3].x == (if (a) 0 else 3)
   = seek a predicate which includes the entry facts and is preserved by one back-edge; bounded observations are not an invariant or a proof

warning: WP could not characterize the aborts of `loop_evidence_shapes::continue_loop` exactly, so its emitted `aborts_if` clauses are a lower bound and the specification carries `aborts_if_is_partial`. Complete the abort behavior and remove that pragma before relying on the contract. Reasons:
  = an emitted abort condition is `vacuous` or relies on a `result_of` which is not related to the callee's actual result
   ┌─ tests/inference/loop_evidence_shapes.move:22:5
   │
22 │ ╭     fun continue_loop(a: bool): u64 {
23 │ │         let i = 0;
24 │ │         let x = 0;
25 │ │         while (i < 3) {
   · │
30 │ │         x
31 │ │     }
   │ ╰─────^

warning: WP inferred `vacuous` conditions after this loop without an invariant. The loop havoc left part of the inferred condition unconstrained. Add a loop invariant before relying on the inferred specification.
   ┌─ tests/inference/loop_evidence_shapes.move:37:17
   │
37 │             i = i + 1;
   │                 ^
   │
   = loop-invariant evidence (bounded to 3 completed back-edge traversal(s); diagnostic only)
   = source-visible loop-carried state: i
   = bounded WP status: exact within the displayed bound
   = bounded loop-head facts (for paths reaching each head):
       head[0]: head[0].i == 0
       head[1]: 1 < n ==> head[1].i == 1
       head[2]: 2 < n ==> head[2].i == 2
       head[3]: 3 < n ==> head[3].i == 3
   = seek a predicate which includes the entry facts and is preserved by one back-edge; bounded observations are not an invariant or a proof

warning: WP could not characterize the aborts of `loop_evidence_shapes::break_loop` exactly, so its emitted `aborts_if` clauses are a lower bound and the specification carries `aborts_if_is_partial`. Complete the abort behavior and remove that pragma before relying on the contract. Reasons:
  = an abort condition carried no usable information
   ┌─ tests/inference/loop_evidence_shapes.move:34:5
   │
34 │ ╭     fun break_loop(n: u64): u64 {
35 │ │         let i = 0;
36 │ │         loop {
37 │ │             i = i + 1;
   · │
40 │ │         i
41 │ │     }
   │ ╰─────^

Verification:
warning: WP inferred `vacuous` conditions after this loop without an invariant. The loop havoc left part of the inferred condition unconstrained. Add a loop invariant before relying on the inferred specification.
   ┌─ loop_evidence_shapes.enriched.move:10:16
   │
10 │         while (i < 2) {
   │                ^
   │
   = loop-invariant evidence (bounded to 3 completed back-edge traversal(s); diagnostic only)
   = source-visible loop-carried state: i, x
   = bounded WP status: exact within the displayed bound
   = bounded loop-head facts (for paths reaching each head):
       head[0]: head[0].i == 0
                head[0].x == 0
       head[1]: head[1].i == 1
                head[1].x == (if (!a || !b) 0 else 1)
       head[2]: head[2].i == 2
                head[2].x == (if (!a || !b) 0 else 2)
       head[3]: no source-level fact retained
   = seek a predicate which includes the entry facts and is preserved by one back-edge; bounded observations are not an invariant or a proof

warning: WP could not characterize the aborts of `loop_evidence_shapes::nested_if` exactly, so its emitted `aborts_if` clauses are a lower bound and the specification carries `aborts_if_is_partial`. Complete the abort behavior and remove that pragma before relying on the contract. Reasons:
  = an emitted abort condition is `vacuous` or relies on a `result_of` which is not related to the callee's actual result
   ┌─ loop_evidence_shapes.enriched.move:7:5
   │
 7 │ ╭     fun nested_if(a: bool, b: bool): u64 {
 8 │ │         let i = 0;
 9 │ │         let x = 0;
10 │ │         while (i < 2) {
   · │
18 │ │         x
19 │ │     }
   │ ╰─────^

warning: WP inferred `vacuous` conditions after this loop without an invariant. The loop havoc left part of the inferred condition unconstrained. Add a loop invariant before relying on the inferred specification.
   ┌─ loop_evidence_shapes.enriched.move:29:16
   │
29 │         while (i < 3) {
   │                ^
   │
   = loop-invariant evidence (bounded to 3 completed back-edge traversal(s); diagnostic only)
   = source-visible loop-carried state: i, x
   = bounded WP status: exact within the displayed bound
   = bounded loop-head facts (for paths reaching each head):
       head[0]: head[0].i == 0
                head[0].x == 0
       head[1]: head[1].i == 1
                head[1].x == (if (a) 0 else 1)
       head[2]: head[2].i == 2
                head[2].x == (if (a) 0 else 2)
       head[3]: head[3].i == 3
                head[3].x == (if (a) 0 else 3)
   = seek a predicate which includes the entry facts and is preserved by one back-edge; bounded observations are not an invariant or a proof

warning: WP could not characterize the aborts of `loop_evidence_shapes::continue_loop` exactly, so its emitted `aborts_if` clauses are a lower bound and the specification carries `aborts_if_is_partial`. Complete the abort behavior and remove that pragma before relying on the contract. Reasons:
  = an emitted abort condition is `vacuous` or relies on a `result_of` which is not related to the callee's actual result
   ┌─ loop_evidence_shapes.enriched.move:26:5
   │
26 │ ╭     fun continue_loop(a: bool): u64 {
27 │ │         let i = 0;
28 │ │         let x = 0;
29 │ │         while (i < 3) {
   · │
34 │ │         x
35 │ │     }
   │ ╰─────^

warning: WP inferred `vacuous` conditions after this loop without an invariant. The loop havoc left part of the inferred condition unconstrained. Add a loop invariant before relying on the inferred specification.
   ┌─ loop_evidence_shapes.enriched.move:45:17
   │
45 │             i = i + 1;
   │                 ^
   │
   = loop-invariant evidence (bounded to 3 completed back-edge traversal(s); diagnostic only)
   = source-visible loop-carried state: i
   = bounded WP status: exact within the displayed bound
   = bounded loop-head facts (for paths reaching each head):
       head[0]: head[0].i == 0
       head[1]: 1 < n ==> head[1].i == 1
       head[2]: 2 < n ==> head[2].i == 2
       head[3]: 3 < n ==> head[3].i == 3
   = seek a predicate which includes the entry facts and is preserved by one back-edge; bounded observations are not an invariant or a proof

warning: WP could not characterize the aborts of `loop_evidence_shapes::break_loop` exactly, so its emitted `aborts_if` clauses are a lower bound and the specification carries `aborts_if_is_partial`. Complete the abort behavior and remove that pragma before relying on the contract. Reasons:
  = an abort condition carried no usable information
   ┌─ loop_evidence_shapes.enriched.move:42:5
   │
42 │ ╭     fun break_loop(n: u64): u64 {
43 │ │         let i = 0;
44 │ │         loop {
45 │ │             i = i + 1;
   · │
48 │ │         i
49 │ │     }
   │ ╰─────^
*/

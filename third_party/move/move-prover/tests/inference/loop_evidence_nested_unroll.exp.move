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
    spec inner_of_unrolled(): u64 {
        pragma opaque = true, aborts_if_is_partial = true;
    }

}
/*
Inference diagnostics:
warning: WP inferred `vacuous` conditions after this loop without an invariant. The loop havoc left part of the inferred condition unconstrained. Add a loop invariant before relying on the inferred specification.
   ┌─ tests/inference/loop_evidence_nested_unroll.move:15:20
   │
15 │             while (j < 2) {
   │                    ^
   │
   = loop-invariant evidence (bounded to 3 completed back-edge traversal(s); diagnostic only)
   = source-visible loop-carried state: x
   = bounded WP status: partial
   = bounded loop-head facts (for paths reaching each head):
       head[0]: head[0].x == 0
       head[1]: head[1].x == 1
       head[2]: head[2].x == 2
       head[3]: no source-level fact retained
   = partial evidence: 2 loops in this function are unrolled; facts at a loop reached through an earlier one hold for that bounded prefix only
   = partial evidence: this loop lies in the body of an unrolled loop; the facts hold for the first pass of that loop only
   = seek a predicate which includes the entry facts and is preserved by one back-edge; bounded observations are not an invariant or a proof

warning: WP could not characterize the aborts of `loop_evidence_nested_unroll::inner_of_unrolled` exactly, so its emitted `aborts_if` clauses are a lower bound and the specification carries `aborts_if_is_partial`. Complete the abort behavior and remove that pragma before relying on the contract. Reasons:
  = an abort condition carried no usable information
   ┌─ tests/inference/loop_evidence_nested_unroll.move:7:5
   │
 7 │ ╭     fun inner_of_unrolled(): u64 {
 8 │ │         let i = 0;
 9 │ │         let x = 0;
10 │ │         while ({
   · │
21 │ │         x
22 │ │     }
   │ ╰─────^

Verification:
warning: WP inferred `vacuous` conditions after this loop without an invariant. The loop havoc left part of the inferred condition unconstrained. Add a loop invariant before relying on the inferred specification.
   ┌─ loop_evidence_nested_unroll.enriched.move:15:20
   │
15 │             while (j < 2) {
   │                    ^
   │
   = loop-invariant evidence (bounded to 3 completed back-edge traversal(s); diagnostic only)
   = source-visible loop-carried state: x
   = bounded WP status: partial
   = bounded loop-head facts (for paths reaching each head):
       head[0]: head[0].x == 0
       head[1]: head[1].x == 1
       head[2]: head[2].x == 2
       head[3]: no source-level fact retained
   = partial evidence: 2 loops in this function are unrolled; facts at a loop reached through an earlier one hold for that bounded prefix only
   = partial evidence: this loop lies in the body of an unrolled loop; the facts hold for the first pass of that loop only
   = seek a predicate which includes the entry facts and is preserved by one back-edge; bounded observations are not an invariant or a proof

warning: WP could not characterize the aborts of `loop_evidence_nested_unroll::inner_of_unrolled` exactly, so its emitted `aborts_if` clauses are a lower bound and the specification carries `aborts_if_is_partial`. Complete the abort behavior and remove that pragma before relying on the contract. Reasons:
  = an abort condition carried no usable information
   ┌─ loop_evidence_nested_unroll.enriched.move:7:5
   │
 7 │ ╭     fun inner_of_unrolled(): u64 {
 8 │ │         let i = 0;
 9 │ │         let x = 0;
10 │ │         while ({
   · │
21 │ │         x
22 │ │     }
   │ ╰─────^
*/

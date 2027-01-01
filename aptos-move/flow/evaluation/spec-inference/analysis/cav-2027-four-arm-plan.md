# CAV 2027 four-arm matrix analysis plan

This plan is locked before the matrix. It implements architect rulings #183853, #183998 (all six amendments), and #184141. The round manifest records this plan's commit hash, and the first matrix cell starts only after that commit. Pilot cells are not matrix cells and are not analysed under this plan.

## 1. Population and primary outcome

A **cell** is one target × arm × replicate within one model/configuration round. The four arms are `agent-pure` (P), `agent-plugin` (A), `hybrid-flexible` (HF), and `hybrid-guided` (HG). Rounds with different models or materially different configurations are reported separately, never silently pooled.

The analysis population is every scheduled, apparatus-valid matrix cell, including timeouts, token exhaustion, rejected candidates, and disqualified contracts. Exclusions are limited to invalid identity (section 5) and metric-specific telemetry gaps (section 6).

The **primary outcome is binary completion**: an independently accepted session within the common budget **and** every essential withheld mutant killed. In particular:

- timeout or token exhaustion before acceptance is not complete, even if its frozen candidate is later adequate;
- operational/checker failure, forbidden weakening, bytecode or edit-policy violation, or a surviving mutant is not complete;
- only an independently accepted session with no surviving mutant but at least one required mutant lacking a verdict is **unmeasured**, not demonstrated complete. The known non-complete cases above remain non-complete even when no mutation run exists.

Report three explicitly labelled completion analyses for every arm and confirmatory contrast:

1. **Primary, arm-level lower-bound scenario:** unmeasured counts as non-complete in the apparatus-valid denominator.
2. **Measured-only sensitivity scenario:** unmeasured cells are excluded, reproducing the v2 denominator and its pairwise missing-data handling.
3. **Arm-level upper-bound sensitivity scenario:** unmeasured counts as complete in the apparatus-valid denominator.

These are lower and upper bounds only on each individual arm's completion rate. Applying the same imputation to all arms yields common-imputation sensitivity scenarios, **not** mathematical bounds on left-minus-right contrasts or Holm results; different arms can have different unmeasured cells. Separately, for each confirmatory contrast, report two asymmetric extreme-assignment point estimates on the same fixed apparatus-valid paired support, leaving known outcomes unchanged:

- **Contrast upper bound:** the left arm's unmeasured cells count as complete and the right arm's as non-complete.
- **Contrast lower bound:** the left arm's unmeasured cells count as non-complete and the right arm's as complete.

Compute these with the task-weighted completion-difference estimand in section 4. They are the bounds of the contrast point estimate; compute no test and no interval for them. They do not replace the three common-imputation inferential scenarios. Show the unmeasured count separately in every case and recompute the confirmatory family under all three scenarios. If any confirmatory conclusion changes across the scenarios, state that in the paper's text, not only in a table.

Report each arm's raw complete/total count as well as the task-weighted contrasts below. A raw cell proportion is descriptive; no binomial interval over replicates is allowed.

## 2. Confirmatory comparisons

All contrasts are left minus right for completion differences, or left over right for resource ratios, so the direction is explicit in each table.

| family | arms | interpretation |
|---|---|---|
| C1 | A versus P | effect of the plugin bundle, with WP and inference-derived loop evidence absent in both arms |
| C2F | HF versus A | effect of adding WP under agent-chosen use |
| C2G | HG versus A | effect of adding WP under mandatory guided use |
| secondary | HG versus HF | guided versus flexible workflow among WP arms |
| secondary | HG versus P and HF versus P | end-to-end descriptive contrasts, not isolated WP effects |

C1, C2F, and C2G are the confirmatory family for binary completion, with Holm-adjusted two-sided p-values across these three. HF and HG are never pooled. HG−HF appears in the tactics sub-table as secondary. Pure versus plugin describes the plugin as a bundle; it does not attribute an effect to an individual hook, skill, or tool.

Completion may sit near the ceiling in the plugin arms. This changes nothing: no outcome, stratum, or confirmatory family may be added after the first matrix cell has run.

If a second model round is authorized, model comparisons are within arm and paired by `(task, replicate)`. They remain exploratory unless their family is separately locked before that round starts.

## 3. Resource outcomes and stratification

Cost, API-equivalent tokens, model turns, and prover calls are secondary outcomes. Candidate checks, wall time, and restricted time to accepted completion are additional descriptive outcomes.

The **headline resource effect per contrast is a ratio of task-weighted means, left over right**, with its task-bootstrap interval:

1. For each arm, average the metric over its apparatus-valid, metric-complete cells within each task, including failed and timed-out cells.
2. Average those per-task means with equal weight over the tasks represented in both arms of the contrast.
3. Divide the left-arm task-weighted mean by the right-arm task-weighted mean.

Report these ratios overall and separately in the two pre-round manifest strata: loop-free and loop-bearing. Use the same form for API-equivalent cost, token categories, model turns, and prover calls. A zero left-arm mean with a positive right-arm mean gives ratio zero. If the observed right-arm mean is zero, the ratio is **undefined**: report both arm means instead, never infinity, an epsilon-substituted ratio, or a dropped task. Absolute differences belong in the appendix. No secondary outcome receives significance wording: the text states only the estimate and its interval.

Because an arm that fails early can be cheap, also report per-arm **cost per complete cell**: total API-equivalent cost over the complete-telemetry cost cohort divided by complete cells in that same cohort. If the cohort or its complete-cell count is zero, this quantity is **undefined**, not zero or infinity. It is descriptive, without interval or significance claims. Disclose the cohort size and complete-cell count.

## 4. Resampling, estimands, and tests

Retain the v2 task-clustered design.

For binary completion and appendix absolute differences:

1. Pair arms within each `(task, replicate)` block.
2. For each task, average the observed replicate-level left−right differences for that contrast and metric.
3. Average those task means with equal weight over tasks.

For headline resource ratios, compute the ratio defined in section 3 rather than a mean of per-cell ratios. In every bootstrap draw, resample the same tasks jointly for all arms, outcomes, and strata so their dependence is preserved, then recompute the estimand. Use 10,000 two-sided 95% percentile bootstrap resamples with archived seed `20260907`. When the observed right-arm mean is positive, report the point ratio. The percentile interval is **undefined** if any bootstrap draw has a zero right-arm mean or no task represented in both arms, even when observed support is nonempty. Report empty-support draws separately from zero-denominator draws; either condition suppresses the interval, and both counts must be shown when both occur. Do not discard such draws, substitute epsilon, or fabricate a finite interval. If the observed data have no tasks represented in both arms, the point estimate and interval are both undefined.

For each confirmatory completion contrast, use a two-sided randomization test that independently flips the sign of the two-arm difference within each `(task, replicate)` block, with 10,000 draws and the same seed. Apply Holm across C1, C2F, and C2G. **This sign-flip test concerns the sharp null of no cell-level effect on the 26 observed tasks. The task-bootstrap interval is the analysis that speaks about tasks in general.** The paper must preserve this wording distinction. Significance comes only from Holm-adjusted tests, never from inspecting an unadjusted interval.

For pairwise differences, a block contributes only when both arms have that metric; a missing replicate does not erase the task's other observed replicates. For resource ratios, report the tasks and cells contributing to each arm's task-weighted means. Report the number of contributing blocks, tasks, and cells beside every estimate; never present reduced-support results as if they used the full matrix.

This preserves the independent unit specified in [`DESIGN.md`](../DESIGN.md) section 6 and implemented in [`codex_round_report.py`](codex_round_report.py).

## 5. Invalid apparatus identity

Identity is checked against the locked round manifest, including visible initial tree, configuration, controller/prompts, plugin, Flow/prover, model, and mutant identities. An apparatus identity must never change within a cell.

- Exclude an identity-invalid cell from all technical and resource analyses and from every paired block. Do not score its candidate, impute a result, or replace it with a selectively rerun success.
- If identity failure invalidates the shared round configuration rather than an isolated cell, invalidate the affected round segment as a whole; do not mix versions in one confirmatory round.
- Report invalid cells by arm, target, replicate, reason, and identity field. Their artifacts remain archived.
- A permitted infrastructure retry under the same locked identity is one cell: accumulate its resource use across attempts and retain the attempt history. It is not a fresh replicate.

Apparatus invalidity is not an agent failure; ordinary timeout, verifier failure, and contract rejection remain outcomes. See [`DESIGN.md`](../DESIGN.md) section 7.

## 6. Partial telemetry

Telemetry completeness is independent of technical validity. Keep a technically valid cell in completion and mutant analyses even if usage is incomplete.

Reconcile request/message IDs and attempts before declaring a gap. A missing turn- or session-level total does **not** exclude a metric when the complete request-level ledger reconstructs it. If a metric remains incomplete:

- exclude the cell only from the affected token, cost, timing, turn, or prover-call summaries; never enter zero;
- retain all unaffected outcomes and metrics;
- follow the metric-specific support rules in section 4;
- disclose missing cells and contributing counts by arm and contrast, and investigate differential missingness before interpreting resource effects.

The v2 evidence motivates this distinction: three Terra cells and one Sol cell lacked failed-attempt turn totals, but all requests were recorded and priced, so their costs remained usable ([`round-8.md`](../results/corpus-v4/round-8.md), operational notes in both model sections).

Costs in the paper are API-equivalent, computed from archived vendor list-price token classes; the agent CLI's dollar figure is never used. Genuine non-task startup warmups are archived and excluded identically in every arm. Timeouts and valid retries consume budget and remain in resource summaries.

## 7. Supplemental timeout analysis

At wall-time or token exhaustion, interrupt and drain under the common rule, freeze and hash the exact post-stop candidate before retries or cleanup, and archive the final files, diff, terminal reason, and telemetry. The primary outcome remains non-complete.

Offline, on that exact frozen hash, rerun the independent parse, edit-policy, weakening, bytecode, and clean-proof checks. Only a candidate that parses, passes policy, and passes the unmutated clean proof is eligible for supplemental mutation scoring. Run the same withheld mutants under the same VC ceiling as accepted cells.

Report in a separate timeout table: timed-out cells, eligible frozen candidates, all-mutants-killed candidates, surviving-mutant candidates, and unmeasured candidates. There is no adequacy score when the clean proof fails, and no exploratory partial or per-obligation score. Supplemental adequacy never changes primary completion, operational-success counts, or confirmatory contrasts. Eligibility and scores use only post-session evidence and are never fed back to the agent.

## 8. Reporting, legacy disclosure, and open owner choices

For every arm report scheduled, identity-valid, complete, non-complete, unmeasured, timed-out, and telemetry-incomplete cells, plus the effective denominator for every table and bound. Archive the locked plan, manifests, frozen candidates, independent-checker outputs, per-mutant verdicts, request ledger, derived cells, and deterministic table-generation inputs so every number is replayable.

New tables use new matrix rounds only. If any v3 result is retained elsewhere in the paper, disclose that v3's `agent-only` arm could expose inference-derived loop evidence; it is not a clean no-WP baseline under the new treatment definition (ruling #183853 item 1).

Two choices remain with the owner: the repetition count/matrix budget, and whether a second model round runs. They do not change any definition above. A second round's model comparison is exploratory unless its family is locked before that round.

## 9. Execution

All four arms of one `(task, replicate)` block run on the same worker under the same concurrency setting. The arms' order or start within the block is determined by an archived seed, never by arm name; archive both the seed and the resulting schedule. Workers may differ between blocks, but a block whose arms ran on different workers is apparatus-invalid under section 5. A concurrency mismatch within a block is likewise apparatus-invalid.

Each cell records its worker, configured concurrency, actual concurrent cell count and number of other cells running concurrently in its container, and that `/proc` was shared. Missing or inconsistent execution records cannot establish apparatus identity. The paper's setup and threats to validity disclose the shared `/proc` execution model and concurrent-cell accounting.

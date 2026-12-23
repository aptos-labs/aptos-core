# Simple-IT in Forge

This experiment replaces the round manager on a fresh validator swarm.
It checks that voting by validator count and voting by stake select exactly
the same quorums in every epoch. The swarm starts with equal stakes. The
first block can trigger reconfiguration and distribute unequal proposer
rewards. The heaviest 2f validators must still fall short of a stake quorum
and the lightest 2f+1 must reach it. Otherwise the engine refuses to start.
Only a binary built with both `simple-it` and `failpoints` may enable
`consensus.simple_it_checkpoint_blocks`. The default is off. The experiment is
unsuitable for an existing chain.

## What decides block order

The implementation follows the non-speculative protocol in figures 2 and 4 of
[Simple-IT](https://arxiv.org/abs/2606.14404). It uses Aptos validator network
peer authentication. No forwarded message carries a transferable vote.

* The proposer rotates once per round. The leader sends the proposal body once.
  ECHO and READY carry its hash. A process sends READY on 27 matching ECHOs
  or 14 matching READYs in the 40-validator suite. Delivery requires 27 READYs
  and the matching proposal body. A relay may supply a missing body, never the
  leader's authority to start an ECHO.
* A safe proposal extends a safe parent and skips only disabled rounds. The
  process votes COMMIT once or raises a timeout once. When the current
  proposal becomes safe, it casts any eligible vote before ordering, even
  when the COMMIT quorum arrived first. It advances after voting or timing
  out on a safe proposal, or upon disablement. A later COMMIT quorum can
  order ancestors.
* A process sends ACCEPT for a timeout after 27 timeout votes or 14 ACCEPTs.
  It disables the round after 27 ACCEPTs. The timeout and COMMIT sender sets
  count unique authenticated peers.
* The execution pipeline uses unsigned parent and order descriptors locally.
  These have no certificate authority. The node never relaxes QC signature
  verification. The actual executed LedgerInfo still needs an ordinary BLS
  quorum for storage and state sync.

## Checkpoints and keys

Each SLH-DSA-SHA2-192s share signs a domain-separated digest of the epoch
genesis ID and the executed LedgerInfo. Checkpoint heights count ordered
ancestors, excluding disabled rounds. Epoch-ending blocks also qualify.
Checkpoint collection is asynchronous and does not gate new proposals.

| Validator configuration | Identity check | Required for a history import |
| --- | --- | --- |
| No `consensus.simple_it_key_dir` | A new SLH key generated on startup, bound to the validator address, epoch and genesis ID by BLS | Signed execution proof. Any attached SLH certificate must also verify. |
| Pinned `consensus.simple_it_key_dir` | The same binding plus a match against a separately provisioned registry | Both the execution proof and SLH quorum over exactly the same LedgerInfo |

For a pinned epoch E, provision `<dir>/E/validators.bcs` as a BCS-encoded
`BTreeMap<AccountAddress, Vec<u8>>` containing one distinct SLH verification
key per validator. Each node needs only its own raw 96-byte
`<dir>/E/signing.key` with owner-only permissions on Unix. Startup checks
membership, key format, local key agreement and a sign/verify self-test.
Missing, duplicate or mismatched keys stop startup. Pinning assumes all
operators receive the same authenticated registry. The local swarm helper
generates disposable test keys. There is no production key distribution,
custody, rotation or registry agreement mechanism here.

Three blocking workers share the immutable stateless key. Each sends its
16,224-byte signature and key binding to f+1 rotating collectors (14 of 40).
A collector checks peer identity, domain and signature. It saves a certificate
when it has a matching local statement and 27 distinct valid shares. Imports
recheck the target, signer uniqueness, voting power and every signature.
Collector counts include multiple observations of one height. Once every
two seconds a collector can request missing shares for one incomplete round.
Peers rate-limit requests and reply with their stored share. On restart,
a collector seeds recent unfinished rounds from its own saved shares.
Remote votes are transient. No timer guarantees a certificate at every height.

## Durable state and restart

A validator keeps one synchronous SchemaDB journal per epoch under its data
directory. The header binds the schema version, author, epoch state, genesis
block, checkpoint interval and optional registry. Each ECHO body and send
lock reaches the journal before broadcast. The actor saves the ordered path
before passing it to execution. Startup rebuilds the committed execution
window from the local ledger, accumulator, epoch proof and archived blocks.
It restores only local sends, without inferring safety or delivery. A missing
or incompatible journal on a non-fresh ledger stops startup. Never remove
the marker or copy an old journal into a live signer.

For local execution, the serialized commit futures stage eligible statements
under their covering proof before committing that proof to AptosDB. This
includes ancestors committed as a prefix. After commit, one journal batch
publishes the proof and pending jobs and removes the staging record. A
same-epoch restart can finish that batch when the committed tip matches
exactly. A different tip does not release staged signatures. A pending row
remains on disk while signing. Completion replaces it with the share in one
batch. This requires a single writer and intact local storage. The databases
do not share a transaction. The journal has no rollback protection, quota,
compaction policy for old records or supported cross-version migration.

## Repair and limits

The failpoint `consensus::process::any` drops inbound consensus messages.
A lagging node requests the original senders' signals and missing bodies.
The sender can read its own earlier messages from disk. A separate execution
timer requests a proof if ordering advanced ahead of execution. A proof alone
must match a locally ordered block ID and have a valid execution quorum.
It cannot supply a new ordered block.

A history reply starts at the requester's ordered ID. The receiver checks
the full parent chain, proposer, payloads, timestamps and terminal proof.
The memory cache and each archive reply cover at most 1,536 ordered blocks.
The journal can serve earlier segments. The reply aims for 2 MB or 16 MB
for a gap of at least 64 rounds. In pinned mode the sender can pass the soft
budget to find its first usable certificate. The scan stops at 30 MiB of
stored path data and the serialized reply must fit 32 MiB. A missing
certified boundary within those limits can stall repair.

A same-epoch repair spanning at least 50,000 ledger versions or 128 blocks
can use state sync after the tip and ancestry pass validation. Shorter
segments, epoch-ending targets and paths missing the execution window use
replay. Before aborting execution the actor saves the path and proof and
builds the window. While running, it retries only that target and suspends
voting until the committed LedgerInfo and accumulator match. An operation
that never returns can stall epoch shutdown.

Only a verified SLH target authorizes reconstruction of historical signing
jobs. For each boundary the validator checks the committed block event,
height, round, timestamp and ID, then reads the accumulator at the block's
final version. One batch publishes all recovered jobs and clears the sync
intent. A restart at the exact target can finish this step. Imports with
only BLS evidence count missed boundaries in `state_sync_skipped_checkpoint`.
Report storage RPC bytes with consensus egress, since state sync shifts
traffic between protocols.

The suite disables optimistic batches and extends Quorum Store retention
after expiry from 60 to 600 seconds. Proof validity is unchanged and batch
store quotas still apply. The epoch lasts one hour after initial
reconfiguration. Timeout doubles after each complete leader rotation
without ordering. Repair continues on the initial timeout. The actor defers
future-dated blocks until the local clock catches up.

## Production blockers

Keep this experiment disabled on existing networks. Ordinary state sync,
validator channel authentication, execution proofs, epoch transitions and
Quorum Store still rely on classical cryptography. Pinning only strengthens
the checkpoint and history path. A production migration needs an authenticated
registry and network upgrade, support for the actual stake distribution,
a trusted bootstrap and recovery protocol, and a qualified signer service.
Independent rollback detection, bounded disk retention with archival
availability, crash testing across both stores and live epoch transitions,
and a proof connecting the actor to the model remain open. A warm restart
can fail if ordinary sync moved the ledger beyond the local archive. The
process tests do not exercise disk loss, competing instances, interrupted
epoch handoff or every intermediate state of a transfer. See the
[proof scope](formal/README.md).

### Suggested rollout sequence

1. Exercise a separately provisioned registry on a multi-epoch private
   test network. Compare checkpoint hashes and signer coverage against
   independently read execution roots. Test key rotation, partial registry
   rollout, state pruning, restart during transfer and total disk loss.
2. Validate the target network's exact validator weights and churn before
   activation. If the count and stake tests disagree, the current protocol
   cannot run. A weighted replacement needs its own safety and liveness
   proof and an implementation review.
3. Run shadow checkpointing against ordinary consensus without granting
   it ordering authority. Monitor per-height coverage, oldest pending job,
   signing throughput, disk growth, catch-up time and total egress. Verify
   that an independent client can bootstrap and follow epoch changes.
4. Rehearse a coordinated activation and rollback at authenticated epoch
   boundaries, including an unavailable validator and an out-of-date
   binary. Preserve the durable send locks across restarts. Never switch
   an individual voter between protocols in the middle of an epoch.

These are proposed release gates. The experiment implements neither a live
migration nor a rollback procedure.

## Reproduce

Use the package-level optimization below for local validator timing tests.
Generic SLH signing is instantiated inside the consensus crate. An
unoptimized node finished ledger repair but missed the 120-second signing
deadline with 18 shares complete and 79 jobs still pending. Keep the
deadline and fault schedule unchanged across runs.

```sh
cargo test -p aptos-consensus --lib --features simple-it,failpoints simple_it
cargo test -p aptos-forge-cli simple_it_isolated_helm_config
cargo --config 'profile.dev.package.aptos-consensus.opt-level=2' build --locked -p aptos-node --features failpoints,simple-it,smoke-test
SMOKE_TEST_BIN_DIR="$PWD/target/debug" cargo test -p smoke-test --lib --features simple-it simple_it_ -- --ignored --nocapture --test-threads=1
```

Build the Forge validator with `failpoints,simple-it`. Use 40 validators, zero
full nodes, a 390-second duration and the matching runner image.

| Forge suite | Checkpoint interval in blocks | Inbound faults |
| --- | ---: | --- |
| `simple_it_40` | 8 | 13 rotating every 53 seconds |
| `simple_it_40_16` | 16 | 13 rotating every 53 seconds |
| `simple_it_40_healthy` | 8 | None |

Report compressed consensus bytes separately from serialized per-message
counts. The latter include Simple-IT repairs and checkpoint signatures.
Compare throughput, committed cadence, longest stall and catch-up alongside
egress. A low byte count during a stalled chain is not a performance win.

## Rotating omission results on December 22, 2026

Both repeat runs used the validator and runner images built from
`df75fdda72f6f97e2bdc4650c33246181d3759a5` with `failpoints,simple-it`.
The suite was `simple_it_40` on `aptos-forge-3`, with 40 validators,
zero full nodes, maximum offered load, 390 seconds and a checkpoint every
eight blocks. The test rotates the 13 validators dropping inbound consensus
messages every 53 seconds. All 27 reachable validators are needed for a quorum.
The earlier [replay run](https://github.com/aptos-labs/aptos-core/actions/runs/51005187664)
used `b6e44f6898` and the same suite.

| Measurement | Replay | [State sync A](https://github.com/aptos-labs/aptos-core/actions/runs/51109073115) | [State sync B](https://github.com/aptos-labs/aptos-core/actions/runs/51113787076) |
| --- | ---: | ---: | ---: |
| Checks passed | 4/5 | 5/5 | 5/5 |
| Rounds in six successive windows | 193, 103, 102, 67, 14, 94 | 165, 124, 99, 103, 73, 78 | 185, 118, 104, 88, 66, 61 |
| Largest observed gap at a window boundary, ledger versions | 550,413 | 743,337 | 745,464 |
| Ledger TPS during rotation | 2,062 | 3,101 | 3,004 |
| Final catch-up, seconds | 25 | 26 | 21 |
| Committed blocks per second over sampled chain | 5.209 | 5.853 | 5.682 |
| Encoded consensus outbound GB | 16.21 | 17.60 | 17.30 |
| Encoded storage RPC outbound GB | Unmeasured | 20.58 | 19.62 |
| State sync operations across validators | 0 | 35 | 39 |
| Block imports via state sync across validators | 0 | 4,964 | 5,117 |
| Checkpoint heights skipped by those imports, summed across validators | 0 | 620 | 639 |
| Maximum pending signatures on one pod at final sample | 2 | 5 | 3 |

Ledger TPS divides the sum of cycle transaction counts by the sum of measured
cycle durations. Cadence and outbound bytes include bootstrap. Storage RPC
bytes include normal polling and requests and responses across all validators.
The replay run did not record this metric, so total egress savings cannot be
inferred. Block imports and skipped heights can include the same block on
different validators. No signing queue drops were reported in either repeat.

The slowest windows beat the minimum of 26 rounds, and final catch-up
finished inside the 30-second limit. The longest stalls were still 29.56
and 33.13 seconds. Emitter p99 latency reached 39.3 and 47.1 seconds.
These runs provide evidence for this omission schedule only. They do not
establish checkpoint completeness, arbitrary Byzantine liveness or safe
crash recovery. See the [assumptions and proofs](formal/README.md).

## Durable recovery results on December 23, 2026

Both runs used `simple_it_40` on `aptos-forge-3` with 40 validators, zero
full nodes, maximum offered load, 390 seconds, 13 rotating inbound omissions
and a checkpoint every eight ordered blocks. Both used the BLS-bound
configuration without a pinned registry. The second build staged jobs before
ledger commit and restored recent collector retries on restart. These runs
did not deliberately restart validators.

| Measurement | [Journal and backfill, b9147a86d2](https://github.com/aptos-labs/aptos-core/actions/runs/51386161092) | [Staged commits, 7f6fd749cc](https://github.com/aptos-labs/aptos-core/actions/runs/51389756008) |
| --- | ---: | ---: |
| Forge checks passed | 5/5 | 5/5 |
| Rounds per 53-second window | 167, 113, 95, 62, 66, 75 | 161, 103, 105, 75, 68, 69 |
| Largest observed window-boundary gap, ledger versions | 669,360 | 672,415 |
| Ledger TPS during rotation | 2,881 | 2,988 |
| Emitter committed TPS | 3,275 | 3,409 |
| Committed blocks per second over sampled chain | 4.235 | 4.519 |
| Longest non-epoch stall, seconds | 32.31 | 28.95 |
| Emitter p99 latency, seconds | 43.2 | 39.7 |
| Final catch-up, seconds | 25 | 24 |
| Encoded consensus outbound GB | 18.08 | 16.25 |
| Encoded storage RPC outbound GB | 18.95 | 20.27 |
| Checkpoint message GB before compression | 5.05 | 2.47 |
| Shares replayed | 185,787 | 18,441 |
| History replies with verified SLH certificates | 35 | 45 |
| State sync operations | 45 | 58 |
| Blocks imported via state sync | 4,318 | 4,499 |
| Checkpoint jobs reconstructed | 514 | 499 |
| Checkpoint boundaries skipped | 37 | 73 |
| Scheduled jobs / signed jobs at final sample | 8,917 / 8,830 | 9,654 / 9,616 |
| Maximum pending jobs on one pod at final sample | 4 | 5 |

The two encoded traffic categories summed to 37.03 and 36.51 GB before
rounding. The serialized checkpoint count overlaps consensus traffic and
cannot be added to that total. The samples include bootstrap and differ in
elapsed time. One run per build cannot isolate the causes of the observed
change in share replays, throughput or egress. A verified history reply can
lead to ordinary replay or state sync. Restored jobs and skipped boundaries
are summed across validators. Neither count establishes the number of
distinct certified heights. Forge allows BLS-only imports in this configuration.

### Local fault tests

All six four-validator tests passed on the optimized build with the same
runtime as `7f6fd749cc`. The 135-second isolation test injected one failed
transfer, imported 390 blocks, restored 49 signing jobs and skipped zero.
After rotation the recovered validator was required for a quorum. The nodes
agreed at ledger version 1,701. The pinned tests used 32-block intervals and
restored six jobs each with zero skipped, including the process restart
after a failed sync attempt. The other tests covered a short outage, a loss
of quorum followed by three rotations, and a restarted voter required for
progress. Each compared ledger accumulator roots at a common version.

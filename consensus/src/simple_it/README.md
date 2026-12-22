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

## Checkpoints

Each validator generates a fresh private SLH-DSA-SHA2-192s key from OS entropy.
Its BLS key binds the SLH verification key, validator address, epoch and epoch
genesis ID. After execution commits, each validator signs a domain-separated
digest of the epoch genesis ID and the LedgerInfo at the selected chain height.
This schedule counts committed ancestors and excludes skipped rounds. Signing
runs on up to three blocking tasks sharing an immutable stateless signing
key. The digest queue covers one retained history window, with a minimum
of 64 entries. When the queue fills, the checkpointer drains a completion
before reading more events. A local commit waits for channel capacity
while the consensus actor continues processing timers and messages.
The incoming execution callback stream remains unbounded. Sustained signer
overload can cause lag or memory growth. Forge checks saturation and pending
work separately. No certificate is required for the next proposal.

Each signer sends to f+1 rotating collectors (14 of 40), so at least one
collector is correct with at most f static faults. This costs additional
egress. Delivery and processing of shares are best effort. A certificate is counted once per
collector after it has committed the matching ledger and obtained 27 distinct
valid shares. Metrics sum collector observations, so they do not count unique
checkpoint heights. Checkpoint traffic includes the key binding. Recent shares
are in memory. The experiment does not serve archival proofs or rely on
checkpoint delivery for ordering.

## Recovery and limits

The fault injection drops inbound consensus messages through the existing
`consensus::process::any` failpoint. The lagging validator requests the original
senders' signals and missing bodies. For longer gaps it can follow a contiguous
chain from its ordered root to a verified executed LedgerInfo. It verifies the
links, payloads and terminal proof before importing the chain. This path
depends on BLS. A separate execution-progress timer probes from the executed
round. If the node has already ordered the peer's tip, it can request just its
execution proof. The receiver requires a local block ID match and verifies
the signatures. History is bounded to 1,536 ordered blocks. There is no
unbounded recovery guarantee.

A same-epoch repair spanning at least 50,000 ledger versions or 128
blocks can use Aptos state sync after the signed tip and the complete
ancestry have passed validation. Small segments, epoch-ending targets
and segments missing the execution window use ordinary replay. The
sender aims for 2 MB per segment or 16 MB for a gap of 64 rounds or
more, with a 32 MiB serialized ceiling. The window is reconstructed
before aborting execution. After abort the actor retries only that
target and suspends voting until the local LedgerInfo and accumulator
match. An operation that never returns can stall epoch shutdown.

State sync counts the imported blocks toward checkpoint height but does
not produce local signatures for them. The metric
`state_sync_skipped_checkpoint` counts those height boundaries per node.
The signed-job backlog excludes them. Other local commits still depend on
delivery of their execution callbacks. A gap can reduce checkpoint coverage.
Report validator storage RPC traffic alongside consensus bytes, since
state sync can shift traffic between the two protocols.

The suite uses proof-backed or inline Quorum Store batches, disables optimistic
batch inclusion and uses a one-hour epoch after initial reconfiguration.
A lagging validator seeing a newer epoch requests an ordinary epoch proof.
The suite extends Quorum Store's post-expiration retention from 60 seconds
to 600 seconds for old payload fetches. Proof validity is unchanged. This
uses more storage and remains subject to the batch store quotas. It does not test stake changes, arbitrary
Byzantine payloads, individual slashing evidence, or persistent restart
recovery. A local marker prevents restarting the experimental signer in the
same epoch with lost vote history. A production design would need a durable
protocol journal, independently registered post-quantum keys, post-quantum
channel authentication and a verified checkpoint recovery protocol.

The timeout doubles after each full validator rotation without ordering.
Repair continues on the initial timeout schedule. The actor defers insertion
of future-dated blocks until local time catches up. See the [proof scope](formal/README.md)
for the precise fault and synchrony assumptions.

## Reproduce

```sh
cargo test -p aptos-consensus --lib --features simple-it,failpoints simple_it
cargo test -p aptos-forge-cli simple_it_isolated_helm_config
cargo build -p aptos-node --features failpoints,simple-it,smoke-test
SMOKE_TEST_BIN_DIR="$PWD/target/debug" cargo test -p smoke-test --lib simple_it_ -- --ignored --nocapture --test-threads=1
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

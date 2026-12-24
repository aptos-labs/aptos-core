# Simple-IT in Forge

This experiment replaces the round manager on a fresh validator swarm.
Each epoch uses the Aptos validator set and its positive voting powers.
For total power W, a quorum Q is floor(2W/3) + 1. A relay needs W − Q + 1.
Each authenticated sender contributes once per signal class, with matching
digests for ECHO and READY. Safety assumes strictly less than one third
faulty power across the epoch. A validator count alone cannot establish
that condition. The counts below describe 40 equal-stake validators.
Only a binary built with both `simple-it` and `failpoints` may enable
`consensus.simple_it_checkpoint_blocks`. The default is off. The experiment is
unsuitable for an existing chain.

## What decides block order

The implementation follows the non-speculative protocol in figures 2 and 4 of
[Simple-IT](https://arxiv.org/abs/2606.14404). It uses Aptos validator network
peer authentication. Pinned nodes also verify ML-DSA-65 signatures on
each Simple-IT message. A forwarded proposal can supply a missing body
but cannot cast a vote on behalf of its original sender.

* The epoch manager supplies the same proposer election as the BLS round
  manager. The leader sends the proposal body once before any replay.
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

## Proposer election and lookahead

The election supports the configured leader reputation, rotation, fixed
leader or per-round schedule. Live admission checks the authenticated sender,
elected author, capped suffix of failed leaders, epoch genesis, inline
transaction filter, payload proofs and batch limits. Validator transactions
must be enabled, expected by the epoch configuration and verified. Their
count and bytes consume the same block budget as user transactions.

The reputation implementation reads committed proposer successes, failures
and the configured seed. Simple-IT parent descriptors have no voter bits.
Consequently voter participation, chain health and subsequent leader choices
can differ from BLS, even for identical proposer histories. Future election
queries require the committed prefix through the configured exclusion lag.
A lagging replica cannot safely populate the live reputation cache from a
historical repair. It checks the authors belong to the committee and that
the skipped rounds form the exact required suffix. A relayed body must match
the delivered digest. A history path must link the ordered root to a verified
execution proof, including a matching checkpoint in pinned mode. Neither
path authorizes a new ECHO. Static elections are rechecked on repair too.

A validator can have one payload pull in progress. Pulls use the ordinary
proposal generator and run outside the ordering actor. Both the normal
round deadline and the 150 ms repair tick continue during a slow pull.

| Event | Action |
| --- | --- |
| Local ECHO for a parent extending the immediately preceding safe block | With optimistic transmission enabled, the elected next leader can pull a private draft. The pending parent contributes to transaction exclusion and backpressure without entering the block store. |
| Matching local READY while the parent round is still open | Recheck the parent, local election, child slot and backpressure. Journal the child ECHO and body before broadcasting the ordinary Simple-IT proposal. |
| READY for a different digest | The private draft cannot be announced on that evidence. |
| Parent becomes safe and gets our COMMIT before the pull completes | Keep the matching job for round entry and revalidate the safe descriptor before sending. |
| Timeout, disablement, state sync or a jump past the target | Drop private results. A published child keeps its lock and may itself time out if the parent cannot become safe. |
| Early reception disabled | Defer the validated next-round proposal until entering that round. Replay can supply a lost body after restart. |
| Restart | Restore the durable sends and echoed bodies. Discard all private work. Re-establish delivery and parent safety before voting. |

The counter `optimistic_prepared` counts started drafts. Only
`optimistic_proposal` counts broadcasts before entering the child round.
`prepared_proposal` counts drafts published at round entry or later.
`regular_proposal` tracks the ordinary path. Early ECHO and READY do not
permit early COMMIT or execution. Optimistic **batch** selection remains
disabled. Without a transferable parent signer set, a recovering validator
needs a proof of store or inline transactions to retrieve the payload.

## Checkpoints and keys

Each SLH-DSA-SHA2-192s share signs a domain-separated digest of the epoch
genesis ID, executed LedgerInfo, ordered height and rolling prefix digest.
The digest starts at the epoch genesis ID. Each step hashes a domain tag,
the previous digest, new height, round, block ID and timestamp using SHA3-256
over canonical BCS. Checkpoint heights count ordered
ancestors, excluding disabled rounds. Epoch-ending blocks also qualify.
Checkpoint collection is asynchronous and does not gate new proposals.

| Validator configuration | Identity check | Required for a history import |
| --- | --- | --- |
| No `consensus.simple_it_key_dir` | A new SLH key generated on startup, bound to the validator address, epoch and genesis ID by BLS | Replay requires an execution proof and verification of any attached SLH certificate. Fast sync requires both proofs. |
| Pinned `consensus.simple_it_key_dir` | The same binding plus pinned checkpoint and message keys | Both the execution proof and SLH quorum over exactly the same LedgerInfo |

### Pinned mode

Provision an independent key pair per validator, signature scheme and epoch.
For epoch E each node needs the following under `consensus.simple_it_key_dir`.

| Path | Contents |
| --- | --- |
| `E/validators.bcs` | Canonical BCS of `BTreeMap<AccountAddress, Vec<u8>>` with distinct SLH verification keys |
| `E/message-validators.bcs` | Canonical BCS of `BTreeMap<AccountAddress, MlDsa65PublicKey>` with distinct ML-DSA verification keys |
| `E/signing.key` | Validator's own 96-byte SLH signing key, owner-only on Unix |
| `E/message.seed` | Validator's own 32-byte ML-DSA seed, owner-only on Unix |
| `safety/` | Existing writable directory outside the node data directory, backed by independent persistent storage |

Startup checks membership, key format and agreement with the local keys.
The message domain includes the epoch state, genesis block, checkpoint
interval and both registries. Signatures cover the peer, epoch, round and
complete body, including history and repair messages. Each signature adds
3,309 bytes before encoding. The unpinned Forge suite omits these signatures.
The local swarm helper generates disposable keys only.

### Independent provisioning on Unix

Build the offline tool once. Each validator performs generation independently
in its own private root. Use a fresh epoch and substitute the operator's address.

```sh
cargo build --locked --release -p aptos-consensus --example simple_it_keys --features simple-it
tool=target/release/examples/simple_it_keys
mkdir -m 700 "$root"
"$tool" generate --root "$root" --author "$address" --epoch 3
```

The generator refuses to replace an existing epoch. For later epochs reuse
the same private root. Send only `3/registration.bcs` to the coordinator
and authenticate the printed address and fingerprint independently. The
coordinator checks membership against the expected validator set and
collects those authenticated lines in `roster.txt`. Each file in
`registrations/` should have its own name. Assembly requires a new output
directory and rejects missing, duplicate, substituted and wrong-epoch records.

```sh
"$tool" assemble --epoch 3 --interval 32 --roster roster.txt \
    --output public-3 registrations/*.bcs
```

The output contains only the two public maps. Verify the printed commitment
independently, stage it through governance and distribute those maps to each
validator's epoch directory. Mount the independent safety store separately.
Keep partially generated private directories offline pending manual recovery.
An untrusted roster defeats the fingerprint check. This utility provides
local file provisioning only. It does not provide remote signing, hardware
isolation or recovery from a compromised operator.

### Registry handoff

The optional `consensus.simple_it_registry_activation_epoch` requires pinned
keys. From that epoch onward validators require an exact match against the
on-chain `0x1::simple_it_registry::Registry` resource at epoch startup.
Before activation the operator must authenticate both public registries.
The standalone [Move package](registry) is exercised on a private genesis.
Publishing it and staging a digest for every epoch require framework
governance. It is absent from the standard framework bundle.

To compute the commitment from the canonical **public** files, run the
following with the epoch directory, epoch and checkpoint interval as arguments.

```sh
python3 - "$epoch_dir" "$epoch" "$interval" <<'PYTHON'
import hashlib, pathlib, struct, sys
directory = pathlib.Path(sys.argv[1])
payload = b"APTOS::SimpleItRegistry::v1" + struct.pack("<QQ", *map(int, sys.argv[2:]))
for name in ["validators.bcs", "message-validators.bcs"]:
    payload += (directory / name).read_bytes()
print(hashlib.sha3_256(payload).hexdigest())
PYTHON
```

The framework signer calls `set_for_next_epoch` with the next epoch and
the raw 32-byte digest. Staging a subsequent digest preserves the current
entry for restarting validators. A missing or mismatched required digest
stops startup. A commitment authenticates the manifest but does not distribute
keys or coordinate the initial change of consensus protocol.

### Checkpoint collection

Three blocking workers share the immutable stateless key. Each sends its
16,224-byte signature and key binding to rotating collectors
whose combined stake reaches the relay threshold (14 of 40 equal voters).
A collector checks peer identity, domain and signature. It saves a certificate
when it has a matching local statement and a quorum of distinct
valid shares by stake. Imports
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
do not share a transaction. Journal schema 8 binds the on-chain consensus
configuration, including proposer election, and rejects older formats.
Run a fresh swarm with one build. The checkpoint statement, pinned message
domain and repair messages changed together. There is no supported in-place
migration or mixed-version rollout.

Pinned nodes link sends, ordered paths, outbox publication and pruning to
an independent witness. Each update persists a previous and next position
in the local batch, then advances the witness before broadcast or signing.
Recovery accepts a matching position or a single linked, unpublished
successor. The next epoch must be consecutive. A restored old data directory
with an intact newer witness fails closed. Separate paths alone do not
ensure separate failure domains. Rollback of both stores, arbitrary disk
edits, copied signing keys and competing writers are outside this guarantee.

Pinned replicas can opt into `consensus.simple_it_history_blocks`. Leave
it unset on archival peers. A pruning pass retires 128 committed heights
at a time while retaining at least 6,144 heights and the execution window
plus one. An unresolved signing job in the prefix postpones the pass.
The same journal batch advances a permanent height and round floor and
removes expired records. The floor prevents revoting on discarded rounds.
This bounds ordinary active history under sustained signing progress.
It sets no hard disk quota for stalled rounds, pending jobs or old epochs.
A lagging node beyond all available history cannot recover this way.

## Repair and limits

The failpoint `consensus::process::any` drops inbound consensus messages.
A lagging node requests the original senders' signals and missing bodies.
The sender can read its own earlier messages from disk. A separate execution
timer requests a proof if ordering advanced ahead of execution. A proof alone
must match a locally ordered block ID and have a valid execution quorum.
It cannot supply a new ordered block.

A stalled validator probes up to three rotating peers per repair tick.
Each peer advertises its committed tip and a recent checkpoint that also
has an execution proof. The selector alternates between preferring the
highest such checkpoint above the ordered root and rotating through
remaining sources. It coalesces requests for the same root for 900 ms.
The advertised heights only affect scheduling.

If at least W − Q + 1 stake advertises progress beyond the current round,
the node can request up to eight rounds of durable votes every 300 ms
without waiting for its normal timeout. Each peer reads only its own
indexed sends and rate limits each requester to one batch per 200 ms.
Responses must be in increasing round order and fit the eight-round span.
The receiver feeds each signal through ordinary per-peer deduplication
and quorum checks. Periodic single-round replay remains available for
lost proposals. A relayed payload still requires a delivered digest.

A history reply starts at the requester's ordered ID. The receiver checks
the full parent chain, proposer, payloads, timestamps and terminal proof.
The memory cache and each archive reply cover at most 1,536 ordered blocks.
The journal can serve earlier segments. The reply aims for 2 MB or 16 MB
for a gap of at least 64 rounds. In pinned mode the sender can pass the soft
budget to find its first usable certificate. The scan stops at 30 MiB of
stored path data and the serialized reply must fit 32 MiB. A missing
certified boundary within those limits can stall repair.

A same-epoch repair spanning at least 50,000 ledger versions or 128 blocks
can use state sync only if both a BLS execution quorum and an SLH checkpoint
certify the same non-ending LedgerInfo. The direct path sends a 48-byte
link per omitted body and full blocks for the execution window. The
receiver extends its own durable prefix through every link and full block,
checks the resulting height and digest against the signed checkpoint,
and validates all supplied bodies and parent descriptors. State sync
provides the committed ledger through the target. Missing bodies can
never enter ordinary replay. The direct reply is bounded to 1,536 entries
and 30 MiB before envelope overhead. The archive first looks up the
round at the requester's ordered height plus 1,536, then searches for
a joint checkpoint at or below that round and the local commit tip.
Skipped rounds do not consume the block budget. Each segment has its
own signed endpoint. An endpoint more than 1,536 blocks ahead no longer
forces a full-history response. If the source cannot construct a segment,
the source tries ordinary history. Unpinned nodes may replay a separately
proven BLS-only suffix. Pinned imports always require both proofs.

Before aborting execution the actor saves the path, proof, certificate and
sync intent. The intent covers the ordered but unexecuted prefix plus
the incoming path, with a combined limit of 3,072 blocks. While running, the
actor retries the same target with voting suspended. It polls the transfer
and authenticated ingress concurrently. The FIFO holds at most 4,096
messages, 256 per validator, 32 MiB of encoded data and 32 rounds ahead
of the target. Overflow costs a replay. Buffered messages confer no vote
or delivery credit. They undergo ordinary validation again on dequeue.
The actor discards speculative work and reloads send locks above the
installed root before releasing the matching epoch, round and generation.
New checkpoint work pauses during transfer. Already committed signing
jobs may finish. Stop drains an in-flight call and leaves voting closed.
Missing or changed
intent, inconsistent ancestry, uncovered checkpoints, and mismatches in
the committed ledger or accumulator prevent a successful return. An
operation that never returns can stall epoch shutdown.

For each checkpoint boundary the validator checks the committed block
event, height, round, timestamp and ID, then reads the accumulator at the
block's final version. Existing statements must match. One batch publishes
all newly recovered jobs and clears the intent. On restart with an intent,
the node verifies both saved proofs and walks the saved path back to its
committed tip. With no progress it clears the plan. At an intermediate
tip with a complete execution window it reconstructs only the committed
prefix. If that window includes a compact link without a body, startup
must complete the saved authenticated target before building the tree. At the target it reconciles the whole range. An unrelated local
tip stops startup. Physical rollback of both stores is outside this model.

For completed repairs compare `state_sync_checkpoint_expected` with the
sum of `state_sync_checkpoint_existing` and `state_sync_checkpoint_restored`.
These process counters reset on restart. Timing histograms distinguish
archive reads, proof verification, path checks, plan persistence, pipeline
abort, transfer, restoration and replay submission. The sum across
validators includes overlapping work and cannot measure the critical path.
Report storage RPC bytes with consensus egress, since state sync shifts
traffic between protocols.

The suite disables optimistic batches and extends Quorum Store retention
after expiry from 60 to 600 seconds. Proof validity is unchanged and batch
store quotas still apply. The epoch lasts one hour after initial
reconfiguration. The timeout doubles after each committee-sized group of
unsuccessful rounds. The deadline runs independently of repair polling.
Repair continues on the initial timeout. The actor defers
future-dated blocks until the local clock catches up.

## Production blockers

Keep this experiment disabled on existing networks. The feature gates and
the normal consensus default remain in place. The following work remains before a live deployment.

1. Review the protocol, prove the actor refines the verified decisions
   under realistic scheduling, and validate epoch handoff and catch-up
   against the target network's stake distribution and churn.
2. Qualify a signer service, protect the witness independently, rehearse
   disk loss, interrupted epoch handoff, key compromise and stale replicas.
   Provide authenticated bootstrap and durable archival availability.
3. Audit and deploy registry governance and key distribution. Establish a
   post-quantum trust path for the transport, execution, state sync, epoch
   transitions and Quorum Store. These still use classical cryptography.
4. Measure pinned-mode throughput, queue stability, checkpoint coverage
   and total egress on a representative cluster. Rehearse coordinated
   protocol activation and rollback at authenticated epoch boundaries.
   Preserve durable locks across restarts. Never switch one voter between
   protocols in the middle of an epoch.

A warm restart can fail if ordinary sync moved the ledger beyond the local
archive. The [proof scope](formal/README.md) lists additional assumptions.

## Reproduce

Use the package-level optimization below for local validator timing tests.
Generic SLH signing is instantiated inside the consensus crate. An
unoptimized node finished ledger repair but missed the 120-second signing
deadline with 18 shares complete and 79 jobs still pending. Keep the
deadline and fault schedule unchanged across runs.

```sh
cargo test -p aptos-consensus --lib --features simple-it,failpoints simple_it
cargo test -p aptos-forge-cli
cargo run --locked -p aptos --bin aptos -- move test --package-dir consensus/src/simple_it/registry --skip-fetch-latest-git-deps
cargo --config 'profile.dev.package.aptos-consensus.opt-level=2' build --locked -p aptos-node --features failpoints,simple-it,smoke-test
SMOKE_TEST_BIN_DIR="$PWD/target/debug" cargo test -p smoke-test --lib --features simple-it simple_it_ -- --ignored --nocapture --test-threads=1
```

Build the Forge validator with `failpoints,simple-it`. Use 40 validators, zero
full nodes, a 390-second duration and the matching runner image. For the
long ceiling comparison set the duration to 900 seconds on both engines.

| Forge suite | Checkpoint interval in blocks | Inbound faults |
| --- | ---: | --- |
| `simple_it_40_bls` | Ordinary BLS | 13 rotating every 53 seconds |
| `simple_it_40` | 8 | 13 rotating every 53 seconds |
| `simple_it_40_no_opt` | 8, optimistic proposal transmission off | 13 rotating every 53 seconds |
| `simple_it_40_16` | 16 | 13 rotating every 53 seconds |
| `simple_it_40_healthy` | 8 | None |
| `simple_it_40_bls_healthy` | Ordinary BLS | None |
| `simple_it_40_ceiling` | 8, 2 GB Quorum Store disk quota per author | None |
| `simple_it_40_bls_ceiling` | Ordinary BLS, same 2 GB quota | None |

For the larger disk quota with rotating faults use `simple_it_40_rotation`
and `simple_it_40_bls_rotation`. Append `_4k` for a 4,000-output chunk
limit or `_4k_two_peers` for that chunk size with up to two concurrent
sources per request. These suites keep the original six windows, round
progress requirements, 30-second catch-up and 40-second stall limit.
A failed event read caused by the REST event index trailing the ledger
is retried after 50, 100 and 200 ms. Each attempt uses a fresh response.
Persistent errors fail the measurement and the test clears its injected
faults. No missing validator is excluded from the sample.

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

## Weighted and pinned recovery checks

All eight local scenarios passed on the validator built from `9645f27248`.
The ordinary BLS engine committed user transactions using the proven V2
batch path. A four-node Simple-IT swarm verified one pinned repair certificate
at version 829. A second swarm verified three at version 823 after restart
during a failed transfer. They recovered seven and six jobs respectively,
with zero skipped. With a 135-second isolation and an injected transfer
failure, the unpinned swarm synced 372 blocks, recovered 47 jobs, skipped
zero and agreed at version 1,693 after rotation.

A five-node private genesis included the registry package. Each validator
had independent keys for each epoch. A testnet governance transaction
staged the epoch 3 manifest during epoch 2. A validator with 100 of 260
initial stake units went offline after activation. The other four stayed
at version 82 during the observation interval. All five reached matching
roots at 190 after the restart. A second restart with a deliberately stale
journal and intact witness failed closed. Restoring the current journal
allowed agreement at 222. This exercise uses local testnet authority and
two directories on one machine. It does not establish physical independence
or a production governance rollout.

## Storage RPC comparison methodology

Use `simple_it_40_bls` for the ordinary BLS engine. Both suites use
`simple_it_proven_batches` in a dedicated Forge build. This requests the
V2 payload format and excludes all authors from optimistic batch selection.
The [first control](https://github.com/aptos-labs/aptos-core/actions/runs/51405201144)
disabled optimistic batches without installing the matching V2 pull provider.
The V1 fallback filtered out V2 batches, and the seed transactions expired.
All 1,854 sampled block intervals contained only two system transactions.
The 31,375,953 storage RPC bytes from that failed startup are excluded.

The storage metric sums `aptos_network_app_outbound_traffic_sum` with
`role="validator"`, `metric="size"` and `protocol_id="StorageServiceRpc"`.
It includes requests, replies, polling and bootstrap. The consensus counter
uses the consensus protocols separately. Adding these categories omits
other traffic such as mempool. Neither metric counts provider billing or
physical link overhead. The two reporters query at slightly different times.

For a workload-adjusted estimate, divide each counter by the sampled
number of block intervals times the mean ledger version delta. This includes
system transactions. For an estimate of recovery pressure, at each window
boundary measure each isolated node's gap to the maximum observed version.
Sum the change in those gaps during their isolation windows. This counts
the same version once per affected validator. This accumulated lag can be
resolved through either consensus replay or state sync. The logs do not
identify the number of downloaded versions.

### Matched 40-validator results on December 23, 2026

Both runs used `aptos-forge-3`, zero full nodes, maximum offered load,
390 seconds, ordinary BLS Quorum Store proofs, and the same 13 isolated
validators in each of six 53-second windows. The BLS control used the
ordinary round manager with slim votes and slim timeouts disabled. The
Simple-IT build selected the V2 proven-batch provider directly and the
later control selected that same provider through the Forge option.
Simple-IT checkpointed every eight ordered blocks. This run used BLS-bound
SLH keys without the pinned registries, ML-DSA messages or witness.

| Measurement | [BLS, 9645f27248](https://github.com/aptos-labs/aptos-core/actions/runs/51414470018) | [Simple-IT, 2e8b27f836](https://github.com/aptos-labs/aptos-core/actions/runs/51410229788) |
| --- | ---: | ---: |
| Forge checks passed | 4/5 | 5/5 |
| Rounds in successive omission windows | 568, 159, 107, 67, 45, 120 | 170, 113, 95, 44, 44, 84 |
| Ledger TPS during rotation | 4,977 | 2,686 |
| Sampled ledger transactions, approximate | 2,290,675 | 1,578,082 |
| Seconds between first and last sampled block | 478.786 | 566.307 |
| Sampled block rate per second | 8.551 | 4.245 |
| Cumulative isolated-validator lag growth in ledger versions | 20,546,096 | 11,103,291 |
| Encoded storage RPC outbound, GB | 25.438 | 17.951 |
| Encoded consensus outbound, GB | 24.096 | 15.957 |
| Sum of the two, GB | 49.535 | 33.908 |
| Storage RPC, kB per sampled ledger transaction | 11.105 | 11.375 |
| Consensus, kB per sampled ledger transaction | 10.519 | 10.112 |
| Sum of the two, kB per sampled ledger transaction | 21.625 | 21.487 |
| Storage RPC bytes per unit of accumulated lag | 1,238 | 1,617 |
| Final catch-up | Timed out after 30 s | 23 s |

GB and kB use decimal units. The BLS traffic reporter confirmed ordinary
votes and no Simple-IT messages. Its single failed check was final recovery.
Validator 22 was at 1,961,075 against a fixed target of 1,961,085 at the
deadline. The other 39 had reached the target. Those ten versions measure
the deficit against the target, not the distance to the moving chain tip.
The Simple-IT run recorded a 39.12-second stall, 48 state sync operations,
5,106 block imports, 606 reconstructed signing jobs and 44 checkpoint
boundaries skipped across validators. Its emitter reported 3,183 committed
TPS and 54.1-second p99 latency. The BLS run lacked a final emitter summary.

Simple-IT sent 29.4% fewer storage bytes while the sampled chain included
31.1% fewer ledger transactions. Storage per sampled transaction rose 2.4%.
The sum per transaction fell 0.6%. During the rotation itself ledger TPS
fell 46.0%. Differences in elapsed time, work and repair pressure limit
attribution. One pair of runs cannot establish a repeatable bandwidth
saving or predict the cost of pinned operation.

### Configured election and optimistic proposals on December 23, 2026

The two later runs used the same `simple_it_40` workload and deadlines.
Both used unpinned checkpoint keys, BLS execution proofs and proven V2
Quorum Store batches. The earlier BLS control sent ordinary votes and
optimistic proposals. Its reference numbers below come from that existing
run. The two Simple-IT revisions differ in how they schedule repair
requests. Several features changed together between the original build
and the first revision. These samples cannot isolate the effects of
individual changes or establish repeatability.

| Measurement | [BLS](https://github.com/aptos-labs/aptos-core/actions/runs/51414470018) | [Original Simple-IT](https://github.com/aptos-labs/aptos-core/actions/runs/51410229788) | [Lookahead, 335ce3eabb](https://github.com/aptos-labs/aptos-core/actions/runs/51429051539) | [Coalesced repair, 0bb339668c](https://github.com/aptos-labs/aptos-core/actions/runs/51437972697) |
| --- | ---: | ---: | ---: | ---: |
| Checks passed | 4/5 | 5/5 | 4/5 | 4/5 |
| Ledger TPS over six fault windows | 4,977 | 2,686 | 3,524 | 3,711 |
| First window ledger TPS | 10,104 | 3,984 | 4,571 | 9,778 |
| Remaining five windows ledger TPS | 3,952 | 2,427 | 3,315 | 2,497 |
| Whole-sample blocks per second | 8.551 | 4.245 | 5.770 | 7.686 |
| Encoded consensus outbound, GB | 24.096 | 15.957 | 20.891 | 20.601 |
| Encoded storage RPC outbound, GB | 25.438 | 17.951 | 19.612 | 20.593 |
| Combined kB per sampled ledger transaction | 21.625 | 21.487 | 21.667 | 21.332 |
| Validators below the final target at 30 seconds | 1 | 0 | 1 | 6 |
| Largest deficit against the fixed target in versions | 10 | 0 | 420,811 | 43,540 |

In the final sample, the first 53 seconds accounted for 17,393 of the
402,958 fewer ledger transactions than BLS. The remaining 95.7% of that
gap arose after rotation began. The previous revision had a much slower
first window and faster subsequent windows. The available counters do not
separate time spent waiting on consensus, downloading data or executing it.

| Validator counters across the swarm | 335ce3eabb | 0bb339668c |
| --- | ---: | ---: |
| Early proposals broadcast | 1,490 | 2,464 |
| Private drafts published at or after round entry | 552 | 496 |
| Ordinary proposals | 314 | 199 |
| Archive replies | 847 | 293 |
| Completed history repairs | 138 | 138 |
| Serialized SimpleITRepair messages, GB | 7.422 | 2.053 |
| State sync operations | 59 | 93 |
| State-synced blocks | 7,259 | 12,297 |
| Rebuilt checkpoint jobs | 892 | 1,505 |
| Skipped checkpoint boundaries | 25 | 35 |
| Largest pending signature count per validator at sampling | 3 | 4 |

Serialized message counts and bytes precede network compression. Do not add
them to the encoded egress numbers. The final run recorded 342 history
requests. Five validators reached 1,485,475 and one reached 1,491,570
against a target of 1,529,015. The revised run sent fewer archive replies
and still missed the recovery deadline. The previous
run missed by more versions on fewer nodes. Neither run qualifies for
production. The dedicated no-lookahead suite is available for a separate
ablation.

The final local build passed all ten Simple-IT swarm tests. Disabling early
reception yielded zero early broadcasts with transmission off and 65 with
transmission on. Both committees committed user traffic and agreed on roots.
A 32-block gap recovered by replay alone. The long unpinned outage synced
762 blocks after a forced retry, restored 34 signing jobs and skipped 61.
The two pinned recovery cases skipped zero. The weighted epoch transition
rejected a stale journal and recovered after restoring the current journal.
These checks cover local schedules and cannot substitute for a pinned
40-validator performance and recovery run.

### Interrupted sync and pinned rotation on December 23, 2026

Revision `a12b323504` passed 495 consensus library tests with nine ignored,
157 config tests, ten Forge CLI tests, and all twelve local Simple-IT
swarm tests. Kani verified twelve harnesses, Z3 checked 80 non-vacuous
obligations, and the one-round search visited 27,833 states. The verification
boundaries in [formal/README.md](formal/README.md) still apply.

The journal test reopened a six-block chain at all seven committed prefix
lengths with simulated database reads. The local tests used real validator
processes and pinned credentials. An earlier run passed eleven of twelve
tests. Its post-transfer restart test could finish the REST catch-up check
before consensus started because the downloaded ledger already satisfied
the target. The corrected test requires ten more versions beyond both the
source sample and the pre-crash ledger, then compares roots at that higher
version. It still requires a recorded restart and exactly one reconciled
intent. Six repeated restart cases passed on two builds with the journal
change. In the final full suite the post-transfer restart stopped at 1,009,
passed 1,019 and restored nine jobs. The pre-transfer restart stopped at
101, passed 835 and restored seven. Neither skipped a boundary.

The unpinned expired-batch test transferred 733 blocks after one forced
retry, restored 92 jobs and skipped zero. A second omission required the
returning node to participate. All nodes agreed at version 2,529. A separate
32-block gap used replay. The weighted swarm transitioned from epoch 2
to 3, stopped at version 84 below quorum and advanced to 192 after return.

The pinned rotation test first isolates two of four equal voters. It
restores quorum and then twice switches the isolated voter before the
previous one catches up. The following times measure when all three live
REST endpoints first pass the pre-switch version. The local timeout is
60 seconds per switch. The 30-second Forge check measures final catch-up
to a fixed target after faults end, a different condition.

| Local pinned run in execution order | First switch, s | Second switch, s | Extra replay requests across nodes |
| --- | ---: | ---: | ---: |
| Control A | 20.32 | 30.49 | 0 |
| Three-round lookahead A | 4.68 | 39.58 | 128 |
| Three-round lookahead B | 23.17 | 7.13 | 97 |
| Control B | Timed out | Unreached | 0 |
| Final full suite with lookahead | 3.86 | 45.61 | 146 |

Both controls use the interrupted-sync changes before replay lookahead.
The lookahead build also checks absolute height overflow. These are fresh
local swarms with different election histories. Other tests ran concurrently.
The samples do not establish a repeatable speedup. In the final suite
one validator alone initiated 137 extra replay broadcasts. A broadcast can
elicit multiple signed responses. Neither a latency bound nor a bandwidth
improvement follows from this experiment.

Three additional isolated runs sampled each validator's local REST ledger
version and checkpoint events about once a second. Each completed both
switches and agreed on a common root. The following rows are in run order.
Times come from the test's 200 ms progress checks. The event samples follow
a separate schedule and can straddle a commit.

| Pinned build | First switch, s | Second switch, s |
| --- | ---: | ---: |
| Three-round lookahead | 10.81 | 5.31 |
| Three-round lookahead | 5.10 | 9.18 |
| Control | 3.67 | 13.08 |

During the first switch of the first run, the returning replica reported
two verified checkpoint repairs by the 1.8 s sample. Between the 2.8 s
and 6.8 s samples its ordered counter grew from 137 to 153. Its ledger
stayed at version 574 through 9.8 s, while the source stayed at 667. Both
reported 673 at 10.9 s. No fast transfer occurred during this switch.
This rules out a slow state transfer as the sole explanation for local
delays. The counters cannot distinguish time waiting for a final ordering
quorum from time waiting on execution or its proof. These pinned local
observations do not explain the unpinned Forge timings.

### Checkpoint-backed state sync in the 40-validator workload

The runs use the same 390-second maximum-load configuration, 13 rotating
inbound omissions, 53-second windows, 30-second final catch-up limit,
proven V2 batches and zero full nodes on `aptos-forge-3`. Both Simple-IT
images checkpoint every eight ordered blocks. They use BLS-bound SLH keys
and omit pinned message authentication and the independent witness.
The new pinned replay schedule and crash recovery therefore need their own
qualification. The existing BLS reference predates these tests.

The [first attempt on a12b323504](https://github.com/aptos-labs/aptos-core/actions/runs/51465816083)
failed before the load test. Forge logged healthy versions for 39 validators.
Validator 37 refused REST connections for over 20 minutes. The runner log
does not establish why. This failed startup contributes no throughput or
egress measurement.

The [d37a691d6f run](https://github.com/aptos-labs/aptos-core/actions/runs/51449863984)
passed the final catch-up check in 23 seconds and failed the changing-quorum
test. The fourth window advanced 14 rounds against a minimum of 26. The
fifth had zero transaction and round progress. Validator 14 started that
window 933,008 ledger versions behind. All 27 reachable validators ended
at the starting tip of 1,285,995. Endpoint snapshots cannot tell when the
last returning validator caught up or when it could vote again.

In that run, 60 state transfers covered 9,112 blocks. The outbox restored
all 1,157 expected checkpoint jobs. Transfer calls averaged 6.107 seconds,
proof checks 19 ms, path checks 151 ms and restoration plus tree rebuild
362 ms. Transfer accounted for 77.8% of recorded phase seconds across
validators. These durations include parallel work. They cannot attribute a
particular stall to one phase.

| Measurement | [BLS control](https://github.com/aptos-labs/aptos-core/actions/runs/51414470018) | [d37a691d6f](https://github.com/aptos-labs/aptos-core/actions/runs/51449863984) | [a12b323504 retry](https://github.com/aptos-labs/aptos-core/actions/runs/51471112972) |
| --- | ---: | ---: | ---: |
| Checks passed | 4/5 | 4/5 | 4/5 |
| Rounds per omission window | 568, 159, 107, 67, 45, 120 | 626, 122, 54, 14, 0, 70 | 555, 117, 57, 27, 14, 49 |
| First window ledger TPS | 10,104 | 10,322 | 10,025 |
| Remaining five windows ledger TPS | 3,952 | 1,817 | 2,066 |
| All six windows ledger TPS | 4,977 | 3,235 | 3,392 |
| Sampled blocks per second | 8.551 | 6.469 | 5.319 |
| Sampled ledger transactions, approximate | 2,290,675 | 1,655,218 | 1,809,202 |
| Storage RPC outbound, GB | 25.438 | 17.225 | 18.434 |
| Consensus outbound, GB | 24.096 | 19.675 | 18.791 |
| Combined kB per sampled ledger transaction | 21.625 | 22.293 | 20.575 |
| Final catch-up | Timed out at 30 s | 23 s | 24 s |

The retry's only failure was window five, with 14 rounds in 53.008 seconds
against a minimum of 26. The ledger advanced 41,878 versions. Validator 14
started 937,138 versions behind. All 27 reachable validators ended at
1,369,834. Across the run, 58 transfers covered 8,293 blocks. All 1,057
expected jobs were restored and the largest sampled pending count was
three per validator. Transfer averaged 6.489 seconds per call and accounted
for 78.3% of recorded phase seconds. Proof verification averaged 16 ms.
At sampling time the plan and abort histograms each counted 59 calls,
one more than the completed transfer histogram. The snapshots cannot
establish the fate of any in-flight job.

Relative to BLS, the retry's rotation TPS was 31.8% lower. First-window
TPS was within 1% of BLS. Combined storage and consensus egress per sampled
ledger transaction was 4.9% lower. The previous build measured 3.1% higher.
These samples do not establish a stable egress advantage. The strongest
repeatable concern is progress when a returning voter has accumulated
several windows of lag and there is no spare quorum power. Measure
when each returnee reaches the starting version, resumes voting and
contributes to the next commit before attributing the delay to a particular
phase. Require passing rotation and final catch-up checks under pinned
authentication with the original thresholds before considering activation.

## Compact recovery experiment

[Runtime 83d6754db5](https://github.com/aptos-labs/aptos-core/commit/83d6754db50118b637660da30c0814d31660f7f9)
uses a fresh 40-validator swarm per run, equal stake, no full nodes, a
one-hour epoch, unpaced MaxLoad with 40,000 outstanding transactions and
two submission validators. Both engines use proven-only BLS Quorum Store
with 600 seconds of extra retention, proposal lookahead and BLS execution.
Simple-IT checkpoints every eight ordered blocks. Remote runs use
BLS-bound SLH keys without pinned message authentication or an independent
witness. Pinned recovery was exercised separately on local swarms.

The main comparison runs for 390 seconds with six 53-second windows.
The longer 900-second runs have 15 windows. Ledger TPS divides the sum
of maximum ledger version changes by the summed elapsed time of the
windows. The post-warm-up measure excludes the initial window. Ledger versions
include system transactions. Emitter committed TPS counts user traffic on
its own measurement interval. Cadence and byte totals cover a broader
sample. Per-transaction egress divides the sum of encoded consensus and
storage RPC bytes by the sampled block count times the reported average
transactions per block. These estimates exclude other protocols.

### Rotating inbound consensus omissions

Thirteen validators drop inbound consensus traffic, rotating four each
window. The first column is a historical comparison. The two new runs
used the same image and the original progress and catch-up checks.

| Metric | [Earlier Simple-IT](https://github.com/aptos-labs/aptos-core/actions/runs/51471112972) | [BLS](https://github.com/aptos-labs/aptos-core/actions/runs/51498648613) | [Compact Simple-IT](https://github.com/aptos-labs/aptos-core/actions/runs/51501021910) |
| --- | ---: | ---: | ---: |
| Ledger TPS, all six | 3,392 | 5,010 | 4,066 |
| Ledger TPS, last five | 2,065 | 4,041 | 2,821 |
| Ledger TPS by window | 10,025 / 4,373 / 2,413 / 867 / 790 / 1,884 | 9,855 / 6,730 / 4,456 / 2,667 / 1,972 / 4,382 | 10,291 / 6,298 / 4,115 / 2,224 / 954 / 514 |
| Rounds by window | 555 / 117 / 57 / 27 / 14 / 49 | 866 / 188 / 108 / 63 / 41 / 101 | 574 / 200 / 97 / 47 / 15 / 32 |
| Sampled blocks/s | 5.319 | 9.453 | 6.341 |
| Ledger transactions/block | 677 | 461 | 676 |
| Consensus outbound GB | 18.791 | 28.293 | 20.343 |
| Storage RPC outbound GB | 18.434 | 32.037 | 23.951 |
| Combined kB/sampled transaction | 20.575 | 25.276 | 22.193 |
| Final catch-up seconds | 24 | 30 | 20 |
| Failed check | 14 of 26 rounds | 41.71 s stall exceeds 40 s | 15 of 26 rounds |

BLS reported 5,427 emitter TPS. The failed Simple-IT progress checks
prevented an equivalent emitter summary. The compact run gained 19.9%
ledger TPS over the earlier run, with a 36.6% gain after rotation began.
It fell 18.8% short of the new BLS control overall and 30.2% short after
the first window. Its last window regressed. Single runs do not isolate
how much each change contributed.

SimpleITRepair fell from 1.538 GB to 0.059 GB. Total storage traffic
grew 29.9% over the previous Simple-IT run and combined bytes per sampled
transaction grew 7.9%. The new run used 12.2% fewer combined bytes per
sampled transaction than BLS. Transferred blocks increased from 8,293 to
10,251 across validators. Transfers fell from 58 to 25, all 25 installed
compact prefixes. Average time in sync_to_target grew from 6.49 to
19.56 seconds. It accounted for 488.95 seconds, 97.8% of summed repair
phase time across peers. Overlapping work means these seconds cannot be
interpreted as wall-clock stall time. The scrape reported 1,302 expected
and restored checkpoint jobs, zero skipped, 842 enqueued messages, 821
drained and no overflow. It reported zero range responses. The healthy
run exercised replay. The rotation gives no independent estimate of the
replay benefit.

The next performance question is why large state transfers take so long
when four returning validators are needed for quorum. Separate storage
download, proof processing, execution and commit timings per returning
validator. Keep the voting barrier and both target checks in place.

All 12 local swarms passed, including pinned direct installation, a
rotating partition, restart before transfer and restart between ledger
commit and checkpoint publication. The forced retries checked an unchanged
vote count across a retry. These results do not establish liveness for
every fault schedule or production readiness.

### Healthy throughput and Quorum Store capacity

The first [BLS attempt](https://github.com/aptos-labs/aptos-core/actions/runs/51493842829)
missed catch-up by 648,062 versions on validator 0. The first
[Simple-IT attempt](https://github.com/aptos-labs/aptos-core/actions/runs/51496345333)
passed but fell from 9,111 to 15 ledger TPS. Neither had configured
omissions. These runs exposed a measurement issue. A passing progress
check can coexist with almost no user commits.

[Forge runner d73b9a882c](https://github.com/aptos-labs/aptos-core/commit/d73b9a882cc20f0d30c0c9726cb1cc63bf104cec)
added quota counters and two ceiling suites. All runs kept the same
validator image. The ceiling suites change only the per-author Quorum
Store disk quota. The 120 MB memory quota, 600-second retention buffer
and the two transaction submission destinations stay fixed.

| 390-second run | [BLS 300 MB](https://github.com/aptos-labs/aptos-core/actions/runs/51503621391) | [Simple-IT 300 MB](https://github.com/aptos-labs/aptos-core/actions/runs/51510382955) | [BLS 2 GB](https://github.com/aptos-labs/aptos-core/actions/runs/51505931423) | [Simple-IT 2 GB](https://github.com/aptos-labs/aptos-core/actions/runs/51508123471) |
| --- | ---: | ---: | ---: | ---: |
| All-window ledger TPS | 5,134 | 5,195 | 8,674 | 8,036 |
| Last five windows | 4,361 | 4,402 | 8,586 | 7,849 |
| Last window | 15 | 15 | 8,286 | 5,988 |
| Emitter committed TPS | unavailable | 5,008 | 8,596 | 7,997 |
| Emitter p99, seconds | unavailable | 5.5 | 5.1 | 31.3 |
| Quota rejections | 85,156 | 100,869 | none reported | none reported |
| Consensus outbound GB | 50.060 | 39.352 | 75.382 | 53.251 |
| Storage RPC outbound GB | 1.306 | 0.054 | 0.056 | 0.155 |
| Combined kB/sampled transaction | 25.499 | 19.591 | 22.326 | 17.090 |
| Forge checks passed | 4/5 | 5/5 | 5/5 | 5/5 |

The BLS retry at 300 MB missed catch-up on validator 31. Both 300 MB
runs recorded storage quota rejections and ended with near-zero emitter
throughput. The count sums rejection events across validators, including
retries. The quota counters are lazy. Both 2 GB runs reported batch
creation and no rejection series. In Quorum Store a full disk quota
prevents admitting new batches from the affected author, even when the
ordering pipeline can keep advancing. The larger setting is experimental.
It permits up to 80 GB across 40 authors per validator before overhead.
It is not a production sizing recommendation.

The short 2 GB pair put Simple-IT 8.6% behind BLS after warm-up, with
23.5% lower combined bytes per sampled transaction. Simple-IT averaged
6,177 ledger TPS over the final two windows compared with 8,473 for BLS.
One submission validator trailed by 17,934 versions at the last sample.
Simple-IT recorded 12 direct installs, 474 checkpoint jobs restored,
3,063 buffered and drained messages, and 3,214 replay batches. No
omissions were injected. The metrics do not identify the cause of that
late lag. The short run alone cannot establish a stable ceiling.

### Sustained load beyond the retention buffer

The 900-second configuration provided 15 windows with no injected
omissions. The post-warm-up sample spans about 742 seconds. All three
completed measurements below used the 2 GB setting and reported batch
creation with no quota rejection series.

| Metric | [BLS](https://github.com/aptos-labs/aptos-core/actions/runs/51515989447) | [Simple-IT first attempt](https://github.com/aptos-labs/aptos-core/actions/runs/51512525055) | [Simple-IT successful repeat](https://github.com/aptos-labs/aptos-core/actions/runs/51521874507) |
| --- | ---: | ---: | ---: |
| Forge checks passed | 5/5 | 3/5 | 5/5 |
| Ledger TPS, all windows | 8,500 | 8,348 | 8,640 |
| Ledger TPS, last 14 | 8,470 | 8,286 | 8,581 |
| Ledger TPS, last three | 8,396 | 8,513 | 8,286 |
| Emitter committed TPS | 8,443 | unavailable | 8,598 |
| Emitter p99, seconds | 5.6 | unavailable | 10.0 |
| Sampled blocks/s | 32.032 | 21.326 | 21.300 |
| Average ledger transactions/block | 239 | 350 | 373 |
| Consensus outbound GB | 156.749 | 116.122 | 113.838 |
| Storage RPC outbound GB | 0.103 | 0.636 | 0.337 |
| Combined kB/sampled transaction | 20.128 | 15.189 | 14.409 |
| Largest sampled version spread | 4,502 | 7,029,308 | 55,378 |
| Maximum outstanding signing jobs per pod at scrape | — | 36 | 5 |

The first Simple-IT attempt missed the 30-second catch-up target by
7,029,318 versions on validator 2 and exceeded the signing backlog limit
of 32. The log does not establish that both failures occurred on the same
validator. Another [attempt](https://github.com/aptos-labs/aptos-core/actions/runs/51519443449)
aborted after seven windows when the Forge event query unwrapped an
AptosDB "ledger version too new" error. It is excluded from the table.
The successful repeat installed six compact prefixes, restored 108
checkpoint jobs with one already present, drained all 3,146 buffered
messages and sent 8,439 replay batches.

For this workload the observed sustained rate is about 8,500 ledger TPS.
The passing Simple-IT run averaged 1.3% more post-warm-up ledger TPS and
28.4% fewer combined bytes per sampled transaction than the BLS run.
Simple-IT's storage RPC traffic was 3.27 times as large, its emitter p99
was higher and its largest sampled lag was greater. The difference in
throughput is small relative to run variability. A single passing pair at
one offered backlog cannot establish a protocol maximum or a reliable
advantage. In particular, the 2 GB comparison used no injected faults.
The rotating tests retained the original 300 MB quota. Their results
cannot predict progress under rotation with the larger quota.

## Rotation with the larger Quorum Store quota

The validator and first Forge runner used
[9f2bc44c16](https://github.com/aptos-labs/aptos-core/commit/9f2bc44c16).
The two-peer runs used the same validator with
[runner 32f0437fb6](https://github.com/aptos-labs/aptos-core/commit/32f0437fb6).
The 40-validator workloads use 2 GB per author, six 53-second windows
and the same 13 rotating omissions. BLS and Simple-IT both apply
transaction outputs. Chunk size is a limit, and the actual mean varies
with the final partial request. The default client requests up to 1,000
outputs from up to three peers. The 4,000-output experiments change
both the client and server limits and preserve the network byte caps.
The two-peer variant changes only the maximum peer count relative to the
4,000-output setting. No production defaults changed.

The new height-bounded lookup was exercised separately on a local pinned
swarm. In `simple_it_pinned_multi_segment_sync` the returning validator
installed two authenticated segments covering 2,031 blocks, reached a
matching accumulator root and restored all 64 checkpoint jobs without a
skip. A journal regression with 1,664 ordered blocks and gaps between
rounds failed before the change and passed afterward. The lookup still
requires a reachable joint certificate and the corresponding execution
window. A source that lacks these records can still require fallback or
a different archival peer.

### Results under rotating omissions

Each row is one completed run. TPS uses ledger version deltas over
the six windows. The last five windows start with the first rotation.
The byte columns use decimal units. The combined per-transaction rate
uses the separate block sample, as in the compact recovery experiment.

| Engine and run | Outputs / max peers | Ledger TPS | Last five TPS | Consensus GB | Storage GB | Combined kB/txn | Failed check |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | --- |
| [BLS](https://github.com/aptos-labs/aptos-core/actions/runs/51620632404) | 1,000 / 3 | 4,997 | 3,925 | 23.999 | 26.218 | 21.549 | Validator 22 was 10 versions short at 30 s |
| [Simple-IT](https://github.com/aptos-labs/aptos-core/actions/runs/51623324983) | 1,000 / 3 | 4,381 | 3,206 | 23.568 | 29.054 | 23.552 | 44.41 s stall |
| [BLS](https://github.com/aptos-labs/aptos-core/actions/runs/51628238405) | 4,000 / 3 | 5,268 | 4,283 | 27.742 | 32.577 | 24.224 | 40.51 s stall |
| [Simple-IT](https://github.com/aptos-labs/aptos-core/actions/runs/51625902103) | 4,000 / 3 | 5,047 | 4,040 | 21.981 | 27.230 | 21.050 | Validator 22 was 10 versions short at 30 s |
| [BLS](https://github.com/aptos-labs/aptos-core/actions/runs/51637557330) | 4,000 / 2 | 5,393 | 4,500 | 25.222 | 20.316 | 18.466 | Validator 22 was 249,436 versions short at 30 s |
| [Simple-IT](https://github.com/aptos-labs/aptos-core/actions/runs/51633576671) | 4,000 / 2 | 4,807 | 3,737 | 24.631 | 22.794 | 20.053 | 40.30 s stall |

All six completed runs passed four of five Forge checks and advanced at
least 26 rounds in each window. None reported quota rejections. A separate
[BLS two-peer attempt](https://github.com/aptos-labs/aptos-core/actions/runs/51636038507)
exhausted the three event-index retries on validator 13 before completing
a window and is excluded. The retry returned a named error. The underlying
index lag remains unresolved.

Simple-IT accounted for 1,476, 1,532 and 1,511 expected checkpoint jobs
respectively, including two already present in the last run. No skipped
jobs were reported. These swarms used BLS-bound SLH keys, with pinned
message authentication and the independent witness exercised only locally.
The rotation results do not establish the contribution of the long-gap
lookup. No segmented direct response was recorded in these three runs.

### Where time and traffic went

The table divides cluster-wide accumulated stage seconds by the total
number of applied outputs. Timers include downstream handoff and may
overlap. Storage bytes also include polling and bootstrap. Scrape times
differ and some chunks are still in flight. These ratios describe the
observed work and cannot be added to obtain a wall-clock latency.

| Simple-IT outputs / max peers | Mean chunk | Output requests / applied chunk | Apply µs/output | Ledger update µs/output | Commit µs/output | Storage bytes/output |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 1,000 / 3 | 998 | 2.95 | 27.1 | 28.5 | 33.7 | 1,619 |
| 4,000 / 3 | 3,974 | 2.88 | 16.0 | 16.6 | 28.8 | 1,580 |
| 4,000 / 2 | 3,964 | 2.00 | 15.2 | 15.5 | 29.1 | 1,098 |

The larger chunks with default peer selection raised Simple-IT ledger
TPS 15.2% overall and 26.0% after the first window. They left a 4.2%
overall gap to matched BLS with 13.1% lower combined bytes per sampled
transaction. Reducing the peer limit to two saved 16.3% of Simple-IT
storage traffic relative to that setting and lost 4.8% of throughput.
Single samples cannot separate scheduling variation from treatment effects.

The first runner lacked a usable pod label. Only the two-peer runner
resolved individual validators. In the fifth window of the Simple-IT
two-peer run, validator 14 returned 1,312,095 versions behind. The other
three returning validators were 773,496 versions behind. Across the run,
validator 14 accumulated 36.02 seconds in commit, 27.34 seconds in ledger
update and 24.41 seconds applying outputs. Its BLS counterpart accumulated
38.01 seconds in commit. These totals identify a shared source of work
without attributing an entire stall to one validator.

Keep 4,000 outputs and default peer selection as a test candidate. Before
rollout, measure the last committed version, target, pending output chunks
and time to first new vote per returning node around each rotation.
Prioritize the commit pipeline and the transition from a completed state
transfer to live voting. Keep the existing voting barrier, proof checks,
and progress deadlines. A passing repeat with pinned authentication,
independent witnesses and rotating faults remains necessary.

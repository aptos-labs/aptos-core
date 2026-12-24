# What the Simple-IT checks establish

This is a verification of decision rules and an abstract protocol with
separate tests of the Rust receiver and live nodes. There is no mechanized
refinement proof from the entire asynchronous validator to this model.

## Reproduce

Run these from the repository root. The two Python checks require Python 3.10+
and the first uses z3-solver (tested with 4.14.0). The Kani harness uses
standalone Kani 0.68.0. Run it outside the source tree to keep build output
out of the repository.

```sh
d="$PWD/consensus/src/simple_it"
python3 "$d/formal/check.py"
python3 "$d/formal/explore.py"
work="$(mktemp -d)"
mkdir "$work/formal"
cp "$d/rules.rs" "$work/"
cp "$d/formal/kani.rs" "$work/formal/"
(cd "$work" && kani formal/kani.rs --output-format terse)
cargo test --locked -p aptos-consensus --lib --features simple-it,failpoints simple_it
cargo --config 'profile.dev.package.aptos-consensus.opt-level=2' build --locked -p aptos-node --features failpoints,simple-it,smoke-test
SMOKE_TEST_BIN_DIR="$PWD/target/debug" cargo test --locked -p smoke-test --lib --features simple-it simple_it_ -- --ignored --nocapture --test-threads=1
```

## Trust and fault model

A single fresh epoch starts from a common genesis. Membership is fixed with
positive integer voting powers, total power W and at most F = W − Q
Byzantine power across the epoch, where Q = floor(2W/3) + 1. Correct nodes have a single writer and retain
their send locks. Crashes count as omissions. No rollback of storage or
duplicated validator identity is allowed. Authenticated peer IDs, block
hashes, canonical parent descriptors, BLS, ML-DSA and SLH-DSA verification
are trusted. Honest execution signers must only sign a chain after ordering it.

For safety, packets can be dropped, duplicated, reordered or delayed forever.
Byzantine validators can equivocate and help different quorums selectively.
For progress, correct nodes must eventually process messages and timers,
fetch missing bodies, obtain valid payloads, and retain or recover needed
history. Executing a block and making required data available must eventually
succeed. A permanent partition leaving less than Q responsive power
can prevent progress indefinitely.

## Evidence

| Check | Coverage | Boundary |
| --- | --- | --- |
| Kani in `kani.rs` | Thirteen harnesses import the runtime `rules.rs` by path. They check send locks, lock restoration, quorum math, parent and order predicates, collector uniqueness, backoff, voting before order, execution repair guards, the anchored state sync threshold and span, weighted thresholds, early proposal eligibility and recovery ticket matching. | The backoff check uses a 500 ms base and distances 1 through 2519 with 40 validators. The collector check uses 40 validators. The threshold check covers positive totals below 2⁸⁰ and every subset power between zero and the total. Send, network and storage effects are outside Kani. |
| Rust in `round_tests.rs` | Every four-peer ECHO and READY table over two hashes or absence, both READY lock states and every next message. Every four-peer COMMIT, TIMEOUT and ACCEPT sender set, both ACCEPT lock states and every next message. | 209,952 + 98,304 one-message transitions through the real receiver. The families are checked separately. Only the selected family's lock varies. |
| Z3 in `check.py` | 80 non-vacuous obligations including inductive counter invariants for arbitrary positive total stake, witness positions, pruning, pairwise disagreement, prefix and repair lemmas, persisted sends, local commit publication, outbox accounting and conditional progress. Every premise is checked for satisfiability. | This abstracts away packet queues, peer identities after deduplication, time except for inequalities, and the implementation of signature and block validation. |
| State search in `explore.py` | All reachable states of a one-round abstraction for three honest replicas and one faulty peer. Permuting honest nodes does not change the state. | Sender thresholds replace receive queues. A valid proposal has an eventually available body and parent proof. The faulty leader can send two different hashes, with a common validity setting. |
| Swarm tests | Real validator binaries, transactions, message drops and catch-up. Rotation, restart and pinned recovery tests compare transaction accumulator roots at a common version. | Finite runs cover particular schedules. A loss failpoint is weaker than arbitrary Byzantine behavior. |

## Weighted thresholds

The solver uses n for total stake, f for F and b for actual faulty power.
An honest transition adds an arbitrary positive weight subject to the
remaining honest capacity for the signal. Distinct authenticated signers
with matching statements contribute to each threshold. Voting power is
fixed within an epoch. Quorums need Q, and relays need at least F + 1.
Two quorums intersect in more than F power. A quorum contains more than F
honest power. Both arguments cover all residues of W modulo three. At
equal unit weights and 3f + 1 parties these reduce to the familiar 2f + 1
and f + 1. The explicit state search remains a four-party unit-weight model.

## Safety argument

1. For any pair of competing values, an honest node sends at most one ECHO
   and one READY for that round. The first honest READY for a value requires
   a quorum of ECHOs since faulty power cannot seed a READY cascade.
   Two ECHO quorums intersect in an honest node. Only one digest can be delivered.
   Honest ECHO senders with more than F power had the body. This last fact is useful
   only while bodies remain retrievable.
2. An honest node sends at most one of COMMIT and TIMEOUT. The first honest
   ACCEPT needs a timeout quorum. Any disablement requires an honest ACCEPT.
   A COMMIT quorum and a timeout quorum would intersect in an honest voter,
   contradicting the lock. A block may become safe after a timeout. This
   does not give the voter permission to change its vote.
3. Fix a committed round c. A later safe edge from p to r with p < c < r
   would require c to be disabled. If p = c, unique delivery fixes its
   identity. If p > c, the induction hypothesis applies at p. Following
   strictly decreasing parents proves the committed prefix is preserved.
   This also explains why round-only COMMIT messages depend on unique RBC
   delivery and why they cannot authorize ordering without the local safe chain.
4. A repaired chain must start at the local ordered ID, have canonical parent
   links and end at the signed execution tip. A first bad repair would need
   an honest signer who had already ordered the bad prefix. This is impossible
   under the execution-signing assumption. A proof-only response must match
   an already ordered block. The Rust actor checks signatures separately.

### One-round lookahead

A private payload pull cannot send, vote or execute. The actor rechecks
the parent and acquires the ordinary ECHO lock before early publication.
The first safety argument is independent of when ECHO occurs or which
candidate the local election returned. READY for a parent does not establish
its delivery. A speculative child can therefore become unextendable. The
safe-parent rule in step 3 must still hold before COMMIT or order. After
a timeout the actor may discard a private draft, but never replace a
published child. Kani checks the early-send predicate and the child vote
guard. The caller's digest comparison, scheduling and journal writes remain
outside that harness.

## State sync and retries

The actor selects a single validated target beyond its ordered prefix.
The execution proxy records a completed logical time only after sync and
executor reset succeed. A storage read error can leave logical time at
the target while the old tree remains unusable. The next attempt can
skip the transfer but must still pass the ledger and accumulator checks.
The Z3 model checks these transitions, monotonicity and conditional
activation given eventual success. It also checks that splitting a
verified path preserves the number of checkpoint boundaries and the
global index of a recovered block. For heights B ≤ L ≤ D ≤ T, the checks
partition eligible jobs into the already published local range (B, L],
the committed range restored on restart (L, D] and the remaining suffix
(D, T]. The model assumes a contiguous ordered chain, correct identification
of existing jobs, and accurate block events and accumulator reads. Kani
checks the anchored threshold and overflow handling for the combined span
of locally ordered and incoming blocks. The recovery harness checks that
a second request cannot replace the active one, a mismatched completion
leaves voting closed, and neither a duplicate nor a stale ticket can
release a later transfer to the same target. It assumes the actor calls
finish only after all installation checks and durable lock restoration.
It does not model Tokio scheduling, the bounded inbox or database I/O.

These checks assume one pinned target, preserved voting locks, agreement
on the authenticated chain, correct state sync and no rollback. They do
not prove that network calls return, that storage always makes progress,
or that the async implementation maintains those assumptions. The long
swarm test injects a failure before the first transfer and checks the
accumulator after catch-up. It then rotates the omission and requires the
returning voter to make progress and sign again. A separate execution proxy
test injects notification and reset errors for the same target. Pinned
restart tests interrupt the validator before transfer and after the database
commit but before outbox publication. A journal test uses a real SchemaDB
with a simulated ledger at every committed prefix of six blocks. It tests
reconciliation after the proof checks separately. These tests do not
model a mid-write crash.

## Progress argument and limits

The state search allows a faulty voter to help each threshold independently.
Each action permanently adds a flag. A fair terminal state must have exhausted
every action enabled by honest messages alone. In a valid round, delivery
by one honest node implies more than F honest READY power. With eventual delivery,
all honest nodes relay, obtain the body, and can mark it safe once the parent
and disabled-gap evidence arrive. ACCEPT propagates by the same threshold.
If nobody can advance via safety or disablement, all correct timers eventually
expire. Honest timeouts reach Q, so all correct nodes disable
and advance. This is round advancement, which by itself can continue without
ordering any new block.

| Scenario | Reachable states | Fair terminal states | Terminals with only some honest nodes ordering |
| --- | ---: | ---: | ---: |
| Timely correct leader | 211 | 1 | 0 |
| Delayed correct leader | 5,436 | 13 | 4 |
| No valid proposal | 3,387 | 68 | 0 |
| Equivocating leader with available parents | 18,799 | 186 | 48 |

Selective COMMIT delivery can leave only one honest node ordering. Others
must be able to learn that prefix through a later commit or verified recovery.
A sufficient successful-round condition starts with a correct leader and a
usable parent chain. Assume entry skew at most 2Δ, proposal preparation at
most Δ, and three authenticated delivery and processing phases each bounded
by Δ, including clock waits. A deadline strictly above 6Δ suffices for all
honest votes before timeout. Eventual delivery of those votes yields order.
The full-rotation lemma applies only to schedules that visit each validator.
With reputation or other non-rotating schedules, assume infinitely many
timely rounds with common election results, a correct proposer and a usable
parent. A child already bound to an unavailable parent does not qualify.
These assumptions imply infinitely many ordered blocks. The solver checks
the conditional implications. It does not derive timing bounds from Tokio,
queue capacity, system clocks, backpressure or the network. The timeout
uses saturating arithmetic and cannot exceed the machine limit.

## Rotating omissions and retention

For omission faults let D be the unavailable power, L be reachable power
initially unable to vote on the live tip, and R be returning power that
becomes ready. A quorum is available exactly when L − R ≤ F − D.
With 13 down out of 40 equal validators, even one
unready returnee can stop progress. This assumes the other reachable
validators are ready and cooperating. Rotating omissions do not model
rotating compromises of signing keys.

For a lag of G ordered blocks, importing I of them while the source orders
A more leaves G + A − I at the next probe. If I > A on every successful
attempt and the current gap fits the retained window, this nonnegative
integer strictly decreases and stays within the window. Matching the
production rate can leave a positive gap forever. With a stationary source,
each positive import decreases the sum of gaps across returning validators.
These are conditional ranking arguments. They require a fixed live set during
repair, a reachable source with a complete path and proof, fair retries and
successful transfers. They give no 53-second deadline guarantee. Ledger
versions, elapsed rounds and ordered blocks are different units.

## Crash and signing model

Fix an epoch, validator, round and exclusion class. ECHO and READY each
lock one digest. COMMIT and TIMEOUT share one lock. Before a network
observation the durable record must agree with the emitted value. The
induction allows a crash before or after an atomic journal write. A
restart discards the unflushed choice and restores the durable value.
Replay agrees with the first observation. If even one correct identity
can roll back, two quorums in a 3f + 1 unit-weight example can intersect
in the f Byzantine
identities and that one voter. No local marker can detect a complete
rollback to a previously valid snapshot.

In the pinned model, each local position equals the independent witness
or leads by a single unpublished step. External observations never exceed
the witnessed sequence. Z3 assumes positions identify immutable linked
prefixes and checks sequence monotonicity. The Rust test also checks a
stale writer and epoch discontinuity. Pruning assumes committed ordered
rounds grow by at least one per height and the first pending key is the
minimum. The solver checks that the retained window, future votes and
pending jobs stay above the discard boundary. It cannot verify the key
codec, disk ordering or physical independence of the stores.

For a local checkpoint covered by one proof, distinguish staged, committed
and published. A committed checkpoint is either staged or published,
exclusively. Publication implies commitment. Stage before committing the
exact tip, then publish the pending row and clear the stage atomically.
Reopen compares the persistent stage against the committed tip. A matching
stage is published once. An uncommitted stage can be discarded. The model
assumes a serialized commit chain, correct coverage of all prefix blocks
and no independent change of the tip during reconciliation. It does not
cover an external state sync jumping over a locally committed target.

Let P be durable pending statements including active jobs, B the busy workers
and D the durable completed shares. Scheduled = P + D and 0 ≤ B ≤ min(3, P).
A crash sets B to zero. Each start or atomic completion decreases 2P − B by
one. Once arrivals and crashes stop, the backlog drains under fair selection,
successful signing and storage, and continued processing in the same epoch.
A stalled or stopped worker, sustained overload or epoch shutdown violates
those premises. This proves no guarantee about delivery of remote shares.

## Remaining obligations before production

* Prove refinement for the asynchronous actor, peer authentication,
  execution, storage, checkpoint scheduler and epoch transition. SchemaDB
  atomicity and the DB APIs are assumptions. Unit tests reopen a real
  journal across stage, publish and send boundaries. They do not simulate
  power loss or prove cross-store atomicity.
* Establish catch-up with bounded disk retention, pruning and finite
  channels. Archive replies can cross the memory window if a reachable
  source has contiguous data and a valid boundary within each message.
  The positive-import ranking argument assumes this availability. The
  600-second Quorum Store buffer remains subject to storage quotas.
* Establish eventual checkpoint collection. Sending to collectors with more than F power
  includes at least one honest recipient under static faults. Rotating
  retries and local share recovery still require enough signers, message
  delivery and a sufficiently long retention interval.
* Verify agreement on registered keys and the bootstrap root, implement
  post-quantum channel and epoch authentication, and test target network
  stake churn. State sync, execution and Quorum Store still depend on BLS.

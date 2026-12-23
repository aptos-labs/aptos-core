# Copyright (c) Aptos Foundation
# Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

"""Inductive obligations for the Simple-IT protocol. Requires z3-solver.

Each counter counts *honest senders*, not packets. A Byzantine sender may
contribute to every competing value independently. No fairness is needed for
safety. Liveness checks are conditional on the hypotheses in README.md.
"""

from typing import NamedTuple

import z3 as z

f, b = z.Ints("f b")
n = 3 * f + 1
h, q = n - b, 2 * f + 1
domain = z.And(f >= 1, b >= 0, b <= f)
checked = 0


def prove(name, premises, conclusion):
    global checked
    solver = z.Solver()
    solver.add(domain, premises)
    if solver.check() != z.sat:
        raise AssertionError(f"vacuous or unknown premises for {name}")
    solver.add(z.Not(conclusion))
    result = solver.check()
    if result != z.unsat:
        raise AssertionError(
            (
                name,
                result,
                solver.model() if result == z.sat else solver.reason_unknown(),
            )
        )
    checked += 1
    print("PASS", name)


class State(NamedTuple):
    # Two arbitrary distinct digests suffice for a pairwise disagreement.
    ex: object
    ey: object
    rx: object
    ry: object
    commit: object
    timeout: object
    accept: object


def inv(s):
    return z.And(
        *[z.And(v >= 0, v <= h) for v in s],
        s.ex + s.ey <= h,
        s.rx + s.ry <= h,
        s.commit + s.timeout <= h,
        z.Implies(s.rx > 0, s.ex + b >= q),
        z.Implies(s.ry > 0, s.ey + b >= q),
        z.Implies(s.accept > 0, s.timeout + b >= q),
    )


def safety():
    s = State(*z.Ints("ex ey rx ry commit timeout accept"))
    prove("empty epoch", z.BoolVal(True), inv(State(*([0] * 7))))
    # An honest send increments one counter. Duplicate receives, omissions,
    # reordering and changes to Byzantine messages alone are stutter steps.
    # Enabling whenever a threshold could be seen overapproximates delivery.
    # The local send guard and the authenticated sender sets impose capacity.
    steps = {
        "ex": s.ex + s.ey < h,
        "ey": s.ex + s.ey < h,
        "rx": z.And(s.rx + s.ry < h, z.Or(s.ex + b >= q, s.rx + b > f)),
        "ry": z.And(s.rx + s.ry < h, z.Or(s.ey + b >= q, s.ry + b > f)),
        "commit": s.commit + s.timeout < h,
        "timeout": s.commit + s.timeout < h,
        "accept": z.And(s.accept < h, z.Or(s.timeout + b >= q, s.accept + b > f)),
    }
    for key, guard in steps.items():
        nxt = s._replace(**{key: getattr(s, key) + 1})
        prove("induction " + key, z.And(inv(s), guard), inv(nxt))
    prove("two READY values impossible", inv(s), z.Or(s.rx == 0, s.ry == 0))
    prove(
        "unique delivered proposal", inv(s), z.Not(z.And(s.rx + b >= q, s.ry + b >= q))
    )
    prove(
        "commit excludes disable",
        inv(s),
        z.Not(z.And(s.commit + b >= q, s.accept + b >= q)),
    )
    prove(
        "disable requires honest timeout quorum contribution",
        z.And(inv(s), s.accept + b >= q),
        s.timeout >= n - 2 * f,
    )
    # Induct on the height of a later safe chain. Base equality uses RBC
    # uniqueness. The first edge crossing a committed round must include it.
    c, p, r = z.Ints("committed_round parent child")
    parent_contains_c = z.Bool("parent_contains_c")
    same_at_c = z.Bool("same_at_c")
    prove(
        "prefix induction at every safe edge",
        z.And(
            c >= 1,
            p >= 0,
            r > c,
            p < r,
            inv(s),
            s.commit + b >= q,
            z.Implies(p < c, s.accept + b >= q),  # safe-parent skip rule
            z.Implies(p == c, same_at_c),  # unique RBC delivery
            z.Implies(p > c, parent_contains_c),  # induction hypothesis
        ),
        z.Or(z.And(p == c, same_at_c), z.And(p > c, parent_contains_c)),
    )
    # An executed proof accepted by repair or a checkpoint requires an
    # honest sender. The first honest signer must have locally ordered that
    # prefix. Initial genesis is common. A quorum cannot originate by replay
    # of a prefix that no honest node has executed.
    x, y = z.Ints("signers_x signers_y")
    prove(
        "execution or checkpoint certificate has an honest signer",
        z.And(x >= 0, x <= h, x + b >= q),
        x > 0,
    )
    prove(
        "certificates intersect at an honest signer",
        z.And(x <= h, y <= h, x + b >= q, y + b >= q),
        x + y > h,
    )


def stake():
    # w is the weight of an arbitrary subset of size k. In a sorted vector
    # of positive weights, no subset of size <=2f can outweigh its largest
    # 2f entries, and no subset of size >=2f+1 can weigh less than the
    # smallest 2f+1. Apply the same facts to its complement.
    total, heavy, light, k, w = z.Ints("total heavy light k weight")
    threshold = (2 * total) / 3 + 1

    def extrema(size, weight):
        return z.And(
            z.Implies(size <= 2 * f, weight <= heavy),
            z.Implies(size >= q, weight >= light),
        )

    # Exchange proof of the extrema for any positive sorted powers.
    # Start with the 2f largest. Removing an element loses at least
    # the boundary weight, adding an outsider gains at most that much.
    # For the smallest quorum the inequalities run the other way.
    removed, added, pivot, loss, gain = z.Ints("removed added pivot loss gain")
    exchange = z.And(removed >= 0, added >= 0, pivot > 0, loss >= 0, gain >= 0)
    prove(
        "heaviest 2f upper bound",
        z.And(
            exchange, added <= removed, loss >= removed * pivot, gain <= added * pivot
        ),
        gain <= loss,
    )
    prove(
        "lightest quorum lower bound",
        z.And(
            exchange, added >= removed, loss <= removed * pivot, gain >= added * pivot
        ),
        gain >= loss,
    )
    admitted = z.And(
        total >= n,
        0 <= k,
        k <= n,
        0 <= w,
        w <= total,
        0 < heavy,
        heavy < threshold,
        threshold <= light,
        light <= total,
        extrema(k, w),
        extrema(n - k, total - w),
    )
    prove(
        "every admitted subset agrees on quorum", admitted, (k >= q) == (w >= threshold)
    )
    prove(
        "f faults iff below one third by stake", admitted, (k <= f) == (3 * w < total)
    )
    # Check both sides of the threshold are realizable on a 40-node epoch
    # with a reward paid to one proposer, including worst-case subsets.
    scale = 100_000_000_000_000
    reward = z.Int("reward")
    forge = z.And(
        f == 13, 0 < reward, reward <= scale // 1000, total == 40 * scale + reward
    )
    prove(
        "Forge reward skew retains quorum equivalence",
        forge,
        z.And(26 * scale + reward < threshold, threshold <= 27 * scale),
    )


def repair():
    # Fix an arbitrary bad prefix absent from every quorum-ordered
    # chain. Assume only that an honest execution signer has already
    # ordered the signed prefix and that the tip uniquely commits its
    # ancestry. Can Byzantine certificates bootstrap the first bad repair?
    bad_orders, bad_signers = z.Ints("bad_orders bad_signers")

    def invariant(orders, signers):
        return z.And(orders == 0, signers == 0)

    def step(orders, signers):
        # Both operations may stutter. Neither step can justify itself.
        return z.And(
            orders >= bad_orders,
            orders <= h,
            signers >= bad_signers,
            signers <= h,
            z.Implies(orders > bad_orders, bad_signers + b >= q),
            z.Implies(signers > bad_signers, bad_orders > bad_signers),
        )

    after, signed = z.Ints("after signed")
    prove(
        "repair cannot bootstrap an unapproved prefix",
        z.And(invariant(bad_orders, bad_signers), step(after, signed)),
        invariant(after, signed),
    )
    # A missing execution decision is distinct from missing order. Every
    # accepted response has to improve one frontier, never roll one back.
    executed, ordered, peer = z.Ints("executed ordered peer")
    bounds = z.And(0 <= executed, executed <= ordered, peer > executed)
    next_ordered = z.If(peer > ordered, peer, ordered)
    prove(
        "proof only and history partition the outstanding requests",
        bounds,
        z.Xor(z.And(executed < peer, peer <= ordered), peer > ordered),
    )
    prove(
        "applied repair monotonically advances the executed prefix",
        bounds,
        z.And(next_ordered >= ordered, peer > executed, peer <= next_ordered),
    )
    # Retention counts ordered blocks, including ancestors but excluding
    # disabled rounds. These are heights, independent of the round counters.
    local_height, source_height = z.Ints("local_height source_height")
    parent, first, length = z.Ints("retained_parent first_missing length")
    prove(
        "retention alone cannot guarantee repair beyond the window",
        z.And(
            local_height >= 0,
            first == local_height + 1,
            length == 1536,
            source_height - local_height > length,
            parent == source_height - length,
        ),
        parent >= first,
    )


def state_sync():
    # One certified non-ending target pinned for this attempt and all retries.
    # Execution can already be at target on a retry after a DB read error.
    executed, ordered, target, logical = z.Ints("executed ordered target logical")
    sync_ok, reset_ok, db_ok, accu_ok = z.Bools("sync_ok reset_ok db_ok accu_ok")
    valid = z.And(
        0 <= executed,
        executed <= ordered,
        ordered < target,
        0 <= logical,
        logical <= target,
    )
    invoke = logical < target
    completed = z.Or(z.Not(invoke), z.And(sync_ok, reset_ok))
    new_logical = z.If(completed, target, logical)
    resume = z.And(completed, db_ok, accu_ok)
    new_root = z.If(resume, target, ordered)
    prove(
        "failed sync or reset permits retry at the same target",
        z.And(valid, invoke, z.Or(z.Not(sync_ok), z.Not(reset_ok))),
        z.And(new_logical < target, new_root == ordered, z.Not(resume)),
    )
    prove(
        "failed storage validation keeps the actor in recovery",
        z.And(valid, completed, z.Or(z.Not(db_ok), z.Not(accu_ok))),
        z.And(new_logical == target, new_root == ordered, z.Not(resume)),
    )
    prove(
        "recovery attempts preserve both frontiers",
        valid,
        z.And(
            logical <= new_logical,
            new_logical <= target,
            ordered <= new_root,
            new_root <= target,
            z.Implies(resume, new_root == new_logical),
        ),
    )
    prove(
        "an eventually successful retry activates the certified boundary",
        z.And(valid, sync_ok, reset_ok, db_ok, accu_ok),
        z.And(resume, new_root == target, new_logical == target),
    )
    # Height counts blocks, not rounds. Repeated segments and a single
    # segment must account for exactly the same missed checkpoints.
    height, first, second, interval = z.Ints("height first second interval")
    boundaries = z.And(height >= 0, first > 0, second > 0, interval > 0)
    start = height / interval
    mid = (height + first) / interval
    end = (height + first + second) / interval
    prove(
        "splitting a path preserves skipped checkpoint counts",
        boundaries,
        z.And(mid >= start, end >= mid, (mid - start) + (end - mid) == end - start),
    )


def rotating_quorum():
    # Restrict these progress claims to omission faults. After a rotation
    # the identities returning to service can be different in each period.
    down, lag, repaired = z.Ints("down lag repaired")
    bounds = z.And(
        0 <= down, down <= f, 0 <= lag, lag <= n - down, 0 <= repaired, repaired <= lag
    )
    ready = n - down - lag + repaired
    prove(
        "exact repair requirement after a rotation of omissions",
        bounds,
        (ready >= q) == (lag - repaired <= f - down),
    )
    prove(
        "at the fault limit the last returning voter is required",
        z.And(bounds, down == f, lag > 0, repaired < lag),
        ready < q,
    )
    # Model one complete probe, fetch, verification and import attempt.
    # The source was gap blocks ahead at the probe and has advanced by
    # arrivals more blocks by the next probe. A segmented repair cannot
    # import beyond the certified prefix it actually fetched.
    gap, arrivals, imported, capacity = z.Ints("gap arrivals imported capacity")
    step = z.And(
        0 < gap, gap <= capacity, 0 <= arrivals, 0 <= imported, imported <= gap
    )
    remaining = gap + arrivals - imported
    prove(
        "net positive repair shrinks lag and preserves retention",
        z.And(step, imported > arrivals),
        z.And(0 <= remaining, remaining < gap, remaining <= capacity),
    )
    prove(
        "matching a moving chain's rate can leave a permanent gap",
        z.And(step, imported == arrivals, arrivals > 0),
        remaining == gap,
    )
    # In a rotation with exactly q reachable nodes and all earlier work
    # drained, no new orders occur until the missing voters return.
    # The sum of individual gaps then ranks successful repair steps.
    other = z.Int("sum_other_gaps")
    prove(
        "a stalled frontier drains after finitely many successful repairs",
        z.And(step, other >= 0, arrivals == 0, imported >= 1),
        z.And(other + remaining >= 0, other + remaining < other + gap),
    )


def crash_recovery():
    # Fix an arbitrary author, epoch, round and exclusion class. -1 means
    # absent. A value names a digest for ECHO and READY, or one of COMMIT
    # and TIMEOUT. Keep the first observed packet as a ghost variable.
    volatile, durable, observed, candidate = z.Ints(
        "volatile durable observed candidate"
    )

    def consistent(v, d, o):
        return z.And(
            v >= -1, d >= -1, o >= -1, z.Or(d == -1, v == d), z.Or(o == -1, d == o)
        )

    inv = consistent(volatile, durable, observed)
    prove("empty journal", z.BoolVal(True), consistent(-1, -1, -1))
    for name, guard, v, d, o in [
        (
            "choose before fsync",
            z.And(volatile == -1, candidate >= 0),
            candidate,
            durable,
            observed,
        ),
        ("atomic WAL publish", volatile >= 0, volatile, volatile, observed),
        (
            "first network observation",
            z.And(observed == -1, durable >= 0, volatile == durable),
            volatile,
            durable,
            durable,
        ),
        (
            "restart discards only unflushed choices",
            z.BoolVal(True),
            durable,
            durable,
            observed,
        ),
    ]:
        prove(name, z.And(inv, guard), consistent(v, d, o))
    prove(
        "replay and delayed delivery agree with first observation",
        z.And(inv, observed >= 0, volatile == durable),
        volatile == observed,
    )
    # If a voter can lose even one externally visible lock, a COMMIT
    # quorum and a timeout quorum can overlap only in that voter and b.
    prove(
        "one rollback can exhaust the honest intersection", b == f, 2 * (q - b) - h == 1
    )


def commit_publication():
    # Track one checkpoint covered by the current local execution proof.
    # Assumptions: serialized commit futures, no rollback, no independent
    # change to the committed tip until publication/recovery has finished.
    # Each predicate is persistent across crashes. "published" includes
    # jobs whose durable share has already replaced their pending row.
    staged, committed, published = z.Bools("staged committed published")

    def consistent(s, c, p):
        return z.And(z.Implies(p, c), z.Implies(c, z.Xor(s, p)), z.Not(z.And(s, p)))

    inv = consistent(staged, committed, published)
    prove("empty local commit", z.BoolVal(True), consistent(False, False, False))
    for name, guard, s, c, p in [
        ("stage under the selected tip", z.Not(committed), True, False, False),
        ("commit the exact tip", staged, True, True, False),
        ("publish after commit", committed, False, True, True),
        (
            "reopen and reconcile",
            z.BoolVal(True),
            False,
            committed,
            z.Or(published, z.And(staged, committed)),
        ),
    ]:
        prove(name, z.And(inv, guard), consistent(s, c, p))

    # On reopen, publish only rows tagged with the current proof. A second
    # reopen cannot create a duplicate job. In the one-tip model a different
    # ledger is the old ledger and means the staged prefix never committed.
    issued = z.Or(published, z.And(staged, committed))
    prove("restart issues exactly committed jobs", inv, issued == committed)
    prove(
        "restart never requeues a previously issued job",
        z.And(inv, published),
        z.Not(z.And(staged, committed)),
    )
    prove(
        "committing before staging would lose required work on restart",
        z.And(inv, z.Not(staged), z.Not(committed)),
        z.Not(consistent(staged, True, published)),
    )


def signing_pipeline():
    # Pending rows include running jobs. A synchronous batch moves an
    # arbitrary number of verified backfill statements into the outbox.
    scheduled, pending, busy, signed, added = z.Ints(
        "scheduled pending busy signed added"
    )

    def balance(s, p, b, d):
        return z.And(s == p + d, d >= 0, p >= b, b >= 0, b <= 3)

    inv = balance(scheduled, pending, busy, signed)
    prove("empty disk outbox", z.BoolVal(True), balance(0, 0, 0, 0))

    def rank(p, b):
        return 2 * p - b

    for name, guard, s, p, b, d in [
        (
            "atomic new or backfilled jobs",
            added > 0,
            scheduled + added,
            pending + added,
            busy,
            signed,
        ),
        (
            "worker starts",
            z.And(pending > busy, busy < 3),
            scheduled,
            pending,
            busy + 1,
            signed,
        ),
        ("atomic completion", busy > 0, scheduled, pending - 1, busy - 1, signed + 1),
        ("process stops", z.BoolVal(True), scheduled, pending, 0, signed),
    ]:
        post = balance(s, p, b, d)
        if name in ("worker starts", "atomic completion"):
            post = z.And(post, rank(p, b) == rank(pending, busy) - 1)
        prove("disk outbox " + name, z.And(inv, guard), post)
    prove(
        "pending work has a start or completion after the last crash",
        z.And(inv, pending > 0),
        z.And(rank(pending, busy) > 0, z.Or(busy > 0, z.And(pending > busy, busy < 3))),
    )
    prove(
        "deletion without durable share loses a job",
        z.And(inv, pending > 0),
        z.Not(balance(scheduled, pending - 1, 0, signed)),
    )


def archive():
    # Ordered heights, independent of the number of disabled rounds.
    start, tip, limit, cut = z.Ints("start tip limit cut")
    step = z.And(start >= 0, limit > 0, start < cut, cut <= tip, cut - start <= limit)
    prove(
        "segmented disk history strictly reduces a stationary deficit",
        step,
        z.And(0 <= tip - cut, tip - cut < tip - start),
    )
    # A certified endpoint reached by one or more segments may cover a
    # partial interval. Its global event index is independent of segmentation.
    base, offset, distance = z.Ints("base offset distance")
    prove(
        "stable block index for reconstructed checkpoints",
        z.And(
            step,
            base >= 0,
            offset >= 0,
            distance >= 0,
            distance <= cut - start,
            offset == cut - start - distance,
        ),
        base + cut - distance == base + start + offset,
    )


def progress():
    # Finite monotone counters cannot change forever in one round. In a fair
    # terminal state all enabled correct sends and their deliveries happened.
    # No Byzantine sender must cooperate. A single safe delivery propagates by
    # induction on its parents and totality of each disabled gap.
    relays, final = z.Ints("relays final")
    prove(
        "READY and ACCEPT totality in fair closure",
        z.And(
            relays >= 0,
            relays <= h,
            relays + b >= q,
            final >= relays,
            final <= h,
            z.Implies(relays > f, final == h),
        ),
        final >= q,
    )
    safe, timed, accept, advanced = z.Ints("safe timed accepted advanced")
    closure = z.And(
        *[z.And(v >= 0, v <= h) for v in (safe, timed, accept, advanced)],
        z.Implies(safe > 0, safe == h),  # preceding totality plus parent induction
        z.Implies(safe == h, advanced == h),
        z.Implies(z.And(safe == 0, advanced < h), timed == h),
        z.Implies(timed >= q, accept == h),
        z.Implies(accept >= q, advanced == h),
    )
    prove("fair round advances with or without a proposal", closure, advanced == h)
    prove(
        "an honest ECHO holder survives any f omissions",
        z.And(relays >= 0, relays <= h, relays + b >= q),
        relays > f,
    )
    # In the synchronous suffix assume a correct leader, safe parent, available
    # data and that all processing, clock skew and queue costs are in delta.
    delta, timeout, skew, send = z.Ints("delta deadline entry_skew proposal_cost")
    prove(
        "honest leader before every deadline",
        z.And(
            delta > 0,
            skew >= 0,
            skew <= 2 * delta,
            send >= 0,
            send <= delta,
            timeout > 6 * delta,
        ),
        skew + send + 3 * delta < timeout,
    )
    echo, ready, votes = z.Ints("stable_echo stable_ready stable_commit")
    prove(
        "honest synchronous round commits without faulty votes",
        z.And(
            echo == h,
            z.Implies(echo >= q, ready == h),
            z.Implies(ready >= q, votes == h),
        ),
        votes >= q,
    )
    # At most b slots can be led by faulty validators in any full
    # rotation. A correct slot in a stable, sufficiently long rotation
    # has the preceding successful-leader guarantee.
    failed, successes = z.Ints("faulty_slots successful_slots")
    prove(
        "an entire timely rotation cannot miss all commits",
        z.And(failed >= 0, failed <= b, successes >= n - failed, successes <= n),
        successes >= q,
    )
    prove(
        "at least one live collector and enough honest shares",
        z.BoolVal(True),
        z.And(f + 1 > b, h >= q),
    )
    # No claim of progress with permanent message loss or unbounded delays.
    prove("a partition can prevent a quorum", b == f, h - 1 < q)


def regression_witnesses():
    # Require concrete prior failures to remain reproducible.
    delta = z.Int("path_delay_ms")
    executed, ordered, peer = z.Ints("local_executed local_ordered remote_executed")
    for name, witness in [
        ("three collectors can all be down", z.And(f == 13, b == 13, 3 <= b)),
        (
            "fixed 500ms expires before READY quorum",
            z.And(f == 13, delta > 0, delta <= 200, 3 * delta > 500),
        ),
        (
            "ordered height hides missing execution proof",
            z.And(
                0 <= executed,
                executed <= ordered,
                ordered <= 10,
                executed < peer,
                peer <= ordered,
            ),
        ),
    ]:
        solver = z.Solver()
        solver.add(domain, witness)
        if solver.check() != z.sat:
            raise AssertionError(name)
        print("PRIOR WITNESS", name)


if __name__ == "__main__":
    regression_witnesses()
    safety()
    stake()
    repair()
    state_sync()
    rotating_quorum()
    crash_recovery()
    commit_publication()
    signing_pipeline()
    archive()
    progress()
    print(f"{checked} non-vacuous obligations proved")

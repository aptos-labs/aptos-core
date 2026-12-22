# Copyright (c) Aptos Foundation
# Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

"""Explore a Simple-IT round with three honest validators and one Byzantine.

A transition represents the first receipt of sufficient messages for an
action. Delay any honest message arbitrarily, and allow the faulty sender to
help any threshold independently or to withhold forever. Collapse states
modulo permutation of the honest replicas. No external dependencies.
"""

(
    ECHO_X,
    ECHO_Y,
    READY_X,
    READY_Y,
    SAFE_X,
    SAFE_Y,
    COMMIT,
    TIMEOUT,
    ACCEPT,
    DISABLED,
    ORDER,
) = (1 << i for i in range(11))
ECHO = ECHO_X | ECHO_Y
READY = READY_X | READY_Y
SAFE = SAFE_X | SAFE_Y
VOTE = COMMIT | TIMEOUT
VALUES = ((ECHO_X, READY_X, SAFE_X), (ECHO_Y, READY_Y, SAFE_Y))


def advanced(local):
    return bool(local & DISABLED or (local & SAFE and local & VOTE))


def enabled(local, count, helper, honest_leader, valid, timely):
    """helper=0 gives mandatory actions in a fair terminal configuration."""
    for echo, ready, safe in VALUES:
        if not local & ECHO and (
            (honest_leader and echo == ECHO_X) or (not honest_leader and helper)
        ):
            yield echo
        if not local & READY and (
            count[echo] + helper >= 3 or count[ready] + helper >= 2
        ):
            yield ready
        # For a valid parent chain and disabled gaps, honest ECHO senders
        # eventually supply the body. An invalid proposal never becomes safe.
        if valid and not local & SAFE and count[ready] + helper >= 3:
            yield safe
    if not advanced(local) and not local & VOTE:
        if local & SAFE:
            yield COMMIT
        elif not timely:
            yield TIMEOUT
    if not local & ACCEPT and (
        count[TIMEOUT] + helper >= 3 or count[ACCEPT] + helper >= 2
    ):
        yield ACCEPT
    if not local & DISABLED and count[ACCEPT] + helper >= 3:
        yield DISABLED
    if local & SAFE and not local & ORDER and count[COMMIT] + helper >= 3:
        yield ORDER


def explore(name, honest_leader, valid, timely):
    # All transitions strictly increase the number of local flags. Infinite
    # executions must eventually stutter. Fairness forbids stuttering while
    # an action supported solely by correct messages remains enabled.
    initial = (0, 0, 0)
    seen = {initial}
    todo = [initial]
    edges = terminal = partial_order = 0
    while todo:
        state = todo.pop()
        union = state[0] | state[1] | state[2]
        count = {
            flag: sum(bool(x & flag) for x in state)
            for flag in (ECHO_X, ECHO_Y, READY_X, READY_Y, TIMEOUT, ACCEPT, COMMIT)
        }
        assert union & READY != READY, state
        assert union & SAFE != SAFE, state
        assert not (union & ORDER and union & DISABLED), state
        assert all(x & VOTE != VOTE for x in state), state
        assert all(not x & ORDER or x & SAFE for x in state), state
        mandatory = False
        for i, local in enumerate(state):
            if i and local == state[i - 1]:
                continue
            args = (honest_leader, valid, timely)
            mandatory |= any(enabled(local, count, 0, *args))
            for flag in enabled(local, count, 1, *args):
                assert not flag & local
                new = list(state)
                new[i] |= flag
                successor = tuple(sorted(new))
                edges += 1
                if successor not in seen:
                    seen.add(successor)
                    todo.append(successor)
        if not mandatory:
            terminal += 1
            assert all(map(advanced, state)), state
            if timely:
                assert all(x & ORDER for x in state), state
            if not valid:
                assert all(x & DISABLED for x in state), state
            if union & ORDER and not all(x & ORDER for x in state):
                partial_order += 1
    assert terminal > 0
    print(
        name,
        "states",
        len(seen),
        "edges",
        edges,
        "fair terminals",
        terminal,
        "partial ordering",
        partial_order,
    )
    return partial_order


if __name__ == "__main__":
    if not __debug__:
        raise RuntimeError("Run without -O to enable invariants")
    explore("timely correct leader", True, True, True)
    explore("delayed correct leader", True, True, False)
    explore("no valid proposal", False, False, False)
    # A Byzantine peer may release COMMIT selectively. The others must
    # advance, but need a later commit or certified repair for total ordering.
    partial = explore("equivocating leader", False, True, False)
    assert partial > 0

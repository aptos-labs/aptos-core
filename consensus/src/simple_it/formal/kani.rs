// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! See formal/README.md for the standalone Kani invocation.
#[path = "../rules.rs"]
mod rules;
use rules::{Action, Sent};

fn action() -> Action {
    match kani::any::<u8>() {
        0 => Action::Echo,
        1 => Action::Ready,
        2 => Action::Commit,
        3 => Action::Timeout,
        _ => Action::Accept,
    }
}

// Inductive over arbitrarily many steps, including stale messages and retries.
// Build every legal subset by choosing each of the five actions independently.
#[kani::proof]
fn send_invariant() {
    let mut sent = Sent::default();
    assert!(sent.undecided());
    if kani::any() {
        sent.record(Action::Echo, false);
    }
    if kani::any() {
        sent.record(Action::Ready, false);
    }
    if kani::any() {
        sent.record(Action::Accept, false);
    }
    if kani::any() {
        sent.record(Action::Commit, true);
    }
    if kani::any() {
        sent.record(Action::Timeout, false);
    }
    let before = sent;
    let safe = kani::any();
    let a = action();
    let accepted = sent.record(a, safe);
    assert!(!(sent.contains(Action::Commit) && sent.contains(Action::Timeout)));
    assert!(!accepted || (!before.contains(a) && sent.contains(a)));
    assert!(!accepted || a != Action::Commit || safe);
    let old = action();
    assert!(!before.contains(old) || sent.contains(old));
    assert!(!sent.record(a, safe));
    if before.undecided() && (a == Action::Timeout || (a == Action::Commit && safe)) {
        assert!(accepted);
    }
}

#[kani::proof]
fn exact_thresholds() {
    let f = usize::from(kani::any::<u16>());
    kani::assume(f > 0 && 3 * f + 1 <= 65535);
    let c = usize::from(kani::any::<u16>());
    kani::assume(c <= 3 * f + 1);
    assert_eq!(rules::quorum(c, f), c >= 2 * f + 1);
    assert_eq!(rules::relay(c, f, false), c >= 2 * f + 1);
    assert_eq!(rules::relay(c, f, true), c >= f + 1);
    assert!(!rules::relay(f, f, true));
}

#[kani::proof]
fn extends_only_a_safe_parent_with_disabled_gap() {
    let (root, parent, r) = (kani::any::<u64>(), kani::any::<u64>(), kani::any::<u64>());
    let (safe, disabled, committed) = (kani::any(), kani::any(), kani::any());
    let extend = rules::can_extend(root, parent, r, safe, disabled);
    assert!(!extend || (root <= parent && parent < r && safe && disabled));
    assert_eq!(
        rules::can_order(extend, committed),
        safe && disabled && committed && parent >= root && r > parent
    );
}

#[kani::proof]
fn distinct_collectors_40() {
    let (start, a, b) = (
        kani::any::<usize>(),
        kani::any::<usize>(),
        kani::any::<usize>(),
    );
    kani::assume(start < 40 && a <= 13 && b <= 13 && a != b);
    let x = rules::collector(start, a, 40);
    let y = rules::collector(start, b, 40);
    assert!(x < 40 && y < 40 && x != y);
}

#[kani::proof]
fn adaptive_after_unsuccessful_rotation() {
    let distance = kani::any::<u64>();
    kani::assume(distance > 0 && distance < 40 * 63);
    let now = rules::deadline_ms(500, distance, 40);
    let next = rules::deadline_ms(500, distance + 40, 40);
    assert!(next >= now && now >= 500);
    assert!(next > now || now == u64::MAX);
}

#[kani::proof]
fn buffered_quorum_cannot_skip_the_vote() {
    let (r, current) = (kani::any::<u64>(), kani::any::<u64>());
    let mut sent = Sent::default();
    let timed_out = kani::any();
    if timed_out {
        sent.record(Action::Timeout, false);
    }
    let safe = kani::any();
    if rules::should_vote(r, current, safe, sent.undecided()) {
        assert!(sent.record(Action::Commit, safe));
    }
    if r == current && rules::can_order(safe, true) {
        assert!(!sent.undecided());
    }
    assert_eq!(
        sent.contains(Action::Commit),
        safe && r == current && !timed_out
    );
}

#[kani::proof]
fn missing_execution_proof() {
    let (executed, ordered, peer) = (kani::any::<u64>(), kani::any::<u64>(), kani::any::<u64>());
    kani::assume(executed <= ordered);
    let (same_epoch, same_block) = (kani::any(), kani::any());
    let ask = rules::needs_sync(executed, peer);
    let forward = rules::decision_matches(executed, ordered, peer, same_epoch, same_block);
    assert_eq!(ask, peer > executed);
    assert_eq!(forward, ask && peer <= ordered && same_epoch && same_block);
}

#[kani::proof]
#[kani::unwind(10)]
fn reward_skew_does_not_change_four_validator_quorums() {
    // Exhaust all four-byte weight vectors and all 16 choices of voters.
    // The companion Z3 check handles arbitrary integer voting power.
    let mut weights = kani::any::<[u8; 4]>().map(u64::from);
    let mut power = 0u128;
    let mut total = 0u128;
    let mut count = 0;
    for weight in weights {
        total += u128::from(weight);
        if kani::any() {
            count += 1;
            power += u128::from(weight);
        }
    }
    let q = total * 2 / 3 + 1;
    if rules::equivalent_quorums(&mut weights, q) {
        assert_eq!(count >= 3, power >= q);
        assert_eq!(count <= 1, power * 3 < total);
    }
}

#[kani::proof]
fn sync_only_forward_within_one_epoch() {
    let (local, target) = (kani::any::<u64>(), kani::any::<u64>());
    let (count, ends) = (kani::any::<usize>(), kani::any::<bool>());
    let sync = rules::use_state_sync(local, target, count, ends);
    let gap = u128::from(target).saturating_sub(u128::from(local));
    assert_eq!(
        sync,
        !ends && count > 0 && gap > 0 && (gap >= 50_000 || count >= 128)
    );
}

// Each lock has five classes, of which COMMIT and TIMEOUT are mutually
// exclusive. Four successful sends therefore cover every possible log.
// Model a crash at any WAL boundary, including before the network send.
#[kani::proof]
#[kani::unwind(6)]
fn reopen_preserves_every_durable_send() {
    let mut live = Sent::default();
    let mut reopened = Sent::default();
    let crash_after: u8 = kani::any();
    kani::assume(crash_after <= 4);
    for i in 0..crash_after {
        let a = action();
        let safe = kani::any();
        if live.record(a, safe) {
            assert!(reopened.record(a, true));
            assert!(!reopened.record(a, true));
        }
        assert!(!reopened.contains(Action::Commit) || !reopened.contains(Action::Timeout));
        let prior = action();
        assert_eq!(live.contains(prior), reopened.contains(prior));
        assert!(i < 4);
    }
    let future = action();
    let safe = kani::any();
    assert_eq!(live.record(future, safe), reopened.record(future, safe));
}

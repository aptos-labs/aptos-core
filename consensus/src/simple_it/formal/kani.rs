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
    let total = (3 * f + 1) as u128;
    assert_eq!(rules::quorum(c as u128, total), c >= 2 * f + 1);
    assert_eq!(rules::relay(c as u128, total, false), c >= 2 * f + 1);
    assert_eq!(rules::relay(c as u128, total, true), c >= f + 1);
    assert!(!rules::relay(f as u128, total, true));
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
fn weighted_thresholds_match_execution() {
    let power = kani::any::<u128>();
    let total = kani::any::<u128>();
    kani::assume(total > 0 && total < (1u128 << 80) && power <= total);
    let q = 2 * total / 3 + 1;
    assert_eq!(rules::quorum(power, total), power >= q);
    assert_eq!(rules::relay(power, total, true), power > total - q);
    assert_eq!(rules::relay(power, total, false), power >= q);
}

#[kani::proof]
fn sync_only_forward_within_one_epoch() {
    let (local, target) = (kani::any::<u64>(), kani::any::<u64>());
    let (count, ends) = (kani::any::<usize>(), kani::any::<bool>());
    let anchored = kani::any();
    let sync = rules::use_state_sync(local, target, count, ends, anchored);
    let gap = u128::from(target).saturating_sub(u128::from(local));
    assert_eq!(
        sync,
        anchored && !ends && count > 0 && gap > 0 && (gap >= 50_000 || count >= 128)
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

#[kani::proof]
fn early_announcement_never_votes_the_child() {
    let (r, p, c) = (kani::any::<u64>(), kani::any::<u64>(), kani::any::<u64>());
    let (open, disabled, ready, free) = (kani::any(), kani::any(), kani::any(), kani::any());
    let publish = rules::can_announce_child(r, p, c, open, disabled, ready, free);
    assert_eq!(
        publish,
        p == r && u128::from(c) == u128::from(r) + 1 && open && !disabled && ready && free
    );
    if publish {
        assert!(!rules::should_vote(c, r, true, true));
        let mut sent = Sent::default();
        assert!(sent.record(Action::Echo, false));
        assert!(!sent.record(Action::Echo, false));
        assert!(!sent.record(Action::Commit, false));
        assert!(sent.record(Action::Timeout, false));
        assert!(!sent.record(Action::Commit, true));
    }
}

#[kani::proof]
fn sync_covers_unexecuted_ordered_prefix() {
    let (executed, ordered, incoming) =
        (kani::any::<u64>(), kani::any::<u64>(), kani::any::<u64>());
    let result = rules::sync_range(executed, ordered, incoming);
    let end = u128::from(ordered) + u128::from(incoming);
    let fits = end <= u128::from(u64::MAX)
        && end <= u128::from(executed) + u128::from(rules::MAX_SYNC_BLOCKS);
    assert_eq!(
        result.is_some(),
        ordered >= executed && incoming > 0 && fits
    );
    if let Some(len) = result {
        assert_eq!(u128::from(executed) + u128::from(len), end);
        assert!(len >= incoming);
    }
}

#[kani::proof]
fn only_matching_completion_releases_recovery() {
    let mut b = rules::Barrier::default();
    let (epoch, round): (u64, u64) = kani::any();
    let (e, r): (u64, u64) = kani::any();
    let old = b.begin(epoch, round).unwrap();
    assert!(!b.active());
    assert!(b.begin(e, r).is_none());
    let ok = b.finish(old, e, r);
    assert_eq!(ok, epoch == e && round == r);
    assert_eq!(b.active(), ok);
    if !ok {
        assert!(b.finish(old, epoch, round));
    }
    assert!(!b.finish(old, epoch, round));
    let new = b.begin(epoch, round).unwrap();
    assert!(!b.finish(old, epoch, round));
    assert!(!b.active());
    assert!(b.finish(new, epoch, round));
    assert!(b.active());
}

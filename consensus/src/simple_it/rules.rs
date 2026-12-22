// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Pure decision rules shared by the validator and the standalone Kani harness.
//! Counts refer to distinct authenticated senders, for one epoch, round and
//! digest (where applicable). The epoch constructor enforces n = 3f + 1.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Echo,
    Ready,
    Commit,
    Timeout,
    Accept,
}

#[derive(Clone, Copy, Default)]
pub struct Sent(u8);

impl Sent {
    pub fn contains(self, a: Action) -> bool {
        self.0 & (1 << a as u8) != 0
    }

    pub fn undecided(self) -> bool {
        !self.contains(Action::Timeout) && !self.contains(Action::Commit)
    }

    /// Single writer. Record before sending, including on retry and loopback.
    pub fn record(&mut self, a: Action, safe: bool) -> bool {
        if self.contains(a)
            || (a == Action::Commit && !safe)
            || (matches!(a, Action::Commit | Action::Timeout) && !self.undecided())
        {
            return false;
        }
        self.0 |= 1 << a as u8;
        true
    }
}

pub fn quorum(count: usize, f: usize) -> bool {
    count > 2 * f
}

pub fn relay(count: usize, f: usize, cascade: bool) -> bool {
    if cascade {
        count > f
    } else {
        quorum(count, f)
    }
}

pub fn can_order(safe: bool, committed: bool) -> bool {
    safe && committed
}

pub fn can_extend(
    root: u64,
    parent: u64,
    round: u64,
    parent_safe: bool,
    gap_disabled: bool,
) -> bool {
    root <= parent && parent < round && parent_safe && gap_disabled
}

/// A complete unsuccessful leader rotation doubles the timeout. A fresh
/// ordered tip resets the distance. Avoid a shift or multiplication overflow.
pub fn deadline_ms(base: u64, distance: u64, validators: u64) -> u64 {
    let rotations = distance.saturating_sub(1) / validators;
    base.max(1).saturating_mul(1u64 << rotations.min(63))
}

/// A fixed group of three may all be Byzantine. Distinct consecutive indices
/// guarantee a correct collector with f+1 destinations under a static fault set.
pub fn collector(start: usize, offset: usize, n: usize) -> usize {
    (start + offset) % n
}

/// The current round must vote before delivering, even when the last missing
/// input was the proposal body and a COMMIT quorum was already buffered.
pub fn should_vote(round: u64, current: u64, safe: bool, undecided: bool) -> bool {
    round == current && safe && undecided
}

/// Compare execution progress, since a node may have ordered ahead of its
/// execution pipeline. A peer may reply with a proof alone or with history.
pub fn needs_sync(executed: u64, advertised: u64) -> bool {
    advertised > executed
}

pub fn decision_matches(
    executed: u64,
    ordered: u64,
    round: u64,
    same_epoch: bool,
    same_block: bool,
) -> bool {
    same_epoch && same_block && executed < round && round <= ordered
}

/// The heaviest 2f must fall short, and the lightest 2f+1 must qualify.
/// These two extremal sets suffice for every subset of nonnegative weights.
/// Reject unsupported committee sizes and nonstandard quorum thresholds.
pub fn equivalent_quorums(weights: &mut [u64], quorum_power: u128) -> bool {
    let n = weights.len();
    if !(4..=u16::MAX as usize).contains(&n) || n % 3 != 1 || weights.contains(&0) {
        return false;
    }
    weights.sort_unstable();
    let power = |w: &[u64]| w.iter().copied().map(u128::from).sum::<u128>();
    let f = n / 3;
    quorum_power == 2 * power(weights) / 3 + 1
        && power(&weights[n - 2 * f..]) < quorum_power
        && power(&weights[..2 * f + 1]) >= quorum_power
}

/// The caller first verifies the full path, terminal execution certificate
/// and execution window. Small gaps are cheaper to re-execute.
pub fn use_state_sync(local: u64, target: u64, blocks: usize, ends_epoch: bool) -> bool {
    !ends_epoch && target > local && blocks > 0 && (target - local >= 50_000 || blocks >= 128)
}

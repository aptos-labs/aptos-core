// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Pure decision rules shared by the validator and the standalone Kani harness.
//! Power refers to distinct authenticated senders in one epoch and round,
//! grouped by digest where applicable. Total power fits in 80 bits.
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

/// W is the sum of at most u16::MAX positive u64 stakes. At most
/// W-Q stake is faulty. A relay must therefore carry at least W-Q+1.
pub fn quorum(power: u128, total: u128) -> bool {
    power * 3 > total * 2
}

pub fn relay(power: u128, total: u128, cascade: bool) -> bool {
    if cascade {
        power * 3 >= total
    } else {
        quorum(power, total)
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

/// Walk the committee once, starting at a rotating index, until the
/// selected power exceeds the maximum possible faulty power.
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

/// The caller first verifies the full path, terminal execution certificate
/// and execution window. Small gaps are cheaper to re-execute.
pub fn use_state_sync(
    local: u64,
    target: u64,
    blocks: usize,
    ends_epoch: bool,
    anchored: bool,
) -> bool {
    anchored
        && !ends_epoch
        && target > local
        && blocks > 0
        && (target - local >= 50_000 || blocks >= 128)
}

/// One-round speculation is only a permission to start reliable broadcast.
/// It does not change delivery, voting or ordering eligibility.
pub fn can_announce_child(
    current: u64,
    parent: u64,
    child: u64,
    undecided: bool,
    disabled: bool,
    matching_ready: bool,
    child_free: bool,
) -> bool {
    current == parent
        && current.checked_add(1) == Some(child)
        && undecided
        && !disabled
        && matching_ready
        && child_free
}

// Bound the local unexecuted prefix plus one incoming segment.
pub const MAX_SYNC_BLOCKS: u64 = 3072;

pub fn sync_range(executed: u64, ordered: u64, incoming: u64) -> Option<u64> {
    let tip = ordered.checked_add(incoming)?;
    let len = tip.checked_sub(executed)?;
    if executed > ordered {
        return None;
    }
    (incoming > 0 && len <= MAX_SYNC_BLOCKS).then_some(len)
}

#[cfg(test)]
mod recovery_tests {
    use super::*;

    #[test]
    fn sync_requires_a_checkpoint_and_includes_interrupted_execution() {
        for anchored in [false, true] {
            assert_eq!(use_state_sync(1, 50_001, 1, false, anchored), anchored);
            assert_eq!(use_state_sync(1, 2, 128, false, anchored), anchored);
            assert!(!use_state_sync(1, 50_000, 127, false, anchored));
            assert!(!use_state_sync(1, 50_001, 128, true, anchored));
        }
        assert_eq!(sync_range(20, 25, 140), Some(145));
        assert_eq!(sync_range(25, 25, 140), Some(140));
        assert_eq!(sync_range(25, 24, 140), None);
        assert_eq!(sync_range(0, u64::MAX, 1), None);
        assert_eq!(sync_range(u64::MAX, u64::MAX, 1), None);
        assert_eq!(sync_range(0, MAX_SYNC_BLOCKS, 1), None);
    }
}

/// One actor owns both transitions and the right to send. Retries retain
/// their ticket. An old completion cannot release a new recovery.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ticket {
    epoch: u64,
    round: u64,
    generation: u64,
}
#[derive(Default)]
pub struct Barrier {
    generation: u64,
    pending: Option<Ticket>,
}
impl Barrier {
    pub fn active(&self) -> bool {
        self.pending.is_none()
    }

    pub fn begin(&mut self, epoch: u64, round: u64) -> Option<Ticket> {
        if !self.active() {
            return None;
        }
        self.generation = self.generation.checked_add(1)?;
        let t = Ticket {
            epoch,
            round,
            generation: self.generation,
        };
        self.pending = Some(t);
        Some(t)
    }

    pub fn finish(&mut self, t: Ticket, epoch: u64, round: u64) -> bool {
        if self.pending != Some(t) || t.epoch != epoch || t.round != round {
            return false;
        }
        self.pending = None;
        true
    }
}

// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! A tip advertisement is a scheduling hint. Only the existing proof and
//! path verification can authorize importing data from the selected peer.
use super::{Author, BTreeMap, Duration, Instant};
use aptos_types::validator_verifier::ValidatorVerifier;

// Allow six repair ticks for an archive read and a large network reply.
// Requests can overlap after this delay since packets may disappear.
const RETRY: Duration = Duration::from_millis(900);

#[derive(Default)]
pub(super) struct Repair {
    offers: BTreeMap<Author, u64>,
    anchors: BTreeMap<Author, u64>,
    progress: BTreeMap<Author, u64>,
    last_request: Option<(u64, Instant)>,
    cursor: Option<Author>,
    fair_turn: bool,
}

impl Repair {
    #[cfg(test)]
    fn offer(&mut self, peer: Author, tip: u64) {
        self.advertise(peer, tip, 0);
    }

    pub(super) fn advertise(&mut self, peer: Author, tip: u64, anchor: u64) {
        self.offers.insert(peer, tip);
        self.progress.insert(peer, tip);
        self.anchors
            .insert(peer, if anchor <= tip { anchor } else { 0 });
    }

    // In pinned mode the final rounds after a certified boundary may
    // require live replay from the original voters. Pipeline a small number
    // only when more than the fault budget advertises that much progress.
    // This grants no voting credit and never advances a round.
    pub(super) fn replay_through(&self, current: u64, verifier: &ValidatorVerifier) -> u64 {
        let mut end = current;
        for _ in 0..super::recovery::BATCH {
            let ahead = self
                .progress
                .iter()
                .filter_map(|(author, tip)| (*tip > end).then_some(author));
            if verifier.check_voting_power(ahead, false).is_err() {
                break;
            }
            end += 1;
        }
        end
    }

    pub(super) fn request(&mut self, root: u64, executed: u64, now: Instant) -> Option<Author> {
        if let Some((after, sent)) = self.last_request {
            if after != root {
                self.fair_turn = false;
            } else if now.duration_since(sent) < RETRY {
                return None;
            }
        }
        self.offers.retain(|_, tip| *tip > executed);
        let peer = if self.fair_turn {
            // Never let a peer advertising an impossible height monopolize
            // retries. Keep unselected offers until consumed or overtaken.
            let next = self
                .offers
                .keys()
                .find(|p| self.cursor.is_none_or(|last| **p > last))
                .or_else(|| self.offers.keys().next())?;
            self.cursor = Some(*next);
            *next
        } else {
            *self
                .offers
                .iter()
                .max_by_key(|(p, tip)| {
                    let anchor = self.anchors.get(*p).copied().unwrap_or_default();
                    (anchor.saturating_sub(root), **tip)
                })?
                .0
        };
        self.fair_turn = !self.fair_turn;
        self.offers.remove(&peer);
        self.last_request = Some((root, now));
        Some(peer)
    }
}

/// Spread probes across the committee. A single validator's rotating
/// starting position visits every peer, including with unequal stake.
pub(super) fn probes(peers: &[Author], own: usize, step: usize) -> Vec<Author> {
    let n = peers.len();
    let fanout = n.min(3);
    (0..fanout)
        .map(|i| (own + step % n + i * n / fanout) % n)
        .filter(|index| *index != own)
        .map(|index| peers[index])
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn peer(i: u8) -> Author {
        Author::new([i; 32])
    }

    #[test]
    fn coalesces_replies_and_retries_after_loss_or_progress() {
        let mut repair = Repair::default();
        let now = Instant::now();
        repair.offer(peer(1), 20);
        repair.offer(peer(2), 55);
        repair.offer(peer(3), 10);
        assert_eq!(repair.request(12, 10, now), Some(peer(2)));
        assert_eq!(repair.request(12, 10, now + RETRY / 2), None);
        assert_eq!(repair.request(12, 10, now + RETRY), Some(peer(1)));
        repair.offer(peer(4), 58);
        assert_eq!(repair.request(20, 20, now + RETRY), Some(peer(4)));
        assert_eq!(repair.request(58, 58, now + RETRY), None);
    }

    #[test]
    fn prefer_joint_checkpoint_then_rotate_even_if_tip_is_higher() {
        let mut repair = Repair::default();
        let now = Instant::now();
        repair.advertise(peer(1), 100, 101);
        repair.advertise(peer(2), 80, 60);
        repair.advertise(peer(3), 70, 65);
        assert_eq!(repair.request(10, 10, now), Some(peer(3)));
        repair.advertise(peer(3), 70, 65);
        assert_eq!(repair.request(10, 10, now + RETRY), Some(peer(1)));
    }

    #[test]
    fn lying_advertisements_cannot_starve_an_honest_source() {
        let mut repair = Repair::default();
        let now = Instant::now();
        repair.offer(peer(9), 12);
        for i in 0..10 {
            for bad in 0..4 {
                repair.offer(peer(bad), u64::MAX);
            }
            if repair.request(1, 1, now + RETRY * i) == Some(peer(9)) {
                return;
            }
        }
        panic!("honest source never tried");
    }

    #[test]
    fn replay_lookahead_requires_distinct_relay_power_at_every_height() {
        let (signers, verifier) =
            aptos_types::validator_verifier::random_validator_verifier(4, None, true);
        let mut repair = Repair::default();
        for _ in 0..3 {
            repair.offer(signers[0].author(), u64::MAX);
        }
        assert_eq!(repair.replay_through(10, &verifier), 10);
        repair.offer(signers[1].author(), 12);
        assert_eq!(repair.replay_through(10, &verifier), 12);
        assert_eq!(repair.replay_through(12, &verifier), 12);
        repair.offer(signers[2].author(), u64::MAX);
        assert_eq!(repair.replay_through(12, &verifier), 20);
        assert_eq!(repair.replay_through(u64::MAX - 1, &verifier), u64::MAX);
    }

    #[test]
    fn rotating_probes_cover_every_other_validator_without_duplicates() {
        for n in 1..=40 {
            let peers: Vec<_> = (0..n).map(peer).collect();
            for own in 0..peers.len() {
                let mut seen = std::collections::BTreeSet::new();
                for step in 0..peers.len() {
                    let targets = probes(&peers, own, step);
                    assert!(targets.len() <= 3 && !targets.contains(&peers[own]));
                    assert_eq!(
                        targets
                            .iter()
                            .collect::<std::collections::BTreeSet<_>>()
                            .len(),
                        targets.len()
                    );
                    seen.extend(targets);
                }
                assert_eq!(seen.len(), peers.len() - 1);
            }
        }
    }
}

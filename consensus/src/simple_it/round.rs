// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Simple-IT, non-speculative protocol (arXiv:2606.14404, figures 2 and 4).
//! A sender is always the authenticated network peer, never a field in a vote.
use super::{
    rules::{self, Action, Sent},
    Author, HashValue,
};
use aptos_types::validator_verifier::ValidatorVerifier;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) enum Signal {
    Echo(HashValue),
    Ready(HashValue),
    Commit,
    Timeout,
    Accept,
}

#[derive(Default)]
pub(super) struct Round {
    echoes: HashMap<Author, HashValue>,
    ready: HashMap<Author, HashValue>,
    commits: HashSet<Author>,
    timeouts: HashSet<Author>,
    accepts: HashSet<Author>,
    pub sent: Vec<Signal>,
    lock: Sent,
    pub delivered: Option<HashValue>,
    pub disabled: bool,
    pub committed: bool,
    pub safe: bool,
}

impl Round {
    pub fn can_echo(&self) -> bool {
        !self.lock.contains(Action::Echo)
    }

    pub fn undecided(&self) -> bool {
        self.lock.undecided()
    }

    /// Restore only the send lock and local contribution. Never infer a
    /// safe parent from our own earlier vote. A single large validator
    /// can itself cross a threshold, including a relay still due at crash.
    pub fn restore(
        &mut self,
        s: Signal,
        author: Author,
        verifier: &ValidatorVerifier,
    ) -> anyhow::Result<Option<Signal>> {
        anyhow::ensure!(self.record_send(s, true), "contradictory persisted signals");
        Ok(self.receive(author, s, verifier))
    }

    pub fn record(&mut self, s: Signal) -> bool {
        self.record_send(s, self.safe)
    }

    fn record_send(&mut self, s: Signal, safe: bool) -> bool {
        let a = match s {
            Signal::Echo(_) => Action::Echo,
            Signal::Ready(_) => Action::Ready,
            Signal::Commit => Action::Commit,
            Signal::Timeout => Action::Timeout,
            Signal::Accept => Action::Accept,
        };
        if !self.lock.record(a, safe) {
            return false;
        }
        self.sent.push(s);
        true
    }

    pub fn receive(
        &mut self,
        sender: Author,
        signal: Signal,
        verifier: &ValidatorVerifier,
    ) -> Option<Signal> {
        use Signal::*;
        verifier.get_voting_power(&sender)?;
        let total = verifier.total_voting_power();
        match signal {
            Echo(id) | Ready(id) => {
                let votes = if matches!(signal, Echo(_)) {
                    &mut self.echoes
                } else {
                    &mut self.ready
                };
                if votes.contains_key(&sender) {
                    return None;
                }
                votes.insert(sender, id);
                let power = verifier
                    .sum_voting_power(
                        votes
                            .iter()
                            .filter_map(|(peer, v)| (*v == id).then_some(peer)),
                    )
                    .ok()?;
                if matches!(signal, Ready(_)) && rules::quorum(power, total) {
                    self.delivered = Some(id);
                }
                if rules::relay(power, total, matches!(signal, Ready(_)))
                    && !self.lock.contains(Action::Ready)
                {
                    return Some(Ready(id));
                }
            },
            Commit => {
                if !self.commits.insert(sender) {
                    return None;
                }
                let power = verifier.sum_voting_power(self.commits.iter()).ok()?;
                self.committed = rules::quorum(power, total);
            },
            Timeout | Accept => {
                let threshold_met = if signal == Timeout {
                    if !self.timeouts.insert(sender) {
                        return None;
                    }
                    let power = verifier.sum_voting_power(self.timeouts.iter()).ok()?;
                    rules::relay(power, total, false)
                } else {
                    if !self.accepts.insert(sender) {
                        return None;
                    }
                    let power = verifier.sum_voting_power(self.accepts.iter()).ok()?;
                    self.disabled = rules::quorum(power, total);
                    rules::relay(power, total, true)
                };
                if threshold_met && !self.lock.contains(Action::Accept) {
                    return Some(Accept);
                }
            },
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::{Signal::*, *};
    fn peer(i: u8) -> Author {
        let mut bytes = [0; 32];
        bytes[0] = i;
        Author::new(bytes)
    }

    #[test]
    fn equivocation_and_duplicate_senders() {
        let (_, verifier) =
            aptos_types::validator_verifier::random_validator_verifier(40, None, true);
        let mut state = Round::default();
        let a = HashValue::zero();
        let b = HashValue::sha3_256_of(b"b");
        for i in 0..26 {
            assert_eq!(state.receive(peer(i), Echo(a), &verifier), None);
            assert_eq!(state.receive(peer(i), Echo(b), &verifier), None);
            assert_eq!(state.receive(peer(i), Echo(a), &verifier), None);
        }
        assert_eq!(state.receive(peer(26), Echo(a), &verifier), Some(Ready(a)));
        assert!(state.record(Ready(a)));
        for i in 0..13 {
            assert_eq!(state.receive(peer(i), Ready(b), &verifier), None);
        }
        assert_eq!(state.delivered, None);
        for i in 13..40 {
            assert_eq!(state.receive(peer(i), Ready(a), &verifier), None);
        }
        assert_eq!(state.delivered, Some(a));
    }

    #[test]
    fn cascading_and_timeout_exclusion() {
        let (_, verifier) =
            aptos_types::validator_verifier::random_validator_verifier(40, None, true);
        let mut r = Round::default();
        let id = HashValue::zero();
        for i in 0..13 {
            assert_eq!(r.receive(peer(i), Ready(id), &verifier), None);
            assert_eq!(r.receive(peer(i), Accept, &verifier), None);
        }
        assert_eq!(r.receive(peer(13), Ready(id), &verifier), Some(Ready(id)));
        assert_eq!(r.receive(peer(13), Accept, &verifier), Some(Accept));
        assert!(r.record(Timeout));
        assert!(r.record(Accept));
        assert!(!r.undecided());
        for i in 14..26 {
            r.receive(peer(i), Accept, &verifier);
        }
        assert!(!r.disabled);
        r.receive(peer(26), Accept, &verifier);
        assert!(r.disabled);
    }

    #[test]
    fn heavy_validator_recovers_outstanding_relay() {
        let (v, verifier) =
            aptos_types::validator_verifier::random_validator_verifier_with_voting_power(
                4,
                None,
                true,
                &[7, 1, 1, 1],
            );
        let mut r = Round::default();
        assert_eq!(
            r.restore(Timeout, v[0].author(), &verifier).unwrap(),
            Some(Accept)
        );
        assert!(!r.disabled);
        assert!(r.record(Accept));
        r.receive(v[0].author(), Accept, &verifier);
        assert!(r.disabled);
        assert!(!r.record(Commit));
        let mut r = Round::default();
        let id = HashValue::zero();
        assert_eq!(
            r.restore(Echo(id), v[0].author(), &verifier).unwrap(),
            Some(Ready(id))
        );
        assert!(r.delivered.is_none() && !r.safe);
    }

    #[test]
    fn timeout_votes_do_not_disable_without_accepts() {
        let (_, verifier) =
            aptos_types::validator_verifier::random_validator_verifier(40, None, true);
        let mut r = Round::default();
        for i in 0..26 {
            assert_eq!(r.receive(peer(i), Timeout, &verifier), None);
        }
        assert_eq!(r.receive(peer(26), Timeout, &verifier), Some(Accept));
        assert!(!r.disabled);
        let mut r = Round::default();
        for i in 0..26 {
            r.receive(peer(i), Commit, &verifier);
        }
        assert!(!r.committed);
        r.receive(peer(26), Commit, &verifier);
        assert!(r.committed && !r.safe);
    }
}

#[cfg(test)]
#[path = "formal/round_tests.rs"]
mod formal_round_tests;

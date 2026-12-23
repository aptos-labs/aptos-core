// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Simple-IT, non-speculative protocol (arXiv:2606.14404, figures 2 and 4).
//! A sender is always the authenticated network peer, never a field in a vote.
use super::{
    rules::{self, Action, Sent},
    Author, HashValue,
};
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
    /// delivered body or a safe parent from our own earlier vote.
    pub fn restore(&mut self, s: Signal, author: Author, f: usize) -> anyhow::Result<()> {
        anyhow::ensure!(self.record_send(s, true), "contradictory persisted signals");
        self.receive(author, s, f);
        Ok(())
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

    pub fn receive(&mut self, sender: Author, signal: Signal, f: usize) -> Option<Signal> {
        use Signal::*;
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
                let count = votes.values().filter(|&&v| v == id).count();
                if matches!(signal, Ready(_)) && rules::quorum(count, f) {
                    self.delivered = Some(id);
                }
                if rules::relay(count, f, matches!(signal, Ready(_)))
                    && !self.lock.contains(Action::Ready)
                {
                    return Some(Ready(id));
                }
            },
            Commit => {
                self.commits.insert(sender);
                self.committed = rules::quorum(self.commits.len(), f);
            },
            Timeout | Accept => {
                let threshold_met = if signal == Timeout {
                    self.timeouts.insert(sender);
                    rules::relay(self.timeouts.len(), f, false)
                } else {
                    self.accepts.insert(sender);
                    self.disabled = rules::quorum(self.accepts.len(), f);
                    rules::relay(self.accepts.len(), f, true)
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
        Author::new([i; 32])
    }

    #[test]
    fn equivocation_and_duplicate_senders() {
        let mut state = Round::default();
        let a = HashValue::zero();
        let b = HashValue::sha3_256_of(b"b");
        for i in 0..26 {
            assert_eq!(state.receive(peer(i), Echo(a), 13), None);
            assert_eq!(state.receive(peer(i), Echo(b), 13), None);
            assert_eq!(state.receive(peer(i), Echo(a), 13), None);
        }
        assert_eq!(state.receive(peer(26), Echo(a), 13), Some(Ready(a)));
        assert!(state.record(Ready(a)));
        for i in 0..13 {
            assert_eq!(state.receive(peer(i), Ready(b), 13), None);
        }
        assert_eq!(state.delivered, None);
        for i in 13..40 {
            assert_eq!(state.receive(peer(i), Ready(a), 13), None);
        }
        assert_eq!(state.delivered, Some(a));
    }

    #[test]
    fn cascading_and_timeout_exclusion() {
        let mut r = Round::default();
        let id = HashValue::zero();
        for i in 0..13 {
            assert_eq!(r.receive(peer(i), Ready(id), 13), None);
            assert_eq!(r.receive(peer(i), Accept, 13), None);
        }
        assert_eq!(r.receive(peer(13), Ready(id), 13), Some(Ready(id)));
        assert_eq!(r.receive(peer(13), Accept, 13), Some(Accept));
        assert!(r.record(Timeout));
        assert!(r.record(Accept));
        assert!(!r.undecided());
        for i in 14..26 {
            r.receive(peer(i), Accept, 13);
        }
        assert!(!r.disabled);
        r.receive(peer(26), Accept, 13);
        assert!(r.disabled);
    }

    #[test]
    fn timeout_votes_do_not_disable_without_accepts() {
        let mut r = Round::default();
        for i in 0..26 {
            assert_eq!(r.receive(peer(i), Timeout, 13), None);
        }
        assert_eq!(r.receive(peer(26), Timeout, 13), Some(Accept));
        assert!(!r.disabled);
        let mut r = Round::default();
        for i in 0..26 {
            r.receive(peer(i), Commit, 13);
        }
        assert!(!r.committed);
        r.receive(peer(26), Commit, 13);
        assert!(r.committed && !r.safe);
    }
}

#[cfg(test)]
#[path = "formal/round_tests.rs"]
mod formal_round_tests;

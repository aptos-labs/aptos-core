// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Holds slim votes, slim order votes and slim round timeouts that arrived before this node
//! could process them.
//!
//! A slim vote has no `SyncInfo`, so a node that has not entered the vote's round cannot
//! catch up from the vote. A slim order vote has no QC, so a node that has not formed the
//! QC cannot use the order vote yet. A slim round timeout has neither. This buffer keeps
//! such messages until the node gets the missing certificate from its own vote aggregation,
//! a proposal, a full timeout message, or a `SyncInfo` that it asked for.
//!
//! The buffer keeps at most one message per author and round, and only for a bounded
//! window of rounds, so a Byzantine validator cannot grow it without limit.

use aptos_consensus_types::{
    common::{Author, Round},
    order_vote::OrderVote,
    slim_vote_msg::SlimRoundTimeoutMsg,
    vote::Vote,
};
use aptos_crypto::HashValue;
use std::collections::BTreeMap;

/// The number of rounds above the current round for which votes are kept.
pub const DEFAULT_FUTURE_VOTE_ROUNDS: Round = 2;
const MAX_EXPERIMENTAL_FUTURE_VOTE_ROUNDS: Round = 30;

/// The number of rounds above the highest ordered round for which order votes are kept.
/// This is the same window that `RoundManager` accepts for regular order votes.
pub const MAX_FUTURE_ORDER_VOTE_ROUNDS: Round = 100;

pub struct PendingSlimVotes {
    max_future_vote_rounds: Round,
    votes: BTreeMap<Round, BTreeMap<Author, Vote>>,
    order_votes: BTreeMap<Round, BTreeMap<Author, OrderVote>>,
    timeouts: BTreeMap<Round, BTreeMap<Author, SlimRoundTimeoutMsg>>,
}

impl PendingSlimVotes {
    pub fn new(max_future_vote_rounds: Round) -> Self {
        Self {
            max_future_vote_rounds: max_future_vote_rounds.min(MAX_EXPERIMENTAL_FUTURE_VOTE_ROUNDS),
            votes: BTreeMap::new(),
            order_votes: BTreeMap::new(),
            timeouts: BTreeMap::new(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.votes.is_empty() && self.order_votes.is_empty() && self.timeouts.is_empty()
    }

    /// Keeps a vote for a round above `current_round`. Returns false if the vote is outside
    /// the window, or if the buffer already has a vote from the same author for that round.
    pub fn insert_vote(&mut self, current_round: Round, vote: Vote) -> bool {
        let round = vote.vote_data().proposed().round();
        if round <= current_round
            || round > current_round.saturating_add(self.max_future_vote_rounds)
        {
            return false;
        }
        let votes = self.votes.entry(round).or_default();
        if votes.contains_key(&vote.author()) {
            return false;
        }
        votes.insert(vote.author(), vote);
        true
    }

    /// Removes the votes for `current_round` and below, and returns those for `current_round`.
    pub fn take_votes(&mut self, current_round: Round) -> Vec<Vote> {
        let later_rounds = self.votes.split_off(&current_round.saturating_add(1));
        std::mem::replace(&mut self.votes, later_rounds)
            .remove(&current_round)
            .map(|votes| votes.into_values().collect())
            .unwrap_or_default()
    }

    /// Keeps an order vote for a round above `highest_ordered_round`. Returns false if the
    /// order vote is outside the window, or if the buffer already has an order vote from the
    /// same author for that round.
    pub fn insert_order_vote(
        &mut self,
        highest_ordered_round: Round,
        order_vote: OrderVote,
    ) -> bool {
        let round = order_vote.ledger_info().round();
        if round <= highest_ordered_round
            || round >= highest_ordered_round.saturating_add(MAX_FUTURE_ORDER_VOTE_ROUNDS)
        {
            return false;
        }
        let order_votes = self.order_votes.entry(round).or_default();
        if order_votes.contains_key(&order_vote.author()) {
            return false;
        }
        order_votes.insert(order_vote.author(), order_vote);
        true
    }

    /// Removes the order votes for `highest_ordered_round` and below. Then removes and returns
    /// the order votes whose block has a QC, as `has_qc` tells.
    pub fn take_ready_order_votes(
        &mut self,
        highest_ordered_round: Round,
        has_qc: impl Fn(HashValue) -> bool,
    ) -> Vec<OrderVote> {
        self.order_votes = self
            .order_votes
            .split_off(&highest_ordered_round.saturating_add(1));
        let ready_rounds: Vec<Round> =
            self.order_votes
                .iter()
                .filter(|(_, order_votes)| {
                    order_votes.values().next().is_some_and(|order_vote| {
                        has_qc(order_vote.ledger_info().consensus_block_id())
                    })
                })
                .map(|(round, _)| *round)
                .collect();
        ready_rounds
            .into_iter()
            .filter_map(|round| self.order_votes.remove(&round))
            .flat_map(|order_votes| order_votes.into_values())
            .collect()
    }

    /// Keeps a round timeout for `current_round` or a round above it. Returns false if the
    /// timeout is outside the window, or if the buffer already has a timeout from the same
    /// author for that round.
    pub fn insert_timeout(&mut self, current_round: Round, timeout: SlimRoundTimeoutMsg) -> bool {
        let round = timeout.round();
        if round < current_round
            || round > current_round.saturating_add(self.max_future_vote_rounds)
        {
            return false;
        }
        let timeouts = self.timeouts.entry(round).or_default();
        if timeouts.contains_key(&timeout.author()) {
            return false;
        }
        timeouts.insert(timeout.author(), timeout);
        true
    }

    /// Removes the round timeouts below `current_round`. Then removes and returns the
    /// timeouts for `current_round` whose QC is local, as `has_qc` tells.
    pub fn take_ready_timeouts(
        &mut self,
        current_round: Round,
        has_qc: impl Fn(&SlimRoundTimeoutMsg) -> bool,
    ) -> Vec<SlimRoundTimeoutMsg> {
        self.timeouts = self.timeouts.split_off(&current_round);
        let Some(timeouts) = self.timeouts.get_mut(&current_round) else {
            return vec![];
        };
        let ready_authors: Vec<Author> = timeouts
            .iter()
            .filter(|(_, timeout)| has_qc(timeout))
            .map(|(author, _)| *author)
            .collect();
        let ready = ready_authors
            .into_iter()
            .filter_map(|author| timeouts.remove(&author))
            .collect();
        if timeouts.is_empty() {
            self.timeouts.remove(&current_round);
        }
        ready
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aptos_consensus_types::{
        quorum_cert::QuorumCert,
        round_timeout::{RoundTimeout, RoundTimeoutReason},
        timeout_2chain::TwoChainTimeout,
        vote_data::VoteData,
    };
    use aptos_types::{
        aggregate_signature::AggregateSignature,
        block_info::BlockInfo,
        ledger_info::{LedgerInfo, LedgerInfoWithSignatures},
        validator_signer::ValidatorSigner,
        validator_verifier::random_validator_verifier,
    };

    fn block_info(round: Round) -> BlockInfo {
        BlockInfo::new(
            1,
            round,
            HashValue::sha3_256_of(&round.to_le_bytes()),
            HashValue::zero(),
            0,
            0,
            None,
        )
    }

    fn vote(signer: &ValidatorSigner, round: Round) -> Vote {
        let vote_data = VoteData::new(block_info(round), block_info(round - 1));
        let ledger_info = LedgerInfo::new(BlockInfo::empty(), vote_data.hash());
        Vote::new(vote_data, signer.author(), ledger_info, signer).unwrap()
    }

    fn order_vote(signer: &ValidatorSigner, round: Round) -> OrderVote {
        let ledger_info = LedgerInfo::new(block_info(round), HashValue::zero());
        OrderVote::new_with_signature(
            signer.author(),
            ledger_info.clone(),
            signer.sign(&ledger_info).unwrap(),
        )
    }

    fn slim_timeout(
        signer: &ValidatorSigner,
        round: Round,
        hqc_round: Round,
    ) -> SlimRoundTimeoutMsg {
        let hqc_block = block_info(hqc_round);
        let quorum_cert = QuorumCert::new(
            VoteData::new(hqc_block.clone(), block_info(hqc_round - 1)),
            LedgerInfoWithSignatures::new(
                LedgerInfo::new(BlockInfo::empty(), HashValue::zero()),
                AggregateSignature::empty(),
            ),
        );
        let timeout = TwoChainTimeout::new(1, round, quorum_cert);
        let signature = timeout.sign(signer).unwrap();
        SlimRoundTimeoutMsg::new(&RoundTimeout::new(
            timeout,
            signer.author(),
            RoundTimeoutReason::Unknown,
            signature,
        ))
    }

    use aptos_crypto::hash::CryptoHash;

    #[test]
    fn timeouts_wait_for_their_round_and_qc() {
        let signers: Vec<_> = (0..3).map(|i| ValidatorSigner::random([i; 32])).collect();
        let mut pending = PendingSlimVotes::new(DEFAULT_FUTURE_VOTE_ROUNDS);

        // Only rounds in [current, current + DEFAULT_FUTURE_VOTE_ROUNDS] are kept.
        assert!(!pending.insert_timeout(10, slim_timeout(&signers[0], 9, 8)));
        assert!(pending.insert_timeout(10, slim_timeout(&signers[0], 10, 9)));
        assert!(pending.insert_timeout(10, slim_timeout(&signers[1], 10, 8)));
        assert!(pending.insert_timeout(10, slim_timeout(&signers[0], 12, 9)));
        assert!(!pending.insert_timeout(10, slim_timeout(&signers[0], 13, 9)));
        // One timeout per author and round.
        assert!(!pending.insert_timeout(10, slim_timeout(&signers[0], 10, 8)));

        // Nothing is released while no QC is local.
        assert!(pending.take_ready_timeouts(10, |_| false).is_empty());

        // Only the timeouts of the current round whose QC is local are released.
        let block_9 = block_info(9).id();
        let ready = pending.take_ready_timeouts(10, |timeout| timeout.hqc_block_id() == block_9);
        assert_eq!(ready.len(), 1);
        assert_eq!(ready[0].author(), signers[0].author());
        assert_eq!(ready[0].round(), 10);

        // A later round becomes ready when this node enters it.
        assert!(pending.take_ready_timeouts(11, |_| true).is_empty());
        let ready = pending.take_ready_timeouts(12, |_| true);
        assert_eq!(ready.len(), 1);
        assert_eq!(ready[0].round(), 12);
        assert!(pending.is_empty());
    }

    #[test]
    fn slim_timeout_round_trip() {
        let (signers, verifier) = random_validator_verifier(4, None, false);
        let slim = slim_timeout(&signers[0], 10, 9);
        slim.verify(signers[0].author(), &verifier).unwrap();
        assert!(slim.verify(signers[1].author(), &verifier).is_err());

        let hqc_block = block_info(9);
        let quorum_cert = |certified: BlockInfo| {
            QuorumCert::new(
                VoteData::new(certified, block_info(8)),
                LedgerInfoWithSignatures::new(
                    LedgerInfo::new(BlockInfo::empty(), HashValue::zero()),
                    AggregateSignature::empty(),
                ),
            )
        };
        let timeout = slim.to_round_timeout(quorum_cert(hqc_block)).unwrap();
        assert_eq!(timeout.round(), 10);
        assert_eq!(timeout.two_chain_timeout().hqc_round(), 9);
        assert_eq!(SlimRoundTimeoutMsg::new(&timeout), slim);
        // A QC for another block does not fit.
        assert!(slim.to_round_timeout(quorum_cert(block_info(8))).is_err());
    }

    #[test]
    fn votes_are_bounded_and_released_by_round() {
        let signers: Vec<_> = (0..3).map(|i| ValidatorSigner::random([i; 32])).collect();
        let mut pending = PendingSlimVotes::new(DEFAULT_FUTURE_VOTE_ROUNDS);

        // Only rounds in (current, current + DEFAULT_FUTURE_VOTE_ROUNDS] are kept.
        assert!(!pending.insert_vote(10, vote(&signers[0], 10)));
        assert!(pending.insert_vote(10, vote(&signers[0], 11)));
        assert!(pending.insert_vote(10, vote(&signers[1], 11)));
        assert!(pending.insert_vote(10, vote(&signers[0], 12)));
        assert!(!pending.insert_vote(10, vote(&signers[0], 13)));
        // One vote per author and round.
        assert!(!pending.insert_vote(10, vote(&signers[0], 11)));

        assert!(pending.take_votes(10).is_empty());
        let ready = pending.take_votes(11);
        assert_eq!(ready.len(), 2);
        assert!(ready.iter().all(|v| v.vote_data().proposed().round() == 11));

        // Moving past a round drops its votes.
        assert!(pending.take_votes(13).is_empty());
        assert!(pending.is_empty());
    }

    #[test]
    fn larger_window_preserves_votes_and_timeouts_until_their_round() {
        let signer = ValidatorSigner::random([1; 32]);
        let mut pending = PendingSlimVotes::new(30);

        assert!(pending.insert_vote(10, vote(&signer, 40)));
        assert!(!pending.insert_vote(10, vote(&signer, 41)));
        assert!(pending.insert_timeout(10, slim_timeout(&signer, 40, 9)));
        assert!(!pending.insert_timeout(10, slim_timeout(&signer, 41, 9)));

        assert!(pending.take_votes(39).is_empty());
        assert!(pending.take_ready_timeouts(39, |_| true).is_empty());
        assert_eq!(pending.take_votes(40).len(), 1);
        assert!(pending.take_ready_timeouts(40, |_| false).is_empty());
        assert_eq!(pending.take_ready_timeouts(40, |_| true).len(), 1);
    }

    #[test]
    fn order_votes_wait_for_their_qc() {
        let signers: Vec<_> = (0..2).map(|i| ValidatorSigner::random([i; 32])).collect();
        let mut pending = PendingSlimVotes::new(DEFAULT_FUTURE_VOTE_ROUNDS);

        assert!(!pending.insert_order_vote(5, order_vote(&signers[0], 5)));
        assert!(!pending
            .insert_order_vote(5, order_vote(&signers[0], 5 + MAX_FUTURE_ORDER_VOTE_ROUNDS)));
        assert!(pending.insert_order_vote(5, order_vote(&signers[0], 6)));
        assert!(pending.insert_order_vote(5, order_vote(&signers[1], 6)));
        assert!(pending.insert_order_vote(5, order_vote(&signers[0], 7)));
        assert!(!pending.insert_order_vote(5, order_vote(&signers[0], 7)));

        // Nothing is released while no QC is local.
        assert!(pending.take_ready_order_votes(5, |_| false).is_empty());

        // Only the round whose block has a QC is released.
        let block_7 = block_info(7).id();
        let ready = pending.take_ready_order_votes(5, |id| id == block_7);
        assert_eq!(ready.len(), 1);
        assert_eq!(ready[0].ledger_info().round(), 7);

        // Ordering past round 6 drops its order votes.
        assert!(pending.take_ready_order_votes(6, |_| true).is_empty());
        assert!(pending.is_empty());
    }
}

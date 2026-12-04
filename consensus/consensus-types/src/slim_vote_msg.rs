// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Vote messages without attached certificates.
//!
//! Validators broadcast votes to all peers, so each receiver forms every QC itself. The
//! `SyncInfo` in a `VoteMsg` and the QC in an `OrderVoteMsg` repeat data that the receiver
//! already has in the normal case. When certificates are large (for example, ML-DSA
//! certificates without aggregation), these copies dominate network traffic.
//!
//! A receiver that is behind gets the missing certificates from proposals and timeout
//! messages that carry a full `SyncInfo`, or asks a peer with a `SyncInfoRequest`.
//!
//! A `SlimRoundTimeoutMsg` applies the same idea to round timeouts.

use crate::{
    common::{Author, Round},
    order_vote::OrderVote,
    quorum_cert::QuorumCert,
    round_timeout::{RoundTimeout, RoundTimeoutReason},
    timeout_2chain::{TimeoutSigningRepr, TwoChainTimeout},
    vote::Vote,
};
use anyhow::{ensure, Context};
use aptos_crypto::HashValue;
use aptos_short_hex_str::AsShortHexStr;
use aptos_types::{consensus_signature::ConsensusSignature, validator_verifier::ValidatorVerifier};
use serde::{Deserialize, Serialize};
use std::fmt::{Display, Formatter};

/// A non-timeout vote without the sender's `SyncInfo`.
#[derive(Debug, Deserialize, Serialize, Clone, PartialEq, Eq)]
pub struct SlimVoteMsg {
    vote: Vote,
}

impl Display for SlimVoteMsg {
    fn fmt(&self, f: &mut Formatter) -> std::fmt::Result {
        write!(f, "SlimVoteMsg: [{}]", self.vote)
    }
}

impl SlimVoteMsg {
    pub fn new(vote: Vote) -> Self {
        Self { vote }
    }

    pub fn vote(&self) -> &Vote {
        &self.vote
    }

    pub fn epoch(&self) -> u64 {
        self.vote.epoch()
    }

    pub fn proposed_block_id(&self) -> HashValue {
        self.vote.vote_data().proposed().id()
    }

    /// Timeout votes must carry a `SyncInfo`, so a slim vote cannot be a timeout vote.
    pub fn verify(&self, sender: Author, validator: &ValidatorVerifier) -> anyhow::Result<()> {
        ensure!(
            self.vote.author() == sender,
            "Vote author {:?} is different from the sender {:?}",
            self.vote.author(),
            sender,
        );
        ensure!(
            !self.vote.is_timeout(),
            "A slim vote cannot carry a timeout"
        );
        self.vote.verify(validator)
    }
}

/// Asks a peer for its `SyncInfo`. A node sends this when slim votes show that it is
/// behind, because slim votes do not carry the certificates it needs to catch up.
#[derive(Debug, Deserialize, Serialize, Clone, PartialEq, Eq)]
pub struct SyncInfoRequest {
    epoch: u64,
    /// The current round of the requester. A peer replies only if it is ahead.
    round: Round,
}

impl Display for SyncInfoRequest {
    fn fmt(&self, f: &mut Formatter) -> std::fmt::Result {
        write!(
            f,
            "SyncInfoRequest: [epoch: {}, round: {}]",
            self.epoch, self.round
        )
    }
}

impl SyncInfoRequest {
    pub fn new(epoch: u64, round: Round) -> Self {
        Self { epoch, round }
    }

    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    pub fn round(&self) -> Round {
        self.round
    }
}

/// An order vote without the quorum certificate of the ordered block.
#[derive(Debug, Deserialize, Serialize, Clone)]
pub struct SlimOrderVoteMsg {
    order_vote: OrderVote,
}

impl Display for SlimOrderVoteMsg {
    fn fmt(&self, f: &mut Formatter) -> std::fmt::Result {
        write!(f, "SlimOrderVoteMsg: [{}]", self.order_vote)
    }
}

impl SlimOrderVoteMsg {
    pub fn new(order_vote: OrderVote) -> Self {
        Self { order_vote }
    }

    pub fn order_vote(&self) -> &OrderVote {
        &self.order_vote
    }

    pub fn epoch(&self) -> u64 {
        self.order_vote.epoch()
    }

    /// The receiver checks the order vote against its local QC when it processes the vote.
    pub fn verify(&self, sender: Author, validator: &ValidatorVerifier) -> anyhow::Result<()> {
        ensure!(
            self.order_vote.author() == sender,
            "Order vote author {:?} is different from the sender {:?}",
            self.order_vote.author(),
            sender
        );
        self.order_vote.verify(validator)
    }
}

/// A round timeout without the sender's highest QC and without its `SyncInfo`.
///
/// The timeout signature covers only the epoch, the round, and the round of the sender's
/// highest QC. The message names the block that this QC certifies, and the receiver puts
/// the QC back from its own block store. A receiver that does not have the QC asks the
/// sender for its `SyncInfo`.
#[derive(Debug, Deserialize, Serialize, Clone, PartialEq, Eq)]
pub struct SlimRoundTimeoutMsg {
    epoch: u64,
    round: Round,
    hqc_round: Round,
    hqc_block_id: HashValue,
    author: Author,
    reason: RoundTimeoutReason,
    signature: ConsensusSignature,
}

impl Display for SlimRoundTimeoutMsg {
    fn fmt(&self, f: &mut Formatter) -> std::fmt::Result {
        write!(
            f,
            "SlimRoundTimeoutMsg: [epoch: {}, round: {}, hqc_round: {}, author: {}, reason: {}]",
            self.epoch,
            self.round,
            self.hqc_round,
            self.author.short_str(),
            self.reason
        )
    }
}

impl SlimRoundTimeoutMsg {
    pub fn new(round_timeout: &RoundTimeout) -> Self {
        let timeout = round_timeout.two_chain_timeout();
        Self {
            epoch: timeout.epoch(),
            round: timeout.round(),
            hqc_round: timeout.hqc_round(),
            hqc_block_id: timeout.quorum_cert().certified_block().id(),
            author: round_timeout.author(),
            reason: round_timeout.reason().clone(),
            signature: round_timeout.signature().clone(),
        }
    }

    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    pub fn round(&self) -> Round {
        self.round
    }

    pub fn hqc_round(&self) -> Round {
        self.hqc_round
    }

    pub fn hqc_block_id(&self) -> HashValue {
        self.hqc_block_id
    }

    pub fn author(&self) -> Author {
        self.author
    }

    /// Verifies the timeout signature. The receiver checks the QC when it puts the QC back.
    pub fn verify(&self, sender: Author, validator: &ValidatorVerifier) -> anyhow::Result<()> {
        ensure!(
            self.author == sender,
            "Timeout author {:?} is different from the sender {:?}",
            self.author,
            sender,
        );
        ensure!(
            self.hqc_round < self.round,
            "Timeout round should be larger than the QC round"
        );
        validator
            .verify(
                self.author,
                &TimeoutSigningRepr {
                    epoch: self.epoch,
                    round: self.round,
                    hqc_round: self.hqc_round,
                },
                &self.signature,
            )
            .context("Failed to verify the signature of a slim round timeout")
    }

    /// Rebuilds the full round timeout with `quorum_cert`, which the caller already verified.
    pub fn to_round_timeout(&self, quorum_cert: QuorumCert) -> anyhow::Result<RoundTimeout> {
        ensure!(
            quorum_cert.certified_block().round() == self.hqc_round
                && quorum_cert.certified_block().id() == self.hqc_block_id,
            "The QC for round {} does not match the slim round timeout (hqc_round {})",
            quorum_cert.certified_block().round(),
            self.hqc_round,
        );
        Ok(RoundTimeout::new(
            TwoChainTimeout::new(self.epoch, self.round, quorum_cert),
            self.author,
            self.reason.clone(),
            self.signature.clone(),
        ))
    }
}

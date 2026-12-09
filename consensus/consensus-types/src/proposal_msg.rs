// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

use crate::{
    block::Block, common::Author, proof_of_store::ProofCache, sync_info::SyncInfo,
    timeout_2chain::TwoChainTimeoutCertificate,
};
use anyhow::{anyhow, ensure, format_err, Context, Result};
use aptos_short_hex_str::AsShortHexStr;
use aptos_types::validator_verifier::ValidatorVerifier;
use serde::{Deserialize, Serialize};
use std::fmt;

/// ProposalMsg contains the required information for the proposer election protocol to make its
/// choice (typically depends on round and proposer info).
///
/// EXPERIMENT ONLY. `sync_info` is optional. A proposal whose block extends the QC of the
/// previous round can omit it: the block carries that QC, and the receiver needs nothing
/// else to enter the round. A proposal after a timeout can carry only `timeout_cert`, the
/// timeout certificate of the previous round. The receiver uses its own ordered and commit
/// certificates, or asks the proposer for its `SyncInfo`.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ProposalMsg {
    proposal: Block,
    sync_info: Option<SyncInfo>,
    timeout_cert: Option<TwoChainTimeoutCertificate>,
}

impl ProposalMsg {
    /// Creates a new proposal.
    pub fn new(proposal: Block, sync_info: SyncInfo) -> Self {
        Self {
            proposal,
            sync_info: Some(sync_info),
            timeout_cert: None,
        }
    }

    /// Creates the smallest proposal that a receiver in the previous round can verify. If
    /// the block extends the QC of the previous round, the message has no `SyncInfo`. If the
    /// timeout certificate of the previous round justifies the round, the message carries
    /// only that certificate. Otherwise the message carries the full `SyncInfo`.
    pub fn new_slim(proposal: Block, sync_info: SyncInfo) -> Self {
        let previous_round = proposal.round().checked_sub(1);
        if proposal
            .quorum_cert()
            .certified_block()
            .round()
            .checked_add(1)
            == Some(proposal.round())
        {
            return Self {
                proposal,
                sync_info: None,
                timeout_cert: None,
            };
        }
        match sync_info.highest_2chain_timeout_cert() {
            Some(tc) if Some(tc.round()) == previous_round => Self {
                proposal,
                sync_info: None,
                timeout_cert: Some(tc.clone()),
            },
            _ => Self::new(proposal, sync_info),
        }
    }

    pub fn epoch(&self) -> u64 {
        self.proposal.epoch()
    }

    /// Verifies that the ProposalMsg is well-formed.
    pub fn verify_well_formed(&self) -> Result<()> {
        ensure!(
            !self.proposal.is_nil_block(),
            "Proposal {} for a NIL block",
            self.proposal
        );
        ensure!(
            !self.proposal.is_opt_block(),
            "Proposal {} for an opt block",
            self.proposal
        );
        self.proposal
            .verify_well_formed()
            .context("Fail to verify ProposalMsg's block")?;
        ensure!(
            self.proposal.round() > 0,
            "Proposal for {} has an incorrect round of 0",
            self.proposal,
        );
        ensure!(
            self.sync_info.is_none() || self.timeout_cert.is_none(),
            "Proposal {} carries both SyncInfo and a separate timeout certificate",
            self.proposal
        );
        if let Some(tc) = &self.timeout_cert {
            ensure!(
                self.proposal.epoch() == tc.epoch(),
                "ProposalMsg has different epoch number from its timeout certificate"
            );
        }
        if let Some(sync_info) = &self.sync_info {
            ensure!(
                self.proposal.epoch() == sync_info.epoch(),
                "ProposalMsg has different epoch number from SyncInfo"
            );
            ensure!(
                self.proposal.parent_id() == sync_info.highest_quorum_cert().certified_block().id(),
                "Proposal HQC in SyncInfo certifies {}, but block parent id is {}",
                sync_info.highest_quorum_cert().certified_block().id(),
                self.proposal.parent_id(),
            );
        }
        let previous_round = self
            .proposal
            .round()
            .checked_sub(1)
            .ok_or_else(|| anyhow!("proposal round overflowed!"))?;

        // Without a timeout certificate, the QC in the block must be for the previous round.
        let highest_certified_round = std::cmp::max(
            self.proposal.quorum_cert().certified_block().round(),
            self.timeout_cert().map_or(0, |tc| tc.round()),
        );
        ensure!(
            previous_round == highest_certified_round,
            "Proposal {} does not have a certified round {}",
            self.proposal,
            previous_round
        );
        ensure!(
            self.proposal.author().is_some(),
            "Proposal {} does not define an author",
            self.proposal
        );
        Ok(())
    }

    pub fn verify(
        &self,
        sender: Author,
        validator: &ValidatorVerifier,
        proof_cache: &ProofCache,
        quorum_store_enabled: bool,
        opt_qs_v2_rx_enabled: bool,
        max_batch_txns: u64,
        max_batch_bytes: u64,
    ) -> Result<()> {
        if let Some(proposal_author) = self.proposal.author() {
            ensure!(
                proposal_author == sender,
                "Proposal author {:?} doesn't match sender {:?}",
                proposal_author,
                sender
            );
        }
        let (payload_result, sig_result) = rayon::join(
            || {
                self.proposal().payload().map_or(Ok(()), |p| {
                    p.verify(
                        validator,
                        proof_cache,
                        quorum_store_enabled,
                        opt_qs_v2_rx_enabled,
                        max_batch_txns,
                        max_batch_bytes,
                    )
                })
            },
            || {
                self.proposal()
                    .validate_signature(validator)
                    .map_err(|e| format_err!("{:?}", e))
            },
        );
        payload_result?;
        sig_result?;

        // if there is a timeout certificate, verify its signatures
        if let Some(tc) = self.timeout_cert() {
            tc.verify(validator).map_err(|e| format_err!("{:?}", e))?;
        }
        // Note that we postpone the verification of SyncInfo until it's being used.
        self.verify_well_formed()
    }

    pub fn proposal(&self) -> &Block {
        &self.proposal
    }

    pub fn take_proposal(self) -> Block {
        self.proposal
    }

    pub fn sync_info(&self) -> Option<&SyncInfo> {
        self.sync_info.as_ref()
    }

    /// The timeout certificate of the proposal, in `SyncInfo` or carried alone.
    pub fn timeout_cert(&self) -> Option<&TwoChainTimeoutCertificate> {
        self.timeout_cert.as_ref().or_else(|| {
            self.sync_info
                .as_ref()
                .and_then(|sync_info| sync_info.highest_2chain_timeout_cert())
        })
    }

    pub fn proposer(&self) -> Author {
        self.proposal
            .author()
            .expect("Proposal should be verified having an author")
    }
}

impl fmt::Display for ProposalMsg {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "[proposal {} from ", self.proposal)?;
        match self.proposal.author() {
            Some(author) => write!(f, "{}]", author.short_str()),
            None => write!(f, "NIL]"),
        }
    }
}

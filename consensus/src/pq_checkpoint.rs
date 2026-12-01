// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Post-quantum checkpoints of committed blocks. EXPERIMENT ONLY.
//!
//! Consensus stays BLS. When a checkpoint block commits, each validator signs the
//! LedgerInfo of the block with SLH-DSA-SHA2-128s and broadcasts the signature. A node that
//! collects signatures from a quorum of voting power has a checkpoint certificate.
//!
//! A block is a checkpoint block when it ends the epoch, or when its timestamp is in a
//! later interval than the timestamp of its parent. Each validator decides this from the
//! block alone, so all validators sign the same LedgerInfo.
//!
//! The SLH-DSA keys are derived from the public BLS keys, so they give no security, and
//! certificates stay in memory. The experiment measures the cost of checkpoints only.

use crate::{counters, network::NetworkSender, network_interface::ConsensusMsg};
use aptos_consensus_types::common::Author;
use aptos_crypto::{bls12381, hash::CryptoHash, HashValue};
use aptos_crypto_derive::{BCSCryptoHash, CryptoHasher};
use aptos_logger::prelude::*;
use aptos_types::{
    consensus_signature::slh_dsa::{SlhDsaSignature, SlhDsaSigningKey, SlhDsaVerificationKey},
    epoch_state::EpochState,
    ledger_info::LedgerInfo,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashMap},
    sync::Arc,
    time::Instant,
};
use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver, UnboundedSender};

/// The number of recent checkpoints that a node keeps signatures for.
const MAX_CHECKPOINTS_IN_MEMORY: usize = 32;

/// The message that a checkpoint signature signs. The wrapper keeps checkpoint signatures
/// apart from other signatures on the same LedgerInfo.
#[derive(Clone, Debug, Serialize, Deserialize, CryptoHasher, BCSCryptoHash)]
pub struct PqCheckpoint {
    ledger_info: LedgerInfo,
}

/// The SLH-DSA signature of one validator on one checkpoint.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct PqCheckpointVote {
    author: Author,
    ledger_info: LedgerInfo,
    signature: SlhDsaSignature,
}

impl PqCheckpointVote {
    pub fn author(&self) -> Author {
        self.author
    }

    pub fn epoch(&self) -> u64 {
        self.ledger_info.epoch()
    }
}

/// A block that the pipeline committed.
pub struct CommittedBlock {
    /// The LedgerInfo that the commit votes of the block signed.
    pub ledger_info: LedgerInfo,
    pub parent_timestamp_usecs: u64,
}

fn is_checkpoint(block: &CommittedBlock, interval_usecs: u64) -> bool {
    block.ledger_info.ends_epoch()
        || block.ledger_info.timestamp_usecs() / interval_usecs
            > block.parent_timestamp_usecs / interval_usecs
}

#[derive(Default)]
struct Checkpoint {
    signatures: HashMap<Author, SlhDsaSignature>,
    voting_power: u128,
    /// When this node committed the block.
    committed_at: Option<Instant>,
    certified: bool,
}

pub struct PqCheckpointer {
    epoch_state: Arc<EpochState>,
    author: Author,
    /// `None` when this node is not in the validator set.
    signing_key: Option<Arc<SlhDsaSigningKey>>,
    verification_keys: HashMap<Author, SlhDsaVerificationKey>,
    interval_usecs: u64,
    network_sender: Arc<NetworkSender>,
    last_signed_version: Option<u64>,
    /// By (version, LedgerInfo hash).
    checkpoints: BTreeMap<(u64, HashValue), Checkpoint>,
}

impl PqCheckpointer {
    pub fn new(
        epoch_state: Arc<EpochState>,
        author: Author,
        public_key: &bls12381::PublicKey,
        interval_ms: u64,
        network_sender: Arc<NetworkSender>,
    ) -> Self {
        let signing_key = epoch_state
            .verifier
            .get_voting_power(&author)
            .map(|_| Arc::new(SlhDsaSigningKey::derive(public_key)));
        Self {
            epoch_state,
            author,
            signing_key,
            verification_keys: HashMap::new(),
            interval_usecs: interval_ms.saturating_mul(1000).max(1),
            network_sender,
            last_signed_version: None,
            checkpoints: BTreeMap::new(),
        }
    }

    /// Runs until the epoch manager drops the sender of `vote_rx`.
    pub async fn run(
        mut self,
        mut committed_rx: UnboundedReceiver<CommittedBlock>,
        mut vote_rx: UnboundedReceiver<PqCheckpointVote>,
    ) {
        let verifier = self.epoch_state.verifier.clone();
        let start = Instant::now();
        self.verification_keys = tokio::task::spawn_blocking(move || {
            verifier
                .get_ordered_account_addresses_iter()
                .filter_map(|author| {
                    verifier
                        .get_public_key(&author)
                        .map(|key| (author, SlhDsaVerificationKey::derive(&key)))
                })
                .collect()
        })
        .await
        .expect("SLH-DSA key derivation must not panic");
        info!(
            epoch = self.epoch_state.epoch,
            interval_usecs = self.interval_usecs,
            keygen_ms = start.elapsed().as_millis() as u64,
            "[PqCheckpoint] started"
        );

        let (signed_tx, mut signed_rx) = unbounded_channel();
        loop {
            tokio::select! {
                block = committed_rx.recv() => match block {
                    Some(block) => self.on_committed(block, &signed_tx),
                    None => break,
                },
                Some(vote) = signed_rx.recv() => {
                    self.network_sender
                        .broadcast_without_self(ConsensusMsg::PqCheckpointVoteMsg(Box::new(
                            vote.clone(),
                        )));
                    self.add_vote(vote);
                },
                vote = vote_rx.recv() => match vote {
                    Some(vote) => self.on_peer_vote(vote),
                    None => break,
                },
            }
        }
        info!(epoch = self.epoch_state.epoch, "[PqCheckpoint] stopped");
    }

    fn on_committed(
        &mut self,
        block: CommittedBlock,
        signed_tx: &UnboundedSender<PqCheckpointVote>,
    ) {
        if !is_checkpoint(&block, self.interval_usecs) {
            return;
        }
        let ledger_info = block.ledger_info;
        let version = ledger_info.version();
        // Blocks after the epoch-ending block repeat its version. Sign one of them.
        if self.last_signed_version.is_some_and(|last| version <= last) {
            return;
        }
        self.last_signed_version = Some(version);
        counters::PQ_CHECKPOINT_EVENTS
            .with_label_values(&["committed"])
            .inc();
        self.checkpoints
            .entry((version, ledger_info.hash()))
            .or_default()
            .committed_at
            .get_or_insert_with(Instant::now);

        let Some(signing_key) = self.signing_key.clone() else {
            return;
        };
        let author = self.author;
        let signed_tx = signed_tx.clone();
        // SLH-DSA signing takes tens of milliseconds. Keep it off the async workers.
        tokio::task::spawn_blocking(move || {
            let start = Instant::now();
            let signature = signing_key
                .sign(&PqCheckpoint {
                    ledger_info: ledger_info.clone(),
                })
                .expect("SLH-DSA signing must succeed");
            counters::PQ_CHECKPOINT_SIGN_SECONDS.observe(start.elapsed().as_secs_f64());
            counters::PQ_CHECKPOINT_EVENTS
                .with_label_values(&["signed"])
                .inc();
            let _ = signed_tx.send(PqCheckpointVote {
                author,
                ledger_info,
                signature,
            });
        });
    }

    fn on_peer_vote(&mut self, vote: PqCheckpointVote) {
        counters::PQ_CHECKPOINT_EVENTS
            .with_label_values(&["vote_received"])
            .inc();
        let Some(key) = self.verification_keys.get(&vote.author) else {
            counters::PQ_CHECKPOINT_EVENTS
                .with_label_values(&["vote_invalid"])
                .inc();
            return;
        };
        let start = Instant::now();
        let result = key.verify(
            &PqCheckpoint {
                ledger_info: vote.ledger_info.clone(),
            },
            &vote.signature,
        );
        counters::PQ_CHECKPOINT_VERIFY_SECONDS.observe(start.elapsed().as_secs_f64());
        if result.is_err() {
            counters::PQ_CHECKPOINT_EVENTS
                .with_label_values(&["vote_invalid"])
                .inc();
            warn!(author = vote.author, "[PqCheckpoint] invalid signature");
            return;
        }
        self.add_vote(vote);
    }

    fn add_vote(&mut self, vote: PqCheckpointVote) {
        let Some(voting_power) = self.epoch_state.verifier.get_voting_power(&vote.author) else {
            return;
        };
        let quorum_voting_power = self.epoch_state.verifier.quorum_voting_power();
        let version = vote.ledger_info.version();
        let timestamp_usecs = vote.ledger_info.timestamp_usecs();
        let checkpoint = self
            .checkpoints
            .entry((version, vote.ledger_info.hash()))
            .or_default();
        if checkpoint
            .signatures
            .insert(vote.author, vote.signature)
            .is_none()
        {
            checkpoint.voting_power += voting_power as u128;
        }
        if !checkpoint.certified && checkpoint.voting_power >= quorum_voting_power {
            checkpoint.certified = true;
            counters::PQ_CHECKPOINT_EVENTS
                .with_label_values(&["certified"])
                .inc();
            if let Some(committed_at) = checkpoint.committed_at {
                counters::PQ_CHECKPOINT_CERT_LATENCY_SECONDS
                    .with_label_values(&["commit"])
                    .observe(committed_at.elapsed().as_secs_f64());
            }
            let since_block_secs = aptos_infallible::duration_since_epoch()
                .as_micros()
                .saturating_sub(timestamp_usecs as u128) as f64
                / 1e6;
            counters::PQ_CHECKPOINT_CERT_LATENCY_SECONDS
                .with_label_values(&["block_timestamp"])
                .observe(since_block_secs);
            let num_signers = checkpoint.signatures.len();
            counters::PQ_CHECKPOINT_CERT_BYTES.set((num_signers * SlhDsaSignature::LENGTH) as i64);
            info!(
                epoch = self.epoch_state.epoch,
                version = version,
                signers = num_signers,
                "[PqCheckpoint] certified"
            );
        }
        while self.checkpoints.len() > MAX_CHECKPOINTS_IN_MEMORY {
            self.checkpoints.pop_first();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aptos_types::block_info::BlockInfo;

    fn committed_block(timestamp_usecs: u64, parent_timestamp_usecs: u64) -> CommittedBlock {
        let block_info = BlockInfo::new(
            1,
            10,
            HashValue::random(),
            HashValue::random(),
            100,
            timestamp_usecs,
            None,
        );
        CommittedBlock {
            ledger_info: LedgerInfo::new(block_info, HashValue::zero()),
            parent_timestamp_usecs,
        }
    }

    #[test]
    fn checkpoint_is_first_block_of_an_interval() {
        let interval_usecs = 10_000_000;
        assert!(!is_checkpoint(
            &committed_block(19_000_000, 11_000_000),
            interval_usecs
        ));
        assert!(is_checkpoint(
            &committed_block(20_000_000, 19_000_000),
            interval_usecs
        ));
        assert!(!is_checkpoint(
            &committed_block(20_000_000, 20_000_000),
            interval_usecs
        ));
    }
}

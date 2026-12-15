// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

use crate::{
    monitor,
    network::{NetworkSender, QuorumStoreSender},
    quorum_store::{
        batch_generator::BatchGeneratorCommand,
        batch_store::{BatchStore, BatchWriter},
        counters,
        proof_manager::ProofManagerCommand,
        tracing::{observe_batch, BatchStage},
        types::{Batch, PersistedValue},
    },
};
use anyhow::ensure;
use aptos_channels::aptos_channel;
use aptos_config::config::BatchTransactionFilterConfig;
use aptos_consensus_types::{
    common::verify_batch_info_limits,
    proof_of_store::{BatchInfoExt, BatchKind, SignedBatchInfo, TBatchInfo},
};
use aptos_logger::prelude::*;
use aptos_short_hex_str::AsShortHexStr;
use aptos_types::PeerId;
use futures::StreamExt;
use mini_moka::sync::Cache;
use std::{sync::Arc, time::Duration};
use tokio::{
    sync::{mpsc::Sender, oneshot, Semaphore},
    time::{sleep_until, Instant},
};

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub enum BatchCoordinatorQueueKey {
    Author(PeerId),
    Control,
}

#[derive(Debug)]
pub enum BatchCoordinatorCommand {
    Shutdown(oneshot::Sender<()>),
    NewBatches(PeerId, Vec<Batch<BatchInfoExt>>),
}

/// The `BatchCoordinator` is responsible for coordinating the receipt and persistence of batches.
pub struct BatchCoordinator {
    my_peer_id: PeerId,
    network_sender: Arc<NetworkSender>,
    sender_to_proof_manager: Arc<Sender<ProofManagerCommand>>,
    sender_to_batch_generator: Arc<Sender<BatchGeneratorCommand>>,
    batch_store: Arc<BatchStore>,
    max_batch_txns: u64,
    max_encrypted_batch_txns: u64,
    max_batch_bytes: u64,
    max_total_txns: u64,
    max_total_bytes: u64,
    batch_expiry_gap_when_init_usecs: u64,
    transaction_filter_config: BatchTransactionFilterConfig,
    delayed_batch_votes: Option<Arc<DelayedBatchVotes>>,
}

impl BatchCoordinator {
    pub(crate) fn new(
        my_peer_id: PeerId,
        network_sender: NetworkSender,
        sender_to_proof_manager: Sender<ProofManagerCommand>,
        sender_to_batch_generator: Sender<BatchGeneratorCommand>,
        batch_store: Arc<BatchStore>,
        max_batch_txns: u64,
        max_encrypted_batch_txns: u64,
        max_batch_bytes: u64,
        max_total_txns: u64,
        max_total_bytes: u64,
        batch_expiry_gap_when_init_usecs: u64,
        transaction_filter_config: BatchTransactionFilterConfig,
    ) -> Self {
        Self {
            my_peer_id,
            network_sender: Arc::new(network_sender),
            sender_to_proof_manager: Arc::new(sender_to_proof_manager),
            sender_to_batch_generator: Arc::new(sender_to_batch_generator),
            batch_store,
            max_batch_txns,
            max_encrypted_batch_txns,
            max_batch_bytes,
            max_total_txns,
            max_total_bytes,
            batch_expiry_gap_when_init_usecs,
            transaction_filter_config,
            delayed_batch_votes: None,
        }
    }

    pub(crate) fn with_delayed_batch_votes(
        mut self,
        votes: Option<Arc<DelayedBatchVotes>>,
    ) -> Self {
        self.delayed_batch_votes = votes;
        self
    }

    fn persist_and_send_digests(
        &self,
        persist_requests: Vec<PersistedValue<BatchInfoExt>>,
        approx_created_ts_usecs: u64,
    ) {
        if persist_requests.is_empty() {
            return;
        }

        let batch_store = self.batch_store.clone();
        let network_sender = self.network_sender.clone();
        let sender_to_proof_manager = self.sender_to_proof_manager.clone();
        let delayed_batch_votes = self.delayed_batch_votes.clone();
        tokio::spawn(async move {
            let first_batch_info = persist_requests[0].batch_info().clone();
            let Some(votes) = delayed_batch_votes else {
                let batches = persist_requests
                    .iter()
                    .map(|value| (value.batch_info().clone(), value.summary()))
                    .collect();
                let signed = batch_store.persist(persist_requests);
                Self::send_votes(
                    &network_sender,
                    signed,
                    &first_batch_info,
                    approx_created_ts_usecs,
                )
                .await;
                let _ = sender_to_proof_manager
                    .send(ProofManagerCommand::ReceiveBatches(batches))
                    .await;
                return;
            };

            let batches: Vec<_> = persist_requests
                .into_iter()
                .filter_map(|value| {
                    let batch = (value.batch_info().clone(), value.summary());
                    batch_store.persist_without_vote(value).then_some(batch)
                })
                .collect();
            if batches.is_empty() || votes.pending.is_closed() {
                return;
            }
            let mut batch_infos: Vec<_> = batches.iter().map(|(info, _)| info.clone()).collect();
            let deadline = Instant::now() + votes.delay;
            let fallback_deadline = deadline + votes.delay;
            let permit = votes.pending.try_acquire();
            if sender_to_proof_manager
                .send(ProofManagerCommand::ReceiveBatches(batches))
                .await
                .is_err()
            {
                return;
            }

            if let Ok(ref _permit) = permit {
                record_delayed_votes("queued", batch_infos.len());
                sleep_until(deadline).await;
                if votes.pending.is_closed() {
                    return;
                }
                let mut fallback = Vec::new();
                let mut signed = Vec::new();
                for info in batch_infos {
                    match votes.disposition(&info) {
                        VoteDisposition::Committed => record_delayed_votes("canceled_on_commit", 1),
                        VoteDisposition::Certified => {
                            record_delayed_votes("canceled_at_deadline_on_qc", 1);
                            fallback.push(info);
                        },
                        VoteDisposition::Uncertified => {
                            signed.extend(batch_store.sign_batch_info(info))
                        },
                    }
                }
                record_delayed_votes("sent_after_delay", signed.len());
                Self::send_votes(
                    &network_sender,
                    signed,
                    &first_batch_info,
                    approx_created_ts_usecs,
                )
                .await;
                if fallback.is_empty() {
                    return;
                }
                sleep_until(fallback_deadline).await;
                if votes.pending.is_closed() {
                    return;
                }
                batch_infos = fallback;
            }

            let sent_outcome = if permit.is_ok() {
                "sent_after_qc_fallback"
            } else {
                "sent_queue_full"
            };
            let signed: Vec<_> = batch_infos
                .into_iter()
                .filter_map(|info| {
                    if votes.disposition(&info) == VoteDisposition::Committed {
                        record_delayed_votes("canceled_on_commit", 1);
                        return None;
                    }
                    batch_store.sign_batch_info(info)
                })
                .collect();
            record_delayed_votes(sent_outcome, signed.len());
            Self::send_votes(
                &network_sender,
                signed,
                &first_batch_info,
                approx_created_ts_usecs,
            )
            .await;
        });
    }

    async fn send_votes(
        network_sender: &NetworkSender,
        signed: Vec<SignedBatchInfo<BatchInfoExt>>,
        first_batch_info: &BatchInfoExt,
        approx_created_ts_usecs: u64,
    ) {
        if signed.is_empty() {
            return;
        }
        let peer_id = first_batch_info.author();
        if approx_created_ts_usecs > 0 {
            observe_batch(
                approx_created_ts_usecs,
                peer_id,
                BatchStage::SIGNED,
                first_batch_info,
            );
        }
        if first_batch_info.is_v2() {
            network_sender
                .clone()
                .send_signed_batch_info_msg_v2(signed, vec![peer_id])
                .await;
        } else {
            let signed = signed
                .into_iter()
                .map(|vote| vote.try_into().expect("Batch must be V1"))
                .collect();
            network_sender
                .clone()
                .send_signed_batch_info_msg(signed, vec![peer_id])
                .await;
        }
    }

    fn ensure_max_limits(&self, batches: &[Batch<BatchInfoExt>]) -> anyhow::Result<()> {
        let mut total_txns = 0;
        let mut total_bytes = 0;
        for batch in batches.iter() {
            verify_batch_info_limits(
                batch.batch_info(),
                self.max_batch_txns,
                self.max_batch_bytes,
            )?;
            if batch.batch_info().batch_kind() == Some(BatchKind::Encrypted) {
                ensure!(
                    batch.num_txns() <= self.max_encrypted_batch_txns,
                    "Exceeds encrypted batch txn limit {} > {}",
                    batch.num_txns(),
                    self.max_encrypted_batch_txns,
                );
            }

            total_txns += batch.num_txns();
            total_bytes += batch.num_bytes();
        }
        ensure!(
            total_txns <= self.max_total_txns,
            "Exceeds total txn limit {} > {}",
            total_txns,
            self.max_total_txns,
        );
        ensure!(
            total_bytes <= self.max_total_bytes,
            "Exceeds total bytes limit: {} > {}",
            total_bytes,
            self.max_total_bytes,
        );

        Ok(())
    }

    pub(crate) async fn handle_batches_msg(
        &mut self,
        author: PeerId,
        batches: Vec<Batch<BatchInfoExt>>,
    ) {
        if let Err(e) = self.ensure_max_limits(&batches) {
            error!("Batch from {}: {}", author, e);
            counters::RECEIVED_BATCH_MAX_LIMIT_FAILED.inc();
            return;
        }

        let Some(batch) = batches.first() else {
            error!("Empty batch received from {}", author.short_str().as_str());
            return;
        };

        // Filter the transactions in the batches. If any transaction is rejected,
        // the message will be dropped, and all batches will be rejected.
        if self.transaction_filter_config.is_enabled() {
            let transaction_filter = &self.transaction_filter_config.batch_transaction_filter();
            for batch in batches.iter() {
                for transaction in batch.txns() {
                    if !transaction_filter.allows_transaction(
                        batch.batch_info().batch_id(),
                        batch.author(),
                        batch.digest(),
                        transaction,
                    ) {
                        error!(
                            "Transaction {}, in batch {}, from {}, was rejected by the filter. Dropping {} batches!",
                            transaction.committed_hash(),
                            batch.batch_info().batch_id(),
                            author.short_str().as_str(),
                            batches.len()
                        );
                        counters::RECEIVED_BATCH_REJECTED_BY_FILTER.inc();
                        return;
                    }
                }
            }
        }

        let approx_created_ts_usecs = batch
            .info()
            .expiration()
            .saturating_sub(self.batch_expiry_gap_when_init_usecs);

        if approx_created_ts_usecs > 0 {
            observe_batch(
                approx_created_ts_usecs,
                batch.author(),
                BatchStage::RECEIVED,
                batch.batch_info(),
            );
        }

        let mut persist_requests = vec![];
        for batch in batches.into_iter() {
            // TODO: maybe don't message batch generator if the persist is unsuccessful?
            if let Err(e) = self
                .sender_to_batch_generator
                .send(BatchGeneratorCommand::RemoteBatch(batch.clone()))
                .await
            {
                warn!("Failed to send batch to batch generator: {}", e);
            }
            persist_requests.push(batch.into());
        }
        counters::RECEIVED_BATCH_COUNT.inc_by(persist_requests.len() as u64);
        if author != self.my_peer_id {
            counters::RECEIVED_REMOTE_BATCH_COUNT.inc_by(persist_requests.len() as u64);
        }
        self.persist_and_send_digests(persist_requests, approx_created_ts_usecs);
    }

    pub(crate) async fn start(
        mut self,
        mut command_rx: aptos_channel::Receiver<BatchCoordinatorQueueKey, BatchCoordinatorCommand>,
    ) {
        while let Some(command) = command_rx.next().await {
            match command {
                BatchCoordinatorCommand::Shutdown(ack_tx) => {
                    if let Some(votes) = &self.delayed_batch_votes {
                        votes.pending.close();
                    }
                    ack_tx
                        .send(())
                        .expect("Failed to send shutdown ack to QuorumStoreCoordinator");
                    break;
                },
                BatchCoordinatorCommand::NewBatches(author, batches) => {
                    monitor!(
                        "qs_handle_batches_msg",
                        self.handle_batches_msg(author, batches).await
                    );
                },
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum VoteDisposition {
    Uncertified,
    Certified,
    Committed,
}

/// Recent local observations can arrive before or after the batch itself. A cache miss
/// conservatively sends the vote. Every scheduled vote has a fixed fallback deadline.
pub(crate) struct DelayedBatchVotes {
    delay: Duration,
    pending: Semaphore,
    certified: Cache<BatchInfoExt, ()>,
    committed: Cache<BatchInfoExt, ()>,
}

impl DelayedBatchVotes {
    pub(crate) fn new(delay: Duration, channel_size: usize, max_batches: usize) -> Self {
        let capacity = channel_size.saturating_mul(max_batches).max(1) as u64;
        let cache = || {
            Cache::builder()
                .max_capacity(capacity)
                .time_to_live(delay.saturating_mul(2))
                .build()
        };
        Self {
            delay,
            pending: Semaphore::new(channel_size),
            certified: cache(),
            committed: cache(),
        }
    }

    pub(crate) fn certify(&self, info: BatchInfoExt) {
        self.certified.insert(info, ());
    }

    pub(crate) fn commit(&self, info: BatchInfoExt) {
        self.committed.insert(info, ());
    }

    fn disposition(&self, info: &BatchInfoExt) -> VoteDisposition {
        if self.committed.get(info).is_some() {
            VoteDisposition::Committed
        } else if self.certified.get(info).is_some() {
            VoteDisposition::Certified
        } else {
            VoteDisposition::Uncertified
        }
    }
}

fn record_delayed_votes(outcome: &str, count: usize) {
    if count > 0 {
        counters::DELAYED_BATCH_VOTE_COUNT
            .with_label_values(&[outcome])
            .inc_by(count as u64);
    }
}

#[cfg(test)]
mod delayed_vote_tests {
    use super::*;
    use aptos_consensus_types::proof_of_store::BatchInfo;
    use aptos_crypto::HashValue;
    use aptos_types::quorum_store::BatchId;

    #[test]
    fn delayed_votes_use_exact_metadata_and_commit_overrides_qc() {
        let votes = DelayedBatchVotes::new(Duration::from_millis(1500), 10, 10);
        let batch = |expiration| -> BatchInfoExt {
            BatchInfo::new(
                PeerId::ZERO,
                BatchId::new(0),
                1,
                expiration,
                HashValue::zero(),
                1,
                1,
                0,
            )
            .into()
        };
        let certified = batch(10);
        let renewed = batch(20);
        assert_eq!(votes.disposition(&certified), VoteDisposition::Uncertified);
        votes.certify(certified.clone());
        assert_eq!(votes.disposition(&certified), VoteDisposition::Certified);
        assert_eq!(votes.disposition(&renewed), VoteDisposition::Uncertified);
        votes.commit(certified.clone());
        votes.certify(certified.clone());
        assert_eq!(votes.disposition(&certified), VoteDisposition::Committed);
    }
}

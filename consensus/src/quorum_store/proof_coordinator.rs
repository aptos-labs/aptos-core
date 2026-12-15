// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

use crate::{
    logging::{LogEvent, LogSchema},
    monitor,
    network::QuorumStoreSender,
    quorum_store::{
        batch_generator::BatchGeneratorCommand,
        batch_store::BatchReader,
        counters,
        tracing::{observe_batch, observe_batch_vote_pct, BatchStage},
        utils::Timeouts,
    },
};
use aptos_consensus_types::proof_of_store::{
    proof_needs_super_majority, BatchInfo, BatchInfoExt, ProofCache, ProofOfStore, SignedBatchInfo,
    SignedBatchInfoError, SignedBatchInfoMsg, TBatchInfo,
};
use aptos_logger::prelude::*;
use aptos_short_hex_str::AsShortHexStr;
use aptos_types::{
    quorum_store::signature::{
        BatchAggregateSignature, BatchSignatureAggregator as SignatureAggregator,
        BatchSignatureWithStatus,
    },
    validator_verifier::{ValidatorVerifier, VerifyError},
    PeerId,
};
use std::{
    collections::{hash_map::Entry, HashMap, VecDeque},
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::{
    sync::{mpsc::Receiver, oneshot as TokioOneshot},
    time,
};

#[derive(Debug)]
pub(crate) enum ProofCoordinatorCommand {
    AppendSignature(PeerId, SignedBatchInfoMsg<BatchInfoExt>),
    CommitNotification(Vec<BatchInfoExt>),
    Shutdown(TokioOneshot::Sender<()>),
}

enum BatchSignatureAggregator {
    BatchInfo(SignatureAggregator<BatchInfo>),
    BatchInfoExt(SignatureAggregator<BatchInfoExt>),
}

impl BatchSignatureAggregator {
    pub fn add_signature(&mut self, validator: PeerId, signature: &BatchSignatureWithStatus) {
        match self {
            Self::BatchInfo(aggregator) => aggregator.add_signature(validator, signature),
            Self::BatchInfoExt(aggregator) => aggregator.add_signature(validator, signature),
        }
    }

    pub fn all_voters_count(&self) -> usize {
        match self {
            Self::BatchInfo(aggregator) => aggregator.all_voters().count(),
            Self::BatchInfoExt(aggregator) => aggregator.all_voters().count(),
        }
    }

    pub fn contains_voter(&self, validator: &PeerId) -> bool {
        match self {
            Self::BatchInfo(aggregator) => aggregator.contains_voter(validator),
            Self::BatchInfoExt(aggregator) => aggregator.contains_voter(validator),
        }
    }

    pub fn check_voting_power(
        &self,
        verifier: &ValidatorVerifier,
        check_super_majority: bool,
    ) -> std::result::Result<u128, VerifyError> {
        match self {
            Self::BatchInfo(aggregator) => {
                aggregator.check_voting_power(verifier, check_super_majority)
            },
            Self::BatchInfoExt(aggregator) => {
                aggregator.check_voting_power(verifier, check_super_majority)
            },
        }
    }

    pub fn aggregate_and_verify(
        &mut self,
        verifier: &ValidatorVerifier,
        check_super_majority: bool,
    ) -> Result<(BatchInfoExt, BatchAggregateSignature), VerifyError> {
        match self {
            Self::BatchInfo(aggregator) => {
                let (batch_info, aggregate_sig) = aggregator
                    .aggregate_and_verify_with_threshold(verifier, check_super_majority)?;
                Ok((batch_info.into(), aggregate_sig))
            },
            Self::BatchInfoExt(aggregator) => {
                aggregator.aggregate_and_verify_with_threshold(verifier, check_super_majority)
            },
        }
    }

    pub fn data(&self) -> BatchInfoExt {
        match self {
            Self::BatchInfo(aggregator) => aggregator.data().clone().into(),
            Self::BatchInfoExt(aggregator) => aggregator.data().clone(),
        }
    }
}

struct IncrementalProofState {
    signature_aggregator: BatchSignatureAggregator,
    aggregated_voting_power: u128,
    self_voted: bool,
    completed: bool,
    // The batch committed. A proof that completes after that is not worth a delayed broadcast.
    committed: bool,
    // Pct last time the diff was over 10%
    last_increment_pct: u8,
}

impl IncrementalProofState {
    fn new(sig_aggregator: BatchSignatureAggregator) -> Self {
        Self {
            signature_aggregator: sig_aggregator,
            aggregated_voting_power: 0,
            self_voted: false,
            completed: false,
            committed: false,
            last_increment_pct: 0,
        }
    }

    fn new_batch_info(info: BatchInfo) -> Self {
        Self::new(BatchSignatureAggregator::BatchInfo(
            SignatureAggregator::new(info),
        ))
    }

    fn new_batch_info_ext(info: BatchInfoExt) -> Self {
        Self::new(BatchSignatureAggregator::BatchInfoExt(
            SignatureAggregator::new(info),
        ))
    }

    pub fn voter_count(&self) -> u64 {
        self.signature_aggregator.all_voters_count() as u64
    }

    // Returns the aggregated voting power of all signatures include those that are invalid.
    #[allow(unused)]
    pub fn aggregate_voting_power(&self, verifier: &ValidatorVerifier) -> u64 {
        self.signature_aggregator
            .check_voting_power(verifier, true)
            .unwrap_or(0) as u64
    }

    fn add_signature(
        &mut self,
        signed_batch_info: &SignedBatchInfo<BatchInfoExt>,
        validator_verifier: &ValidatorVerifier,
    ) -> Result<(), SignedBatchInfoError> {
        if signed_batch_info.batch_info() != &self.signature_aggregator.data() {
            return Err(SignedBatchInfoError::WrongInfo((
                signed_batch_info.batch_info().batch_id().id,
                self.signature_aggregator.data().batch_id().id,
            )));
        }

        match validator_verifier.get_voting_power(&signed_batch_info.signer()) {
            Some(voting_power) => {
                let signer = signed_batch_info.signer();
                // Only count voting power the first time a signer votes, so replayed votes
                // can't inflate `aggregated_voting_power` past `total_voting_power`.
                let newly_added = !self.signature_aggregator.contains_voter(&signer);
                self.signature_aggregator
                    .add_signature(signer, signed_batch_info.signature_with_status());
                if newly_added {
                    self.aggregated_voting_power += voting_power as u128;
                }
                if signer == self.signature_aggregator.data().author() {
                    self.self_voted = true;
                }
            },
            None => {
                error!(
                    "Received signature from author not in validator set: {}",
                    signed_batch_info.signer()
                );
                return Err(SignedBatchInfoError::InvalidAuthor);
            },
        }

        Ok(())
    }

    fn check_voting_power(
        &self,
        validator_verifier: &ValidatorVerifier,
        check_super_majority: bool,
    ) -> bool {
        self.signature_aggregator
            .check_voting_power(validator_verifier, check_super_majority)
            .is_ok()
    }

    /// Observes the voting percentage if it's 10% higher than last observation i.e. it
    /// approximately observes every 10% increase in voting power.
    fn observe_voting_pct(&mut self, timestamp: u64, validator_verifier: &ValidatorVerifier) {
        let pct = self
            .aggregated_voting_power
            .saturating_mul(100)
            .saturating_div(validator_verifier.total_voting_power()) as u8;
        let batch_info = self.signature_aggregator.data();
        let author = batch_info.author();
        if pct >= self.last_increment_pct.saturating_add(10) {
            observe_batch_vote_pct(timestamp, author, pct, &batch_info);
            self.last_increment_pct = pct;
        }
    }

    /// Try to aggregate all signatures if the voting power is enough. If the aggregated signature is
    /// valid, return the ProofOfStore.
    pub fn aggregate_and_verify(
        &mut self,
        validator_verifier: &ValidatorVerifier,
        check_super_majority: bool,
    ) -> Result<ProofOfStore<BatchInfoExt>, SignedBatchInfoError> {
        if self.completed {
            panic!("Cannot call take twice, unexpected issue occurred");
        }
        match self
            .signature_aggregator
            .aggregate_and_verify(validator_verifier, check_super_majority)
        {
            Ok((batch_info, aggregated_sig)) => {
                self.completed = true;
                Ok(ProofOfStore::new(batch_info, aggregated_sig))
            },
            Err(_) => Err(SignedBatchInfoError::UnableToAggregate),
        }
    }

    pub fn batch_info(&self) -> BatchInfoExt {
        self.signature_aggregator.data()
    }
}

/// Completed proofs that the batch author holds back. Leaders can include a batch without
/// its proof, so most batches commit before their proof is needed. A proof is broadcast
/// only if its batch has not committed when the delay ends.
struct DelayedProofs {
    delay: Duration,
    proofs: HashMap<BatchInfoExt, ProofOfStore<BatchInfoExt>>,
    // In insertion order, so the deadlines are in ascending order.
    deadlines: VecDeque<(Instant, BatchInfoExt)>,
}

impl DelayedProofs {
    fn new(delay: Duration) -> Self {
        Self {
            delay,
            proofs: HashMap::new(),
            deadlines: VecDeque::new(),
        }
    }

    fn is_enabled(&self) -> bool {
        !self.delay.is_zero()
    }

    fn insert(&mut self, proof: ProofOfStore<BatchInfoExt>, now: Instant) {
        let info = proof.info().clone();
        if self.proofs.insert(info.clone(), proof).is_none() {
            self.deadlines.push_back((now + self.delay, info));
        }
    }

    /// Drops the proof of a committed batch. Returns whether a proof was held.
    fn remove_committed(&mut self, batch: &BatchInfoExt) -> bool {
        self.proofs.remove(batch).is_some()
    }

    /// Takes the proofs whose delay ended and whose batch has not committed.
    fn take_due(&mut self, now: Instant) -> Vec<ProofOfStore<BatchInfoExt>> {
        let mut due = Vec::new();
        while self
            .deadlines
            .front()
            .is_some_and(|(deadline, _)| *deadline <= now)
        {
            if let Some((_, info)) = self.deadlines.pop_front() {
                due.extend(self.proofs.remove(&info));
            }
        }
        due
    }
}

/// Splits `items` in order into chunks of at most `chunk_size` items.
fn into_chunks<T>(items: Vec<T>, chunk_size: usize) -> Vec<Vec<T>> {
    let chunk_size = chunk_size.max(1);
    let mut chunks = Vec::with_capacity(items.len().div_ceil(chunk_size));
    let mut items = items.into_iter().peekable();
    while items.peek().is_some() {
        chunks.push(items.by_ref().take(chunk_size).collect());
    }
    chunks
}

pub(crate) struct ProofCoordinator {
    peer_id: PeerId,
    proof_timeout_ms: usize,
    batch_info_to_proof: HashMap<BatchInfoExt, IncrementalProofState>,
    // to record the batch creation time
    batch_info_to_time: HashMap<BatchInfoExt, Instant>,
    timeouts: Timeouts<BatchInfoExt>,
    batch_reader: Arc<dyn BatchReader>,
    batch_generator_cmd_tx: tokio::sync::mpsc::Sender<BatchGeneratorCommand>,
    proof_cache: ProofCache,
    broadcast_proofs: bool,
    batch_expiry_gap_when_init_usecs: u64,
    delayed_proofs: DelayedProofs,
    max_proofs_per_msg: usize,
}

//PoQS builder object - gather signed digest to form PoQS
impl ProofCoordinator {
    pub fn new(
        proof_timeout_ms: usize,
        peer_id: PeerId,
        batch_reader: Arc<dyn BatchReader>,
        batch_generator_cmd_tx: tokio::sync::mpsc::Sender<BatchGeneratorCommand>,
        proof_cache: ProofCache,
        broadcast_proofs: bool,
        batch_expiry_gap_when_init_usecs: u64,
    ) -> Self {
        Self {
            peer_id,
            proof_timeout_ms,
            batch_info_to_proof: HashMap::new(),
            batch_info_to_time: HashMap::new(),
            timeouts: Timeouts::new(),
            batch_reader,
            batch_generator_cmd_tx,
            proof_cache,
            broadcast_proofs,
            batch_expiry_gap_when_init_usecs,
            delayed_proofs: DelayedProofs::new(Duration::ZERO),
            max_proofs_per_msg: usize::MAX,
        }
    }

    /// Holds each completed proof for `delay` before the broadcast, and drops it if its
    /// batch commits first. A zero delay broadcasts each proof at once.
    pub fn with_proof_broadcast_delay(mut self, delay: Duration) -> Self {
        self.delayed_proofs = DelayedProofs::new(delay);
        self
    }

    /// Receivers reject a proof message with more than `receiver_max_num_batches` proofs,
    /// and one delayed broadcast can hold more than that at high load.
    pub fn with_max_proofs_per_msg(mut self, max_proofs_per_msg: usize) -> Self {
        self.max_proofs_per_msg = max_proofs_per_msg;
        self
    }

    async fn broadcast_proofs(
        network_sender: &mut impl QuorumStoreSender,
        proofs: Vec<ProofOfStore<BatchInfoExt>>,
        max_proofs_per_msg: usize,
    ) {
        let (v2_proofs, v1_proofs): (Vec<_>, Vec<_>) =
            proofs.into_iter().partition(|proof| proof.info().is_v2());
        for chunk in into_chunks(v2_proofs, max_proofs_per_msg) {
            network_sender.broadcast_proof_of_store_msg_v2(chunk).await;
        }
        let v1_proofs = v1_proofs
            .into_iter()
            .map(|proof| {
                let (info, sig) = proof.unpack();
                ProofOfStore::new(info.info().clone(), sig)
            })
            .collect();
        for chunk in into_chunks(v1_proofs, max_proofs_per_msg) {
            network_sender.broadcast_proof_of_store_msg(chunk).await;
        }
    }

    fn init_proof(
        &mut self,
        signed_batch_info: &SignedBatchInfo<BatchInfoExt>,
    ) -> Result<(), SignedBatchInfoError> {
        // Check if the signed digest corresponding to our batch
        if signed_batch_info.author() != self.peer_id {
            return Err(SignedBatchInfoError::WrongAuthor);
        }
        let batch_author = self
            .batch_reader
            .exists(signed_batch_info.digest())
            .ok_or(SignedBatchInfoError::NotFound)?;
        if batch_author != signed_batch_info.author() {
            return Err(SignedBatchInfoError::WrongAuthor);
        }

        self.timeouts.add(
            signed_batch_info.batch_info().clone(),
            self.proof_timeout_ms,
        );
        if signed_batch_info.batch_info().is_v2() {
            self.batch_info_to_proof.insert(
                signed_batch_info.batch_info().clone(),
                IncrementalProofState::new_batch_info_ext(signed_batch_info.batch_info().clone()),
            );
        } else {
            self.batch_info_to_proof.insert(
                signed_batch_info.batch_info().clone(),
                IncrementalProofState::new_batch_info(
                    signed_batch_info.batch_info().info().clone(),
                ),
            );
        }
        self.batch_info_to_time
            .entry(signed_batch_info.batch_info().clone())
            .or_insert(Instant::now());
        debug!(
            LogSchema::new(LogEvent::ProofOfStoreInit),
            digest = signed_batch_info.digest(),
            batch_id = signed_batch_info.batch_id().id,
        );
        Ok(())
    }

    fn add_signature(
        &mut self,
        signed_batch_info: SignedBatchInfo<BatchInfoExt>,
        validator_verifier: &ValidatorVerifier,
    ) -> Result<Option<ProofOfStore<BatchInfoExt>>, SignedBatchInfoError> {
        if !self
            .batch_info_to_proof
            .contains_key(signed_batch_info.batch_info())
        {
            self.init_proof(&signed_batch_info)?;
        }
        if let Some(value) = self
            .batch_info_to_proof
            .get_mut(signed_batch_info.batch_info())
        {
            value.add_signature(&signed_batch_info, validator_verifier)?;
            let check_super_majority = proof_needs_super_majority();
            if !value.completed
                && value.check_voting_power(validator_verifier, check_super_majority)
            {
                let proof = {
                    let _timer = counters::SIGNED_BATCH_INFO_VERIFY_DURATION.start_timer();
                    value.aggregate_and_verify(validator_verifier, check_super_majority)?
                };
                // proof validated locally, so adding to cache
                self.proof_cache
                    .insert(proof.info().clone(), proof.multi_signature().clone());
                // quorum store measurements
                let duration = self
                    .batch_info_to_time
                    .remove(signed_batch_info.batch_info())
                    .ok_or(
                        // Batch created without recording the time!
                        SignedBatchInfoError::NoTimeStamps,
                    )?
                    .elapsed();
                counters::BATCH_TO_POS_DURATION.observe_duration(duration);
                return Ok(Some(proof));
            }
        } else {
            return Err(SignedBatchInfoError::NotFound);
        }
        Ok(None)
    }

    fn update_counters_on_expire(state: &IncrementalProofState) {
        // Count late votes separately
        if !state.completed && !state.self_voted {
            counters::BATCH_RECEIVED_LATE_REPLIES_COUNT.inc_by(state.voter_count());
            return;
        }

        counters::BATCH_RECEIVED_REPLIES_COUNT.observe(state.voter_count() as f64);
        counters::BATCH_RECEIVED_REPLIES_VOTING_POWER.observe(state.aggregated_voting_power as f64);
        if !state.completed {
            counters::BATCH_SUCCESSFUL_CREATION.observe(0.0);
        }
    }

    async fn expire(&mut self) {
        let mut batch_ids = vec![];
        for signed_batch_info_info in self.timeouts.expire() {
            if let Some(state) = self.batch_info_to_proof.remove(&signed_batch_info_info) {
                if !state.completed {
                    batch_ids.push(signed_batch_info_info.batch_id());
                }
                Self::update_counters_on_expire(&state);

                // We skip metrics if the proof did not complete and did not get a self vote, as it
                // is considered a proof that was re-inited due to a very late vote.
                if !state.completed && !state.self_voted {
                    continue;
                }

                if !state.completed {
                    counters::TIMEOUT_BATCHES_COUNT.inc();
                    info!(
                        LogSchema::new(LogEvent::IncrementalProofExpired),
                        digest = signed_batch_info_info.digest(),
                        self_voted = state.self_voted,
                    );
                }
            }
        }
        if self
            .batch_generator_cmd_tx
            .send(BatchGeneratorCommand::ProofExpiration(batch_ids))
            .await
            .is_err()
        {
            warn!("Failed to send proof expiration to batch generator");
        }
    }

    pub async fn start(
        mut self,
        mut rx: Receiver<ProofCoordinatorCommand>,
        mut network_sender: impl QuorumStoreSender,
        validator_verifier: Arc<ValidatorVerifier>,
    ) {
        let mut interval = time::interval(Duration::from_millis(100));
        loop {
            tokio::select! {
                Some(command) = rx.recv() => monitor!("proof_coordinator_handle_command", {
                    match command {
                        ProofCoordinatorCommand::Shutdown(ack_tx) => {
                            counters::QUORUM_STORE_MSG_COUNT.with_label_values(&["ProofCoordinator::shutdown"]).inc();
                            ack_tx
                                .send(())
                                .expect("Failed to send shutdown ack to QuorumStore");
                            break;
                        },
                        ProofCoordinatorCommand::CommitNotification(batches) => {
                            counters::QUORUM_STORE_MSG_COUNT.with_label_values(&["ProofCoordinator::commit_notification"]).inc();
                            for batch in batches {
                                if self.delayed_proofs.remove_committed(&batch) {
                                    counters::DELAYED_PROOF_COUNT.with_label_values(&["dropped_on_commit"]).inc();
                                }
                                let digest = batch.digest();
                                if let Entry::Occupied(mut existing_proof) = self.batch_info_to_proof.entry(batch.clone()) {
                                    if batch == existing_proof.get().batch_info() {
                                        existing_proof.get_mut().committed = true;
                                        let incremental_proof = existing_proof.get();
                                        if incremental_proof.completed {
                                            counters::BATCH_SUCCESSFUL_CREATION.observe(1.0);
                                        } else {
                                            info!("QS: received commit notification for batch that did not complete: {}, self_voted: {}", digest, incremental_proof.self_voted);
                                        }
                                        debug!(
                                            LogSchema::new(LogEvent::ProofOfStoreCommit),
                                            digest = digest,
                                            batch_id = batch.batch_id().id,
                                            proof_completed = incremental_proof.completed,
                                        );
                                    }
                                }
                            }
                        },
                        ProofCoordinatorCommand::AppendSignature(signer, signed_batch_infos) => {
                            let signed_batch_infos = signed_batch_infos.take();
                            let Some(signed_batch_info) = signed_batch_infos.first() else {
                                error!("Empty signed batch info received from {}", signer.short_str().as_str());
                                continue;
                            };
                            let info = signed_batch_info.batch_info().clone();
                            let approx_created_ts_usecs = signed_batch_info
                                .expiration()
                                .saturating_sub(self.batch_expiry_gap_when_init_usecs);
                            let self_peer_id = self.peer_id;
                            let enable_broadcast_proofs = self.broadcast_proofs;

                            let mut proofs_iter = signed_batch_infos.into_iter().filter_map(|signed_batch_info| {
                                let peer_id = signed_batch_info.signer();
                                let digest = *signed_batch_info.digest();
                                let batch_id = signed_batch_info.batch_id();
                                match self.add_signature(signed_batch_info, &validator_verifier) {
                                    Ok(Some(proof)) => {
                                        debug!(
                                            LogSchema::new(LogEvent::ProofOfStoreReady),
                                            digest = digest,
                                            batch_id = batch_id.id,
                                        );
                                        Some(proof)
                                    },
                                    Ok(None) => None,
                                    Err(e) => {
                                        // Can happen if we already garbage collected, the commit notification is late, or the peer is misbehaving.
                                        if peer_id == self.peer_id {
                                            info!("QS: could not add signature from self, digest = {}, batch_id = {}, err = {:?}", digest, batch_id, e);
                                        } else {
                                            debug!("QS: could not add signature from peer {}, digest = {}, batch_id = {}, err = {:?}", peer_id, digest, batch_id, e);
                                        }
                                        None
                                    },
                                }
                            }).peekable();
                            if proofs_iter.peek().is_some() {
                                observe_batch(approx_created_ts_usecs, self_peer_id, BatchStage::POS_FORMED, &info);
                                // Record QsProofOfStore in transaction trace (uses local clock
                                // so it's comparable with QsBatchCreated).
                                {
                                    let store = aptos_transaction_tracing::store::TransactionTraceStore::global();
                                    if store.is_enabled() {
                                        store.record_batch_stage(
                                            info.digest(),
                                            aptos_transaction_tracing::types::TransactionStage::QsProofOfStore,
                                        );
                                    }
                                }
                                if enable_broadcast_proofs {
                                    let proofs: Vec<_> = proofs_iter.collect();
                                    if self.delayed_proofs.is_enabled() {
                                        counters::DELAYED_PROOF_COUNT.with_label_values(&["held"]).inc_by(proofs.len() as u64);
                                        let now = Instant::now();
                                        for proof in proofs {
                                            if self.batch_info_to_proof.get(proof.info()).is_some_and(|state| state.committed) {
                                                counters::DELAYED_PROOF_COUNT.with_label_values(&["dropped_on_commit"]).inc();
                                            } else {
                                                self.delayed_proofs.insert(proof, now);
                                            }
                                        }
                                    } else {
                                        Self::broadcast_proofs(&mut network_sender, proofs, self.max_proofs_per_msg).await;
                                    }
                                } else {
                                    let proofs: Vec<_> = proofs_iter.collect();
                                    network_sender.send_proof_of_store_msg_to_self(proofs).await;
                                }
                            }
                            if let Some(value) = self.batch_info_to_proof.get_mut(&info) {
                                value.observe_voting_pct(approx_created_ts_usecs, &validator_verifier);
                            }
                        },
                    }
                }),
                _ = interval.tick() => {
                    monitor!("proof_coordinator_handle_tick", self.expire().await);
                    let due_proofs = self.delayed_proofs.take_due(Instant::now());
                    if !due_proofs.is_empty() {
                        counters::DELAYED_PROOF_COUNT.with_label_values(&["broadcast"]).inc_by(due_proofs.len() as u64);
                        Self::broadcast_proofs(&mut network_sender, due_proofs, self.max_proofs_per_msg).await;
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        network_interface::ConsensusMsg,
        quorum_store::types::Batch,
        test_utils::{
            create_vec_signed_transactions, mock_quorum_store_sender::MockQuorumStoreSender,
        },
    };
    use aptos_types::{quorum_store::BatchId, validator_verifier::random_validator_verifier};

    fn proof_for_test(batch_id: u64) -> ProofOfStore<BatchInfoExt> {
        let batch = Batch::new(
            BatchId::new_for_test(batch_id),
            create_vec_signed_transactions(1),
            1,
            20,
            PeerId::random(),
            0,
        );
        ProofOfStore::new(
            batch.batch_info().clone().into(),
            BatchAggregateSignature::empty(),
        )
    }

    #[test]
    fn delayed_proofs_drop_committed_batches() {
        let delay = Duration::from_millis(500);
        let mut delayed_proofs = DelayedProofs::new(delay);
        assert!(delayed_proofs.is_enabled());
        assert!(!DelayedProofs::new(Duration::ZERO).is_enabled());

        let start = Instant::now();
        let committed = proof_for_test(1);
        let pending = proof_for_test(2);
        let later = proof_for_test(3);
        delayed_proofs.insert(committed.clone(), start);
        delayed_proofs.insert(pending.clone(), start);
        // A second insert of the same proof does not add a second deadline.
        delayed_proofs.insert(pending.clone(), start);
        delayed_proofs.insert(later.clone(), start + Duration::from_millis(100));

        assert!(delayed_proofs.take_due(start + delay / 2).is_empty());
        assert!(delayed_proofs.remove_committed(committed.info()));
        assert!(!delayed_proofs.remove_committed(committed.info()));

        assert_eq!(delayed_proofs.take_due(start + delay), vec![pending]);
        assert_eq!(
            delayed_proofs.take_due(start + delay + Duration::from_millis(100)),
            vec![later]
        );
        assert!(delayed_proofs.proofs.is_empty());
        assert!(delayed_proofs.deadlines.is_empty());
    }

    #[test]
    fn into_chunks_keeps_order() {
        assert_eq!(into_chunks(vec![1, 2, 3, 4, 5], 2), vec![
            vec![1, 2],
            vec![3, 4],
            vec![5]
        ]);
        assert_eq!(into_chunks(vec![1, 2], 20), vec![vec![1, 2]]);
        assert!(into_chunks(Vec::<u8>::new(), 20).is_empty());
        assert_eq!(into_chunks(vec![1, 2], 0), vec![vec![1], vec![2]]);
    }

    #[tokio::test]
    async fn broadcast_proofs_splits_messages() {
        let (tx, mut rx) = tokio::sync::mpsc::channel(10);
        let mut sender = MockQuorumStoreSender::new(tx);
        let proofs: Vec<_> = (1..=5).map(proof_for_test).collect();
        let expected: Vec<_> = proofs
            .iter()
            .map(|proof| proof.info().info().clone())
            .collect();

        ProofCoordinator::broadcast_proofs(&mut sender, proofs, 2).await;

        let mut sizes = Vec::new();
        let mut sent = Vec::new();
        while let Ok((msg, _)) = rx.try_recv() {
            let ConsensusMsg::ProofOfStoreMsg(msg) = msg else {
                panic!("expected a V1 proof message");
            };
            let proofs = msg.take();
            sizes.push(proofs.len());
            sent.extend(proofs.into_iter().map(|proof| proof.info().clone()));
        }
        assert_eq!(sizes, vec![2, 2, 1]);
        assert_eq!(sent, expected);
    }

    /// Regression test for a DoS where a single validator could crash any batch author by
    /// replaying its Quorum Store vote. Each replay used to bump `aggregated_voting_power`
    /// unconditionally (only the `signature_aggregator` BTreeMap deduped by signer), so
    /// `observe_voting_pct` walked `last_increment_pct` past 246 and overflowed the `u8` in
    /// `last_increment_pct + 10`. Under `overflow-checks = true` that panicked the
    /// proof_coordinator task, which the global crash handler turns into a full node exit.
    #[test]
    fn replayed_votes_do_not_inflate_power_or_overflow() {
        let (signers, verifier) = random_validator_verifier(4, None, true);
        let batch_author = signers[0].author();
        let batch = Batch::new(
            BatchId::new_for_test(1),
            create_vec_signed_transactions(1),
            1,
            20,
            batch_author,
            0,
        );
        let batch_info = batch.batch_info().clone();
        let mut state = IncrementalProofState::new_batch_info(batch_info.clone());

        // A single malicious signer (not the batch author, and far below supermajority)
        // replays its vote many more times than the ~11 that previously triggered the
        // overflow for 4 equal-stake validators.
        let malicious = &signers[1];
        let signed: SignedBatchInfo<BatchInfoExt> = SignedBatchInfo::new(batch_info, malicious)
            .expect("failed to sign batch info")
            .into();
        let voting_power = verifier
            .get_voting_power(&malicious.author())
            .expect("malicious signer must be in the validator set")
            as u128;

        for _ in 0..1_000 {
            state
                .add_signature(&signed, &verifier)
                .expect("adding a valid signature should succeed");
            // Must never panic on `u8` overflow, no matter how many times the vote is replayed.
            state.observe_voting_pct(0, &verifier);
        }

        // The counter reflects a single signer regardless of how often the vote was replayed.
        assert_eq!(state.aggregated_voting_power, voting_power);
        // A lone (sub-supermajority) voter never completes the proof, so the entry lingers and
        // keeps receiving replays for the whole proof-timeout window.
        assert!(!state.check_voting_power(&verifier, true));
        // Percentage tracking stays clamped within [0, 100].
        assert!(state.last_increment_pct <= 100);
    }
}

// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

use crate::{
    network::QuorumStoreSender,
    payload_manager::{
        FetchedPayloadUnavailable, PayloadAvailabilityError, QuorumStoreCommitNotifier,
        QuorumStorePayloadManager, TPayloadManager,
    },
    quorum_store::{
        batch_requester::BatchRequester,
        batch_store::{BatchReader, BatchReaderImpl, BatchStore},
        quorum_store_db::QuorumStoreDB,
        types::{Batch, BatchRequest, BatchResponse, PersistedValue},
    },
    test_utils::{build_empty_tree_with_payload_manager, create_vec_signed_transactions},
};
use aptos_config::config::QuorumStoreConfig;
use aptos_consensus_types::{
    block::{block_test_utils::certificate_for_genesis, Block},
    common::{Author, Payload},
    payload::{OptQuorumStorePayload, PayloadExecutionLimit},
    proof_of_store::{
        BatchInfo, BatchInfoExt, BatchKind, ProofOfStore, SignedBatchInfo, TBatchInfo,
    },
};
use aptos_crypto::HashValue;
use aptos_infallible::{duration_since_epoch, Mutex};
use aptos_temppath::TempPath;
use aptos_types::{
    aggregate_signature::PartialSignatures,
    block_info::BlockInfo,
    ledger_info::{LedgerInfo, LedgerInfoWithSignatures},
    quorum_store::BatchId,
    validator_signer::ValidatorSigner,
    validator_verifier::{ValidatorConsensusInfo, ValidatorVerifier},
};
use claims::{assert_err, assert_ok_eq};
use maplit::btreeset;
use move_core_types::account_address::AccountAddress;
use std::{
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::oneshot;

#[derive(Clone)]
struct MockBatchRequester {
    return_value: BatchResponse,
    initial_response: Arc<Mutex<Option<BatchResponse>>>,
}

impl MockBatchRequester {
    fn new(return_value: BatchResponse) -> Self {
        Self {
            return_value,
            initial_response: Arc::new(Mutex::new(None)),
        }
    }
}

#[async_trait::async_trait]
impl QuorumStoreSender for MockBatchRequester {
    async fn request_batch(
        &self,
        _request: BatchRequest,
        _recipient: Author,
        _timeout: Duration,
    ) -> anyhow::Result<BatchResponse> {
        Ok(self
            .initial_response
            .lock()
            .take()
            .unwrap_or_else(|| self.return_value.clone()))
    }

    async fn send_signed_batch_info_msg(
        &self,
        _signed_batch_infos: Vec<SignedBatchInfo<BatchInfo>>,
        _recipients: Vec<Author>,
    ) {
        unimplemented!()
    }

    async fn send_signed_batch_info_msg_v2(
        &self,
        _signed_batch_infos: Vec<SignedBatchInfo<BatchInfoExt>>,
        _recipients: Vec<Author>,
    ) {
        unimplemented!()
    }

    async fn broadcast_batch_msg(&mut self, _batches: Vec<Batch<BatchInfo>>) {
        unimplemented!()
    }

    async fn broadcast_batch_msg_v2(&mut self, _batches: Vec<Batch<BatchInfoExt>>) {
        unimplemented!()
    }

    async fn broadcast_proof_of_store_msg(
        &mut self,
        _proof_of_stores: Vec<ProofOfStore<BatchInfo>>,
    ) {
        unimplemented!()
    }

    async fn broadcast_proof_of_store_msg_v2(
        &mut self,
        _proof_of_stores: Vec<ProofOfStore<BatchInfoExt>>,
    ) {
        unimplemented!()
    }

    async fn send_proof_of_store_msg_to_self(
        &mut self,
        _proof_of_stores: Vec<ProofOfStore<BatchInfoExt>>,
    ) {
        unimplemented!()
    }
}

#[tokio::test]
async fn test_batch_request_exists() {
    let batch = Batch::new(
        BatchId::new_for_test(1),
        create_vec_signed_transactions(1),
        1,
        1,
        AccountAddress::random(),
        0,
    );
    let batch_response = BatchResponse::Batch(batch.clone());

    let validator_signer = ValidatorSigner::random(None);
    let batch_requester = BatchRequester::new(
        1,
        AccountAddress::random(),
        1,
        2,
        1_000,
        1_000,
        MockBatchRequester::new(batch_response),
        ValidatorVerifier::new_single(validator_signer.author(), validator_signer.public_key())
            .into(),
    );

    let (_subscriber_tx, subscriber_rx) = oneshot::channel();
    let result = batch_requester
        .request_batch(
            *batch.digest(),
            batch.expiration(),
            Arc::new(Mutex::new(btreeset![AccountAddress::random()])),
            subscriber_rx,
            |_| true,
        )
        .await;
    let expected: PersistedValue<BatchInfoExt> = PersistedValue::from(batch.clone()).into();
    assert_ok_eq!(result, expected);
}

fn block_with_batch(batch_info: BatchInfo, signer: &ValidatorSigner) -> Block {
    Block::new_proposal(
        Payload::OptQuorumStore(OptQuorumStorePayload::new(
            Vec::<(BatchInfo, Vec<_>)>::new().into(),
            vec![batch_info].into(),
            Vec::<ProofOfStore<BatchInfo>>::new().into(),
            PayloadExecutionLimit::None,
        )),
        1,
        10,
        certificate_for_genesis(),
        signer,
        vec![],
    )
    .unwrap()
}

fn payload_manager(reader: Arc<dyn BatchReader>, author: Author) -> Arc<QuorumStorePayloadManager> {
    let (sender, _receiver) = futures::channel::mpsc::channel(1);
    Arc::new(QuorumStorePayloadManager::new(
        reader,
        Box::new(QuorumStoreCommitNotifier::new(sender)),
        None,
        vec![author],
        [(author, 0)].into(),
    ))
}

fn batch_store(
    db_path: &TempPath,
    epoch: u64,
    last_certified_time: u64,
    db_quota: usize,
    signer: &ValidatorSigner,
) -> Arc<BatchStore> {
    BatchStore::new(
        epoch,
        false,
        last_certified_time,
        Arc::new(QuorumStoreDB::new(db_path)),
        0,
        db_quota,
        1,
        signer.clone(),
        0,
    )
}

fn batch_reader(
    store: Arc<BatchStore>,
    epoch: u64,
    signer: &ValidatorSigner,
    response: BatchResponse,
    config: &QuorumStoreConfig,
) -> Arc<BatchReaderImpl<MockBatchRequester>> {
    Arc::new(BatchReaderImpl::new(
        store,
        BatchRequester::new(
            epoch,
            signer.author(),
            1,
            2,
            100,
            100,
            MockBatchRequester::new(response),
            ValidatorVerifier::new_single(signer.author(), signer.public_key()).into(),
        ),
        config,
    ))
}

#[tokio::test]
async fn test_fetched_batch_preserves_metadata_for_relay() {
    let txns = create_vec_signed_transactions(1);
    let batch = Batch::new_v2(
        BatchId::new_for_test(1),
        txns.clone(),
        10,
        50,
        AccountAddress::random(),
        0,
        BatchKind::Normal,
    );
    let digest = *batch.digest();
    let author = batch.author();
    let proposal_expiration = 55;
    let proposal = BatchInfo::new(
        batch.author(),
        batch.batch_id(),
        batch.epoch(),
        proposal_expiration,
        digest,
        batch.num_txns(),
        batch.num_bytes(),
        batch.gas_bucket_start(),
    );
    let mismatched_proposal = BatchInfo::new(
        batch.author(),
        batch.batch_id(),
        batch.epoch(),
        proposal_expiration,
        digest,
        batch.num_txns(),
        batch.num_bytes() + 1,
        batch.gas_bucket_start(),
    );
    let signer = ValidatorSigner::random(None);
    let db_path = TempPath::new();
    let store = batch_store(&db_path, 10, 10, 2001, &signer);
    let reader = batch_reader(
        store.clone(),
        10,
        &signer,
        BatchResponse::BatchV2(batch),
        &QuorumStoreConfig::default(),
    );

    let responder = AccountAddress::random();
    let other_fetch = reader.get_batch(mismatched_proposal.clone(), vec![responder]);
    let valid_fetch = reader.get_batch(proposal.clone(), vec![responder]);
    assert!(valid_fetch.ptr_eq(&other_fetch));
    let (valid, other) = tokio::join!(valid_fetch, other_fetch);
    assert_eq!(valid.unwrap(), txns);
    assert_eq!(other.unwrap(), txns);

    let manager = payload_manager(reader, author);
    let valid_block = block_with_batch(proposal, &signer);
    let mismatched_block = block_with_batch(mismatched_proposal, &signer);
    assert!(manager.check_payload_availability(&valid_block).is_ok());
    assert!(matches!(
        manager.check_payload_availability(&mismatched_block),
        Err(PayloadAvailabilityError::MetadataMismatch(_))
    ));
    assert_eq!(
        manager
            .get_transactions(&mismatched_block, None)
            .await
            .unwrap()
            .0,
        txns
    );
    let stored: Batch<BatchInfoExt> = store
        .get_batch_from_local(&digest)
        .unwrap()
        .try_into()
        .unwrap();
    stored.verify_with_digest(digest).unwrap();
    assert!(stored.is_v2());
    assert_eq!(stored.expiration(), proposal_expiration);
}

#[tokio::test]
async fn test_fetched_batch_storage_admission() {
    let txns = create_vec_signed_transactions(1);
    let signer = ValidatorSigner::random(None);
    let batch = Batch::new(
        BatchId::new_for_test(1),
        txns.clone(),
        1,
        50,
        signer.author(),
        0,
    );
    let digest = *batch.digest();
    let mismatched = BatchInfo::new(
        AccountAddress::random(),
        batch.batch_id(),
        batch.epoch(),
        batch.expiration(),
        digest,
        batch.num_txns(),
        batch.num_bytes(),
        batch.gas_bucket_start(),
    );
    let db_path = TempPath::new();
    let store = batch_store(&db_path, 1, 0, 2001, &signer);
    let reader = batch_reader(
        store.clone(),
        1,
        &signer,
        BatchResponse::Batch(batch.clone()),
        &QuorumStoreConfig::default(),
    );
    let manager = payload_manager(reader.clone(), mismatched.author());
    let block_store = build_empty_tree_with_payload_manager(manager.clone());
    let block = block_with_batch(mismatched, &signer);

    let error = block_store
        .wait_for_payload(&block, Duration::from_secs(1))
        .await
        .expect_err("unmatched batches must not be admitted for voting");
    assert!(error.is::<FetchedPayloadUnavailable>());
    assert_eq!(
        manager.get_transactions(&block, None).await.unwrap().0,
        txns
    );
    assert!(reader.get_batch_info(&digest).is_none());

    let limited_reader = batch_reader(
        store,
        1,
        &signer,
        BatchResponse::Batch(batch.clone()),
        &QuorumStoreConfig {
            receiver_max_batch_bytes: batch.num_bytes() as usize - 1,
            ..QuorumStoreConfig::default()
        },
    );
    assert_eq!(
        limited_reader
            .get_batch(batch.batch_info().clone(), vec![signer.author()])
            .await
            .unwrap(),
        txns
    );
    assert!(limited_reader.get_batch_info(&digest).is_none());

    // Admission failures leave room for a subsequent matching request.
    assert_eq!(
        reader
            .get_batch(batch.batch_info().clone(), vec![signer.author()])
            .await
            .unwrap(),
        txns
    );
    assert_eq!(
        reader.get_batch_info(&digest).as_ref(),
        Some(batch.batch_info())
    );
}

#[tokio::test]
async fn test_fetched_batch_retention_is_bounded() {
    let signer = ValidatorSigner::random(None);
    let batch = Batch::new(
        BatchId::new_for_test(1),
        create_vec_signed_transactions(1),
        1,
        50,
        signer.author(),
        0,
    );
    let now = duration_since_epoch().as_micros() as u64;
    let max_gap = Duration::from_secs(60).as_micros() as u64;
    let proposal = BatchInfo::new(
        batch.author(),
        batch.batch_id(),
        batch.epoch(),
        now + max_gap * 60,
        *batch.digest(),
        batch.num_txns(),
        batch.num_bytes(),
        batch.gas_bucket_start(),
    );
    // Check the cap with a local clock both caught up to and behind certified time.
    for certified_time in [now, now + 2 * max_gap] {
        let db_path = TempPath::new();
        let store = batch_store(&db_path, 1, certified_time, 2001, &signer);
        let reader = batch_reader(
            store,
            1,
            &signer,
            BatchResponse::Batch(batch.clone()),
            &QuorumStoreConfig {
                batch_expiry_gap_when_init_usecs: max_gap,
                ..QuorumStoreConfig::default()
            },
        );
        let block_store =
            build_empty_tree_with_payload_manager(payload_manager(reader.clone(), signer.author()));
        let block = block_with_batch(proposal.clone(), &signer);

        block_store
            .wait_for_payload(&block, Duration::from_secs(1))
            .await
            .unwrap();
        let expiration = reader
            .get_batch_info(proposal.digest())
            .unwrap()
            .expiration();
        let latest_time = duration_since_epoch().as_micros() as u64;
        assert!(expiration >= now.max(certified_time) + max_gap);
        assert!(expiration <= latest_time.max(certified_time) + max_gap);
    }
}

#[tokio::test]
async fn test_wait_for_payload_requires_local_storage() {
    let txns = create_vec_signed_transactions(1);
    let signer = ValidatorSigner::random(None);
    let batch = Batch::new(
        BatchId::new_for_test(1),
        txns.clone(),
        1,
        50,
        signer.author(),
        0,
    );
    let digest = *batch.digest();
    let block = block_with_batch(batch.batch_info().clone(), &signer);
    let db_path = TempPath::new();
    let store = batch_store(&db_path, 1, 0, 0, &signer);
    let reader = batch_reader(
        store,
        1,
        &signer,
        BatchResponse::Batch(batch),
        &QuorumStoreConfig::default(),
    );
    let manager = payload_manager(reader.clone(), signer.author());
    let block_store = build_empty_tree_with_payload_manager(manager.clone());

    let error = block_store
        .wait_for_payload(&block, Duration::from_secs(1))
        .await
        .expect_err("voting requires a locally available batch");
    assert!(error.is::<FetchedPayloadUnavailable>());
    assert!(reader.get_batch_info(&digest).is_none());
    assert_eq!(
        manager.get_transactions(&block, None).await.unwrap().0,
        txns
    );
}

fn create_ledger_info_with_timestamp(
    timestamp: u64,
) -> (LedgerInfoWithSignatures, ValidatorVerifier) {
    const NUM_SIGNERS: u8 = 1;
    // Generate NUM_SIGNERS random signers.
    let validator_signers: Vec<ValidatorSigner> = (0..NUM_SIGNERS)
        .map(|i| ValidatorSigner::random([i; 32]))
        .collect();
    let block_info = BlockInfo::new(
        1,
        1,
        HashValue::random(),
        HashValue::random(),
        0,
        timestamp,
        None,
    );
    let ledger_info = LedgerInfo::new(block_info, HashValue::random());

    // Create a map from authors to public keys with equal voting power.
    let mut validator_infos = vec![];
    for validator in validator_signers.iter() {
        validator_infos.push(ValidatorConsensusInfo::new(
            validator.author(),
            validator.public_key(),
            1,
        ));
    }

    // Create a map from author to signatures.
    let mut partial_signature = PartialSignatures::empty();
    for validator in validator_signers.iter() {
        partial_signature.add_signature(validator.author(), validator.sign(&ledger_info).unwrap());
    }

    // Let's assume our verifier needs to satisfy all NUM_SIGNERS
    let validator_verifier =
        ValidatorVerifier::new_with_quorum_voting_power(validator_infos, NUM_SIGNERS as u128)
            .expect("Incorrect quorum size.");
    let aggregated_signature = validator_verifier
        .aggregate_signatures(partial_signature.signatures_iter())
        .unwrap();
    let ledger_info_with_signatures =
        LedgerInfoWithSignatures::new(ledger_info, aggregated_signature);

    (ledger_info_with_signatures, validator_verifier)
}

#[tokio::test]
async fn test_joined_fetch_uses_later_expiration() {
    let signer = ValidatorSigner::random(None);
    let txns = create_vec_signed_transactions(1);
    let earlier = Batch::new(
        BatchId::new_for_test(1),
        txns.clone(),
        1,
        40,
        signer.author(),
        0,
    );
    let later = Batch::new(
        BatchId::new_for_test(1),
        txns.clone(),
        1,
        60,
        signer.author(),
        0,
    );
    let later_info = later.batch_info().clone();
    let (ledger_info, verifier) = create_ledger_info_with_timestamp(50);
    let db_path = TempPath::new();
    let store = batch_store(&db_path, 1, 10, 2001, &signer);
    let reader = BatchReaderImpl::new(
        store,
        BatchRequester::new(
            1,
            signer.author(),
            1,
            2,
            100,
            100,
            MockBatchRequester {
                return_value: BatchResponse::Batch(later),
                initial_response: Arc::new(Mutex::new(Some(BatchResponse::NotFound(ledger_info)))),
            },
            verifier.into(),
        ),
        &QuorumStoreConfig::default(),
    );

    let earlier_fetch = reader.get_batch(earlier.batch_info().clone(), vec![signer.author()]);
    let later_fetch = reader.get_batch(later_info.clone(), vec![signer.author()]);
    assert!(earlier_fetch.ptr_eq(&later_fetch));
    let (earlier, later) = tokio::join!(earlier_fetch, later_fetch);
    assert_ok_eq!(earlier, txns);
    assert_ok_eq!(later, txns);
    assert_eq!(reader.get_batch_info(later_info.digest()), Some(later_info));
}

#[tokio::test]
async fn test_batch_request_not_exists_not_expired() {
    let retry_interval_ms = 1_000;
    let expiration = 10_000;

    // Batch has not expired yet
    let (ledger_info_with_signatures, validator_verifier) =
        create_ledger_info_with_timestamp(expiration - 1);

    let batch = Batch::new(
        BatchId::new_for_test(1),
        vec![],
        1,
        expiration,
        AccountAddress::random(),
        0,
    );
    let batch_response = BatchResponse::NotFound(ledger_info_with_signatures);
    let batch_requester = BatchRequester::new(
        1,
        AccountAddress::random(),
        1,
        2,
        retry_interval_ms,
        1_000,
        MockBatchRequester::new(batch_response),
        validator_verifier.into(),
    );

    let request_start = Instant::now();
    let (_subscriber_tx, subscriber_rx) = oneshot::channel();
    let result = batch_requester
        .request_batch(
            *batch.digest(),
            batch.expiration(),
            Arc::new(Mutex::new(btreeset![AccountAddress::random()])),
            subscriber_rx,
            |_| true,
        )
        .await;
    let request_duration = request_start.elapsed();
    assert_err!(result);
    // Retried at least once
    assert!(request_duration > Duration::from_millis(retry_interval_ms as u64));
}

#[tokio::test]
async fn test_batch_request_not_exists_expired() {
    let retry_interval_ms = 1_000;
    let expiration = 10_000;

    // Batch has expired according to the ledger info that will be returned
    let (ledger_info_with_signatures, validator_verifier) =
        create_ledger_info_with_timestamp(expiration + 1);

    let batch = Batch::new(
        BatchId::new_for_test(1),
        vec![],
        1,
        expiration,
        AccountAddress::random(),
        0,
    );
    let batch_response = BatchResponse::NotFound(ledger_info_with_signatures);
    let batch_requester = BatchRequester::new(
        1,
        AccountAddress::random(),
        1,
        2,
        retry_interval_ms,
        1_000,
        MockBatchRequester::new(batch_response),
        validator_verifier.into(),
    );

    let request_start = Instant::now();
    let (_subscriber_tx, subscriber_rx) = oneshot::channel();
    let result = batch_requester
        .request_batch(
            *batch.digest(),
            batch.expiration(),
            Arc::new(Mutex::new(btreeset![AccountAddress::random()])),
            subscriber_rx,
            |_| true,
        )
        .await;
    let request_duration = request_start.elapsed();
    assert_err!(result);
    // No retry because of short-circuiting of expired batch
    assert!(request_duration < Duration::from_millis(retry_interval_ms as u64));
}

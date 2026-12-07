// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

use crate::{
    network::QuorumStoreSender,
    quorum_store::{
        batch_requester::BatchRequester,
        batch_store::{BatchReader, BatchReaderImpl, BatchStore},
        quorum_store_db::QuorumStoreDB,
        types::{Batch, BatchRequest, BatchResponse, PersistedValue},
    },
    test_utils::create_vec_signed_transactions,
};
use aptos_consensus_types::{
    common::Author,
    proof_of_store::{
        BatchInfo, BatchInfoExt, BatchKind, ProofOfStore, SignedBatchInfo, TBatchInfo,
    },
};
use aptos_crypto::HashValue;
use aptos_infallible::Mutex;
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
}

impl MockBatchRequester {
    fn new(return_value: BatchResponse) -> Self {
        Self { return_value }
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
        Ok(self.return_value.clone())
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
            batch.batch_info(),
            Arc::new(Mutex::new(btreeset![AccountAddress::random()])),
            subscriber_rx,
        )
        .await;
    let expected: PersistedValue<BatchInfoExt> = PersistedValue::from(batch.clone()).into();
    assert_ok_eq!(result, expected);

    for (author, num_txns, num_bytes, expected_error) in [
        (
            validator_signer.author(),
            batch.num_txns(),
            batch.num_bytes(),
            "but the batch author is",
        ),
        (
            batch.author(),
            batch.num_txns() + 1,
            batch.num_bytes(),
            "but the batch has",
        ),
        (
            batch.author(),
            batch.num_txns(),
            batch.num_bytes() + 1,
            "but the batch has",
        ),
    ] {
        let proposal_info = BatchInfo::new(
            author,
            batch.batch_id(),
            batch.epoch(),
            batch.expiration(),
            *batch.digest(),
            num_txns,
            num_bytes,
            batch.gas_bucket_start(),
        );
        let (_subscriber_tx, subscriber_rx) = oneshot::channel();
        let error = batch_requester
            .request_batch(
                &proposal_info,
                Arc::new(Mutex::new(btreeset![AccountAddress::random()])),
                subscriber_rx,
            )
            .await
            .expect_err("batch metadata must match the proposal");
        assert!(error.to_string().contains(expected_error));
    }
}

#[tokio::test]
async fn test_fetched_batch_preserves_metadata_for_relay() {
    let batch = Batch::new_v2(
        BatchId::new_for_test(1),
        create_vec_signed_transactions(1),
        10,
        50,
        AccountAddress::random(),
        0,
        BatchKind::Normal,
    );
    let digest = *batch.digest();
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
    let store = BatchStore::new(
        10,
        false,
        10,
        Arc::new(QuorumStoreDB::new(&db_path)),
        0,
        2001,
        2001,
        signer.clone(),
        0,
    );
    let reader = BatchReaderImpl::new(
        store.clone(),
        BatchRequester::new(
            10,
            signer.author(),
            1,
            2,
            100,
            100,
            MockBatchRequester::new(BatchResponse::BatchV2(batch)),
            ValidatorVerifier::new_single(signer.author(), signer.public_key()).into(),
        ),
    );

    let responder = AccountAddress::random();
    let valid_fetch = reader.get_batch(proposal, vec![responder]);
    let invalid_fetch = reader.get_batch(mismatched_proposal, vec![responder]);
    let (valid, invalid) = tokio::join!(valid_fetch, invalid_fetch);
    valid.unwrap();
    let error = invalid.expect_err("a shared fetch must validate each proposal's metadata");
    assert!(error.to_string().contains("but the batch has"));
    let stored: Batch<BatchInfoExt> = store
        .get_batch_from_local(&digest)
        .unwrap()
        .try_into()
        .unwrap();
    stored.verify_with_digest(digest).unwrap();
    assert!(stored.is_v2());
    assert_eq!(stored.expiration(), proposal_expiration);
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
            batch.batch_info(),
            Arc::new(Mutex::new(btreeset![AccountAddress::random()])),
            subscriber_rx,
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
            batch.batch_info(),
            Arc::new(Mutex::new(btreeset![AccountAddress::random()])),
            subscriber_rx,
        )
        .await;
    let request_duration = request_start.elapsed();
    assert_err!(result);
    // No retry because of short-circuiting of expired batch
    assert!(request_duration < Duration::from_millis(retry_interval_ms as u64));
}

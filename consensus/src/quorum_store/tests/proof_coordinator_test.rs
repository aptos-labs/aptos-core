// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

use crate::{
    network_interface::ConsensusMsg,
    quorum_store::{
        batch_store::BatchReader,
        proof_coordinator::{ProofCoordinator, ProofCoordinatorCommand},
        types::Batch,
    },
    test_utils::{create_vec_signed_transactions, mock_quorum_store_sender::MockQuorumStoreSender},
};
use aptos_consensus_types::proof_of_store::{BatchInfo, SignedBatchInfo, SignedBatchInfoMsg};
use aptos_crypto::HashValue;
use aptos_executor_types::ExecutorResult;
use aptos_types::{
    quorum_store::BatchId, transaction::SignedTransaction, validator_signer::ValidatorSigner,
    validator_verifier::random_validator_verifier, PeerId,
};
use futures::future::Shared;
use mini_moka::sync::Cache;
use std::{
    future::Future,
    pin::Pin,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::mpsc::channel;

pub struct MockBatchReader {
    peer: PeerId,
}

impl BatchReader for MockBatchReader {
    fn exists(&self, _digest: &HashValue) -> Option<PeerId> {
        Some(self.peer)
    }

    fn get_batch(
        &self,
        _batch_info: BatchInfo,
        _signers: Vec<PeerId>,
    ) -> Shared<Pin<Box<dyn Future<Output = ExecutorResult<Vec<SignedTransaction>>> + Send>>> {
        unimplemented!()
    }

    fn update_certified_timestamp(&self, _certified_time: u64) {
        unimplemented!()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn test_proof_coordinator_basic() {
    aptos_logger::Logger::init_for_testing();
    let (signers, verifier) = random_validator_verifier(4, None, true);
    let (tx, _rx) = channel(100);
    let proof_cache = Cache::builder().build();
    let proof_coordinator = ProofCoordinator::new(
        100,
        signers[0].author(),
        Arc::new(MockBatchReader {
            peer: signers[0].author(),
        }),
        tx,
        proof_cache.clone(),
        true,
        10,
    );
    let (proof_coordinator_tx, proof_coordinator_rx) = channel(100);
    let (tx, mut rx) = channel(100);
    let network_sender = MockQuorumStoreSender::new(tx);
    let verifier = Arc::new(verifier);
    tokio::spawn(proof_coordinator.start(proof_coordinator_rx, network_sender, verifier.clone()));

    let batch_author = signers[0].author();
    let batch_id = BatchId::new_for_test(1);
    let payload = create_vec_signed_transactions(100);
    let batch = Batch::new(batch_id, payload, 1, 20, batch_author, 0);
    let digest = batch.digest();

    for signer in &signers {
        let signed_batch_info = SignedBatchInfo::new(batch.batch_info().clone(), signer)
            .unwrap()
            .into();
        assert!(proof_coordinator_tx
            .send(ProofCoordinatorCommand::AppendSignature(
                signer.author(),
                SignedBatchInfoMsg::new(vec![signed_batch_info])
            ))
            .await
            .is_ok());
    }

    let proof_msg = match rx.recv().await.expect("channel dropped") {
        (ConsensusMsg::ProofOfStoreMsg(proof_msg), _) => *proof_msg,
        msg => panic!("Expected LocalProof but received: {:?}", msg),
    };
    // check normal path
    assert!(proof_msg.verify(100, &verifier, &proof_cache).is_ok());
    let proofs = proof_msg.take();
    assert_eq!(proofs[0].digest(), digest);
}

// This is testing the bad path where some of the signatures in signed batch infos are bad.
#[tokio::test(flavor = "multi_thread")]
async fn test_proof_coordinator_with_unverified_signatures() {
    aptos_logger::Logger::init_for_testing();
    let (signers, verifier) = random_validator_verifier(10, Some(4), true);
    let verifier = Arc::new(verifier);
    let (tx, _rx) = channel(100);
    let proof_cache = Cache::builder().build();
    let proof_coordinator = ProofCoordinator::new(
        100,
        signers[0].author(),
        Arc::new(MockBatchReader {
            peer: signers[0].author(),
        }),
        tx,
        proof_cache.clone(),
        true,
        10,
    );
    let (proof_coordinator_tx, proof_coordinator_rx) = channel(100);
    let (tx, mut rx) = channel(100);
    let network_sender = MockQuorumStoreSender::new(tx);
    tokio::spawn(proof_coordinator.start(proof_coordinator_rx, network_sender, verifier.clone()));

    let batch_author = signers[0].author();
    for batch_index in 1..10 {
        let batch_id = BatchId::new_for_test(batch_index);
        let payload = create_vec_signed_transactions(100);
        let batch = Batch::new(batch_id, payload, 1, 20, batch_author, 0);
        let digest = batch.digest();

        for (signer_index, signer) in signers.iter().enumerate() {
            if signer_index > 2 {
                let signed_batch_info = SignedBatchInfo::new(batch.batch_info().clone(), signer)
                    .expect("Failed to create SignedBatchInfo")
                    .into();
                assert!(proof_coordinator_tx
                    .send(ProofCoordinatorCommand::AppendSignature(
                        signer.author(),
                        SignedBatchInfoMsg::new(vec![signed_batch_info]),
                    ))
                    .await
                    .is_ok())
            } else {
                let signed_batch_info =
                    SignedBatchInfo::dummy(batch.batch_info().clone().into(), signer.author());
                assert!(proof_coordinator_tx
                    .send(ProofCoordinatorCommand::AppendSignature(
                        signer.author(),
                        SignedBatchInfoMsg::new(vec![signed_batch_info]),
                    ))
                    .await
                    .is_ok());
            }
        }

        let proof_msg = match rx.recv().await.expect("channel dropped") {
            (ConsensusMsg::ProofOfStoreMsg(proof_msg), _) => *proof_msg,
            msg => panic!("Expected LocalProof but received: {:?}", msg),
        };

        let proofs = proof_msg.take();
        assert_eq!(proofs[0].digest(), digest);
        assert_eq!(verifier.pessimistic_verify_set().len(), 3);
    }
}

// With a broadcast delay, the author broadcasts only the proofs of batches that have not
// committed when the delay ends.
#[tokio::test(flavor = "multi_thread")]
async fn test_proof_coordinator_delays_and_drops_proofs() {
    aptos_logger::Logger::init_for_testing();
    let (signers, verifier) = random_validator_verifier(4, None, true);
    let (tx, _rx) = channel(100);
    let proof_cache = Cache::builder().build();
    let delay = Duration::from_millis(1000);
    let proof_coordinator = ProofCoordinator::new(
        10_000,
        signers[0].author(),
        Arc::new(MockBatchReader {
            peer: signers[0].author(),
        }),
        tx,
        proof_cache.clone(),
        true,
        10,
    )
    .with_proof_broadcast_delay(delay);
    let (proof_coordinator_tx, proof_coordinator_rx) = channel(100);
    let (tx, mut rx) = channel(100);
    let network_sender = MockQuorumStoreSender::new(tx);
    let verifier = Arc::new(verifier);
    tokio::spawn(proof_coordinator.start(proof_coordinator_rx, network_sender, verifier.clone()));

    let batch_author = signers[0].author();
    let new_batch = |id| {
        Batch::new(
            BatchId::new_for_test(id),
            create_vec_signed_transactions(10),
            1,
            20,
            batch_author,
            0,
        )
    };
    // The first batch commits after its proof is complete, the second batch commits before
    // its proof is complete, and the third batch does not commit.
    let committed_late = new_batch(1);
    let committed_early = new_batch(2);
    let pending = new_batch(3);
    let commit = |batch: &Batch<BatchInfo>| {
        ProofCoordinatorCommand::CommitNotification(vec![batch.batch_info().clone().into()])
    };
    let signatures = |batch: &Batch<BatchInfo>, signers: &[ValidatorSigner]| {
        signers
            .iter()
            .map(|signer| {
                let signed_batch_info = SignedBatchInfo::new(batch.batch_info().clone(), signer)
                    .unwrap()
                    .into();
                ProofCoordinatorCommand::AppendSignature(
                    signer.author(),
                    SignedBatchInfoMsg::new(vec![signed_batch_info]),
                )
            })
            .collect::<Vec<_>>()
    };

    let start = Instant::now();
    let mut commands = signatures(&committed_late, &signers);
    commands.push(commit(&committed_late));
    commands.extend(signatures(&committed_early, &signers[..1]));
    commands.push(commit(&committed_early));
    commands.extend(signatures(&committed_early, &signers[1..]));
    commands.extend(signatures(&pending, &signers));
    for command in commands {
        assert!(proof_coordinator_tx.send(command).await.is_ok());
    }

    let proof_msg = match rx.recv().await.expect("channel dropped") {
        (ConsensusMsg::ProofOfStoreMsg(proof_msg), _) => *proof_msg,
        msg => panic!("Expected a proof but received: {:?}", msg),
    };
    assert!(start.elapsed() >= delay);
    assert!(proof_msg.verify(100, &verifier, &proof_cache).is_ok());
    let proofs = proof_msg.take();
    assert_eq!(proofs.len(), 1);
    assert_eq!(proofs[0].digest(), pending.digest());

    // The proofs of the committed batches never go out.
    assert!(tokio::time::timeout(Duration::from_millis(500), rx.recv())
        .await
        .is_err());
}

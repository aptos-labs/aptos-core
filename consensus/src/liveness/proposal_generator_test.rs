// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

use crate::{
    block_storage::BlockReader,
    liveness::{
        proposal_generator::{
            ChainHealthBackoffConfig, PipelineBackpressureConfig, ProposalGenerator,
        },
        proposal_status_tracker::TOptQSPullParamsProvider,
        rotating_proposer_election::RotatingProposer,
        unequivocal_proposer_election::UnequivocalProposerElection,
    },
    test_utils::{build_default_empty_tree, MockPayloadManager, TreeInserter},
    util::mock_time_service::SimulatedTimeService,
};
use aptos_consensus_types::{
    block::{block_test_utils::certificate_for_genesis, Block},
    common::Author,
    payload_pull_params::OptQSPayloadPullParams,
    utils::PayloadTxnsSize,
};
use aptos_types::{on_chain_config::ValidatorTxnConfig, validator_signer::ValidatorSigner};
use std::{sync::Arc, time::Duration};

const MAX_BLOCK_GAS_LIMIT: u64 = 30_000;

struct MockOptQSPayloadProvider {}

impl TOptQSPullParamsProvider for MockOptQSPayloadProvider {
    fn get_params(&self) -> Option<OptQSPayloadPullParams> {
        None
    }
}

#[tokio::test]
async fn test_proposal_generation_empty_tree() {
    let signer = ValidatorSigner::random(None);
    let block_store = build_default_empty_tree();
    let proposal_generator = ProposalGenerator::new(
        signer.author(),
        block_store.clone(),
        Arc::new(MockPayloadManager::new(None)),
        Arc::new(SimulatedTimeService::new()),
        Duration::ZERO,
        PayloadTxnsSize::new(1, 10),
        1,
        PayloadTxnsSize::new(1, 10),
        10,
        1,
        Some(MAX_BLOCK_GAS_LIMIT),
        PipelineBackpressureConfig::new_no_backoff(),
        ChainHealthBackoffConfig::new_no_backoff(),
        false,
        ValidatorTxnConfig::default_disabled(),
        Arc::new(MockOptQSPayloadProvider {}),
    );
    let proposer_election = Arc::new(UnequivocalProposerElection::new(Arc::new(
        RotatingProposer::new(vec![signer.author()], 1),
    )));
    let genesis = block_store.ordered_root();

    // Generate proposals for an empty tree.
    let proposal_data = proposal_generator
        .generate_proposal(1, proposer_election.clone())
        .await
        .unwrap();
    let proposal = Block::new_proposal_from_block_data(proposal_data, &signer).unwrap();
    assert_eq!(proposal.parent_id(), genesis.id());
    assert_eq!(proposal.round(), 1);
    assert_eq!(proposal.quorum_cert().certified_block().id(), genesis.id());
    assert_eq!(proposal.block_data().failed_authors().unwrap().len(), 0);

    // Duplicate proposals on the same round are not allowed
    let proposal_err = proposal_generator
        .generate_proposal(1, proposer_election.clone())
        .await
        .err();
    assert!(proposal_err.is_some());
}

#[tokio::test]
async fn test_proposal_generation_parent() {
    let mut inserter = TreeInserter::default();
    let block_store = inserter.block_store();
    let proposal_generator = ProposalGenerator::new(
        inserter.signer().author(),
        block_store.clone(),
        Arc::new(MockPayloadManager::new(None)),
        Arc::new(SimulatedTimeService::new()),
        Duration::ZERO,
        PayloadTxnsSize::new(1, 1000),
        1,
        PayloadTxnsSize::new(1, 500),
        10,
        1,
        Some(MAX_BLOCK_GAS_LIMIT),
        PipelineBackpressureConfig::new_no_backoff(),
        ChainHealthBackoffConfig::new_no_backoff(),
        false,
        ValidatorTxnConfig::default_disabled(),
        Arc::new(MockOptQSPayloadProvider {}),
    );
    let proposer_election = Arc::new(UnequivocalProposerElection::new(Arc::new(
        RotatingProposer::new(vec![inserter.signer().author()], 1),
    )));
    let genesis = block_store.ordered_root();
    let a1 = inserter
        .insert_block_with_qc(certificate_for_genesis(), &genesis, 1)
        .await;
    let b1 = inserter
        .insert_block_with_qc(certificate_for_genesis(), &genesis, 2)
        .await;

    let original_res = proposal_generator
        .generate_proposal(10, proposer_election.clone())
        .await
        .unwrap();
    // With no certifications the parent is genesis
    // generate proposals for an empty tree.
    assert_eq!(original_res.parent_id(), genesis.id());
    // test that we have authors for the skipped rounds (1, 2, .. 9)
    assert_eq!(original_res.failed_authors().unwrap().len(), 9);
    assert_eq!(original_res.failed_authors().unwrap().first().unwrap().0, 1);
    assert_eq!(original_res.failed_authors().unwrap().last().unwrap().0, 9);

    // Once a1 is certified, it should be the one to choose from
    inserter.insert_qc_for_block(a1.as_ref(), None);
    let a1_child_res = proposal_generator
        .generate_proposal(11, proposer_election.clone())
        .await
        .unwrap();
    assert_eq!(a1_child_res.parent_id(), a1.id());
    assert_eq!(a1_child_res.round(), 11);
    assert_eq!(a1_child_res.quorum_cert().certified_block().id(), a1.id());

    // test that we have authors for the skipped rounds (2, 3, .. 10)
    assert_eq!(a1_child_res.failed_authors().unwrap().len(), 9);
    assert_eq!(a1_child_res.failed_authors().unwrap().first().unwrap().0, 2);
    assert_eq!(a1_child_res.failed_authors().unwrap().last().unwrap().0, 10);

    // Once b1 is certified, it should be the one to choose from
    inserter.insert_qc_for_block(b1.as_ref(), None);
    let b1_child_res = proposal_generator
        .generate_proposal(15, proposer_election.clone())
        .await
        .unwrap();
    assert_eq!(b1_child_res.parent_id(), b1.id());
    assert_eq!(b1_child_res.round(), 15);
    assert_eq!(b1_child_res.quorum_cert().certified_block().id(), b1.id());

    // test that we have authors for the skipped rounds (5,  .. 14), as the limit of 10 has been reached
    assert_eq!(b1_child_res.failed_authors().unwrap().len(), 10);
    assert_eq!(b1_child_res.failed_authors().unwrap().first().unwrap().0, 5);
    assert_eq!(b1_child_res.failed_authors().unwrap().last().unwrap().0, 14);
}

#[tokio::test]
async fn test_old_proposal_generation() {
    let mut inserter = TreeInserter::default();
    let block_store = inserter.block_store();
    let proposal_generator = ProposalGenerator::new(
        inserter.signer().author(),
        block_store.clone(),
        Arc::new(MockPayloadManager::new(None)),
        Arc::new(SimulatedTimeService::new()),
        Duration::ZERO,
        PayloadTxnsSize::new(1, 1000),
        1,
        PayloadTxnsSize::new(1, 500),
        10,
        1,
        Some(MAX_BLOCK_GAS_LIMIT),
        PipelineBackpressureConfig::new_no_backoff(),
        ChainHealthBackoffConfig::new_no_backoff(),
        false,
        ValidatorTxnConfig::default_disabled(),
        Arc::new(MockOptQSPayloadProvider {}),
    );
    let proposer_election = Arc::new(UnequivocalProposerElection::new(Arc::new(
        RotatingProposer::new(vec![inserter.signer().author()], 1),
    )));
    let genesis = block_store.ordered_root();
    let a1 = inserter
        .insert_block_with_qc(certificate_for_genesis(), &genesis, 1)
        .await;
    inserter.insert_qc_for_block(a1.as_ref(), None);

    let proposal_err = proposal_generator
        .generate_proposal(1, proposer_election.clone())
        .await
        .err();
    assert!(proposal_err.is_some());
}

#[tokio::test]
async fn test_correct_failed_authors() {
    let inserter = TreeInserter::default();
    let author = inserter.signer().author();
    let peer1 = Author::random();
    let peer2 = Author::random();
    let block_store = inserter.block_store();
    let proposal_generator = ProposalGenerator::new(
        author,
        block_store.clone(),
        Arc::new(MockPayloadManager::new(None)),
        Arc::new(SimulatedTimeService::new()),
        Duration::ZERO,
        PayloadTxnsSize::new(1, 1000),
        1,
        PayloadTxnsSize::new(1, 500),
        10,
        1,
        Some(MAX_BLOCK_GAS_LIMIT),
        PipelineBackpressureConfig::new_no_backoff(),
        ChainHealthBackoffConfig::new_no_backoff(),
        false,
        ValidatorTxnConfig::default_disabled(),
        Arc::new(MockOptQSPayloadProvider {}),
    );
    let proposer_election = Arc::new(UnequivocalProposerElection::new(Arc::new(
        RotatingProposer::new(vec![author, peer1, peer2], 1),
    )));
    let genesis = block_store.ordered_root();

    let result = proposal_generator
        .generate_proposal(6, proposer_election.clone())
        .await
        .unwrap();
    // With no certifications the parent is genesis
    // generate proposals for an empty tree.
    assert_eq!(result.parent_id(), genesis.id());
    // test that we have authors for the skipped rounds (1, 2, .. 5)
    assert_eq!(result.failed_authors().unwrap().len(), 5);
    assert_eq!(result.failed_authors().unwrap()[0], (1, peer1));
    assert_eq!(result.failed_authors().unwrap()[1], (2, peer2));
    assert_eq!(result.failed_authors().unwrap()[2], (3, author));
    assert_eq!(result.failed_authors().unwrap()[3], (4, peer1));
    assert_eq!(result.failed_authors().unwrap()[4], (5, peer2));
}

#[cfg(feature = "simple-it")]
#[tokio::test]
async fn simple_it_private_child_does_not_consume_the_fallback_proposal() {
    use crate::util::time_service::TimeService;
    use aptos_consensus_types::block::block_test_utils::placeholder_certificate_for_block;

    let signer = ValidatorSigner::random(None);
    let store = build_default_empty_tree();
    let clock = Arc::new(SimulatedTimeService::new());
    let generator = ProposalGenerator::new(
        signer.author(),
        store.clone(),
        Arc::new(MockPayloadManager::new(None)),
        clock.clone(),
        Duration::ZERO,
        PayloadTxnsSize::new(100, 100_000),
        100,
        PayloadTxnsSize::new(1, 10),
        10,
        1,
        Some(MAX_BLOCK_GAS_LIMIT),
        PipelineBackpressureConfig::new_no_backoff(),
        ChainHealthBackoffConfig::new_no_backoff(),
        false,
        ValidatorTxnConfig::default_disabled(),
        Arc::new(MockOptQSPayloadProvider {}),
    );
    let election = Arc::new(RotatingProposer::new(vec![signer.author()], 1));
    clock.sleep(Duration::from_secs(1)).await;
    let parent = Block::for_reliable_broadcast(
        generator
            .generate_proposal(1, election.clone())
            .await
            .unwrap(),
    );
    assert!(store.get_block(parent.id()).is_none());
    let descriptor = placeholder_certificate_for_block(
        std::slice::from_ref(&signer),
        parent.id(),
        1,
        parent.parent_id(),
        0,
    );
    assert!(generator
        .prepare_simple_it_child(&parent, certificate_for_genesis(), election.clone())
        .await
        .is_err());
    assert!(generator
        .prepare_simple_it_child(&parent, descriptor.clone(), election.clone())
        .await
        .is_err());
    clock.sleep(Duration::from_secs(1)).await;
    let draft = generator
        .prepare_simple_it_child(&parent, descriptor, election.clone())
        .await
        .unwrap();
    assert_eq!(draft.round(), 2);
    assert_eq!(draft.parent_id(), parent.id());
    assert!(draft.failed_authors().unwrap().is_empty());
    assert!(store.get_block(parent.id()).is_none());
    assert!(generator.can_propose_in_round(2));
    let fallback = generator
        .generate_proposal(2, election.clone())
        .await
        .unwrap();
    assert_eq!(fallback.parent_id(), store.ordered_root().id());
    assert_eq!(fallback.failed_authors().unwrap(), &vec![(
        1,
        signer.author()
    )]);
    assert!(generator.generate_proposal(2, election).await.is_err());
}

// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

use crate::{
    consensus::helpers::generate_traffic_and_assert_committed, smoke_test_environment::SwarmBuilder,
};
use aptos_forge::{NodeExt, SwarmExt};
use std::{collections::HashMap, sync::Arc, time::Duration};

async fn pq_checkpoint_events(
    swarm: &aptos_forge::LocalSwarm,
    peer_id: aptos_types::PeerId,
    event: &str,
) -> i64 {
    swarm
        .validator(peer_id)
        .unwrap()
        .get_metric_with_fields_i64(
            "aptos_consensus_pq_checkpoint_events",
            HashMap::from([("event".to_string(), event.to_string())]),
        )
        .await
        .unwrap()
        .unwrap_or(0)
}

/// With post-quantum checkpoints every second, every validator signs checkpoints and
/// forms certificates, and no checkpoint signature is invalid.
#[tokio::test]
async fn test_pq_checkpoints_form_certificates() {
    let mut swarm = SwarmBuilder::new_local(4)
        .with_init_config(Arc::new(|_, config, _| {
            config.consensus.pq_checkpoint_interval_ms = 1_000;
        }))
        .with_aptos()
        .build()
        .await;
    let validator_peer_ids = swarm.validators().map(|v| v.peer_id()).collect::<Vec<_>>();
    swarm
        .wait_for_all_nodes_to_catchup(Duration::from_secs(60))
        .await
        .unwrap();

    generate_traffic_and_assert_committed(&mut swarm, &validator_peer_ids, Duration::from_secs(20))
        .await;

    for peer_id in validator_peer_ids {
        let signed = pq_checkpoint_events(&swarm, peer_id, "signed").await;
        let certified = pq_checkpoint_events(&swarm, peer_id, "certified").await;
        let invalid = pq_checkpoint_events(&swarm, peer_id, "vote_invalid").await;
        assert!(
            signed >= 5,
            "validator {peer_id} signed {signed} checkpoints"
        );
        assert!(
            certified >= 5,
            "validator {peer_id} formed {certified} certificates"
        );
        assert_eq!(invalid, 0, "validator {peer_id} got invalid signatures");
    }
}

/// Requires a local validator binary built with failpoints,simple-it,smoke-test.
#[tokio::test]
#[ignore = "requires the Forge Simple-IT validator image"]
async fn simple_it_recovers_missing_validator() {
    use aptos_types::on_chain_config::{OnChainChunkyDKGConfig, OnChainRandomnessConfig};
    let mut swarm = SwarmBuilder::new_local(4)
        .with_init_config(Arc::new(|_, config, _| {
            config.api.failpoints_enabled = true;
            config.consensus.simple_it_checkpoint_blocks = Some(8);
            config.consensus.enable_optimistic_proposal_tx = false;
            config.consensus.quorum_store.enable_opt_quorum_store = false;
            config.consensus.round_initial_timeout_ms = 500;
        }))
        .with_init_genesis_config(Arc::new(|config| {
            config.epoch_duration_secs = 3600;
            config.randomness_config_override = Some(OnChainRandomnessConfig::default_disabled());
            config.chunky_dkg_config_override = Some(OnChainChunkyDKGConfig::default_disabled());
        }))
        .with_aptos()
        .build()
        .await;
    let peers = swarm.validators().map(|v| v.peer_id()).collect::<Vec<_>>();
    swarm
        .wait_for_all_nodes_to_catchup(Duration::from_secs(60))
        .await
        .unwrap();
    let client = swarm.validator(peers[3]).unwrap().rest_client();
    let failure = "consensus::process::any".to_string();
    let before = client
        .get_ledger_information()
        .await
        .unwrap()
        .into_inner()
        .version;
    client
        .set_failpoint(failure.clone(), "return".to_string())
        .await
        .unwrap();
    generate_traffic_and_assert_committed(&mut swarm, &peers[..3], Duration::from_secs(12)).await;
    let target = swarm
        .validator(peers[0])
        .unwrap()
        .rest_client()
        .get_ledger_information()
        .await
        .unwrap()
        .into_inner()
        .version;
    assert!(target > before);
    client
        .set_failpoint(failure, "off".to_string())
        .await
        .unwrap();
    swarm
        .wait_for_all_nodes_to_catchup(Duration::from_secs(90))
        .await
        .unwrap();
    let after = client
        .get_ledger_information()
        .await
        .unwrap()
        .into_inner()
        .version;
    println!("SimpleIT fault recovery: before={before}, target={target}, after={after}");
    assert!(after >= target);
    let mut certified = 0;
    for peer in peers {
        let ordered = pq_checkpoint_events(&swarm, peer, "ordered").await;
        let signed = pq_checkpoint_events(&swarm, peer, "signed").await;
        let count = pq_checkpoint_events(&swarm, peer, "certified").await;
        let recovered = pq_checkpoint_events(&swarm, peer, "recovered").await;
        println!("SimpleIT validator {peer} ordered={ordered} signed={signed} certified={count} recovered={recovered}");
        assert!(ordered > 0);
        assert_eq!(pq_checkpoint_events(&swarm, peer, "vote_invalid").await, 0);
        certified += count;
    }
    assert!(certified > 0);
}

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

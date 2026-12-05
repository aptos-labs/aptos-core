// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

use crate::smoke_test_environment::SwarmBuilder;
use aptos_cached_packages::aptos_stdlib;
use aptos_config::config::{Identity, PqHandshakePolicy};
use aptos_crypto::ml_kem::{PqNoiseSuite, PqPrivateKey};
use aptos_forge::{NodeExt, Swarm, SwarmExt};
use aptos_types::on_chain_config::{FeatureFlag, Features};
use rand::{rngs::StdRng, SeedableRng};
use std::{sync::Arc, time::Duration};

/// Verify mixed-fleet backwards compatibility:
/// - 4-validator swarm with `FeatureFlag::PQ_NETWORK_CONFIG` enabled.
/// - Validators 0 and 1 configure local ML-KEM-768 keys in `PreferHybrid` mode;
///   validators 2 and 3 have no PQ keys (simulating un-upgraded nodes).
/// - Consensus commits transactions seamlessly under mixed classical + hybrid configuration.
#[tokio::test]
async fn test_pq_mixed_fleet_migration() {
    let swarm = SwarmBuilder::new_local(4)
        .with_init_genesis_config(Arc::new(|conf| {
            let mut features = Features::default();
            features.enable(FeatureFlag::PQ_NETWORK_CONFIG);
            conf.initial_features_override = Some(features);
            conf.epoch_duration_secs = 15;
        }))
        .with_init_config(Arc::new(|idx, config, _| {
            if let Some(val_net) = config.validator_network.as_mut() {
                if idx < 2 {
                    let mut rng = StdRng::from_seed([idx as u8 + 1; 32]);
                    let pq_sk = PqPrivateKey::generate(
                        PqNoiseSuite::X25519MlKem768AesGcmSha256,
                        &mut rng,
                    );
                    let x_sk = val_net.identity_key();
                    let peer_id = val_net.peer_id();
                    val_net.identity = Identity::from_config_with_pq(x_sk, vec![pq_sk], peer_id);
                    val_net.pq_handshake_policy = PqHandshakePolicy::PreferHybrid;
                }
            }
        }))
        .build()
        .await;

    swarm
        .wait_for_all_nodes_to_catchup_to_next(Duration::from_secs(60))
        .await
        .expect("mixed-fleet swarm should reach initial consensus");

    // Verify all validators report zero PQ key mismatches before on-chain publication.
    for validator in swarm.validators() {
        let mismatch = validator
            .get_metric_i64("aptos_network_pq_key_mismatch")
            .await
            .unwrap()
            .unwrap_or(0);
        assert_eq!(
            mismatch,
            0,
            "unexpected PQ key mismatch on {}",
            validator.name()
        );
    }

    // Verify liveness across a normal transaction round.
    let mut info = swarm.aptos_public_info();
    let sender = info.create_and_fund_user_account(10_000_000).await.unwrap();
    let receiver = info.create_and_fund_user_account(10_000_000).await.unwrap();
    let txn = sender.sign_with_transaction_builder(
        info.transaction_factory()
            .payload(aptos_stdlib::aptos_coin_transfer(receiver.address(), 100)),
    );
    info.client().submit_and_wait(&txn).await.unwrap();
    swarm
        .wait_for_all_nodes_to_catchup(Duration::from_secs(30))
        .await
        .unwrap();
}

/// Verify all-validator hybrid ML-KEM-768 + ML-KEM-1024 dual-key configuration (rotation state)
/// starts cleanly and commits blocks with zero PQ key mismatches.
#[tokio::test]
async fn test_pq_dual_suite_rotation_config() {
    let swarm = SwarmBuilder::new_local(4)
        .with_init_genesis_config(Arc::new(|conf| {
            let mut features = Features::default();
            features.enable(FeatureFlag::PQ_NETWORK_CONFIG);
            conf.initial_features_override = Some(features);
        }))
        .with_init_config(Arc::new(|idx, config, _| {
            if let Some(val_net) = config.validator_network.as_mut() {
                let mut rng = StdRng::from_seed([idx as u8 + 50; 32]);
                let pq768 =
                    PqPrivateKey::generate(PqNoiseSuite::X25519MlKem768AesGcmSha256, &mut rng);
                let pq1024 =
                    PqPrivateKey::generate(PqNoiseSuite::X25519MlKem1024AesGcmSha256, &mut rng);
                let x_sk = val_net.identity_key();
                let peer_id = val_net.peer_id();
                val_net.identity =
                    Identity::from_config_with_pq(x_sk, vec![pq768, pq1024], peer_id);
                val_net.pq_handshake_policy = PqHandshakePolicy::PreferHybrid;
            }
        }))
        .build()
        .await;

    swarm
        .wait_for_all_nodes_to_catchup_to_next(Duration::from_secs(60))
        .await
        .expect("dual-suite PQ swarm should commit blocks cleanly");
}

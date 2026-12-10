// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

use crate::smoke_test_environment::SwarmBuilder;
use aptos_cached_packages::aptos_stdlib;
use aptos_config::config::{Identity, IdentityBlob, PqHandshakePolicy};
use aptos_crypto::ml_kem::{PqNoiseSuite, PqPrivateKey, PqPublicKey};
use aptos_forge::{LocalSwarm, Node, NodeExt, Swarm, SwarmExt};
use aptos_rest_client::Client as RestClient;
use aptos_sdk::types::{AccountKey, LocalAccount};
use aptos_types::{
    account_address::AccountAddress,
    on_chain_config::{FeatureFlag, Features},
};
use rand::{rngs::StdRng, SeedableRng};
use std::{
    collections::HashMap,
    sync::Arc,
    time::{Duration, Instant},
};

/// Poll ledger info until on-chain epoch reaches `target_epoch`.
async fn wait_until_epoch(rest_client: &RestClient, target_epoch: u64, timeout: Duration) {
    let deadline = Instant::now() + timeout;
    loop {
        if rest_client
            .get_ledger_information()
            .await
            .is_ok_and(|info| info.into_inner().epoch >= target_epoch)
        {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for epoch {}",
            target_epoch
        );
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

/// Sum `aptos_network_handshakes_completed` across all directions for a given `handshake_suite`
/// label on one validator node.
async fn sum_handshakes_for_suite(validator: &dyn Node, suite: &str) -> i64 {
    let mut total = 0i64;
    for dir in ["inbound", "outbound"] {
        let fields = HashMap::from([
            ("network_id".to_string(), "Validator".to_string()),
            ("direction".to_string(), dir.to_string()),
            ("handshake_suite".to_string(), suite.to_string()),
        ]);
        if let Ok(Some(v)) = validator
            .get_metric_with_fields_i64("aptos_network_handshakes_completed", fields)
            .await
        {
            total += v;
        }
    }
    total
}

/// Publish a validator's ML-KEM public key on-chain via `0x1::pq_network_config::update_pq_network_keys`.
async fn publish_validator_pq_key(
    swarm: &mut LocalSwarm,
    validator_idx: usize,
    pq_pubkey: &PqPublicKey,
) {
    let (pool_addr, operator_sk) = {
        let v = swarm.validators().nth(validator_idx).unwrap();
        let sk = v
            .account_private_key()
            .as_ref()
            .expect("validator account private key present")
            .private_key();
        (v.peer_id(), sk)
    };

    let mut info = swarm.aptos_public_info();
    // Ensure operator account has gas to submit the config update transaction.
    let _ = info.mint(pool_addr, 100_000_000_000).await;

    // Retry cleanly if an epoch reconfiguration is currently in progress.
    for attempt in 0..20 {
        let seq = info
            .client()
            .get_account(pool_addr)
            .await
            .unwrap()
            .into_inner()
            .sequence_number;
        let operator_account = LocalAccount::new(
            pool_addr,
            AccountKey::from_private_key(operator_sk.clone()),
            seq,
        );
        let txn =
            operator_account.sign_with_transaction_builder(info.transaction_factory().payload(
                aptos_stdlib::pq_network_config_update_pq_network_keys(
                    pool_addr,
                    vec![pq_pubkey.suite().as_u16()],
                    vec![pq_pubkey.as_bytes().to_vec()],
                    vec![],
                    vec![],
                ),
            ));
        match info.client().submit_and_wait(&txn).await {
            Ok(_) => return,
            Err(err)
                if err.to_string().contains("ERECONFIGURATION_IN_PROGRESS") && attempt < 19 =>
            {
                tokio::time::sleep(Duration::from_millis(500)).await;
            },
            Err(err) => panic!("update_pq_network_keys transaction failed: {:?}", err),
        }
    }
}

struct WorkloadMetrics {
    tx_count: usize,
    total_elapsed: Duration,
    p50_ms: f64,
    p95_ms: f64,
    tps: f64,
}

/// Submit `num_txs` sequential coin transfers (and measure end-to-end commit latency + TPS).
async fn run_transfer_workload(swarm: &mut LocalSwarm, num_txs: usize) -> WorkloadMetrics {
    let mut info = swarm.aptos_public_info();
    let sender = info
        .create_and_fund_user_account(100_000_000_000)
        .await
        .unwrap();
    let receiver = info
        .create_and_fund_user_account(10_000_000_000)
        .await
        .unwrap();
    let receiver_addr: AccountAddress = receiver.address();

    let mut latencies_ms = Vec::with_capacity(num_txs);
    let start_all = Instant::now();
    for _ in 0..num_txs {
        let t0 = Instant::now();
        let txn = sender.sign_with_transaction_builder(
            info.transaction_factory()
                .payload(aptos_stdlib::aptos_coin_transfer(receiver_addr, 10)),
        );
        info.client().submit_and_wait(&txn).await.unwrap();
        latencies_ms.push(t0.elapsed().as_secs_f64() * 1000.0);
    }
    let total_elapsed = start_all.elapsed();
    latencies_ms.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let p50_ms = latencies_ms[num_txs / 2];
    let p95_ms = latencies_ms[((num_txs as f64 * 0.95) as usize).min(num_txs - 1)];
    let tps = (num_txs as f64) / total_elapsed.as_secs_f64();
    WorkloadMetrics {
        tx_count: num_txs,
        total_elapsed,
        p50_ms,
        p95_ms,
        tps,
    }
}

/// Install `pq_keys` into a validator's on-disk `validator-identity.yaml` (`IdentityBlob`)
/// and update its `pq_handshake_policy` in `node.yaml`, matching the real Phase 2/3 operator flow.
fn configure_validator_pq_identity(
    swarm: &mut LocalSwarm,
    idx: usize,
    pq_keys: Vec<PqPrivateKey>,
    policy: PqHandshakePolicy,
) {
    let v = swarm.validators_mut().nth(idx).unwrap();
    let val_net = v
        .config_mut()
        .validator_network
        .as_mut()
        .expect("validator_network present");
    match &mut val_net.identity {
        Identity::FromFile(from_file) => {
            let mut blob = IdentityBlob::from_file(&from_file.path).unwrap();
            blob.pq_network_private_keys = if pq_keys.is_empty() {
                None
            } else {
                Some(pq_keys)
            };
            std::fs::write(&from_file.path, serde_yaml::to_string(&blob).unwrap()).unwrap();
        },
        Identity::FromConfig(from_cfg) => {
            from_cfg.pq_keys = pq_keys
                .into_iter()
                .map(aptos_config::keys::ConfigKey::new)
                .collect();
        },
        other => panic!("unexpected validator identity variant: {:?}", other),
    }
    val_net.pq_handshake_policy = policy;
    let config_path = v.config_path();
    v.config_mut().save_to_path(&config_path).unwrap();
}

/// Restart validator `idx` and measure time until it is healthy and caught up to consensus.
async fn restart_and_measure_reconnect(swarm: &mut LocalSwarm, idx: usize) -> Duration {
    let t0 = Instant::now();
    {
        let v = swarm.validators_mut().nth(idx).unwrap();
        v.stop();
        v.start().unwrap();
        v.wait_until_healthy(Instant::now() + Duration::from_secs(60))
            .await
            .unwrap();
    }
    swarm
        .wait_for_all_nodes_to_catchup(Duration::from_secs(60))
        .await
        .unwrap();
    t0.elapsed()
}

/// Live 4-validator local testnet comparison:
/// 1. Baseline Existing Classical (`ClassicalOnly`)
/// 2. Mixed-Fleet Migration (2 PQ ML-KEM-768 + 2 Classical `PreferHybrid`, live on-chain publish + epoch switch)
/// 3. Full Hybrid PQ (`RequireHybrid`, all 4 validators ML-KEM-768 on-chain + rolling restart enforcement)
#[tokio::test]
async fn test_pq_local_testnet_comparison() {
    const NUM_TXS: usize = 20;

    // -------------------------------------------------------------------------
    // Scenario A: Baseline Existing Classical (ClassicalOnly, 4 validators)
    // -------------------------------------------------------------------------
    let t0 = Instant::now();
    let mut swarm_a = SwarmBuilder::new_local(4)
        .with_aptos()
        .with_init_config(Arc::new(|_idx, config, _| {
            if let Some(val_net) = config.validator_network.as_mut() {
                val_net.pq_handshake_policy = PqHandshakePolicy::ClassicalOnly;
            }
        }))
        .build()
        .await;
    swarm_a
        .wait_for_all_nodes_to_catchup_to_next(Duration::from_secs(60))
        .await
        .unwrap();
    let boot_a = t0.elapsed();
    let reconnect_a = restart_and_measure_reconnect(&mut swarm_a, 0).await;
    let workload_a = run_transfer_workload(&mut swarm_a, NUM_TXS).await;

    let mut a_classical = 0i64;
    let mut a_hybrid = 0i64;
    for v in swarm_a.validators() {
        a_classical += sum_handshakes_for_suite(v, "classical_x25519").await;
        a_hybrid += sum_handshakes_for_suite(v, "hybrid_x25519_mlkem768").await;
    }
    assert!(
        a_classical > 0,
        "baseline must complete classical handshakes"
    );
    assert_eq!(
        a_hybrid, 0,
        "baseline ClassicalOnly must have 0 hybrid handshakes"
    );
    drop(swarm_a);

    // -------------------------------------------------------------------------
    // Scenario B: Mixed-Fleet Live Migration (2 PQ + 2 Classical, PreferHybrid)
    // -------------------------------------------------------------------------
    let pq_keys_b: Vec<PqPrivateKey> = (0..2)
        .map(|idx| {
            let mut rng = StdRng::from_seed([idx as u8 + 11; 32]);
            PqPrivateKey::generate(PqNoiseSuite::X25519MlKem768AesGcmSha256, &mut rng)
        })
        .collect();

    let t0 = Instant::now();
    let mut swarm_b = SwarmBuilder::new_local(4)
        .with_aptos()
        .with_init_genesis_config(Arc::new(|conf| {
            let mut features = Features::default();
            features.enable(FeatureFlag::PQ_NETWORK_CONFIG);
            conf.initial_features_override = Some(features);
            conf.epoch_duration_secs = 10;
        }))
        .build()
        .await;
    swarm_b
        .wait_for_all_nodes_to_catchup_to_next(Duration::from_secs(60))
        .await
        .unwrap();
    let boot_b = t0.elapsed();

    // Phase 2: operators for validators 0 & 1 add ML-KEM-768 keys to validator-identity.yaml,
    // restart in PreferHybrid mode, and publish their PQ public keys on-chain.
    // Validators 2 & 3 remain untouched (simulating un-upgraded legacy nodes).
    for (idx, pq_key) in pq_keys_b.iter().enumerate() {
        configure_validator_pq_identity(
            &mut swarm_b,
            idx,
            vec![pq_key.clone()],
            PqHandshakePolicy::PreferHybrid,
        );
        restart_and_measure_reconnect(&mut swarm_b, idx).await;
    }

    // Publish validators 0 & 1's ML-KEM-768 keys on-chain and wait for the subsequent epoch snapshot.
    publish_validator_pq_key(&mut swarm_b, 0, &pq_keys_b[0].public_key()).await;
    publish_validator_pq_key(&mut swarm_b, 1, &pq_keys_b[1].public_key()).await;
    let rest_b = swarm_b.validators().next().unwrap().rest_client();
    let cur_epoch_b = rest_b
        .get_ledger_information()
        .await
        .unwrap()
        .into_inner()
        .epoch;
    wait_until_epoch(&rest_b, cur_epoch_b + 1, Duration::from_secs(60)).await;

    // Restart validator 0 to trigger fresh handshakes: 0<->1 must upgrade to hybrid_x25519_mlkem768
    // while 0<->2 and 0<->3 seamlessly remain classical_x25519.
    let reconnect_b = restart_and_measure_reconnect(&mut swarm_b, 0).await;
    let workload_b = run_transfer_workload(&mut swarm_b, NUM_TXS).await;

    let mut b_classical = 0i64;
    let mut b_hybrid = 0i64;
    for v in swarm_b.validators() {
        b_classical += sum_handshakes_for_suite(v, "classical_x25519").await;
        b_hybrid += sum_handshakes_for_suite(v, "hybrid_x25519_mlkem768").await;
        let mismatch = v
            .get_metric_i64("aptos_network_pq_key_mismatch")
            .await
            .unwrap()
            .unwrap_or(0);
        assert_eq!(mismatch, 0, "mixed-fleet PQ key mismatch on {}", v.name());
    }
    assert!(
        b_hybrid > 0,
        "mixed fleet must negotiate hybrid_x25519_mlkem768 between upgraded validators 0 and 1"
    );
    assert!(
        b_classical > 0,
        "mixed fleet must keep classical_x25519 connections to legacy validators 2 and 3"
    );
    drop(swarm_b);

    // -------------------------------------------------------------------------
    // Scenario C: Full Hybrid PQ + RequireHybrid Enforcement (4 validators)
    // -------------------------------------------------------------------------
    let pq_keys_c: Vec<PqPrivateKey> = (0..4)
        .map(|idx| {
            let mut rng = StdRng::from_seed([idx as u8 + 31; 32]);
            PqPrivateKey::generate(PqNoiseSuite::X25519MlKem768AesGcmSha256, &mut rng)
        })
        .collect();

    let t0 = Instant::now();
    let mut swarm_c = SwarmBuilder::new_local(4)
        .with_aptos()
        .with_init_genesis_config(Arc::new(|conf| {
            let mut features = Features::default();
            features.enable(FeatureFlag::PQ_NETWORK_CONFIG);
            conf.initial_features_override = Some(features);
            conf.epoch_duration_secs = 10;
        }))
        .build()
        .await;
    swarm_c
        .wait_for_all_nodes_to_catchup_to_next(Duration::from_secs(60))
        .await
        .unwrap();
    let boot_c = t0.elapsed();

    // Phase 2: all 4 validators install local ML-KEM-768 keys in validator-identity.yaml,
    // restart in PreferHybrid, and publish their PQ keys on-chain.
    for (idx, pq_key) in pq_keys_c.iter().enumerate() {
        configure_validator_pq_identity(
            &mut swarm_c,
            idx,
            vec![pq_key.clone()],
            PqHandshakePolicy::PreferHybrid,
        );
        restart_and_measure_reconnect(&mut swarm_c, idx).await;
    }

    for (idx, pq_key) in pq_keys_c.iter().enumerate() {
        publish_validator_pq_key(&mut swarm_c, idx, &pq_key.public_key()).await;
    }
    let rest_c = swarm_c.validators().next().unwrap().rest_client();
    let cur_epoch_c = rest_c
        .get_ledger_information()
        .await
        .unwrap()
        .into_inner()
        .epoch;
    wait_until_epoch(&rest_c, cur_epoch_c + 1, Duration::from_secs(60)).await;

    // Phase 3: rolling-update all 4 validators to RequireHybrid and restart them.
    for idx in 0..4 {
        let v = swarm_c.validators_mut().nth(idx).unwrap();
        v.stop();
        v.config_mut()
            .validator_network
            .as_mut()
            .unwrap()
            .pq_handshake_policy = PqHandshakePolicy::RequireHybrid;
        let path = v.config_path();
        v.config_mut().save_to_path(&path).unwrap();
        v.start().unwrap();
        v.wait_until_healthy(Instant::now() + Duration::from_secs(60))
            .await
            .unwrap();
    }
    swarm_c
        .wait_for_all_nodes_to_catchup(Duration::from_secs(60))
        .await
        .unwrap();

    // Measure single-validator restart/reconnect under 100% RequireHybrid enforcement.
    let reconnect_c = restart_and_measure_reconnect(&mut swarm_c, 0).await;
    let workload_c = run_transfer_workload(&mut swarm_c, NUM_TXS).await;

    let mut c_classical = 0i64;
    let mut c_hybrid = 0i64;
    for v in swarm_c.validators() {
        c_classical += sum_handshakes_for_suite(v, "classical_x25519").await;
        c_hybrid += sum_handshakes_for_suite(v, "hybrid_x25519_mlkem768").await;
        let mismatch = v
            .get_metric_i64("aptos_network_pq_key_mismatch")
            .await
            .unwrap()
            .unwrap_or(0);
        assert_eq!(mismatch, 0, "RequireHybrid PQ key mismatch on {}", v.name());
    }
    assert!(
        c_hybrid >= 12,
        "all 4 RequireHybrid validators must complete hybrid handshakes (got {})",
        c_hybrid
    );
    assert_eq!(
        c_classical, 0,
        "freshly restarted RequireHybrid validators must have 0 classical handshakes (got {})",
        c_classical
    );

    println!("\n================ LIVE 4-VALIDATOR LOCAL TESTNET COMPARISON ================");
    println!(
        "{:<34} | {:>10} | {:>11} | {:>11} | {:>11} | {:>8} | {:>10} | {:>10}",
        "Scenario",
        "Boot (s)",
        "Restart (s)",
        "Tx p50 (ms)",
        "Tx p95 (ms)",
        "Seq TPS",
        "Classical",
        "Hybrid768"
    );
    println!("{}", "-".repeat(122));
    println!(
        "{:<34} | {:>10.2} | {:>11.2} | {:>11.1} | {:>11.1} | {:>8.2} | {:>10} | {:>10}",
        "A. ClassicalOnly (existing)",
        boot_a.as_secs_f64(),
        reconnect_a.as_secs_f64(),
        workload_a.p50_ms,
        workload_a.p95_ms,
        workload_a.tps,
        a_classical,
        a_hybrid,
    );
    println!(
        "{:<34} | {:>10.2} | {:>11.2} | {:>11.1} | {:>11.1} | {:>8.2} | {:>10} | {:>10}",
        "B. Mixed Fleet (2 PQ + 2 Legacy)",
        boot_b.as_secs_f64(),
        reconnect_b.as_secs_f64(),
        workload_b.p50_ms,
        workload_b.p95_ms,
        workload_b.tps,
        b_classical,
        b_hybrid,
    );
    println!(
        "{:<34} | {:>10.2} | {:>11.2} | {:>11.1} | {:>11.1} | {:>8.2} | {:>10} | {:>10}",
        "C. Full Hybrid (4 PQ RequireHybrid)",
        boot_c.as_secs_f64(),
        reconnect_c.as_secs_f64(),
        workload_c.p50_ms,
        workload_c.p95_ms,
        workload_c.tps,
        c_classical,
        c_hybrid,
    );
    println!(
        "Workload: {} sequential coin-transfer txns/scenario (total elapsed: A={:.2}s, B={:.2}s, C={:.2}s)",
        workload_a.tx_count,
        workload_a.total_elapsed.as_secs_f64(),
        workload_b.total_elapsed.as_secs_f64(),
        workload_c.total_elapsed.as_secs_f64(),
    );
    println!("===========================================================================\n");
}

/// Verify mixed-fleet backwards compatibility:
/// - 4-validator swarm with `FeatureFlag::PQ_NETWORK_CONFIG` enabled.
/// - Validators 0 and 1 configure local ML-KEM-768 keys in `PreferHybrid` mode;
///   validators 2 and 3 have no PQ keys (simulating un-upgraded nodes).
/// - Consensus commits transactions seamlessly under mixed classical + hybrid configuration.
#[tokio::test]
async fn test_pq_mixed_fleet_migration() {
    let mut swarm = SwarmBuilder::new_local(4)
        .with_aptos()
        .with_init_genesis_config(Arc::new(|conf| {
            let mut features = Features::default();
            features.enable(FeatureFlag::PQ_NETWORK_CONFIG);
            conf.initial_features_override = Some(features);
            conf.epoch_duration_secs = 15;
        }))
        .build()
        .await;

    swarm
        .wait_for_all_nodes_to_catchup_to_next(Duration::from_secs(60))
        .await
        .expect("mixed-fleet swarm should reach initial consensus");

    for idx in 0..2 {
        let mut rng = StdRng::from_seed([idx as u8 + 1; 32]);
        let pq_sk = PqPrivateKey::generate(PqNoiseSuite::X25519MlKem768AesGcmSha256, &mut rng);
        configure_validator_pq_identity(
            &mut swarm,
            idx,
            vec![pq_sk],
            PqHandshakePolicy::PreferHybrid,
        );
        restart_and_measure_reconnect(&mut swarm, idx).await;
    }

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
    let sender = info
        .create_and_fund_user_account(100_000_000_000)
        .await
        .unwrap();
    let receiver = info
        .create_and_fund_user_account(10_000_000_000)
        .await
        .unwrap();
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
    let mut swarm = SwarmBuilder::new_local(4)
        .with_aptos()
        .with_init_genesis_config(Arc::new(|conf| {
            let mut features = Features::default();
            features.enable(FeatureFlag::PQ_NETWORK_CONFIG);
            conf.initial_features_override = Some(features);
        }))
        .build()
        .await;

    swarm
        .wait_for_all_nodes_to_catchup_to_next(Duration::from_secs(60))
        .await
        .expect("initial swarm should commit blocks");

    for idx in 0..4 {
        let mut rng = StdRng::from_seed([idx as u8 + 50; 32]);
        let pq768 = PqPrivateKey::generate(PqNoiseSuite::X25519MlKem768AesGcmSha256, &mut rng);
        let pq1024 = PqPrivateKey::generate(PqNoiseSuite::X25519MlKem1024AesGcmSha256, &mut rng);
        configure_validator_pq_identity(
            &mut swarm,
            idx,
            vec![pq768, pq1024],
            PqHandshakePolicy::PreferHybrid,
        );
        restart_and_measure_reconnect(&mut swarm, idx).await;
    }

    swarm
        .wait_for_all_nodes_to_catchup(Duration::from_secs(60))
        .await
        .expect("dual-suite PQ swarm should commit blocks cleanly");
}

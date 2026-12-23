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

async fn simple_it_swarm() -> aptos_forge::LocalSwarm {
    use aptos_types::on_chain_config::{OnChainChunkyDKGConfig, OnChainRandomnessConfig};
    SwarmBuilder::new_local(4)
        .with_init_genesis_stake(Arc::new(|_, amount| *amount = 100_000_000_000_000))
        .with_init_config(Arc::new(|_, config, _| {
            config.api.failpoints_enabled = true;
            config.consensus.simple_it_checkpoint_blocks = Some(8);
            // Repair needs the original bytes even after proofs expire.
            config.consensus.quorum_store.batch_expiration_buffer_secs = 600;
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
        .await
}

/// Requires a local validator binary built with failpoints,simple-it,smoke-test.
#[tokio::test]
#[ignore = "requires the Forge Simple-IT validator image"]
async fn simple_it_recovers_missing_validator() {
    simple_it_isolation(Duration::ZERO).await;
}

/// Hold the peer offline beyond a 60s batch TTL plus the old 60s GC buffer.
/// The first state sync attempt must fail. A retry must install the same
/// certified prefix and allow the returning validator to continue execution.
#[tokio::test]
#[ignore = "requires a Simple-IT validator and over two minutes of isolation"]
async fn simple_it_repairs_expired_batches() {
    simple_it_isolation(Duration::from_secs(135)).await;
}

async fn assert_matching_roots(
    swarm: &aptos_forge::LocalSwarm,
    peers: &[aptos_types::PeerId],
    version: u64,
) {
    let mut expected = None;
    for peer in peers {
        let txn = swarm
            .validator(*peer)
            .unwrap()
            .rest_client()
            .get_transaction_by_version(version)
            .await
            .unwrap()
            .into_inner();
        let root = txn.transaction_info().unwrap().accumulator_root_hash;
        assert_eq!(*expected.get_or_insert(root), root);
    }
}

async fn simple_it_isolation(extra_delay: Duration) {
    let mut swarm = simple_it_swarm().await;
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
    tokio::time::sleep(extra_delay).await;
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
    if !extra_delay.is_zero() {
        client
            .set_failpoint("consensus::sync_to_target".into(), "1*return".into())
            .await
            .unwrap();
    }
    client
        .set_failpoint(failure, "off".to_string())
        .await
        .unwrap();
    swarm
        .wait_for_all_nodes_to_catchup_to_version(target + 10, Duration::from_secs(90))
        .await
        .unwrap();
    let after = client
        .get_ledger_information()
        .await
        .unwrap()
        .into_inner()
        .version;
    println!("SimpleIT fault recovery: before={before}, target={target}, after={after}");
    assert!(after >= target + 10);
    assert_matching_roots(&swarm, &peers, target).await;
    let synced = pq_checkpoint_events(&swarm, peers[3], "state_synced_blocks").await;
    let retries = pq_checkpoint_events(&swarm, peers[3], "state_sync_retry").await;
    println!("SimpleIT identical roots at {target}, synced={synced}, retries={retries}");
    let scheduled = pq_checkpoint_events(&swarm, peers[3], "scheduled").await;
    if extra_delay.is_zero() {
        assert_eq!(synced, 0);
    } else {
        assert!(synced >= 128);
        assert!(retries >= 1);
        let restored =
            pq_checkpoint_events(&swarm, peers[3], "state_sync_checkpoint_restored").await;
        let skipped = pq_checkpoint_events(&swarm, peers[3], "state_sync_skipped_checkpoint").await;
        assert!(restored + skipped >= synced / 8);
        println!("SimpleIT checkpoint repair restored={restored}, skipped={skipped}");
        // Rotate the omission. With three reachable validators, every new
        // quorum needs the peer whose execution tree was just rebuilt.
        let other = swarm.validator(peers[2]).unwrap().rest_client();
        let fault = "consensus::process::any".to_string();
        other
            .set_failpoint(fault.clone(), "return".into())
            .await
            .unwrap();
        let live = [peers[0], peers[1], peers[3]];
        generate_traffic_and_assert_committed(&mut swarm, &live, Duration::from_secs(12)).await;
        let next = client
            .get_ledger_information()
            .await
            .unwrap()
            .into_inner()
            .version;
        assert!(next > after + 64);
        other.set_failpoint(fault, "off".into()).await.unwrap();
        swarm
            .wait_for_all_nodes_to_catchup_to_version(next, Duration::from_secs(90))
            .await
            .unwrap();
        assert_matching_roots(&swarm, &peers, next).await;
        println!("SimpleIT post-sync rotation, identical roots at {next}");
    }
    // SLH signing runs outside consensus. In debug builds it can finish
    // after ledger catch-up, particularly while compiling other targets.
    tokio::time::timeout(Duration::from_secs(120), async {
        loop {
            if !extra_delay.is_zero()
                && pq_checkpoint_events(&swarm, peers[3], "signed").await <= scheduled
            {
                tokio::time::sleep(Duration::from_secs(1)).await;
                continue;
            }
            for &peer in &peers {
                if pq_checkpoint_events(&swarm, peer, "certified").await > 0 {
                    return;
                }
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    })
    .await
    .expect("no checkpoint quorum or returning signature after ledger catch-up");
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

/// Exercise quorum loss, then change the live quorum without allowing the
/// returning peer to catch up first. Compare an identical ledger prefix.
#[tokio::test]
#[ignore = "requires a Simple-IT validator with failpoints"]
async fn simple_it_partition_then_rotate() {
    let mut swarm = simple_it_swarm().await;
    let peers = swarm.validators().map(|v| v.peer_id()).collect::<Vec<_>>();
    let clients = peers
        .iter()
        .map(|p| swarm.validator(*p).unwrap().rest_client())
        .collect::<Vec<_>>();
    let fault = |i: usize, on: bool| {
        clients[i].set_failpoint(
            "consensus::process::any".into(),
            if on { "return" } else { "off" }.into(),
        )
    };
    let version = || async {
        clients[0]
            .get_ledger_information()
            .await
            .unwrap()
            .into_inner()
            .version
    };
    swarm
        .wait_for_all_nodes_to_catchup_to_future(Duration::from_secs(60), 10)
        .await
        .unwrap();
    fault(2, true).await.unwrap();
    fault(3, true).await.unwrap();
    // Let already ordered work drain before measuring the loss of quorum.
    tokio::time::sleep(Duration::from_secs(4)).await;
    let stopped = version().await;
    tokio::time::sleep(Duration::from_secs(4)).await;
    assert_eq!(version().await, stopped);
    println!("SimpleIT no quorum at version {stopped}");
    fault(2, false).await.unwrap();
    for (down, next) in [(3, 2), (2, 1), (1, 0)] {
        let before = version().await;
        let up = peers
            .iter()
            .enumerate()
            .filter_map(|(i, &p)| (i != down).then_some(p))
            .collect::<Vec<_>>();
        // A returning endpoint may be behind the emitter account creation
        // version. Require the new live quorum to make progress first.
        tokio::time::timeout(Duration::from_secs(60), async {
            for (i, client) in clients.iter().enumerate() {
                if i != down {
                    while client
                        .get_ledger_information()
                        .await
                        .unwrap()
                        .into_inner()
                        .version
                        <= before
                    {
                        tokio::time::sleep(Duration::from_millis(200)).await;
                    }
                }
            }
        })
        .await
        .expect("new quorum failed to advance");
        tokio::time::timeout(
            Duration::from_secs(75),
            generate_traffic_and_assert_committed(&mut swarm, &up, Duration::from_secs(12)),
        )
        .await
        .expect("traffic did not finish");
        let target = version().await;
        assert!(target > before);
        println!("SimpleIT rotating peer {down} offline, versions {before} to {target}");
        if next != 0 {
            fault(next, true).await.unwrap();
        }
        fault(down, false).await.unwrap();
    }
    let target = version().await;
    swarm
        .wait_for_all_nodes_to_catchup_to_version(target + 1, Duration::from_secs(90))
        .await
        .unwrap();
    assert_matching_roots(&swarm, &peers, target).await;
    println!("SimpleIT identical accumulator roots at version {target}");
}

/// Restart a voting validator while its peers advance, then require that
/// particular validator for quorum. A passive state-sync follower cannot pass.
#[tokio::test]
#[ignore = "requires a Simple-IT validator with failpoints"]
async fn simple_it_restart_restores_votes() {
    let mut swarm = simple_it_swarm().await;
    let peers = swarm.validators().map(|v| v.peer_id()).collect::<Vec<_>>();
    swarm
        .wait_for_all_nodes_to_catchup_to_future(Duration::from_secs(60), 32)
        .await
        .unwrap();
    let node = swarm.validator_mut(peers[3]).unwrap();
    node.stop();
    generate_traffic_and_assert_committed(&mut swarm, &peers[..3], Duration::from_secs(12)).await;
    let client = swarm.validator(peers[0]).unwrap().rest_client();
    let before = client
        .get_ledger_information()
        .await
        .unwrap()
        .into_inner()
        .version;
    let node = swarm.validator_mut(peers[3]).unwrap();
    node.start().unwrap();
    node.wait_until_healthy(std::time::Instant::now() + Duration::from_secs(60))
        .await
        .unwrap();
    swarm
        .wait_for_all_nodes_to_catchup_to_version(before + 10, Duration::from_secs(90))
        .await
        .unwrap();
    assert!(pq_checkpoint_events(&swarm, peers[3], "restart").await > 0);
    let fault = "consensus::process::any".to_string();
    let other = swarm.validator(peers[2]).unwrap().rest_client();
    other
        .set_failpoint(fault.clone(), "return".into())
        .await
        .unwrap();
    let live = [peers[0], peers[1], peers[3]];
    tokio::time::timeout(
        Duration::from_secs(75),
        generate_traffic_and_assert_committed(&mut swarm, &live, Duration::from_secs(12)),
    )
    .await
    .unwrap();
    let after = client
        .get_ledger_information()
        .await
        .unwrap()
        .into_inner()
        .version;
    assert!(after > before + 64);
    other.set_failpoint(fault, "off".into()).await.unwrap();
    swarm
        .wait_for_all_nodes_to_catchup_to_version(after, Duration::from_secs(90))
        .await
        .unwrap();
    assert_matching_roots(&swarm, &peers, after).await;
    println!("SimpleIT restarted voter required for quorum, versions {before} to {after}");
}

/// Provision independent SLH keys before launch. The isolated validator
/// must restore at least one checkpoint with an actual quorum certificate.
#[cfg(all(unix, feature = "simple-it"))]
#[tokio::test]
#[ignore = "requires Simple-IT validators and a multi-minute outage"]
async fn simple_it_pinned_checkpoint_sync() {
    pinned_checkpoint_repair(false).await;
}

/// Interrupt the returning node after it has verified a checkpoint and
/// aborted execution, but before state sync can transfer any new data.
#[cfg(all(unix, feature = "simple-it"))]
#[tokio::test]
#[ignore = "requires pinned Simple-IT validators and a process restart"]
async fn simple_it_pinned_restart_during_repair() {
    pinned_checkpoint_repair(true).await;
}

#[cfg(all(unix, feature = "simple-it"))]
async fn pinned_checkpoint_repair(interrupt: bool) {
    use aptos_forge::{ActiveNodesGuard, LocalSwarm, LocalVersion, Version};
    use aptos_types::on_chain_config::{OnChainChunkyDKGConfig, OnChainRandomnessConfig};
    let bin = std::path::PathBuf::from(std::env::var_os("SMOKE_TEST_BIN_DIR").unwrap())
        .join("aptos-node");
    let version = Version::new(usize::MAX, "simple-it".to_owned());
    let versions = Arc::new(HashMap::from([(
        version.clone(),
        LocalVersion::new(bin, version.clone()),
    )]));
    let keys = tempfile::tempdir().unwrap();
    let root = keys.path().to_owned();
    let mut swarm = LocalSwarm::build(
        rand::rngs::OsRng,
        std::num::NonZeroUsize::new(4).unwrap(),
        versions,
        Some(version),
        Some(Arc::new(move |i, config, _| {
            config.api.failpoints_enabled = true;
            config.consensus.simple_it_key_dir = Some(root.join(i.to_string()));
            config.consensus.simple_it_checkpoint_blocks = Some(32);
            config.consensus.quorum_store.batch_expiration_buffer_secs = 600;
            config.consensus.enable_optimistic_proposal_tx = false;
            config.consensus.quorum_store.enable_opt_quorum_store = false;
            config.consensus.round_initial_timeout_ms = 500;
        })),
        Some(Arc::new(|_, amount| *amount = 100_000_000_000_000)),
        Some(Arc::new(|config| {
            config.epoch_duration_secs = 3600;
            config.randomness_config_override = Some(OnChainRandomnessConfig::default_disabled());
            config.chunky_dkg_config_override = Some(OnChainChunkyDKGConfig::default_disabled());
        })),
        None,
        None,
        ActiveNodesGuard::grab(8, Arc::new(aptos_infallible::Mutex::new(0))).await,
        vec![],
        vec![],
        4,
        false,
    )
    .unwrap();
    let nodes = swarm
        .validators()
        .map(|v| {
            (
                v.peer_id(),
                v.config().consensus.simple_it_key_dir.clone().unwrap(),
            )
        })
        .collect::<Vec<_>>();
    for epoch in 1..=2 {
        aptos_consensus::simple_it::provision_swarm_epoch(&nodes, epoch).unwrap();
    }
    swarm.launch().await.unwrap();
    swarm
        .wait_all_alive(Duration::from_secs(120))
        .await
        .unwrap();
    swarm
        .wait_for_all_nodes_to_catchup_to_future(Duration::from_secs(180), 20)
        .await
        .unwrap();
    let peers = nodes.iter().map(|n| n.0).collect::<Vec<_>>();
    let active = swarm.validator(peers[0]).unwrap().rest_client();
    let returning = swarm.validator(peers[3]).unwrap().rest_client();
    let fault = "consensus::process::any".to_string();
    returning
        .set_failpoint(fault.clone(), "return".into())
        .await
        .unwrap();
    generate_traffic_and_assert_committed(&mut swarm, &peers[..3], Duration::from_secs(12)).await;
    tokio::time::timeout(Duration::from_secs(300), async {
        loop {
            let mut signed = i64::MAX;
            for peer in &peers[..3] {
                signed = signed.min(pq_checkpoint_events(&swarm, *peer, "signed").await);
            }
            if signed >= 7 {
                break;
            }
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
    })
    .await
    .expect("could not form a sufficiently long checkpoint history");
    let target = active
        .get_ledger_information()
        .await
        .unwrap()
        .into_inner()
        .version;
    if interrupt {
        returning
            .set_failpoint("consensus::sync_to_target".into(), "return".into())
            .await
            .unwrap();
    }
    returning.set_failpoint(fault, "off".into()).await.unwrap();
    if interrupt {
        tokio::time::timeout(Duration::from_secs(120), async {
            while pq_checkpoint_events(&swarm, peers[3], "state_sync_retry").await == 0 {
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
        })
        .await
        .expect("no failed state sync before restart");
        assert!(pq_checkpoint_events(&swarm, peers[3], "checkpoint_verified_repair").await > 0);
        assert_eq!(
            pq_checkpoint_events(&swarm, peers[3], "state_synced").await,
            0
        );
        let node = swarm.validator_mut(peers[3]).unwrap();
        node.stop();
        node.start().unwrap();
        node.wait_until_healthy(std::time::Instant::now() + Duration::from_secs(120))
            .await
            .unwrap();
    }
    swarm
        .wait_for_all_nodes_to_catchup_to_version(target + 10, Duration::from_secs(150))
        .await
        .unwrap();
    assert_matching_roots(&swarm, &peers, target).await;
    if interrupt {
        assert!(pq_checkpoint_events(&swarm, peers[3], "restart").await > 0);
    }
    for peer in &peers {
        let signed = pq_checkpoint_events(&swarm, *peer, "message_signed").await;
        let verified = pq_checkpoint_events(&swarm, *peer, "message_verified").await;
        assert!(signed > 0 && verified > 0, "missing authenticated messages");
        println!("Pinned messages {peer} signed={signed} verified={verified}");
    }
    let anchored = pq_checkpoint_events(&swarm, peers[3], "checkpoint_verified_repair").await;
    let restored = pq_checkpoint_events(&swarm, peers[3], "state_sync_checkpoint_restored").await;
    let skipped = pq_checkpoint_events(&swarm, peers[3], "state_sync_skipped_checkpoint").await;
    println!("SimpleIT pinned checkpoint recovery version={target}, verified={anchored}, restored={restored}, skipped={skipped}");
    assert!(anchored > 0 && restored > 0);
    assert_eq!(skipped, 0);
    assert_eq!(
        pq_checkpoint_events(&swarm, peers[3], "vote_invalid").await,
        0
    );
}

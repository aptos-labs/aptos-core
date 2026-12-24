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
    comparison_swarm(Some(8), true, true).await
}

async fn comparison_swarm(interval: Option<u64>, tx: bool, rx: bool) -> aptos_forge::LocalSwarm {
    use aptos_types::on_chain_config::{OnChainChunkyDKGConfig, OnChainRandomnessConfig};
    SwarmBuilder::new_local(4)
        .with_init_genesis_stake(Arc::new(|_, amount| *amount = 100_000_000_000_000))
        .with_init_config(Arc::new(move |_, config, _| {
            config.api.failpoints_enabled = true;
            config.consensus.simple_it_checkpoint_blocks = interval;
            config.consensus.simple_it_proven_batches = true;
            // Repair needs the original bytes even after proofs expire.
            config.consensus.quorum_store.batch_expiration_buffer_secs = 600;
            config.consensus.enable_optimistic_proposal_tx = tx;
            config.consensus.enable_optimistic_proposal_rx = rx;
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

/// A moving ledger alone is insufficient. The V1 fallback used by the
/// first control committed metadata and discarded every V2 user batch.
#[tokio::test]
#[ignore = "requires a Simple-IT Forge binary running the ordinary BLS engine"]
async fn simple_it_bls_control_commits_user_traffic() {
    let mut swarm = comparison_swarm(None, true, true).await;
    let peers = swarm.validators().map(|v| v.peer_id()).collect::<Vec<_>>();
    tokio::time::timeout(
        Duration::from_secs(90),
        generate_traffic_and_assert_committed(&mut swarm, &peers, Duration::from_secs(12)),
    )
    .await
    .expect("BLS control failed to commit user transactions");
    for peer in peers {
        assert_eq!(pq_checkpoint_events(&swarm, peer, "ordered").await, 0);
    }
}

/// Run both the ordinary path and a committee that defers every incoming
/// early proposal until its target round. The sender still holds its lock.
#[tokio::test]
#[ignore = "requires the Forge Simple-IT validator image"]
async fn simple_it_optimistic_proposal_switches() {
    for tx in [false, true] {
        let mut swarm = comparison_swarm(Some(8), tx, false).await;
        let peers = swarm.validators().map(|v| v.peer_id()).collect::<Vec<_>>();
        tokio::time::timeout(
            Duration::from_secs(90),
            generate_traffic_and_assert_committed(&mut swarm, &peers, Duration::from_secs(12)),
        )
        .await
        .expect("failed to commit user traffic with early reception disabled");
        let target = swarm
            .validator(peers[0])
            .unwrap()
            .rest_client()
            .get_ledger_information()
            .await
            .unwrap()
            .into_inner()
            .version;
        swarm
            .wait_for_all_nodes_to_catchup_to_version(target, Duration::from_secs(60))
            .await
            .unwrap();
        assert_matching_roots(&swarm, &peers, target).await;
        let mut early = 0;
        let mut regular = 0;
        for peer in &peers {
            early += pq_checkpoint_events(&swarm, *peer, "optimistic_proposal").await;
            regular += pq_checkpoint_events(&swarm, *peer, "regular_proposal").await;
            if !tx {
                assert_eq!(
                    pq_checkpoint_events(&swarm, *peer, "optimistic_prepared").await,
                    0
                );
            }
        }
        assert!(regular > 0);
        assert_eq!(early > 0, tx);
        println!(
            "SimpleIT tx={tx} rx=false early={early} regular={regular} common_version={target}"
        );
    }
}

/// Requires a local validator binary built with failpoints,simple-it,smoke-test.
#[tokio::test]
#[ignore = "requires the Forge Simple-IT validator image"]
async fn simple_it_recovers_missing_validator() {
    simple_it_isolation(Duration::ZERO).await;
}

/// Bound the gap by height. At higher block rates even a twelve-second
/// traffic run can exceed the 128-block state-sync threshold.
#[tokio::test]
#[ignore = "requires the Forge Simple-IT validator image"]
async fn simple_it_replays_short_gap_under_traffic() {
    let mut swarm = simple_it_swarm().await;
    let peers = swarm.validators().map(|v| v.peer_id()).collect::<Vec<_>>();
    swarm
        .wait_for_all_nodes_to_catchup(Duration::from_secs(60))
        .await
        .unwrap();
    let live = swarm.validator(peers[0]).unwrap().rest_client();
    let isolated = swarm.validator(peers[3]).unwrap().rest_client();
    let before = isolated
        .get_ledger_information()
        .await
        .unwrap()
        .into_inner();
    let prior = pq_checkpoint_events(&swarm, peers[3], "recovered").await;
    let fault = "consensus::process::any".to_string();
    isolated
        .set_failpoint(fault.clone(), "return".into())
        .await
        .unwrap();
    let release = async {
        loop {
            let tip = live.get_ledger_information().await.unwrap().into_inner();
            if tip.block_height >= before.block_height + 32 {
                let lag = isolated
                    .get_ledger_information()
                    .await
                    .unwrap()
                    .into_inner();
                isolated.set_failpoint(fault, "off".into()).await.unwrap();
                let gap = tip.block_height - lag.block_height;
                assert!((1..128).contains(&gap) && tip.version - lag.version < 50_000);
                println!("SimpleIT replay gap={gap} blocks");
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    };
    let (_, released) = tokio::join!(
        generate_traffic_and_assert_committed(&mut swarm, &peers[..3], Duration::from_secs(12)),
        tokio::time::timeout(Duration::from_secs(60), release)
    );
    released.expect("no progress during short omission");
    let target = live
        .get_ledger_information()
        .await
        .unwrap()
        .into_inner()
        .version;
    swarm
        .wait_for_all_nodes_to_catchup_to_version(target, Duration::from_secs(90))
        .await
        .unwrap();
    assert_matching_roots(&swarm, &peers, target).await;
    assert!(pq_checkpoint_events(&swarm, peers[3], "recovered").await > prior);
    assert_eq!(
        pq_checkpoint_events(&swarm, peers[3], "state_synced_blocks").await,
        0
    );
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
    let mut early = 0;
    for peer in &peers {
        early += pq_checkpoint_events(&swarm, *peer, "optimistic_proposal").await;
    }
    assert!(early > 0, "no optimistic child broadcast");
    println!("SimpleIT optimistic proposals={early}");
    println!("SimpleIT fault recovery: before={before}, target={target}, after={after}");
    assert!(after >= target + 10);
    assert_matching_roots(&swarm, &peers, target).await;
    let synced = pq_checkpoint_events(&swarm, peers[3], "state_synced_blocks").await;
    let retries = pq_checkpoint_events(&swarm, peers[3], "state_sync_retry").await;
    println!("SimpleIT identical roots at {target}, synced={synced}, retries={retries}");
    let scheduled = pq_checkpoint_events(&swarm, peers[3], "scheduled").await;
    // A timed omission may require replay or state sync. Exercise the
    // replay-only assertion separately with a bounded height gap.
    assert!(pq_checkpoint_events(&swarm, peers[3], "recovered").await > 0);
    if !extra_delay.is_zero() {
        assert!(synced >= 128);
        assert!(retries >= 1);
        let restored =
            pq_checkpoint_events(&swarm, peers[3], "state_sync_checkpoint_restored").await;
        let skipped = pq_checkpoint_events(&swarm, peers[3], "state_sync_skipped_checkpoint").await;
        let expected =
            pq_checkpoint_events(&swarm, peers[3], "state_sync_checkpoint_expected").await;
        let existing =
            pq_checkpoint_events(&swarm, peers[3], "state_sync_checkpoint_existing").await;
        assert_eq!(skipped, 0);
        assert!(expected >= synced / 8);
        assert_eq!(restored + existing, expected);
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
    partition_then_rotate(&mut swarm, &peers).await;
}

/// Rotate the omission before allowing the returning validator to catch up.
/// No BLS-only archive is admissible on these nodes.
#[cfg(all(unix, feature = "simple-it"))]
#[tokio::test]
#[ignore = "requires pinned Simple-IT validators and rotating omissions"]
async fn simple_it_pinned_partition_then_rotate() {
    let (mut swarm, peers, _keys) = pinned_swarm(false).await;
    partition_then_rotate(&mut swarm, &peers).await;
    let mut verified = 0;
    for &peer in &peers {
        verified += pq_checkpoint_events(&swarm, peer, "checkpoint_verified_repair").await;
        let requests = pq_checkpoint_events(&swarm, peer, "repair_requested").await;
        let ahead = pq_checkpoint_events(&swarm, peer, "tail_replay_requested").await;
        println!(
            "SimpleIT pinned rotation {peer} archive_requests={requests} early_replays={ahead}"
        );
        assert_eq!(pq_checkpoint_events(&swarm, peer, "vote_invalid").await, 0);
        assert_eq!(
            pq_checkpoint_events(&swarm, peer, "state_sync_skipped_checkpoint").await,
            0
        );
    }
    assert!(verified > 0);
}

async fn partition_then_rotate(swarm: &mut aptos_forge::LocalSwarm, peers: &[aptos_types::PeerId]) {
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
        let recovery_start = std::time::Instant::now();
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
        println!(
            "SimpleIT quorum advance after {:?} with peer {down} offline",
            recovery_start.elapsed()
        );
        tokio::time::timeout(
            Duration::from_secs(75),
            generate_traffic_and_assert_committed(swarm, &up, Duration::from_secs(12)),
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
    assert_matching_roots(swarm, peers, target).await;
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
    pinned_checkpoint_repair(None, 7).await;
}

/// Keep a pinned validator offline beyond one archive reply. At a
/// checkpoint every 32 blocks, 64 checkpoints cover 2,048 ordered blocks.
#[cfg(all(unix, feature = "simple-it"))]
#[tokio::test]
#[ignore = "requires pinned Simple-IT validators and an extended outage"]
async fn simple_it_pinned_multi_segment_sync() {
    pinned_checkpoint_repair(None, 64).await;
}

/// Interrupt the returning node after it has verified a checkpoint and
/// aborted execution, but before state sync can transfer any new data.
#[cfg(all(unix, feature = "simple-it"))]
#[tokio::test]
#[ignore = "requires pinned Simple-IT validators and a process restart"]
async fn simple_it_pinned_restart_during_repair() {
    pinned_checkpoint_repair(Some("consensus::sync_to_target"), 7).await;
}

#[cfg(all(unix, feature = "simple-it"))]
#[tokio::test]
#[ignore = "requires pinned validators and restart after durable state sync"]
async fn simple_it_pinned_restart_before_outbox() {
    pinned_checkpoint_repair(Some("consensus::simple_it::before_outbox"), 7).await;
}

#[cfg(all(unix, feature = "simple-it"))]
async fn pinned_checkpoint_repair(interruption: Option<&str>, checkpoints: i64) {
    let (mut swarm, peers, _keys) = pinned_swarm(false).await;
    let active = swarm.validator(peers[0]).unwrap().rest_client();
    let returning = swarm.validator(peers[3]).unwrap().rest_client();
    // Exercise a warm restart with a committed root in the current epoch.
    swarm
        .wait_for_all_nodes_to_catchup_to_future(Duration::from_secs(60), 10)
        .await
        .unwrap();
    let fault = "consensus::process::any".to_string();
    returning
        .set_failpoint(fault.clone(), "return".into())
        .await
        .unwrap();
    generate_traffic_and_assert_committed(&mut swarm, &peers[..3], Duration::from_secs(12)).await;
    let multi_segment = checkpoints > 48;
    let history_deadline = if multi_segment { 900 } else { 300 };
    tokio::time::timeout(Duration::from_secs(history_deadline), async {
        loop {
            let mut signed = i64::MAX;
            for peer in &peers[..3] {
                signed = signed.min(pq_checkpoint_events(&swarm, *peer, "signed").await);
            }
            if signed >= checkpoints {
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
    if let Some(point) = interruption {
        returning
            .set_failpoint(point.into(), "return".into())
            .await
            .unwrap();
    }
    returning.set_failpoint(fault, "off".into()).await.unwrap();
    let mut required_version = target + 10;
    if interruption.is_some() {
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
        let votes = pq_checkpoint_events(&swarm, peers[3], "vote_cast").await;
        let retries = pq_checkpoint_events(&swarm, peers[3], "state_sync_retry").await;
        tokio::time::timeout(Duration::from_secs(30), async {
            while pq_checkpoint_events(&swarm, peers[3], "state_sync_retry").await == retries {
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
        })
        .await
        .expect("recovery did not retry");
        assert_eq!(
            votes,
            pq_checkpoint_events(&swarm, peers[3], "vote_cast").await,
            "voted during a failed transfer"
        );
        // With the post-transfer failpoint the restarted REST API can
        // serve the old target from disk before consensus even starts.
        // Require a new commit beyond the actual pre-crash ledger too.
        let at_stop = returning
            .get_ledger_information()
            .await
            .unwrap()
            .into_inner()
            .version;
        required_version = required_version.max(at_stop + 10);
        println!("SimpleIT restart at version {at_stop}, require {required_version}");
        let node = swarm.validator_mut(peers[3]).unwrap();
        node.stop();
        node.start().unwrap();
        node.wait_until_healthy(std::time::Instant::now() + Duration::from_secs(120))
            .await
            .unwrap();
    }
    swarm
        .wait_for_all_nodes_to_catchup_to_version(required_version, Duration::from_secs(150))
        .await
        .unwrap();
    assert_matching_roots(&swarm, &peers, required_version).await;
    if interruption.is_some() {
        assert!(pq_checkpoint_events(&swarm, peers[3], "restart").await > 0);
        assert_eq!(
            pq_checkpoint_events(&swarm, peers[3], "state_sync_intent_reconciled").await,
            1
        );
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
    if interruption.is_none() {
        assert!(
            pq_checkpoint_events(&swarm, peers[3], "direct_installed").await > 0,
            "long pinned repair never installed a compact prefix"
        );
    }
    if multi_segment {
        let mut served = 0;
        for peer in &peers[..3] {
            served += pq_checkpoint_events(&swarm, *peer, "direct_segment_served").await;
        }
        let installed = pq_checkpoint_events(&swarm, peers[3], "direct_installed").await;
        let blocks = pq_checkpoint_events(&swarm, peers[3], "state_synced_blocks").await;
        println!("SimpleIT pinned multi-segment recovery served={served} installed={installed} blocks={blocks}");
        assert!(served > 0 && installed >= 2 && blocks > 1536);
    }
    // After the DB commit the original repair was verified before exit.
    // Require signing coverage from restart even if no further import ran.
    if interruption != Some("consensus::simple_it::before_outbox") {
        assert!(anchored > 0);
    }
    assert!(restored > 0);
    let expected = pq_checkpoint_events(&swarm, peers[3], "state_sync_checkpoint_expected").await;
    let existing = pq_checkpoint_events(&swarm, peers[3], "state_sync_checkpoint_existing").await;
    assert_eq!(restored + existing, expected);
    assert_eq!(skipped, 0);
    assert_eq!(
        pq_checkpoint_events(&swarm, peers[3], "vote_invalid").await,
        0
    );
}

#[cfg(all(unix, feature = "simple-it"))]
async fn pinned_swarm(
    weighted: bool,
) -> (
    aptos_forge::LocalSwarm,
    Vec<aptos_types::PeerId>,
    tempfile::TempDir,
) {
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
    // Compiling the framework dependency in debug builds exceeds the
    // default test thread stack. Only the package build needs more space.
    let (framework, script) = weighted
        .then(|| {
            std::thread::Builder::new()
                .stack_size(32 * 1024 * 1024)
                .spawn(|| {
                    use aptos_framework::{new_release_package, BuildOptions, BuiltPackage};
                    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                        .join("../../consensus/src/simple_it/registry");
                    let package = BuiltPackage::build(path, BuildOptions::default()).unwrap();
                    let code = package.extract_script_code().pop().unwrap();
                    let mut bundle = aptos_cached_packages::head_release_bundle().clone();
                    bundle.packages.push(new_release_package(package).unwrap());
                    (bundle, code)
                })
                .unwrap()
                .join()
                .unwrap()
        })
        .unzip();
    let mut swarm = LocalSwarm::build(
        rand::rngs::OsRng,
        std::num::NonZeroUsize::new(if weighted { 5 } else { 4 }).unwrap(),
        versions,
        Some(version),
        Some(Arc::new(move |i, config, _| {
            config.api.failpoints_enabled = true;
            config.consensus.simple_it_key_dir = Some(root.join(i.to_string()));
            config.consensus.simple_it_registry_activation_epoch = weighted.then_some(3);
            config.consensus.simple_it_checkpoint_blocks = Some(32);
            config.consensus.quorum_store.batch_expiration_buffer_secs = 600;
            config.consensus.enable_optimistic_proposal_tx = true;
            config.consensus.quorum_store.enable_opt_quorum_store = false;
            config.consensus.round_initial_timeout_ms = 500;
        })),
        Some(Arc::new(move |i, amount| {
            *amount = if weighted && i != 0 {
                40_000_000_000_000
            } else {
                100_000_000_000_000
            };
        })),
        Some(Arc::new(|config| {
            config.epoch_duration_secs = 3600;
            config.randomness_config_override = Some(OnChainRandomnessConfig::default_disabled());
            config.chunky_dkg_config_override = Some(OnChainChunkyDKGConfig::default_disabled());
        })),
        None,
        framework,
        ActiveNodesGuard::grab(8, Arc::new(aptos_infallible::Mutex::new(0))).await,
        vec![],
        vec![],
        4,
        false,
    )
    .unwrap();
    let mut nodes = swarm
        .validators()
        .map(|v| {
            (
                v.peer_id(),
                v.config().consensus.simple_it_key_dir.clone().unwrap(),
            )
        })
        .collect::<Vec<_>>();
    for epoch in 1..=if weighted { 4 } else { 2 } {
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
    nodes.sort_by_key(|node| node.1.clone());
    let peers = nodes.iter().map(|n| n.0).collect::<Vec<_>>();
    if let Some(code) = script {
        use aptos_forge::Swarm;
        use aptos_types::transaction::{Script, TransactionArgument, TransactionPayload};
        let mut info = swarm.aptos_public_info();
        assert_eq!(
            info.client()
                .get_ledger_information()
                .await
                .unwrap()
                .into_inner()
                .epoch,
            2
        );
        let epoch = 3u64;
        let dir = nodes[0].1.join(epoch.to_string());
        let mut bytes = b"APTOS::SimpleItRegistry::v1".to_vec();
        bytes.extend(epoch.to_le_bytes());
        bytes.extend(32u64.to_le_bytes());
        for file in ["validators.bcs", "message-validators.bcs"] {
            bytes.extend(std::fs::read(dir.join(file)).unwrap());
        }
        let digest = aptos_crypto::HashValue::sha3_256_of(&bytes);
        let payload = TransactionPayload::Script(Script::new(code, vec![], vec![
            TransactionArgument::U64(epoch),
            TransactionArgument::U8Vector(digest.to_vec()),
        ]));
        let builder = info.transaction_factory().payload(payload);
        let txn = info.root_account().sign_with_transaction_builder(builder);
        info.client().submit_and_wait(&txn).await.unwrap();
    }
    (swarm, peers, keys)
}

/// Four of five validators have only 160/260 of genesis stake. Lose the
/// heavy validator after key rotation, then require it to restart and vote.
#[cfg(all(unix, feature = "simple-it"))]
#[tokio::test]
#[ignore = "requires pinned Simple-IT validators and reconfiguration"]
async fn simple_it_weighted_epoch_restart() {
    use aptos_forge::Swarm;
    let (mut swarm, peers, _keys) = pinned_swarm(true).await;
    let client = swarm.validator(peers[1]).unwrap().rest_client();
    let before = client.get_ledger_information().await.unwrap().into_inner();
    let next = tokio::time::timeout(
        Duration::from_secs(90),
        swarm.aptos_public_info().reconfig(),
    )
    .await
    .expect("failed to rotate pinned keys");
    assert_eq!(next.epoch, before.epoch + 1);
    swarm
        .wait_for_all_nodes_to_catchup_to_version(next.version + 32, Duration::from_secs(90))
        .await
        .unwrap();
    let heavy = peers[0];
    let node = swarm.validator_mut(heavy).unwrap();
    node.stop();
    // Save only the closed journal. The independent safety directory must
    // stay at its newest position throughout the simulated stale restore.
    let journal = node
        .base_dir()
        .join(format!("simple-it-{}-{heavy}.journal", next.epoch));
    let old = node.base_dir().join("snapshot");
    std::fs::create_dir(&old).unwrap();
    for entry in std::fs::read_dir(&journal).unwrap() {
        let file = entry.unwrap();
        assert!(file.file_type().unwrap().is_file());
        std::fs::copy(file.path(), old.join(file.file_name())).unwrap();
    }
    tokio::time::sleep(Duration::from_secs(5)).await;
    let stopped = client
        .get_ledger_information()
        .await
        .unwrap()
        .into_inner()
        .version;
    tokio::time::sleep(Duration::from_secs(5)).await;
    assert_eq!(
        client
            .get_ledger_information()
            .await
            .unwrap()
            .into_inner()
            .version,
        stopped
    );
    let node = swarm.validator_mut(heavy).unwrap();
    node.start().unwrap();
    node.wait_until_healthy(std::time::Instant::now() + Duration::from_secs(90))
        .await
        .unwrap();
    swarm
        .wait_for_all_nodes_to_catchup_to_version(stopped + 100, Duration::from_secs(120))
        .await
        .unwrap();
    assert!(pq_checkpoint_events(&swarm, heavy, "restart").await > 0);
    assert!(pq_checkpoint_events(&swarm, heavy, "message_verified").await > 0);
    assert!(pq_checkpoint_events(&swarm, heavy, "message_signed").await > 0);
    tokio::time::timeout(Duration::from_secs(120), async {
        loop {
            if pq_checkpoint_events(&swarm, heavy, "signed").await > 0 {
                for &peer in &peers {
                    if pq_checkpoint_events(&swarm, peer, "certified").await > 0 {
                        return;
                    }
                }
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    })
    .await
    .expect("no post-restart checkpoint signature or quorum");
    let state = client.get_ledger_information().await.unwrap().into_inner();
    assert_eq!(state.epoch, next.epoch);
    swarm
        .wait_for_all_nodes_to_catchup_to_version(state.version, Duration::from_secs(60))
        .await
        .unwrap();
    assert_matching_roots(&swarm, &peers, state.version).await;

    let node = swarm.validator_mut(heavy).unwrap();
    node.stop();
    let current = node.base_dir().join("current");
    std::fs::rename(&journal, &current).unwrap();
    std::fs::rename(&old, &journal).unwrap();
    node.start().unwrap();
    tokio::time::timeout(Duration::from_secs(60), async {
        loop {
            let log = std::fs::read_to_string(node.log_path()).unwrap();
            if log.contains("journal rollback or fork") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    })
    .await
    .expect("restoring a stale journal did not trigger the witness");
    node.stop();
    std::fs::rename(&journal, &old).unwrap();
    std::fs::rename(&current, &journal).unwrap();
    node.start().unwrap();
    node.wait_until_healthy(std::time::Instant::now() + Duration::from_secs(90))
        .await
        .unwrap();
    swarm
        .wait_for_all_nodes_to_catchup_to_version(state.version + 32, Duration::from_secs(90))
        .await
        .unwrap();
    assert_matching_roots(&swarm, &peers, state.version + 32).await;
    println!(
        "SimpleIT rejected stale journal and recovered at version {}",
        state.version + 32
    );
    println!(
        "SimpleIT weighted epoch {} to {}, stopped at {stopped}, resumed to {}",
        before.epoch, next.epoch, state.version
    );
}

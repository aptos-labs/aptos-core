// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

use super::*;
use crate::{
    peer_manager::{conn_notifs_channel, ConnectionNotification, ConnectionRequest},
    transport::ConnectionMetadata,
};
use aptos_channels::{aptos_channel, message_queues::QueueStyle};
use aptos_config::{
    config::{AccessControlPolicy, Peer, PeerRole, PeerSet, HANDSHAKE_VERSION},
    network_id::NetworkId,
};
use aptos_crypto::{test_utils::TEST_SEED, x25519, Uniform};
use aptos_logger::info;
use aptos_time_service::{MockTimeService, TimeService};
use aptos_types::{account_address::AccountAddress, network_address::NetworkAddress};
use futures::{executor::block_on, future, SinkExt};
use maplit::{hashmap, hashset};
use rand::{rngs::StdRng, SeedableRng};
use std::{collections::HashSet, io, str::FromStr};
use tokio_retry::strategy::FixedInterval;

const MAX_TEST_CONNECTIONS: usize = 3;
const CONNECTIVITY_CHECK_INTERVAL: Duration = Duration::from_secs(5);
const CONNECTION_DELAY: Duration = Duration::from_millis(100);
const MAX_CONNECTION_DELAY: Duration = Duration::from_secs(60);
const DEFAULT_BASE_ADDR: &str = "/ip4/127.0.0.1/tcp/9090";

// TODO: the test code could use a lot of love.

// TODO(philiphayes): just use `CONNECTION_DELAY + MAX_CONNNECTION_DELAY_JITTER`
// when the const adds are stabilized, instead of this weird thing...
const MAX_DELAY_WITH_JITTER: Duration = Duration::from_millis(
    CONNECTION_DELAY.as_millis() as u64 + MAX_CONNECTION_DELAY_JITTER.as_millis() as u64,
);

fn network_address(addr_str: &'static str) -> NetworkAddress {
    NetworkAddress::from_str(addr_str).unwrap()
}
fn network_address_with_pubkey(
    addr_str: &'static str,
    pubkey: x25519::PublicKey,
) -> NetworkAddress {
    network_address(addr_str).append_prod_protos(pubkey, HANDSHAKE_VERSION)
}

fn test_peer(index: AccountAddress) -> (PeerId, Peer, x25519::PublicKey, NetworkAddress) {
    test_peer_with_address(index, DEFAULT_BASE_ADDR)
}

fn test_peer_with_address(
    peer_id: AccountAddress,
    addr_str: &'static str,
) -> (PeerId, Peer, x25519::PublicKey, NetworkAddress) {
    let pubkey = x25519::PrivateKey::generate_for_testing().public_key();
    let pubkeys = hashset! { pubkey };
    let addr = network_address_with_pubkey(addr_str, pubkey);
    (
        peer_id,
        Peer::new(vec![addr.clone()], pubkeys, PeerRole::Validator),
        pubkey,
        addr,
    )
}

fn update_peer_with_address(mut peer: Peer, addr_str: &'static str) -> (Peer, NetworkAddress) {
    let keys: Vec<_> = peer.keys.iter().collect();
    let key = *keys.first().unwrap();
    let addr = network_address_with_pubkey(addr_str, *key);
    peer.addresses = vec![addr.clone()];
    (peer, addr)
}

struct TestHarness {
    network_context: NetworkContext,
    peers_and_metadata: Arc<PeersAndMetadata>,
    mock_time: MockTimeService,
    connection_reqs_rx: aptos_channel::Receiver<PeerId, ConnectionRequest>,
    connection_notifs_tx: conn_notifs_channel::Sender,
    conn_mgr_reqs_tx: aptos_channels::Sender<ConnectivityRequest>,
}

impl TestHarness {
    fn new(seeds: PeerSet) -> (Self, ConnectivityManager<FixedInterval>) {
        let network_context = NetworkContext::mock();
        let time_service = TimeService::mock();
        let (connection_reqs_tx, connection_reqs_rx) =
            aptos_channel::new(QueueStyle::FIFO, 1, None);
        let (connection_notifs_tx, connection_notifs_rx) = conn_notifs_channel::new();
        let (conn_mgr_reqs_tx, conn_mgr_reqs_rx) = aptos_channels::new_test(0);
        let peers_and_metadata = PeersAndMetadata::new(&[network_context.network_id()]);

        let conn_mgr = ConnectivityManager::new(
            network_context,
            time_service.clone(),
            peers_and_metadata.clone(),
            seeds,
            ConnectionRequestSender::new(connection_reqs_tx),
            connection_notifs_rx,
            conn_mgr_reqs_rx,
            CONNECTIVITY_CHECK_INTERVAL,
            FixedInterval::new(CONNECTION_DELAY),
            MAX_CONNECTION_DELAY,
            Some(MAX_TEST_CONNECTIONS),
            true, /* mutual_authentication */
            true, /* enable_latency_aware_dialing */
            None, /* access_control_policy */
            2,    /* num_dials_before_backoff */
            2,    /* max_parallel_peer_latency_pings */
        );
        let mock = Self {
            network_context,
            peers_and_metadata,
            mock_time: time_service.into_mock(),
            connection_reqs_rx,
            connection_notifs_tx,
            conn_mgr_reqs_tx,
        };
        (mock, conn_mgr)
    }

    async fn trigger_connectivity_check(&self) {
        info!("Advance time to trigger connectivity check");
        self.mock_time
            .advance_async(CONNECTIVITY_CHECK_INTERVAL)
            .await;
    }

    async fn trigger_pending_dials(&self) {
        info!("Advance time to trigger dial");
        self.mock_time.advance_async(MAX_DELAY_WITH_JITTER).await;
    }

    async fn get_connected_size(&mut self) -> usize {
        info!("Sending ConnectivityRequest::GetConnectedSize");
        let (queue_size_tx, queue_size_rx) = oneshot::channel();
        self.conn_mgr_reqs_tx
            .send(ConnectivityRequest::GetConnectedSize(queue_size_tx))
            .await
            .unwrap();
        queue_size_rx.await.unwrap()
    }

    async fn get_dial_queue_size(&mut self) -> usize {
        info!("Sending ConnectivityRequest::GetDialQueueSize");
        let (queue_size_tx, queue_size_rx) = oneshot::channel();
        self.conn_mgr_reqs_tx
            .send(ConnectivityRequest::GetDialQueueSize(queue_size_tx))
            .await
            .unwrap();
        queue_size_rx.await.unwrap()
    }

    async fn send_new_peer_await_delivery(
        &mut self,
        peer_id: PeerId,
        notif_peer_id: PeerId,
        address: NetworkAddress,
    ) {
        info!(
            "Sending NewPeer notification for peer: {}",
            peer_id.short_str()
        );
        let mut metadata = ConnectionMetadata::mock_with_role_and_origin(
            notif_peer_id,
            PeerRole::Unknown,
            ConnectionOrigin::Outbound,
        );
        metadata.addr = address;
        let notif = peer_manager::ConnectionNotification::NewPeer(metadata, NetworkId::Validator);
        self.send_notification_await_delivery(peer_id, notif).await;
    }

    async fn send_lost_peer_await_delivery(&mut self, peer_id: PeerId, address: NetworkAddress) {
        info!(
            "Sending LostPeer notification for peer: {}",
            peer_id.short_str()
        );
        let mut metadata = ConnectionMetadata::mock_with_role_and_origin(
            peer_id,
            PeerRole::Unknown,
            ConnectionOrigin::Outbound,
        );
        metadata.addr = address;
        let notif = peer_manager::ConnectionNotification::LostPeer(metadata, NetworkId::Validator);
        self.send_notification_await_delivery(peer_id, notif).await;
    }

    async fn send_notification_await_delivery(
        &mut self,
        peer_id: PeerId,
        notif: peer_manager::ConnectionNotification,
    ) {
        let (delivered_tx, delivered_rx) = oneshot::channel();
        self.connection_notifs_tx
            .push_with_feedback(peer_id, notif, Some(delivered_tx))
            .unwrap();
        delivered_rx.await.unwrap();
    }

    async fn expect_disconnect_inner(
        &mut self,
        peer_id: PeerId,
        address: NetworkAddress,
        result: Result<(), PeerManagerError>,
    ) {
        info!("Waiting to receive disconnect request");
        let success = result.is_ok();
        match self.connection_reqs_rx.next().await.unwrap() {
            ConnectionRequest::DisconnectPeer(p, _, result_tx) => {
                assert_eq!(peer_id, p);
                result_tx.send(result).unwrap();
            },
            request => panic!(
                "Unexpected ConnectionRequest, expected DisconnectPeer: {:?}",
                request
            ),
        }
        if success {
            self.send_lost_peer_await_delivery(peer_id, address).await;
        }
    }

    async fn expect_disconnect_success(&mut self, peer_id: PeerId, address: NetworkAddress) {
        self.expect_disconnect_inner(peer_id, address, Ok(())).await;
    }

    async fn expect_disconnect_fail(&mut self, peer_id: PeerId, address: NetworkAddress) {
        let error = PeerManagerError::NotConnected(peer_id);
        self.expect_disconnect_inner(peer_id, address, Err(error))
            .await;
    }

    async fn wait_until_empty_dial_queue(&mut self) {
        // Wait for dial queue to be empty. Without this, it's impossible to guarantee that a completed
        // dial is removed from a dial queue. We need this guarantee to see the effects of future
        // triggers for connectivity check.
        info!("Waiting for dial queue to be empty");
        while self.get_dial_queue_size().await > 0 {}
    }

    async fn expect_one_dial_inner(
        &mut self,
        result: Result<(), PeerManagerError>,
    ) -> (PeerId, NetworkAddress) {
        info!("Waiting to receive dial request");
        let success = result.is_ok();
        let (peer_id, address) = match self.connection_reqs_rx.next().await.unwrap() {
            ConnectionRequest::DialPeer(peer_id, address, result_tx) => {
                result_tx.send(result).unwrap();
                (peer_id, address)
            },
            request => panic!(
                "Unexpected ConnectionRequest, expected DialPeer: {:?}",
                request
            ),
        };
        if success {
            self.send_new_peer_await_delivery(peer_id, peer_id, address.clone())
                .await;
        }
        (peer_id, address)
    }

    async fn expect_one_dial(
        &mut self,
        expected_peer_id: PeerId,
        expected_address: NetworkAddress,
        result: Result<(), PeerManagerError>,
    ) {
        let (peer_id, address) = self.expect_one_dial_inner(result).await;

        assert_eq!(peer_id, expected_peer_id);
        assert_eq!(address, expected_address);

        self.wait_until_empty_dial_queue().await;
    }

    async fn expect_one_dial_success(
        &mut self,
        expected_peer_id: PeerId,
        expected_address: NetworkAddress,
    ) {
        self.expect_one_dial(expected_peer_id, expected_address, Ok(()))
            .await;
    }

    async fn expect_one_dial_fail(
        &mut self,
        expected_peer_id: PeerId,
        expected_address: NetworkAddress,
    ) {
        let error = PeerManagerError::IoError(io::Error::from(io::ErrorKind::ConnectionRefused));
        self.expect_one_dial(expected_peer_id, expected_address, Err(error))
            .await;
    }

    async fn expect_num_dials(&mut self, num_expected: usize) {
        for _ in 0..num_expected {
            let _ = self.expect_one_dial_inner(Ok(())).await;
        }
        self.wait_until_empty_dial_queue().await;
    }

    async fn send_update_discovered_peers(&mut self, src: DiscoverySource, peers: PeerSet) {
        info!("Sending UpdateDiscoveredPeers");
        self.conn_mgr_reqs_tx
            .send(ConnectivityRequest::UpdateDiscoveredPeers(src, peers))
            .await
            .unwrap();
    }
}

#[test]
fn connect_to_seeds_on_startup() {
    let (seed_peer_id, seed_peer, _, seed_addr) = test_peer(AccountAddress::ONE);
    let seeds: PeerSet = hashmap! {seed_peer_id => seed_peer.clone()};
    let (mut mock, conn_mgr) = TestHarness::new(seeds.clone());

    let test = async move {
        // Peer manager receives a request to connect to the other peer.
        mock.trigger_connectivity_check().await;
        mock.trigger_pending_dials().await;
        mock.expect_one_dial_success(seed_peer_id, seed_addr.clone())
            .await;

        // Sending an UpdateDiscoveredPeers with the same seed address should not
        // trigger any dials.
        mock.send_update_discovered_peers(DiscoverySource::OnChainValidatorSet, seeds)
            .await;
        mock.trigger_connectivity_check().await;
        assert_eq!(0, mock.get_dial_queue_size().await);

        // Sending new address of seed peer
        let (new_seed, new_seed_addr) =
            update_peer_with_address(seed_peer, "/ip4/127.0.1.1/tcp/8080");
        let update = hashmap! {seed_peer_id => new_seed};
        mock.send_update_discovered_peers(DiscoverySource::OnChainValidatorSet, update)
            .await;

        // We expect the peer which changed its address to also disconnect.
        mock.send_lost_peer_await_delivery(seed_peer_id, seed_addr.clone())
            .await;

        // We should try to connect to both the new address and seed address.
        mock.trigger_connectivity_check().await;
        mock.trigger_pending_dials().await;
        mock.expect_one_dial_fail(seed_peer_id, new_seed_addr).await;

        // Waiting to receive dial request to seed peer at seed address
        mock.trigger_connectivity_check().await;
        mock.trigger_pending_dials().await;
        mock.expect_one_dial_success(seed_peer_id, seed_addr).await;
    };
    block_on(future::join(conn_mgr.start(), test));
}

#[test]
fn addr_change() {
    let (other_peer_id, other_peer, _, other_addr) = test_peer(AccountAddress::ZERO);
    let (mut mock, conn_mgr) = TestHarness::new(HashMap::new());

    let test = async move {
        // Sending address of other peer
        let update = hashmap! {other_peer_id => other_peer.clone()};
        mock.send_update_discovered_peers(DiscoverySource::OnChainValidatorSet, update.clone())
            .await;

        // Peer manager receives a request to connect to the other peer.
        mock.trigger_connectivity_check().await;
        mock.trigger_pending_dials().await;
        mock.expect_one_dial_success(other_peer_id, other_addr.clone())
            .await;

        // Send request to connect to other peer at old address. ConnectivityManager should not
        // dial, since we are already connected at the new address.
        mock.send_update_discovered_peers(DiscoverySource::OnChainValidatorSet, update)
            .await;
        mock.trigger_connectivity_check().await;
        assert_eq!(0, mock.get_dial_queue_size().await);

        // Sending new address of other peer
        let (other_peer_new, other_addr_new) =
            update_peer_with_address(other_peer, "/ip4/127.0.1.1/tcp/8080");
        let update = hashmap! {other_peer_id => other_peer_new};
        mock.send_update_discovered_peers(DiscoverySource::OnChainValidatorSet, update)
            .await;
        mock.trigger_connectivity_check().await;
        assert_eq!(1, mock.get_connected_size().await);

        // We expect the peer which changed its address to also disconnect. (even if the address doesn't match storage)
        mock.send_lost_peer_await_delivery(other_peer_id, other_addr_new.clone())
            .await;
        assert_eq!(0, mock.get_connected_size().await);

        // We should receive dial request to other peer at new address
        mock.trigger_connectivity_check().await;
        mock.trigger_pending_dials().await;
        mock.expect_one_dial_success(other_peer_id, other_addr_new)
            .await;
    };
    block_on(future::join(conn_mgr.start(), test));
}

#[test]
fn lost_connection() {
    let (other_peer_id, other_peer, _, other_addr) = test_peer(AccountAddress::ZERO);
    let (mut mock, conn_mgr) = TestHarness::new(HashMap::new());

    let test = async move {
        // Sending address of other peer
        let update = hashmap! {other_peer_id => other_peer};
        mock.send_update_discovered_peers(DiscoverySource::OnChainValidatorSet, update)
            .await;

        // Peer manager receives a request to connect to the other peer.
        mock.trigger_connectivity_check().await;
        mock.trigger_pending_dials().await;
        mock.expect_one_dial_success(other_peer_id, other_addr.clone())
            .await;

        // Sending LostPeer event to signal connection loss
        mock.send_lost_peer_await_delivery(other_peer_id, other_addr.clone())
            .await;

        // Peer manager receives a request to connect to the other peer after loss of
        // connection.
        mock.trigger_connectivity_check().await;
        mock.trigger_pending_dials().await;
        mock.expect_one_dial_success(other_peer_id, other_addr.clone())
            .await;
    };
    block_on(future::join(conn_mgr.start(), test));
}

#[test]
fn disconnect() {
    let (other_peer_id, other_peer, _, other_addr) = test_peer(AccountAddress::ZERO);
    let (mut mock, conn_mgr) = TestHarness::new(HashMap::new());

    let test = async move {
        // Sending pubkey & address of other peer
        let peers = hashmap! {other_peer_id => other_peer.clone()};
        mock.send_update_discovered_peers(DiscoverySource::OnChainValidatorSet, peers)
            .await;

        // Waiting to receive dial request
        mock.trigger_connectivity_check().await;
        mock.trigger_pending_dials().await;
        mock.expect_one_dial_success(other_peer_id, other_addr.clone())
            .await;

        // Sending request to make other peer ineligible (by dropping the key)
        let mut peer = other_peer;
        peer.keys = HashSet::new();
        peer.addresses = vec![network_address(DEFAULT_BASE_ADDR)];

        let peers = hashmap! {other_peer_id => peer};
        mock.send_update_discovered_peers(DiscoverySource::OnChainValidatorSet, peers)
            .await;

        // Peer is now ineligible, we should disconnect from them
        mock.trigger_connectivity_check().await;
        mock.expect_disconnect_success(other_peer_id, other_addr)
            .await;
    };
    block_on(future::join(conn_mgr.start(), test));
}

// Tests that connectivity manager retries dials and disconnects on failure.
#[test]
fn retry_on_failure() {
    let (other_peer_id, peer, _, other_addr) = test_peer(AccountAddress::ZERO);
    let (mut mock, conn_mgr) = TestHarness::new(HashMap::new());

    let test = async move {
        // Sending pubkey set and addr of other peer
        let peers = hashmap! {other_peer_id => peer.clone()};
        mock.send_update_discovered_peers(DiscoverySource::OnChainValidatorSet, peers)
            .await;

        // First dial attempt fails
        mock.trigger_connectivity_check().await;
        mock.trigger_pending_dials().await;
        mock.expect_one_dial_fail(other_peer_id, other_addr.clone())
            .await;

        // We should retry after the failed attempt; this time, it succeeds.
        mock.trigger_connectivity_check().await;
        mock.trigger_pending_dials().await;
        mock.expect_one_dial_success(other_peer_id, other_addr.clone())
            .await;

        // Sending request to make other peer ineligible (by removing key)
        let mut peer = peer;
        peer.keys = HashSet::new();
        peer.addresses = vec![network_address(DEFAULT_BASE_ADDR)];
        let peers = hashmap! {other_peer_id => peer};
        mock.send_update_discovered_peers(DiscoverySource::OnChainValidatorSet, peers)
            .await;

        // Peer manager receives a request to disconnect from the other peer, which fails.
        mock.trigger_connectivity_check().await;
        mock.expect_disconnect_fail(other_peer_id, other_addr.clone())
            .await;

        // Peer manager receives another request to disconnect from the other peer, which now
        // succeeds.
        mock.trigger_connectivity_check().await;
        mock.expect_disconnect_success(other_peer_id, other_addr.clone())
            .await;
    };
    block_on(future::join(conn_mgr.start(), test));
}

// Tests that if we dial an already connected peer or disconnect from an already disconnected
// peer, connectivity manager does not send any additional dial or disconnect requests.
#[test]
fn no_op_requests() {
    let (other_peer_id, peer, _, other_addr) = test_peer(AccountAddress::ZERO);
    let (mut mock, conn_mgr) = TestHarness::new(HashMap::new());

    let test = async move {
        // Sending pubkey set and addr of other peer
        let peers = hashmap! {other_peer_id => peer.clone()};
        mock.send_update_discovered_peers(DiscoverySource::OnChainValidatorSet, peers)
            .await;

        // Peer manager receives a request to connect to the other peer.
        mock.trigger_connectivity_check().await;
        mock.trigger_pending_dials().await;
        mock.expect_one_dial_fail(other_peer_id, other_addr.clone())
            .await;

        // Send a delayed NewPeer notification.
        mock.send_new_peer_await_delivery(other_peer_id, other_peer_id, other_addr.clone())
            .await;
        mock.trigger_connectivity_check().await;

        // Send request to make other peer ineligible.
        let mut peer = peer;
        peer.keys = HashSet::new();
        peer.addresses = vec![network_address(DEFAULT_BASE_ADDR)];
        let peers = hashmap! {other_peer_id => peer};
        mock.send_update_discovered_peers(DiscoverySource::OnChainValidatorSet, peers)
            .await;

        // Peer manager receives a request to disconnect from the other peer, which fails.
        mock.trigger_connectivity_check().await;
        mock.expect_disconnect_fail(other_peer_id, other_addr.clone())
            .await;

        // Send delayed LostPeer notification for other peer.
        mock.send_lost_peer_await_delivery(other_peer_id, other_addr)
            .await;

        // Trigger connectivity check again. We don't expect connectivity manager to do
        // anything - if it does, the task should panic. That may not fail the test (right
        // now), but will be easily spotted by someone running the tests locally.
        mock.trigger_connectivity_check().await;
        assert_eq!(0, mock.get_connected_size().await);
        assert_eq!(0, mock.get_dial_queue_size().await);
    };
    block_on(future::join(conn_mgr.start(), test));
}
fn generate_account_address(val: usize) -> AccountAddress {
    let mut addr = [0u8; AccountAddress::LENGTH];
    let array = val.to_be_bytes();
    addr[AccountAddress::LENGTH - array.len()..].copy_from_slice(&array);
    AccountAddress::new(addr)
}
#[test]
fn backoff_on_failure() {
    let (mut mock, conn_mgr) = TestHarness::new(HashMap::new());

    let test = async move {
        let (peer_id_a, peer_a, _, peer_a_addr) = test_peer(AccountAddress::ONE);
        let (peer_id_b, peer_b, _, peer_b_addr) = test_peer(generate_account_address(2));

        // Sending pubkey set and addr of peers
        let peers = hashmap! {peer_id_a => peer_a, peer_id_b => peer_b};
        mock.send_update_discovered_peers(DiscoverySource::OnChainValidatorSet, peers)
            .await;

        // Send NewPeer notification for peer_b.
        mock.send_new_peer_await_delivery(peer_id_b, peer_id_b, peer_b_addr)
            .await;

        // We fail 10 attempts. In production, an exponential backoff strategy is used.
        for _ in 0..10 {
            // Peer manager receives a request to connect to the seed peer.
            mock.trigger_connectivity_check().await;
            mock.trigger_pending_dials().await;
            mock.expect_one_dial_fail(peer_id_a, peer_a_addr.clone())
                .await;
        }

        // Finally, one dial request succeeds
        mock.trigger_connectivity_check().await;
        mock.trigger_pending_dials().await;
        mock.expect_one_dial_success(peer_id_a, peer_a_addr).await;
    };
    block_on(future::join(conn_mgr.start(), test));
}

// Test that connectivity manager will still connect to a peer if it advertises
// multiple listen addresses and some of them don't work.
#[test]
fn multiple_addrs_basic() {
    let (other_peer_id, mut peer, pubkey, _) = test_peer(AccountAddress::ZERO);
    let (mut mock, conn_mgr) = TestHarness::new(HashMap::new());

    let test = async move {
        // For this test, the peer advertises multiple listen addresses. Assume
        // that the first addr fails to connect while the second addr succeeds.
        let other_addr_1 = network_address_with_pubkey("/ip4/127.0.0.1/tcp/9091", pubkey);
        let other_addr_2 = network_address_with_pubkey("/ip4/127.0.0.1/tcp/9092", pubkey);
        peer.addresses = vec![other_addr_1.clone(), other_addr_2.clone()];

        // Sending address of other peer
        let update = hashmap! {other_peer_id => peer};
        mock.send_update_discovered_peers(DiscoverySource::OnChainValidatorSet, update)
            .await;

        // Assume that the first listen addr fails to connect.
        mock.trigger_connectivity_check().await;
        mock.trigger_pending_dials().await;
        mock.expect_one_dial_fail(other_peer_id, other_addr_1).await;

        // Since the last connection attempt failed for other_addr_1, we should
        // attempt the next available listener address. In this case, the call
        // succeeds and we should connect to the peer.
        mock.trigger_connectivity_check().await;
        mock.trigger_pending_dials().await;
        mock.expect_one_dial_success(other_peer_id, other_addr_2)
            .await;
    };
    block_on(future::join(conn_mgr.start(), test));
}

// Test that connectivity manager will work with multiple addresses even if we
// retry more times than there are addresses.
#[test]
fn multiple_addrs_wrapping() {
    let (other_peer_id, mut peer, pubkey, _) = test_peer(AccountAddress::ZERO);
    let (mut mock, conn_mgr) = TestHarness::new(HashMap::new());

    let test = async move {
        let other_addr_1 = network_address_with_pubkey("/ip4/127.0.0.1/tcp/9091", pubkey);
        let other_addr_2 = network_address_with_pubkey("/ip4/127.0.0.1/tcp/9092", pubkey);
        peer.addresses = vec![other_addr_1.clone(), other_addr_2.clone()];

        // Sending address of other peer
        let update = hashmap! {other_peer_id => peer};
        mock.send_update_discovered_peers(DiscoverySource::OnChainValidatorSet, update)
            .await;

        // Assume that the first listen addr fails to connect.
        mock.trigger_connectivity_check().await;
        mock.trigger_pending_dials().await;
        mock.expect_one_dial_fail(other_peer_id, other_addr_1.clone())
            .await;

        // The second attempt also fails.
        mock.trigger_connectivity_check().await;
        mock.trigger_pending_dials().await;
        mock.expect_one_dial_fail(other_peer_id, other_addr_2).await;

        // Our next attempt should wrap around to the first address.
        mock.trigger_connectivity_check().await;
        mock.trigger_pending_dials().await;
        mock.expect_one_dial_success(other_peer_id, other_addr_1)
            .await;
    };
    block_on(future::join(conn_mgr.start(), test));
}

// Test that connectivity manager will still work when dialing a peer with
// multiple listen addrs and then that peer advertises a smaller number of addrs.
#[test]
fn multiple_addrs_shrinking() {
    let (other_peer_id, mut peer, pubkey, _) = test_peer(AccountAddress::ZERO);
    let (mut mock, conn_mgr) = TestHarness::new(HashMap::new());

    let test = async move {
        let other_addr_1 = network_address_with_pubkey("/ip4/127.0.0.1/tcp/9091", pubkey);
        let other_addr_2 = network_address_with_pubkey("/ip4/127.0.0.1/tcp/9092", pubkey);
        let other_addr_3 = network_address_with_pubkey("/ip4/127.0.0.1/tcp/9093", pubkey);
        peer.addresses = vec![other_addr_1.clone(), other_addr_2, other_addr_3];

        // Sending address of other peer
        let update = hashmap! {other_peer_id => peer.clone()};
        mock.send_update_discovered_peers(DiscoverySource::OnChainValidatorSet, update)
            .await;

        // Assume that the first listen addr fails to connect.
        mock.trigger_connectivity_check().await;
        mock.trigger_pending_dials().await;
        mock.expect_one_dial_fail(other_peer_id, other_addr_1).await;

        let other_addr_4 = network_address_with_pubkey("/ip4/127.0.0.1/tcp/9094", pubkey);
        let other_addr_5 = network_address_with_pubkey("/ip4/127.0.0.1/tcp/9095", pubkey);
        peer.addresses = vec![other_addr_4.clone(), other_addr_5];

        // The peer issues a new, smaller set of listen addrs.
        let update = hashmap! {other_peer_id => peer};
        mock.send_update_discovered_peers(DiscoverySource::OnChainValidatorSet, update)
            .await;

        // After updating the addresses, we should dial the first new address,
        // other_addr_4 in this case.
        mock.trigger_connectivity_check().await;
        mock.trigger_pending_dials().await;
        mock.expect_one_dial_success(other_peer_id, other_addr_4)
            .await;
    };
    block_on(future::join(conn_mgr.start(), test));
}

#[test]
fn public_connection_limit() {
    let mut seeds = HashMap::new();

    for i in 0..=MAX_TEST_CONNECTIONS {
        let (peer_id, peer, _, _) = test_peer(generate_account_address(i));
        seeds.insert(peer_id, peer);
    }

    let (mut mock, conn_mgr) = TestHarness::new(seeds);

    let test = async move {
        // Should receive MAX_TEST_CONNECTIONS for each of the seed peers
        mock.trigger_connectivity_check().await;
        mock.trigger_pending_dials().await;
        mock.expect_num_dials(MAX_TEST_CONNECTIONS).await;

        // Should be expected number of connnections
        assert_eq!(MAX_TEST_CONNECTIONS, mock.get_connected_size().await);

        // Should be no more pending dials, even after a connectivity check.
        mock.trigger_connectivity_check().await;
        assert_eq!(0, mock.get_dial_queue_size().await);
    };
    block_on(future::join(conn_mgr.start(), test));
}

#[test]
fn basic_update_discovered_peers() {
    let mut rng = StdRng::from_seed(TEST_SEED);
    let (mock, mut conn_mgr) = TestHarness::new(HashMap::new());
    let peers_and_metadata = mock.peers_and_metadata.clone();
    let network_id = mock.network_context.network_id();

    // sample some example data
    let peer_id_a = AccountAddress::ZERO;
    let peer_id_b = AccountAddress::ONE;
    let addr_a = network_address("/ip4/127.0.0.1/tcp/9090");
    let addr_b = network_address("/ip4/127.0.0.1/tcp/9091");
    let pubkey_1 = x25519::PrivateKey::generate(&mut rng).public_key();
    let pubkey_2 = x25519::PrivateKey::generate(&mut rng).public_key();

    let pubkeys_1 = hashset! {pubkey_1};
    let pubkeys_2 = hashset! {pubkey_2};
    let pubkeys_1_2 = hashset! {pubkey_1, pubkey_2};

    let peer_a1 = Peer::new(vec![addr_a.clone()], pubkeys_1.clone(), PeerRole::Validator);
    let peer_a2 = Peer::new(vec![addr_a.clone()], pubkeys_2, PeerRole::Validator);
    let peer_b1 = Peer::new(vec![addr_b], pubkeys_1, PeerRole::Validator);
    let peer_a_1_2 = Peer::new(vec![addr_a], pubkeys_1_2, PeerRole::Validator);

    let peers_empty = PeerSet::new();
    let peers_1 = hashmap! {peer_id_a => peer_a1};
    let peers_2 = hashmap! {peer_id_a => peer_a2, peer_id_b => peer_b1.clone()};
    let peers_1_2 = hashmap! {peer_id_a => peer_a_1_2, peer_id_b => peer_b1};

    // basic one peer one discovery source
    conn_mgr.handle_update_discovered_peers(DiscoverySource::OnChainValidatorSet, peers_1.clone());
    verify_trusted_peers(&peers_and_metadata, &network_id, peers_1.clone());

    // same update does nothing
    conn_mgr.handle_update_discovered_peers(DiscoverySource::OnChainValidatorSet, peers_1.clone());
    verify_trusted_peers(&peers_and_metadata, &network_id, peers_1.clone());

    // reset
    conn_mgr
        .handle_update_discovered_peers(DiscoverySource::OnChainValidatorSet, peers_empty.clone());
    verify_trusted_peers(&peers_and_metadata, &network_id, peers_empty.clone());

    // basic union across multiple sources
    conn_mgr.handle_update_discovered_peers(DiscoverySource::OnChainValidatorSet, peers_1.clone());
    verify_trusted_peers(&peers_and_metadata, &network_id, peers_1.clone());
    conn_mgr.handle_update_discovered_peers(DiscoverySource::Config, peers_2);
    verify_trusted_peers(&peers_and_metadata, &network_id, peers_1_2.clone());

    // does nothing even if another source has same set
    conn_mgr
        .handle_update_discovered_peers(DiscoverySource::OnChainValidatorSet, peers_1_2.clone());
    verify_trusted_peers(&peers_and_metadata, &network_id, peers_1_2.clone());
    conn_mgr.handle_update_discovered_peers(DiscoverySource::Config, peers_1_2.clone());
    verify_trusted_peers(&peers_and_metadata, &network_id, peers_1_2.clone());

    // since on-chain and config now contain the same sets, clearing one should do nothing.
    conn_mgr.handle_update_discovered_peers(DiscoverySource::Config, peers_empty.clone());
    verify_trusted_peers(&peers_and_metadata, &network_id, peers_1_2.clone());

    // reset
    conn_mgr
        .handle_update_discovered_peers(DiscoverySource::OnChainValidatorSet, peers_empty.clone());
    verify_trusted_peers(&peers_and_metadata, &network_id, peers_empty.clone());

    // empty update again does nothing
    conn_mgr.handle_update_discovered_peers(DiscoverySource::Config, peers_empty.clone());
    verify_trusted_peers(&peers_and_metadata, &network_id, peers_empty.clone());
}

#[tokio::test(flavor = "multi_thread")]
async fn test_stale_peers_unknown_inbound() {
    // Create a connectivity manager with mutual authentication disabled
    let (mut mock, mut connectivity_manager) = TestHarness::new(HashMap::new());
    connectivity_manager.mutual_authentication = false;

    // Verify we have no trusted peers
    let network_context = mock.network_context;
    let trusted_peers = mock
        .peers_and_metadata
        .get_trusted_peers(&network_context.network_id())
        .unwrap();
    assert!(trusted_peers.is_empty());

    // Create and connect peer 1 (an unknown outbound connection)
    let peer_id_1 = PeerId::random();
    let connection_metadata_1 = ConnectionMetadata::mock_with_role_and_origin(
        peer_id_1,
        PeerRole::Unknown,
        ConnectionOrigin::Outbound,
    );
    let connection_notification = ConnectionNotification::NewPeer(
        connection_metadata_1.clone(),
        network_context.network_id(),
    );
    connectivity_manager.handle_control_notification(connection_notification);

    // Create and connect peer 2 (an unknown inbound connection)
    let peer_id_2 = PeerId::random();
    let connection_metadata = ConnectionMetadata::mock_with_role_and_origin(
        peer_id_2,
        PeerRole::Unknown,
        ConnectionOrigin::Inbound,
    );
    let connection_notification =
        ConnectionNotification::NewPeer(connection_metadata, network_context.network_id());
    connectivity_manager.handle_control_notification(connection_notification);

    // Verify we have 2 peers
    assert_eq!(connectivity_manager.get_connected_peers().len(), 2);

    // Close the stale connections and verify that only peer 1 is disconnected
    tokio::join!(
        connectivity_manager.close_stale_connections(),
        mock.expect_disconnect_fail(peer_id_1, connection_metadata_1.addr)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn test_stale_peers_vfn_inbound() {
    // Create a connectivity manager with mutual authentication disabled
    let (mut mock, mut connectivity_manager) = TestHarness::new(HashMap::new());
    connectivity_manager.mutual_authentication = false;

    // Verify we have no trusted peers
    let network_context = mock.network_context;
    let trusted_peers = mock
        .peers_and_metadata
        .get_trusted_peers(&network_context.network_id())
        .unwrap();
    assert!(trusted_peers.is_empty());

    // Create and connect peer 1 (a vfn inbound connection)
    let peer_id_1 = PeerId::random();
    let connection_metadata = ConnectionMetadata::mock_with_role_and_origin(
        peer_id_1,
        PeerRole::ValidatorFullNode,
        ConnectionOrigin::Inbound,
    );
    let connection_notification =
        ConnectionNotification::NewPeer(connection_metadata, network_context.network_id());
    connectivity_manager.handle_control_notification(connection_notification);

    // Create and connect peer 2 (a validator outbound connection)
    let peer_id_2 = PeerId::random();
    let connection_metadata_2 = ConnectionMetadata::mock_with_role_and_origin(
        peer_id_2,
        PeerRole::Validator,
        ConnectionOrigin::Outbound,
    );
    let connection_notification = ConnectionNotification::NewPeer(
        connection_metadata_2.clone(),
        network_context.network_id(),
    );
    connectivity_manager.handle_control_notification(connection_notification);

    // Verify we have 2 peers
    assert_eq!(connectivity_manager.get_connected_peers().len(), 2);

    // Close the stale connections and verify that only peer 2 is disconnected
    tokio::join!(
        connectivity_manager.close_stale_connections(),
        mock.expect_disconnect_fail(peer_id_2, connection_metadata_2.addr)
    );
}

#[tokio::test]
async fn test_allow_list_filters_peers_to_dial() {
    // Create test peers
    let (peer_id_1, peer_1, _, _) = test_peer(AccountAddress::random());
    let (peer_id_2, peer_2, _, _) = test_peer(AccountAddress::random());
    let (peer_id_3, peer_3, _, _) = test_peer(AccountAddress::random());

    // Create an allow list (with peer 1 and peer 2)
    let allow_list = hashset! { peer_id_1, peer_id_2 };
    let access_control_policy = Some(Arc::new(AccessControlPolicy::AllowList(allow_list)));

    // Create a connectivity manager with the allow list
    let seeds = hashmap! {
        peer_id_1 => peer_1,
        peer_id_2 => peer_2,
        peer_id_3 => peer_3,
    };
    let mut connectivity_manager =
        create_connectivity_manager_with_policy(seeds, access_control_policy);

    // Get the peers to dial
    let peers_to_dial = connectivity_manager.choose_peers_to_dial().await;
    let peer_ids_to_dial: HashSet<_> = peers_to_dial.iter().map(|(id, _)| *id).collect();

    // Verify that only peer 1 and peer 2 are in the list
    assert_eq!(peer_ids_to_dial.len(), 2);
    assert!(peer_ids_to_dial.contains(&peer_id_1) && peer_ids_to_dial.contains(&peer_id_2));
    assert!(
        !peer_ids_to_dial.contains(&peer_id_3),
        "Peer 3 should not be in the dial list!"
    );
}

#[tokio::test]
async fn test_block_list_filters_peers_to_dial() {
    // Create test peers
    let (peer_id_1, peer_1, _, _) = test_peer(AccountAddress::random());
    let (peer_id_2, peer_2, _, _) = test_peer(AccountAddress::random());
    let (peer_id_3, peer_3, _, _) = test_peer(AccountAddress::random());

    // Create a block list with peer 3
    let block_list = hashset! { peer_id_3 };
    let access_control_policy = Some(Arc::new(AccessControlPolicy::BlockList(block_list)));

    // Create a connectivity manager with the block list
    let seeds = hashmap! {
        peer_id_1 => peer_1,
        peer_id_2 => peer_2,
        peer_id_3 => peer_3,
    };
    let mut connectivity_manager =
        create_connectivity_manager_with_policy(seeds, access_control_policy);

    // Get the peers to dial
    let peers_to_dial = connectivity_manager.choose_peers_to_dial().await;
    let peer_ids_to_dial: HashSet<_> = peers_to_dial.iter().map(|(id, _)| *id).collect();

    // Verify that peer_3 is not in the list (it should be blocked)
    assert_eq!(peer_ids_to_dial.len(), 2);
    assert!(peer_ids_to_dial.contains(&peer_id_1) && peer_ids_to_dial.contains(&peer_id_2));
    assert!(
        !peer_ids_to_dial.contains(&peer_id_3),
        "The blocked peer should not be in the dial list!"
    );
}

#[tokio::test]
async fn test_no_policy_dials_all_peers() {
    // Create test peers
    let (peer_id_1, peer_1, _, _) = test_peer(AccountAddress::random());
    let (peer_id_2, peer_2, _, _) = test_peer(AccountAddress::random());
    let (peer_id_3, peer_3, _, _) = test_peer(AccountAddress::random());

    // Create connectivity manager with no access control policy
    let seeds = hashmap! {
        peer_id_1 => peer_1,
        peer_id_2 => peer_2,
        peer_id_3 => peer_3,
    };
    let mut connectivity_manager = create_connectivity_manager_with_policy(seeds, None);

    // Get the peers to dial
    let peers_to_dial = connectivity_manager.choose_peers_to_dial().await;
    let peer_ids_to_dial: HashSet<_> = peers_to_dial.iter().map(|(id, _)| *id).collect();

    // Verify that all peers can be dialed
    assert_eq!(peer_ids_to_dial.len(), 3);
    for peer_id in &[peer_id_1, peer_id_2, peer_id_3] {
        assert!(peer_ids_to_dial.contains(peer_id));
    }
}

/// Creates a connectivity manager with the given access control policy
fn create_connectivity_manager_with_policy(
    seeds: PeerSet,
    access_control_policy: Option<Arc<AccessControlPolicy>>,
) -> ConnectivityManager<FixedInterval> {
    // Create the channels for the connectivity manager
    let network_context = NetworkContext::mock();
    let (connection_reqs_tx, _) = aptos_channel::new(QueueStyle::FIFO, 1, None);
    let (_, connection_notifs_rx) = conn_notifs_channel::new();
    let (_, conn_mgr_reqs_rx) = aptos_channels::new_test(0);

    // Create the connectivity manager
    ConnectivityManager::new(
        network_context,
        TimeService::mock(),
        PeersAndMetadata::new(&[network_context.network_id()]),
        seeds,
        ConnectionRequestSender::new(connection_reqs_tx),
        connection_notifs_rx,
        conn_mgr_reqs_rx,
        CONNECTIVITY_CHECK_INTERVAL,
        FixedInterval::new(CONNECTION_DELAY),
        MAX_CONNECTION_DELAY,
        Some(MAX_TEST_CONNECTIONS),
        true, /* mutual_authentication */
        true, /* enable_latency_aware_dialing */
        access_control_policy,
        2, /* num_dials_before_backoff */
        2, /* max_parallel_peer_latency_pings */
    )
}

/// Verifies that the trusted peers match the expected set
fn verify_trusted_peers(
    peers_and_metadata: &Arc<PeersAndMetadata>,
    network_id: &NetworkId,
    expected_peer_set: HashMap<AccountAddress, Peer>,
) {
    assert_eq!(
        peers_and_metadata.get_trusted_peers(network_id).unwrap(),
        expected_peer_set
    );
}

#[tokio::test]
async fn test_phase2_live_pq_upgrade_reconnect() {
    use crate::{
        noise::HandshakeSuite,
        protocols::wire::handshake::v1::{MessagingProtocolVersion, ProtocolIdSet},
        transport::ConnectionId,
    };
    use aptos_crypto::{
        ml_kem::{PqNoiseSuite, PqPrivateKey},
        test_utils::TEST_SEED,
        Uniform,
    };
    use futures::FutureExt;
    use rand::{rngs::StdRng, SeedableRng};

    let mut rng = StdRng::from_seed(TEST_SEED);
    let local_peer_id = PeerId::from_hex_literal("0x1").unwrap();
    let higher_peer_id = PeerId::from_hex_literal("0x2").unwrap();
    let lower_peer_id = PeerId::from_hex_literal("0x0").unwrap();
    let network_context = NetworkContext::mock_with_peer_id(local_peer_id);
    let network_id = network_context.network_id();
    let peers_and_metadata = PeersAndMetadata::new(&[network_id]);
    let (connection_reqs_tx, mut connection_reqs_rx) =
        aptos_channel::new(QueueStyle::FIFO, 8, None);
    let (_, connection_notifs_rx) = conn_notifs_channel::new();
    let (_, conn_mgr_reqs_rx) = aptos_channels::new_test(0);

    let local_x = x25519::PrivateKey::generate(&mut rng).public_key();
    let higher_x = x25519::PrivateKey::generate(&mut rng).public_key();
    let lower_x = x25519::PrivateKey::generate(&mut rng).public_key();
    let local_pq =
        PqPrivateKey::generate(PqNoiseSuite::X25519MlKem768AesGcmSha256, &mut rng).public_key();
    let higher_pq =
        PqPrivateKey::generate(PqNoiseSuite::X25519MlKem768AesGcmSha256, &mut rng).public_key();
    let lower_pq =
        PqPrivateKey::generate(PqNoiseSuite::X25519MlKem768AesGcmSha256, &mut rng).public_key();

    let mut cm = ConnectivityManager::new(
        network_context,
        TimeService::mock(),
        peers_and_metadata,
        HashMap::new(),
        ConnectionRequestSender::new(connection_reqs_tx),
        connection_notifs_rx,
        conn_mgr_reqs_rx,
        CONNECTIVITY_CHECK_INTERVAL,
        FixedInterval::new(CONNECTION_DELAY),
        MAX_CONNECTION_DELAY,
        Some(MAX_TEST_CONNECTIONS),
        true,
        false,
        None,
        2,
        2,
    );
    cm.set_local_pq_suites(
        [PqNoiseSuite::X25519MlKem768AesGcmSha256]
            .into_iter()
            .collect(),
    );

    // Connect both higher_peer_id and lower_peer_id over classical Noise_IK_25519.
    cm.connected.insert(
        higher_peer_id,
        ConnectionMetadata::mock_with_role_and_origin(
            higher_peer_id,
            PeerRole::Validator,
            ConnectionOrigin::Outbound,
        ),
    );
    cm.connected.insert(
        lower_peer_id,
        ConnectionMetadata::mock_with_role_and_origin(
            lower_peer_id,
            PeerRole::Validator,
            ConnectionOrigin::Inbound,
        ),
    );

    // 1. Only remote peers publish PQ keys (self has NOT published yet) -> must NOT disconnect.
    cm.handle_update_discovered_peers(DiscoverySource::OnChainValidatorSet, hashmap! {
        local_peer_id => Peer::new(vec![], [local_x].into_iter().collect(), PeerRole::Validator),
        higher_peer_id => Peer::new_with_pq(vec![], [higher_x].into_iter().collect(), [higher_pq.clone()].into_iter().collect(), PeerRole::Validator),
        lower_peer_id => Peer::new_with_pq(vec![], [lower_x].into_iter().collect(), [lower_pq.clone()].into_iter().collect(), PeerRole::Validator),
    });
    cm.close_stale_connections().await;
    assert!(connection_reqs_rx.next().now_or_never().is_none());

    // 2. Self ALSO publishes PQ key -> lower-PeerId tie-breaker disconnects ONLY higher_peer_id.
    cm.handle_update_discovered_peers(DiscoverySource::OnChainValidatorSet, hashmap! {
        local_peer_id => Peer::new_with_pq(vec![], [local_x].into_iter().collect(), [local_pq].into_iter().collect(), PeerRole::Validator),
        higher_peer_id => Peer::new_with_pq(vec![], [higher_x].into_iter().collect(), [higher_pq].into_iter().collect(), PeerRole::Validator),
        lower_peer_id => Peer::new_with_pq(vec![], [lower_x].into_iter().collect(), [lower_pq].into_iter().collect(), PeerRole::Validator),
    });
    let (_, req) = futures::future::join(cm.close_stale_connections(), async {
        let req = connection_reqs_rx.next().await.unwrap();
        match req {
            ConnectionRequest::DisconnectPeer(peer_id, DisconnectReason::StaleConnection, tx) => {
                let _ = tx.send(Ok(()));
                peer_id
            },
            other => panic!("unexpected ConnectionRequest: {:?}", other),
        }
    })
    .await;
    assert_eq!(req, higher_peer_id);
    // lower_peer_id must NOT be disconnected (remote has lower PeerId and initiates upgrade).
    assert!(connection_reqs_rx.next().now_or_never().is_none());

    // 3. Once higher_peer_id reconnects over hybrid pqIK, no further disconnect occurs.
    cm.connected.insert(
        higher_peer_id,
        ConnectionMetadata::new_with_handshake_suite(
            higher_peer_id,
            ConnectionId::from(99),
            NetworkAddress::mock(),
            ConnectionOrigin::Outbound,
            MessagingProtocolVersion::V1,
            ProtocolIdSet::empty(),
            PeerRole::Validator,
            HandshakeSuite::HybridX25519MlKem768,
        ),
    );
    cm.close_stale_connections().await;
    assert!(connection_reqs_rx.next().now_or_never().is_none());
}

/// Peers that advertise a PQ key but stay on classical connections (e.g., because they were rolled
/// back to `classical_only`) must not be disconnected repeatedly, or block upgrades of other peers.
#[tokio::test]
async fn test_pq_upgrade_attempts_back_off() {
    use aptos_crypto::{
        ml_kem::{PqNoiseSuite, PqPrivateKey},
        test_utils::TEST_SEED,
        Uniform,
    };
    use rand::{rngs::StdRng, SeedableRng};

    let mut rng = StdRng::from_seed(TEST_SEED);
    let suite = PqNoiseSuite::X25519MlKem768AesGcmSha256;
    let local_peer_id = PeerId::from_hex_literal("0x1").unwrap();
    let peer_a = PeerId::from_hex_literal("0x2").unwrap();
    let peer_b = PeerId::from_hex_literal("0x3").unwrap();
    let network_context = NetworkContext::mock_with_peer_id(local_peer_id);
    let network_id = network_context.network_id();
    let peers_and_metadata = PeersAndMetadata::new(&[network_id]);
    let (connection_reqs_tx, mut connection_reqs_rx) =
        aptos_channel::new(QueueStyle::FIFO, 8, None);
    let (_, connection_notifs_rx) = conn_notifs_channel::new();
    let (_, conn_mgr_reqs_rx) = aptos_channels::new_test(0);
    let time_service = MockTimeService::new();

    let mut cm = ConnectivityManager::new(
        network_context,
        time_service.clone().into(),
        peers_and_metadata.clone(),
        HashMap::new(),
        ConnectionRequestSender::new(connection_reqs_tx),
        connection_notifs_rx,
        conn_mgr_reqs_rx,
        CONNECTIVITY_CHECK_INTERVAL,
        FixedInterval::new(CONNECTION_DELAY),
        MAX_CONNECTION_DELAY,
        Some(MAX_TEST_CONNECTIONS),
        true,
        false,
        None,
        2,
        2,
    );
    cm.set_local_pq_suites([suite].into_iter().collect());

    let mut new_peer = || {
        Peer::new_with_pq(
            vec![],
            [x25519::PrivateKey::generate(&mut rng).public_key()]
                .into_iter()
                .collect(),
            [PqPrivateKey::generate(suite, &mut rng).public_key()]
                .into_iter()
                .collect(),
            PeerRole::Validator,
        )
    };
    let local_peer = new_peer();
    let peers = hashmap! {
        local_peer_id => local_peer.clone(),
        peer_a => new_peer(),
        peer_b => new_peer(),
    };

    // The published local keys must be shared with the transport
    assert_eq!(
        peers_and_metadata.get_published_local_pq_keys(&network_id),
        None
    );
    cm.handle_update_discovered_peers(DiscoverySource::OnChainValidatorSet, peers.clone());
    assert_eq!(
        peers_and_metadata.get_published_local_pq_keys(&network_id),
        Some(local_peer.pq_keys)
    );

    // Both connections always remain classical
    for peer_id in [peer_a, peer_b] {
        cm.connected.insert(
            peer_id,
            ConnectionMetadata::mock_with_role_and_origin(
                peer_id,
                PeerRole::Validator,
                ConnectionOrigin::Inbound,
            ),
        );
    }

    // Runs a connectivity check and returns the peer that was disconnected (if any)
    macro_rules! check {
        () => {{
            let respond = async {
                match tokio::time::timeout(Duration::from_millis(200), connection_reqs_rx.next())
                    .await
                {
                    Ok(Some(ConnectionRequest::DisconnectPeer(peer_id, _, tx))) => {
                        let _ = tx.send(Ok(()));
                        Some(peer_id)
                    },
                    Ok(other) => panic!("unexpected ConnectionRequest: {:?}", other),
                    Err(_) => None,
                }
            };
            futures::future::join(cm.close_stale_connections(), respond)
                .await
                .1
        }};
    }

    // Each peer is tried once, and then they're left alone
    assert_eq!(check!(), Some(peer_a));
    assert_eq!(check!(), Some(peer_b));
    assert_eq!(check!(), None);

    // They're retried after the initial delay, and then the delay doubles
    time_service.advance(Duration::from_secs(600));
    assert_eq!(check!(), Some(peer_a));
    assert_eq!(check!(), Some(peer_b));
    time_service.advance(Duration::from_secs(600));
    assert_eq!(check!(), None);
    time_service.advance(Duration::from_secs(600));
    assert_eq!(check!(), Some(peer_a));
    assert_eq!(check!(), Some(peer_b));
    assert_eq!(check!(), None);

    // Publishing a new key triggers an immediate retry for that peer only
    let mut new_peers = peers;
    new_peers.insert(peer_b, new_peer());
    cm.handle_update_discovered_peers(DiscoverySource::OnChainValidatorSet, new_peers);
    assert_eq!(check!(), Some(peer_b));
    assert_eq!(check!(), None);

    // If the local node disappears from discovery, no local keys are published
    cm.handle_update_discovered_peers(DiscoverySource::OnChainValidatorSet, HashMap::new());
    assert_eq!(
        peers_and_metadata.get_published_local_pq_keys(&network_id),
        None
    );
}

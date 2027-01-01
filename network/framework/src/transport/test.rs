// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

use crate::{
    application::storage::PeersAndMetadata,
    protocols::wire::handshake::v1::{MessagingProtocolVersion, ProtocolId, ProtocolIdSet},
    testutils,
    transport::*,
};
use aptos_config::config::{Peer, PeerRole, PeerSet, HANDSHAKE_VERSION};
use aptos_crypto::{test_utils::TEST_SEED, traits::Uniform, x25519, x25519::PrivateKey};
use aptos_netcore::{
    framing::{read_u16frame, write_u16frame},
    transport::{memory, ConnectionOrigin, Transport},
};
use aptos_time_service::MockTimeService;
use aptos_types::{
    account_address::AccountAddress,
    chain_id::ChainId,
    network_address::{NetworkAddress, Protocol::*},
    PeerId,
};
use bytes::{Bytes, BytesMut};
use futures::{future, io::AsyncWriteExt, stream::StreamExt};
use rand::{rngs::StdRng, SeedableRng};
use std::{io, iter::FromIterator, sync::Arc};
use tokio::runtime::Runtime;

/// Helper to add the trusted peer to the set
fn add_trusted_peer(
    trusted_peers: &mut PeerSet,
    peer_id: PeerId,
    private_key: &x25519::PrivateKey,
    role: PeerRole,
) {
    let pubkey_set = [private_key.public_key()].iter().copied().collect();
    let peer = Peer::new(Vec::new(), pubkey_set, role);
    trusted_peers.insert(peer_id, peer);
}

enum Auth {
    Mutual,
    MaybeMutual,
    ServerOnly,
}

fn setup<TTransport>(
    base_transport: TTransport,
    auth: Auth,
) -> (
    Runtime,
    MockTimeService,
    (PeerId, AptosNetTransport<TTransport>),
    (PeerId, AptosNetTransport<TTransport>),
    Arc<PeersAndMetadata>,
    ProtocolIdSet,
)
where
    TTransport: Transport<Error = io::Error> + Clone,
    TTransport::Output: TSocket,
    TTransport::Outbound: Send + 'static,
    TTransport::Inbound: Send + 'static,
    TTransport::Listener: Send + 'static,
{
    let rt = Runtime::new().unwrap();
    let time_service = TimeService::mock();

    let mut rng = StdRng::from_seed(TEST_SEED);
    let listener_key = x25519::PrivateKey::generate(&mut rng);
    let dialer_key = x25519::PrivateKey::generate(&mut rng);

    let (
        listener_network_context,
        dialer_network_context,
        listener_auth_mode,
        dialer_auth_mode,
        peers_and_metadata,
    ) = match auth {
        Auth::Mutual => {
            // Create the dialer and listener network contexts
            let (dialer_network_context, listener_network_context, peers_and_metadata) =
                testutils::create_client_server_network_context(None, None, None);

            // Add the trusted peers
            let network_id = listener_network_context.network_id();
            let dialer = (
                dialer_network_context.peer_id(),
                &dialer_key,
                PeerRole::Validator,
            );
            let listener = (
                listener_network_context.peer_id(),
                &listener_key,
                PeerRole::Validator,
            );
            insert_trusted_peers(&peers_and_metadata, network_id, vec![dialer, listener]);

            (
                listener_network_context,
                dialer_network_context,
                HandshakeAuthMode::mutual(peers_and_metadata.clone()),
                HandshakeAuthMode::mutual(peers_and_metadata.clone()),
                peers_and_metadata,
            )
        },
        Auth::MaybeMutual => {
            // Create the dialer and listener network contexts
            let (dialer_network_context, listener_network_context, peers_and_metadata) =
                testutils::create_client_server_network_context(
                    Some(dialer_key.public_key()),
                    Some(listener_key.public_key()),
                    None,
                );

            // Add the trusted peers
            let network_id = listener_network_context.network_id();
            let dialer = (
                dialer_network_context.peer_id(),
                &dialer_key,
                PeerRole::Validator,
            );
            let listener = (
                listener_network_context.peer_id(),
                &listener_key,
                PeerRole::Validator,
            );
            insert_trusted_peers(&peers_and_metadata, network_id, vec![dialer, listener]);

            (
                listener_network_context,
                dialer_network_context,
                HandshakeAuthMode::maybe_mutual(peers_and_metadata.clone()),
                HandshakeAuthMode::maybe_mutual(peers_and_metadata.clone()),
                peers_and_metadata,
            )
        },
        Auth::ServerOnly => {
            // Create the dialer and listener network contexts
            let (dialer_network_context, listener_network_context, peers_and_metadata) =
                testutils::create_client_server_network_context(
                    Some(dialer_key.public_key()),
                    Some(listener_key.public_key()),
                    None,
                );

            // Get the network ID
            let network_id = listener_network_context.network_id();

            (
                listener_network_context,
                dialer_network_context,
                HandshakeAuthMode::server_only(&[network_id]),
                HandshakeAuthMode::server_only(&[network_id]),
                peers_and_metadata,
            )
        },
    };

    let supported_protocols =
        ProtocolIdSet::from_iter([ProtocolId::ConsensusRpcBcs, ProtocolId::DiscoveryDirectSend]);
    let chain_id = ChainId::default();
    let listener_transport = AptosNetTransport::new(
        base_transport.clone(),
        listener_network_context,
        time_service.clone(),
        listener_key,
        listener_auth_mode,
        HANDSHAKE_VERSION,
        chain_id,
        supported_protocols.clone(),
        false, /* Disable proxy protocol */
    );

    let dialer_transport = AptosNetTransport::new(
        base_transport,
        dialer_network_context,
        time_service.clone(),
        dialer_key,
        dialer_auth_mode,
        HANDSHAKE_VERSION,
        chain_id,
        supported_protocols.clone(),
        false, /* Disable proxy protocol */
    );

    (
        rt,
        time_service.into_mock(),
        (listener_network_context.peer_id(), listener_transport),
        (dialer_network_context.peer_id(), dialer_transport),
        peers_and_metadata,
        supported_protocols,
    )
}

async fn write_read_msg(socket: &mut impl TSocket, msg: &[u8]) -> Bytes {
    write_u16frame(socket, msg).await.unwrap();
    socket.flush().await.unwrap();

    let mut buf = BytesMut::new();
    read_u16frame(socket, &mut buf).await.unwrap();
    buf.freeze()
}

/// Check that the network address matches the format
/// `"/memory/<port>/noise-ik/<pubkey>/handshake/<version>"`
fn expect_memory_noise_addr(addr: &NetworkAddress) {
    assert!(
        matches!(addr.as_slice(), [Memory(_), NoiseIK(_), Handshake(_)]),
        "addr: '{}'",
        addr
    );
}

/// Check that the network address matches the format
/// `"/ip4/<ipaddr>/tcp/<port>/noise-ik/<pubkey>/handshake/<version>"`
fn expect_ip4_tcp_noise_addr(addr: &NetworkAddress) {
    assert!(
        matches!(addr.as_slice(), [Ip4(_), Tcp(_), NoiseIK(_), Handshake(_)]),
        "addr: '{}'",
        addr
    );
}

fn test_transport_success<TTransport>(
    base_transport: TTransport,
    auth: Auth,
    listen_addr: &str,
    expect_formatted_addr: fn(&NetworkAddress),
) where
    TTransport: Transport<Error = io::Error> + Clone,
    TTransport::Output: TSocket,
    TTransport::Outbound: Send + 'static,
    TTransport::Inbound: Send + 'static,
    TTransport::Listener: Send + 'static,
{
    let (
        rt,
        _mock_time,
        (listener_peer_id, listener_transport),
        (dialer_peer_id, dialer_transport),
        _,
        supported_protocols,
    ) = setup(base_transport, auth);

    let _guard = rt.enter();
    let (mut inbounds, listener_addr) = listener_transport
        .listen_on(listen_addr.parse().unwrap())
        .unwrap();
    expect_formatted_addr(&listener_addr);
    let supported_protocols_clone = supported_protocols.clone();

    // we accept the dialer's inbound connection, check the connection metadata,
    // and verify that the upgraded socket actually works (sends and receives
    // bytes).
    let listener_task = async move {
        // accept one inbound connection from dialer
        let (inbound, _dialer_addr) = inbounds.next().await.unwrap().unwrap();
        let mut conn = inbound.await.unwrap();

        // check connection metadata
        assert_eq!(conn.metadata.remote_peer_id, dialer_peer_id);
        expect_formatted_addr(&conn.metadata.addr);
        assert_eq!(conn.metadata.origin, ConnectionOrigin::Inbound);
        assert_eq!(
            conn.metadata.messaging_protocol,
            MessagingProtocolVersion::V1
        );
        assert_eq!(
            conn.metadata.application_protocols,
            supported_protocols_clone,
        );

        // test the socket works
        let msg = write_read_msg(&mut conn.socket, b"foobar").await;
        assert_eq!(&msg, b"barbaz".as_ref());
        conn.socket.close().await.unwrap();
    };

    // dial the listener, check the connection metadata, and verify that the
    // upgraded socket actually works (sends and receives bytes).
    let dialer_task = async move {
        // dial listener
        let mut conn = dialer_transport
            .dial(listener_peer_id, listener_addr.clone())
            .unwrap()
            .await
            .unwrap();

        // check connection metadata
        assert_eq!(conn.metadata.remote_peer_id, listener_peer_id);
        assert_eq!(conn.metadata.addr, listener_addr);
        assert_eq!(conn.metadata.origin, ConnectionOrigin::Outbound);
        assert_eq!(
            conn.metadata.messaging_protocol,
            MessagingProtocolVersion::V1
        );
        assert_eq!(conn.metadata.application_protocols, supported_protocols);

        // test the socket works
        let msg = write_read_msg(&mut conn.socket, b"barbaz").await;
        assert_eq!(&msg, b"foobar".as_ref());
        conn.socket.close().await.unwrap();
    };

    rt.block_on(future::join(listener_task, dialer_task));
}

fn test_transport_rejects_unauthed_dialer<TTransport>(
    base_transport: TTransport,
    listen_addr: &str,
    expect_formatted_addr: fn(&NetworkAddress),
) where
    TTransport: Transport<Error = io::Error> + Clone,
    TTransport::Output: TSocket,
    TTransport::Outbound: Send + 'static,
    TTransport::Inbound: Send + 'static,
    TTransport::Listener: Send + 'static,
{
    let (
        rt,
        _mock_time,
        (listener_peer_id, listener_transport),
        (dialer_peer_id, dialer_transport),
        peers_and_metadata,
        _supported_protocols,
    ) = setup(base_transport, Auth::Mutual);

    // remove dialer from trusted_peers set
    let network_id = peers_and_metadata.get_registered_networks().next().unwrap();
    let mut trusted_peers = peers_and_metadata.get_trusted_peers(&network_id).unwrap();
    trusted_peers.remove(&dialer_peer_id).unwrap();
    peers_and_metadata
        .set_trusted_peers(&network_id, trusted_peers)
        .unwrap();

    let _guard = rt.enter();
    let (mut inbounds, listener_addr) = listener_transport
        .listen_on(listen_addr.parse().unwrap())
        .unwrap();
    expect_formatted_addr(&listener_addr);

    // we try to accept one inbound connection from the dialer. however, the
    // connection upgrade should fail because the dialer is not authenticated
    // (not in the trusted peers set).
    let listener_task = async move {
        let (inbound, _dialer_addr) = inbounds.next().await.unwrap().unwrap();
        inbound
            .await
            .expect_err("should fail because the dialer is not a trusted peer");
    };

    // we attempt to dial the listener. however, the connection upgrade should
    // fail because we are not authenticated.
    let dialer_task = async move {
        // dial listener
        let fut_upgrade = dialer_transport
            .dial(listener_peer_id, listener_addr.clone())
            .unwrap();
        fut_upgrade
            .await
            .expect_err("should fail because listener rejects our unauthed connection");
    };

    rt.block_on(future::join(listener_task, dialer_task));
}

fn test_transport_maybe_mutual<TTransport>(
    base_transport: TTransport,
    listen_addr: &str,
    expect_formatted_addr: fn(&NetworkAddress),
) where
    TTransport: Transport<Error = io::Error> + Clone,
    TTransport::Output: TSocket,
    TTransport::Outbound: Send + 'static,
    TTransport::Inbound: Send + 'static,
    TTransport::Listener: Send + 'static,
{
    let (
        rt,
        _mock_time,
        (listener_peer_id, listener_transport),
        (dialer_peer_id, dialer_transport),
        peers_and_metadata,
        supported_protocols,
    ) = setup(base_transport, Auth::MaybeMutual);

    let _guard = rt.enter();
    let (mut inbounds, listener_addr) = listener_transport
        .listen_on(listen_addr.parse().unwrap())
        .unwrap();
    expect_formatted_addr(&listener_addr);
    let supported_protocols_clone = supported_protocols.clone();

    // we accept the dialer's inbound connection, check the connection metadata,
    // and verify that the upgraded socket actually works (sends and receives
    // bytes).
    let network_id = peers_and_metadata.get_registered_networks().next().unwrap();
    let listener_task = async move {
        // accept one inbound connection from dialer
        let (inbound, _dialer_addr) = inbounds.next().await.unwrap().unwrap();
        let mut conn = inbound.await.unwrap();

        // check connection metadata
        assert_eq!(conn.metadata.remote_peer_id, dialer_peer_id);
        expect_formatted_addr(&conn.metadata.addr);
        assert_eq!(conn.metadata.origin, ConnectionOrigin::Inbound);
        assert_eq!(
            conn.metadata.messaging_protocol,
            MessagingProtocolVersion::V1
        );
        assert_eq!(
            conn.metadata.application_protocols,
            supported_protocols_clone,
        );
        assert_eq!(
            conn.metadata.role,
            peers_and_metadata
                .get_trusted_peers(&network_id)
                .unwrap()
                .get(&conn.metadata.remote_peer_id)
                .unwrap()
                .role
        );

        // test the socket works
        let msg = write_read_msg(&mut conn.socket, b"foobar").await;
        assert_eq!(&msg, b"barbaz".as_ref());
        conn.socket.close().await.unwrap();

        // Clear the trusted peers and see that we can still connect to the remote but with it
        // being untrusted
        peers_and_metadata
            .set_trusted_peers(&network_id, PeerSet::new())
            .unwrap();

        // accept one inbound connection from dialer
        let (inbound, _dialer_addr) = inbounds.next().await.unwrap().unwrap();
        let mut conn = inbound.await.unwrap();

        // check connection metadata
        assert_eq!(conn.metadata.remote_peer_id, dialer_peer_id);
        expect_formatted_addr(&conn.metadata.addr);
        assert_eq!(conn.metadata.origin, ConnectionOrigin::Inbound);
        assert_eq!(
            conn.metadata.messaging_protocol,
            MessagingProtocolVersion::V1
        );
        assert_eq!(
            conn.metadata.application_protocols,
            supported_protocols_clone,
        );
        assert_eq!(conn.metadata.role, PeerRole::Unknown);

        // test the socket works
        let msg = write_read_msg(&mut conn.socket, b"foobar").await;
        assert_eq!(&msg, b"barbaz".as_ref());
        conn.socket.close().await.unwrap();
    };

    // dial the listener, check the connection metadata, and verify that the
    // upgraded socket actually works (sends and receives bytes).
    let dialer_task = async move {
        // dial listener
        let mut conn = dialer_transport
            .dial(listener_peer_id, listener_addr.clone())
            .unwrap()
            .await
            .unwrap();

        // check connection metadata
        assert_eq!(conn.metadata.remote_peer_id, listener_peer_id);
        assert_eq!(conn.metadata.addr, listener_addr);
        assert_eq!(conn.metadata.origin, ConnectionOrigin::Outbound);
        assert_eq!(
            conn.metadata.messaging_protocol,
            MessagingProtocolVersion::V1
        );
        assert_eq!(conn.metadata.application_protocols, supported_protocols);

        // test the socket works
        let msg = write_read_msg(&mut conn.socket, b"barbaz").await;
        assert_eq!(&msg, b"foobar".as_ref());
        conn.socket.close().await.unwrap();

        // Dial again as an "untrusted" dialer

        // dial listener
        let mut conn = dialer_transport
            .dial(listener_peer_id, listener_addr.clone())
            .unwrap()
            .await
            .unwrap();

        // check connection metadata
        assert_eq!(conn.metadata.remote_peer_id, listener_peer_id);
        assert_eq!(conn.metadata.addr, listener_addr);
        assert_eq!(conn.metadata.origin, ConnectionOrigin::Outbound);
        assert_eq!(
            conn.metadata.messaging_protocol,
            MessagingProtocolVersion::V1
        );
        assert_eq!(conn.metadata.application_protocols, supported_protocols);

        // test the socket works
        let msg = write_read_msg(&mut conn.socket, b"barbaz").await;
        assert_eq!(&msg, b"foobar".as_ref());
        conn.socket.close().await.unwrap();
    };

    rt.block_on(future::join(listener_task, dialer_task));
}

////////////////////////////////////////
// AptosNetTransport<MemoryTransport> //
////////////////////////////////////////

#[test]
fn test_memory_transport_mutual_auth() {
    test_transport_success(
        memory::MemoryTransport,
        Auth::Mutual,
        "/memory/0",
        expect_memory_noise_addr,
    );
}

#[test]
fn test_memory_transport_server_only_auth() {
    test_transport_success(
        memory::MemoryTransport,
        Auth::ServerOnly,
        "/memory/0",
        expect_memory_noise_addr,
    );
}

#[test]
fn test_memory_transport_rejects_unauthed_dialer() {
    test_transport_rejects_unauthed_dialer(
        memory::MemoryTransport,
        "/memory/0",
        expect_memory_noise_addr,
    );
}

#[test]
fn test_memory_transport_maybe_mutual() {
    test_transport_maybe_mutual(
        memory::MemoryTransport,
        "/memory/0",
        expect_memory_noise_addr,
    );
}

/////////////////////////////////////
// AptosNetTransport<TcpTransport> //
/////////////////////////////////////

#[test]
fn test_tcp_transport_mutual_auth() {
    test_transport_success(
        APTOS_TCP_TRANSPORT.clone(),
        Auth::Mutual,
        "/ip4/127.0.0.1/tcp/0",
        expect_ip4_tcp_noise_addr,
    );
}

#[test]
fn test_tcp_transport_server_only_auth() {
    test_transport_success(
        APTOS_TCP_TRANSPORT.clone(),
        Auth::ServerOnly,
        "/ip4/127.0.0.1/tcp/0",
        expect_ip4_tcp_noise_addr,
    );
}

#[test]
fn test_tcp_transport_rejects_unauthed_dialer() {
    test_transport_rejects_unauthed_dialer(
        APTOS_TCP_TRANSPORT.clone(),
        "/ip4/127.0.0.1/tcp/0",
        expect_ip4_tcp_noise_addr,
    );
}

/// Inserts the given peers into the trusted peer set for the specified network
fn insert_trusted_peers(
    peers_and_metadata: &Arc<PeersAndMetadata>,
    network_id: NetworkId,
    peers: Vec<(AccountAddress, &PrivateKey, PeerRole)>,
) {
    // Get a copy of the trusted peers
    let mut trusted_peers = peers_and_metadata.get_trusted_peers(&network_id).unwrap();

    // Insert the new peers
    for (peer_address, private_key, peer_role) in peers {
        add_trusted_peer(&mut trusted_peers, peer_address, private_key, peer_role);
    }

    // Update the trusted peers
    peers_and_metadata
        .set_trusted_peers(&network_id, trusted_peers)
        .unwrap();
}

#[test]
fn test_memory_transport_hybrid_pq_and_metadata() {
    use aptos_config::config::{Peer, PqHandshakePolicy, RoleType};
    use aptos_crypto::{
        ml_kem::{PqNoiseSuite, PqPrivateKey},
        test_utils::TEST_SEED,
        Uniform,
    };
    use aptos_netcore::transport::memory::MemoryTransport;
    use rand::{rngs::StdRng, SeedableRng};

    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    let time_service = TimeService::mock();
    let network_id = NetworkId::Validator;
    let peers_and_metadata = PeersAndMetadata::new(&[network_id]);
    let mut rng = StdRng::from_seed(TEST_SEED);

    let listener_peer_id = PeerId::random();
    let dialer_peer_id = PeerId::random();
    let listener_x = PrivateKey::generate(&mut rng);
    let dialer_x = PrivateKey::generate(&mut rng);
    let listener_pq = PqPrivateKey::generate(PqNoiseSuite::X25519MlKem768AesGcmSha256, &mut rng);
    let dialer_pq = PqPrivateKey::generate(PqNoiseSuite::X25519MlKem768AesGcmSha256, &mut rng);

    let mut trusted = peers_and_metadata.get_trusted_peers(&network_id).unwrap();
    trusted.insert(
        listener_peer_id,
        Peer::new_with_pq(
            vec![],
            [listener_x.public_key()].into_iter().collect(),
            [listener_pq.public_key()].into_iter().collect(),
            PeerRole::Validator,
        ),
    );
    trusted.insert(
        dialer_peer_id,
        Peer::new_with_pq(
            vec![],
            [dialer_x.public_key()].into_iter().collect(),
            [dialer_pq.public_key()].into_iter().collect(),
            PeerRole::Validator,
        ),
    );
    peers_and_metadata
        .set_trusted_peers(&network_id, trusted)
        .unwrap();

    let suites = vec![
        PqNoiseSuite::X25519MlKem768AesGcmSha256,
        PqNoiseSuite::X25519MlKem1024AesGcmSha256,
    ];
    let protocols = ProtocolIdSet::from_iter([
        crate::protocols::wire::handshake::v1::ProtocolId::ConsensusRpcBcs,
    ]);
    let listener_transport = AptosNetTransport::new_with_pq(
        MemoryTransport,
        NetworkContext::new(RoleType::Validator, network_id, listener_peer_id),
        time_service.clone(),
        listener_x,
        vec![listener_pq],
        PqHandshakePolicy::RequireHybrid,
        suites.clone(),
        HandshakeAuthMode::mutual(peers_and_metadata.clone()),
        HANDSHAKE_VERSION,
        ChainId::test(),
        protocols.clone(),
        false,
    );
    let dialer_transport = AptosNetTransport::new_with_pq(
        MemoryTransport,
        NetworkContext::new(RoleType::Validator, network_id, dialer_peer_id),
        time_service,
        dialer_x,
        vec![dialer_pq],
        PqHandshakePolicy::RequireHybrid,
        suites,
        HandshakeAuthMode::mutual(peers_and_metadata),
        HANDSHAKE_VERSION,
        ChainId::test(),
        protocols,
        false,
    );

    let (mut inbounds, listener_addr) = listener_transport
        .listen_on("/memory/0".parse().unwrap())
        .unwrap();

    let listener_task = async move {
        let (inbound, _addr) = inbounds.next().await.unwrap().unwrap();
        let mut conn = inbound.await.unwrap();
        assert_eq!(conn.metadata.remote_peer_id, dialer_peer_id);
        assert_eq!(
            conn.metadata.handshake_suite,
            HandshakeSuite::HybridX25519MlKem768
        );
        let msg = write_read_msg(&mut conn.socket, b"pq-ok").await;
        assert_eq!(&msg, b"pq-hi".as_ref());
        conn.socket.close().await.unwrap();
    };

    let dialer_task = async move {
        let fut = dialer_transport
            .dial(listener_peer_id, listener_addr)
            .unwrap();
        let mut conn = fut.await.unwrap();
        assert_eq!(conn.metadata.remote_peer_id, listener_peer_id);
        assert_eq!(
            conn.metadata.handshake_suite,
            HandshakeSuite::HybridX25519MlKem768
        );
        let msg = write_read_msg(&mut conn.socket, b"pq-hi").await;
        assert_eq!(&msg, b"pq-ok".as_ref());
        conn.socket.close().await.unwrap();
    };

    rt.block_on(future::join(listener_task, dialer_task));
}

#[test]
fn test_network_protocols_over_same_port_mixed_and_hybrid_transport() {
    use crate::protocols::wire::handshake::v1::{MessagingProtocolVersion, ProtocolId};
    use aptos_config::config::{Peer, PqHandshakePolicy, RoleType};
    use aptos_crypto::{
        ml_kem::{PqNoiseSuite, PqPrivateKey},
        test_utils::TEST_SEED,
        Uniform,
    };
    use aptos_netcore::transport::memory::MemoryTransport;
    use rand::{rngs::StdRng, SeedableRng};

    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    let time_service = TimeService::mock();
    let network_id = NetworkId::Validator;
    let mut rng = StdRng::from_seed(TEST_SEED);

    // Server supports both ML-KEM-768 and ML-KEM-1024 in PreferHybrid mode, plus full validator protocols.
    let server_id = PeerId::random();
    let server_x = PrivateKey::generate(&mut rng);
    let server_pq768 = PqPrivateKey::generate(PqNoiseSuite::X25519MlKem768AesGcmSha256, &mut rng);
    let server_pq1024 = PqPrivateKey::generate(PqNoiseSuite::X25519MlKem1024AesGcmSha256, &mut rng);
    let server_protos = ProtocolIdSet::from_iter([
        ProtocolId::ConsensusRpcBcs,
        ProtocolId::ConsensusDirectSendBcs,
        ProtocolId::MempoolDirectSend,
        ProtocolId::StorageServiceRpc,
    ]);

    // Three distinct clients: (1) classical-only, (2) ML-KEM-768, (3) ML-KEM-1024.
    let legacy_id = PeerId::random();
    let legacy_x = PrivateKey::generate(&mut rng);
    let legacy_protos =
        ProtocolIdSet::from_iter([ProtocolId::ConsensusRpcBcs, ProtocolId::MempoolDirectSend]);

    let pq768_id = PeerId::random();
    let pq768_x = PrivateKey::generate(&mut rng);
    let pq768_sk = PqPrivateKey::generate(PqNoiseSuite::X25519MlKem768AesGcmSha256, &mut rng);
    let pq768_protos = ProtocolIdSet::from_iter([
        ProtocolId::ConsensusRpcBcs,
        ProtocolId::ConsensusDirectSendBcs,
        ProtocolId::StorageServiceRpc,
    ]);

    let pq1024_id = PeerId::random();
    let pq1024_x = PrivateKey::generate(&mut rng);
    let pq1024_sk = PqPrivateKey::generate(PqNoiseSuite::X25519MlKem1024AesGcmSha256, &mut rng);
    let pq1024_protos = ProtocolIdSet::from_iter([ProtocolId::ConsensusDirectSendBcs]);

    let pam = PeersAndMetadata::new(&[network_id]);
    let mut trusted = pam.get_trusted_peers(&network_id).unwrap();
    trusted.insert(
        server_id,
        Peer::new_with_pq(
            vec![],
            [server_x.public_key()].into_iter().collect(),
            [server_pq768.public_key(), server_pq1024.public_key()]
                .into_iter()
                .collect(),
            PeerRole::Validator,
        ),
    );
    trusted.insert(
        legacy_id,
        Peer::new(
            vec![],
            [legacy_x.public_key()].into_iter().collect(),
            PeerRole::Validator,
        ),
    );
    trusted.insert(
        pq768_id,
        Peer::new_with_pq(
            vec![],
            [pq768_x.public_key()].into_iter().collect(),
            [pq768_sk.public_key()].into_iter().collect(),
            PeerRole::Validator,
        ),
    );
    trusted.insert(
        pq1024_id,
        Peer::new_with_pq(
            vec![],
            [pq1024_x.public_key()].into_iter().collect(),
            [pq1024_sk.public_key()].into_iter().collect(),
            PeerRole::Validator,
        ),
    );
    pam.set_trusted_peers(&network_id, trusted).unwrap();

    let server_transport = AptosNetTransport::new_with_pq(
        MemoryTransport,
        NetworkContext::new(RoleType::Validator, network_id, server_id),
        time_service.clone(),
        server_x,
        vec![server_pq768, server_pq1024],
        PqHandshakePolicy::PreferHybrid,
        vec![
            PqNoiseSuite::X25519MlKem768AesGcmSha256,
            PqNoiseSuite::X25519MlKem1024AesGcmSha256,
        ],
        HandshakeAuthMode::mutual(pam.clone()),
        HANDSHAKE_VERSION,
        ChainId::test(),
        server_protos,
        false,
    );

    let legacy_transport = AptosNetTransport::new(
        MemoryTransport,
        NetworkContext::new(RoleType::Validator, network_id, legacy_id),
        time_service.clone(),
        legacy_x,
        HandshakeAuthMode::mutual(pam.clone()),
        HANDSHAKE_VERSION,
        ChainId::test(),
        legacy_protos.clone(),
        false,
    );
    let pq768_transport = AptosNetTransport::new_with_pq(
        MemoryTransport,
        NetworkContext::new(RoleType::Validator, network_id, pq768_id),
        time_service.clone(),
        pq768_x,
        vec![pq768_sk],
        PqHandshakePolicy::RequireHybrid,
        vec![PqNoiseSuite::X25519MlKem768AesGcmSha256],
        HandshakeAuthMode::mutual(pam.clone()),
        HANDSHAKE_VERSION,
        ChainId::test(),
        pq768_protos.clone(),
        false,
    );
    let pq1024_transport = AptosNetTransport::new_with_pq(
        MemoryTransport,
        NetworkContext::new(RoleType::Validator, network_id, pq1024_id),
        time_service,
        pq1024_x,
        vec![pq1024_sk],
        PqHandshakePolicy::RequireHybrid,
        vec![PqNoiseSuite::X25519MlKem1024AesGcmSha256],
        HandshakeAuthMode::mutual(pam),
        HANDSHAKE_VERSION,
        ChainId::test(),
        pq1024_protos.clone(),
        false,
    );

    let (mut inbounds, listener_addr) = server_transport
        .listen_on("/memory/0".parse().unwrap())
        .unwrap();

    // Verify legacy NetworkAddress BCS remains completely unchanged (no new Protocol enum variants).
    let bcs_bytes = bcs::to_bytes(&listener_addr).unwrap();
    let decoded_addr: NetworkAddress = bcs::from_bytes(&bcs_bytes).unwrap();
    assert_eq!(decoded_addr, listener_addr);

    let server_task = async move {
        let expected = [
            (legacy_id, HandshakeSuite::ClassicalX25519, legacy_protos),
            (pq768_id, HandshakeSuite::HybridX25519MlKem768, pq768_protos),
            (
                pq1024_id,
                HandshakeSuite::HybridX25519MlKem1024,
                pq1024_protos,
            ),
        ];
        for (exp_peer, exp_suite, exp_protos) in expected {
            let (inbound, _addr) = inbounds.next().await.unwrap().unwrap();
            let mut conn = inbound.await.unwrap();
            assert_eq!(conn.metadata.remote_peer_id, exp_peer);
            assert_eq!(conn.metadata.handshake_suite, exp_suite);
            assert_eq!(
                conn.metadata.messaging_protocol,
                MessagingProtocolVersion::V1
            );
            assert_eq!(conn.metadata.application_protocols, exp_protos);
            let msg = write_read_msg(&mut conn.socket, b"srv-ack").await;
            assert_eq!(&msg, b"cli-msg".as_ref());
            conn.socket.close().await.unwrap();
        }
    };

    let clients_task = async move {
        for (transport, exp_suite) in [
            (&legacy_transport, HandshakeSuite::ClassicalX25519),
            (&pq768_transport, HandshakeSuite::HybridX25519MlKem768),
            (&pq1024_transport, HandshakeSuite::HybridX25519MlKem1024),
        ] {
            let mut conn = transport
                .dial(server_id, listener_addr.clone())
                .unwrap()
                .await
                .unwrap();
            assert_eq!(conn.metadata.remote_peer_id, server_id);
            assert_eq!(conn.metadata.handshake_suite, exp_suite);
            assert_eq!(
                conn.metadata.messaging_protocol,
                MessagingProtocolVersion::V1
            );
            let msg = write_read_msg(&mut conn.socket, b"cli-msg").await;
            assert_eq!(&msg, b"srv-ack".as_ref());
            conn.socket.close().await.unwrap();
        }
    };

    rt.block_on(future::join(server_task, clients_task));
}

#[test]
fn test_failed_handshake_msg_does_not_commit_hybrid_anti_replay() {
    use crate::protocols::wire::handshake::v1::ProtocolId;
    use aptos_config::config::{Peer, PqHandshakePolicy, RoleType};
    use aptos_crypto::{
        ml_kem::{PqNoiseSuite, PqPrivateKey},
        test_utils::TEST_SEED,
        Uniform,
    };
    use aptos_netcore::transport::memory::MemoryTransport;
    use rand::{rngs::StdRng, SeedableRng};

    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    let time_service = TimeService::mock();
    let network_id = NetworkId::Validator;
    let mut rng = StdRng::from_seed(TEST_SEED);

    let server_id = PeerId::random();
    let client_id = PeerId::random();
    let server_x = PrivateKey::generate(&mut rng);
    let client_x = PrivateKey::generate(&mut rng);
    let server_pq = PqPrivateKey::generate(PqNoiseSuite::X25519MlKem768AesGcmSha256, &mut rng);
    let client_pq = PqPrivateKey::generate(PqNoiseSuite::X25519MlKem768AesGcmSha256, &mut rng);

    let pam = PeersAndMetadata::new(&[network_id]);
    let mut trusted = pam.get_trusted_peers(&network_id).unwrap();
    trusted.insert(
        server_id,
        Peer::new_with_pq(
            vec![],
            [server_x.public_key()].into_iter().collect(),
            [server_pq.public_key()].into_iter().collect(),
            PeerRole::Validator,
        ),
    );
    trusted.insert(
        client_id,
        Peer::new_with_pq(
            vec![],
            [client_x.public_key()].into_iter().collect(),
            [client_pq.public_key()].into_iter().collect(),
            PeerRole::Validator,
        ),
    );
    pam.set_trusted_peers(&network_id, trusted).unwrap();

    let protos = ProtocolIdSet::from_iter([ProtocolId::ConsensusRpcBcs]);
    let suites = vec![PqNoiseSuite::X25519MlKem768AesGcmSha256];

    let server_transport = AptosNetTransport::new_with_pq(
        MemoryTransport,
        NetworkContext::new(RoleType::Validator, network_id, server_id),
        time_service.clone(),
        server_x,
        vec![server_pq],
        PqHandshakePolicy::RequireHybrid,
        suites.clone(),
        HandshakeAuthMode::mutual(pam.clone()),
        HANDSHAKE_VERSION,
        ChainId::test(),
        protos.clone(),
        false,
    );

    // Wrong ChainId client (Noise pqIK succeeds, but HandshakeMsg v1 rejects mismatched ChainId).
    let wrong_chain_client = AptosNetTransport::new_with_pq(
        MemoryTransport,
        NetworkContext::new(RoleType::Validator, network_id, client_id),
        time_service.clone(),
        client_x.clone(),
        vec![client_pq.clone()],
        PqHandshakePolicy::RequireHybrid,
        suites.clone(),
        HandshakeAuthMode::mutual(pam.clone()),
        HANDSHAKE_VERSION,
        ChainId::new(99),
        protos.clone(),
        false,
    );

    // Legitimate client with matching ChainId::test().
    let good_client = AptosNetTransport::new_with_pq(
        MemoryTransport,
        NetworkContext::new(RoleType::Validator, network_id, client_id),
        time_service,
        client_x,
        vec![client_pq],
        PqHandshakePolicy::RequireHybrid,
        suites,
        HandshakeAuthMode::mutual(pam),
        HANDSHAKE_VERSION,
        ChainId::test(),
        protos,
        false,
    );

    let (mut inbounds, listener_addr) = server_transport
        .listen_on("/memory/0".parse().unwrap())
        .unwrap();

    let server_task = async move {
        // First inbound fails HandshakeMsg v1 due to ChainId mismatch -> must NOT commit anti-replay.
        let (inbound1, _) = inbounds.next().await.unwrap().unwrap();
        assert!(inbound1.await.is_err());

        // Second inbound with valid ChainId must succeed cleanly.
        let (inbound2, _) = inbounds.next().await.unwrap().unwrap();
        let conn = inbound2.await.unwrap();
        assert_eq!(
            conn.metadata.handshake_suite,
            HandshakeSuite::HybridX25519MlKem768
        );
    };

    let client_task = async move {
        let res1 = wrong_chain_client
            .dial(server_id, listener_addr.clone())
            .unwrap()
            .await;
        assert!(res1.is_err());

        let conn2 = good_client
            .dial(server_id, listener_addr)
            .unwrap()
            .await
            .unwrap();
        assert_eq!(
            conn2.metadata.handshake_suite,
            HandshakeSuite::HybridX25519MlKem768
        );
    };

    rt.block_on(future::join(server_task, client_task));
}

/// The PQ key index must be independent for each address of a peer, and only advance on failures.
/// Otherwise, it could stay out of phase with the address round-robin when a peer's addresses
/// terminate at different nodes.
#[test]
fn test_pq_key_index_is_tracked_per_address() {
    let mut rng = StdRng::from_seed(TEST_SEED);
    let network_context = NetworkContext::mock();
    let ctxt = UpgradeContext::new(
        NoiseUpgrader::new(
            network_context,
            PrivateKey::generate(&mut rng),
            HandshakeAuthMode::server_only(&[network_context.network_id()]),
        ),
        HANDSHAKE_VERSION,
        BTreeMap::new(),
        ChainId::default(),
        network_context.network_id(),
    );
    let peer_id = PeerId::random();
    let validator_addr: NetworkAddress = "/ip4/10.0.0.1/tcp/6182".parse().unwrap();
    let fullnode_addr: NetworkAddress = "/ip4/10.0.0.2/tcp/6182".parse().unwrap();

    // Reading the index doesn't change it
    assert_eq!(ctxt.pq_key_index(peer_id, &validator_addr), 0);
    assert_eq!(ctxt.pq_key_index(peer_id, &validator_addr), 0);

    // Alternate between the addresses, as the connectivity manager does
    for attempt in 0..4 {
        for addr in [&validator_addr, &fullnode_addr] {
            assert_eq!(ctxt.pq_key_index(peer_id, addr), attempt);
            ctxt.record_pq_dial_failure(peer_id, addr);
        }
    }
    assert_eq!(ctxt.pq_key_index(PeerId::random(), &validator_addr), 0);
}

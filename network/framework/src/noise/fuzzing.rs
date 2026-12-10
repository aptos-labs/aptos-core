// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//
// Noise Fuzzing
// =============
//
// This fuzzes the wrappers we have around our Noise library.
//

use crate::{
    noise::{stream::NoiseStream, AntiReplayTimestamps, HandshakeAuthMode, NoiseUpgrader},
    testutils::fake_socket::{ReadOnlyTestSocket, ReadWriteTestSocket},
};
use aptos_config::network_id::NetworkContext;
use aptos_crypto::{noise::NoiseSession, test_utils::TEST_SEED, x25519, Uniform as _};
use futures::{executor::block_on, future::join};
use futures_util::io::AsyncReadExt;
use once_cell::sync::Lazy;
use rand::SeedableRng;

//
// Corpus generation
// =================
//
// - KEYPAIR: a unique keypair for fuzzing
// - generate_first_two_messages: it will generate the first or second message in the handshake.
// - generate_corpus: the function called by our fuzzer to retrieve the corpus.
//

// let's cache the deterministic keypairs
pub static KEYPAIRS: Lazy<(
    (x25519::PrivateKey, x25519::PublicKey, NetworkContext),
    (x25519::PrivateKey, x25519::PublicKey, NetworkContext),
)> = Lazy::new(|| {
    let mut rng = ::rand::rngs::StdRng::from_seed(TEST_SEED);

    let initiator_private_key = x25519::PrivateKey::generate(&mut rng);
    let initiator_public_key = initiator_private_key.public_key();
    let initiator_peer_id =
        aptos_types::account_address::from_identity_public_key(initiator_public_key);
    let initiator_network_context = NetworkContext::mock_with_peer_id(initiator_peer_id);

    let responder_private_key = x25519::PrivateKey::generate(&mut rng);
    let responder_public_key = responder_private_key.public_key();
    let responder_peer_id =
        aptos_types::account_address::from_identity_public_key(responder_public_key);
    let responder_network_context = NetworkContext::mock_with_peer_id(responder_peer_id);
    assert_eq!(
        initiator_network_context.network_id(),
        responder_network_context.network_id()
    );

    (
        (
            initiator_private_key,
            initiator_public_key,
            initiator_network_context,
        ),
        (
            responder_private_key,
            responder_public_key,
            responder_network_context,
        ),
    )
});

fn generate_first_two_messages() -> (Vec<u8>, Vec<u8>) {
    // build
    let (
        (initiator_private_key, initiator_public_key, initiator_network_context),
        (responder_private_key, responder_public_key, responder_network_context),
    ) = KEYPAIRS.clone();
    let initiator = NoiseUpgrader::new(
        initiator_network_context,
        initiator_private_key,
        HandshakeAuthMode::server_only(&[initiator_network_context.network_id()]),
    );
    let responder = NoiseUpgrader::new(
        responder_network_context,
        responder_private_key,
        HandshakeAuthMode::server_only(&[responder_network_context.network_id()]),
    );

    // create exposing socket
    let (mut initiator_socket, mut responder_socket) = ReadWriteTestSocket::new_pair();
    let mut init_msg = Vec::new();
    let mut resp_msg = Vec::new();
    initiator_socket.save_writing(&mut init_msg);
    responder_socket.save_writing(&mut resp_msg);

    // perform the handshake
    let (initiator_session, responder_session) = block_on(join(
        initiator.upgrade_outbound(
            initiator_socket,
            responder_network_context.peer_id(),
            responder_public_key,
            fake_timestamp,
        ),
        responder.upgrade_inbound(responder_socket),
    ));

    // take result
    let (initiator_session, _) = initiator_session.unwrap();
    let (responder_session, peer_id, _) = responder_session.unwrap();

    // some sanity checks
    assert_eq!(initiator_session.get_remote_static(), responder_public_key);
    assert_eq!(responder_session.get_remote_static(), initiator_public_key);
    assert_eq!(initiator_network_context.peer_id(), peer_id);

    (init_msg, resp_msg)
}

pub fn generate_corpus(r#gen: &mut aptos_proptest_helpers::ValueGenerator) -> Vec<u8> {
    let (init_msg, resp_msg) = generate_first_two_messages();
    // choose a random one
    let strategy = proptest::arbitrary::any::<bool>();
    if r#gen.generate(strategy) {
        init_msg
    } else {
        resp_msg
    }
}

//
// Fuzzing
// =======
//
// - fuzz_initiator: fuzzes the second message of the handshake, received by the initiator.
// - fuzz_responder: fuzzes the first message of the handshake, received by the responder.
//

/// let's provide the same timestamp everytime, faster
fn fake_timestamp() -> [u8; AntiReplayTimestamps::TIMESTAMP_SIZE] {
    [0u8; AntiReplayTimestamps::TIMESTAMP_SIZE]
}

/// Fuzz a client during the handshake
pub fn fuzz_initiator(data: &[u8]) {
    // setup initiator
    let (
        (initiator_private_key, _, initiator_network_context),
        (_, responder_public_key, responder_network_context),
    ) = KEYPAIRS.clone();
    let initiator = NoiseUpgrader::new(
        initiator_network_context,
        initiator_private_key,
        HandshakeAuthMode::server_only(&[initiator_network_context.network_id()]),
    );

    // setup NoiseStream
    let mut fake_socket = ReadOnlyTestSocket::new(data);
    fake_socket.set_trailing();

    // send a message, then read fuzz data
    let _ = block_on(initiator.upgrade_outbound(
        fake_socket,
        responder_network_context.peer_id(),
        responder_public_key,
        fake_timestamp,
    ));
}

/// Fuzz a server during the handshake
pub fn fuzz_responder(data: &[u8]) {
    // setup responder
    let (_, (responder_private_key, _, responder_network_context)) = KEYPAIRS.clone();
    let responder = NoiseUpgrader::new(
        responder_network_context,
        responder_private_key,
        HandshakeAuthMode::server_only(&[responder_network_context.network_id()]),
    );

    // setup NoiseStream
    let mut fake_socket = ReadOnlyTestSocket::new(data);
    fake_socket.set_trailing();

    // read fuzz data
    let _ = block_on(responder.upgrade_inbound(fake_socket));
}

/// Fuzz a peer post-handshake
pub fn fuzz_post_handshake(data: &[u8]) {
    if data.is_empty() {
        return;
    }

    // setup fake socket
    let mut fake_socket = ReadOnlyTestSocket::new(data);
    fake_socket.set_trailing();

    // setup a NoiseStream with a dummy state
    let noise_session = NoiseSession::new_for_testing();
    let mut peer = NoiseStream::new(fake_socket, noise_session);

    // read fuzz data
    block_on(async move {
        let mut buffer = [0u8; 1024];
        let _ = peer.read(&mut buffer).await;
    });
}

/// Fuzz a same-port multiplexed classical + hybrid PQNoise server under both
/// `PreferHybrid` and `RequireHybrid` policies. Must never panic or OOM on arbitrary input.
pub fn fuzz_multiplexed_server(data: &[u8]) {
    use aptos_config::config::PqHandshakePolicy;
    use aptos_crypto::ml_kem::{PqNoiseSuite, PqPrivateKey};

    let (_, (responder_private_key, _, responder_network_context)) = KEYPAIRS.clone();
    let pq768 = PqPrivateKey::from_seed(PqNoiseSuite::X25519MlKem768AesGcmSha256, [0x11u8; 64]);
    let pq1024 = PqPrivateKey::from_seed(PqNoiseSuite::X25519MlKem1024AesGcmSha256, [0x22u8; 64]);
    let suites = vec![
        PqNoiseSuite::X25519MlKem768AesGcmSha256,
        PqNoiseSuite::X25519MlKem1024AesGcmSha256,
    ];

    for policy in [
        PqHandshakePolicy::PreferHybrid,
        PqHandshakePolicy::RequireHybrid,
    ] {
        let responder = NoiseUpgrader::new_with_pq(
            responder_network_context,
            responder_private_key.clone(),
            vec![pq768.clone(), pq1024.clone()],
            policy,
            suites.clone(),
            HandshakeAuthMode::server_only(&[responder_network_context.network_id()]),
        );
        let mut fake_socket = ReadOnlyTestSocket::new(data);
        fake_socket.set_trailing();
        let _ = block_on(responder.upgrade_inbound_with_commit(fake_socket));
    }
}

//
// Tests
// =====
//
// To ensure fuzzers will not break, this test the fuzzers.
//

#[test]
fn test_noise_fuzzers() {
    let (init_msg, resp_msg) = generate_first_two_messages();
    fuzz_responder(&init_msg);
    fuzz_initiator(&resp_msg);
    fuzz_post_handshake(&resp_msg);
}

#[test]
fn test_pq_multiplexed_fuzzer_boundaries() {
    use crate::noise::PQ_WIRE_MAGIC;

    // Empty and short frames
    fuzz_multiplexed_server(&[]);
    fuzz_multiplexed_server(&PQ_WIRE_MAGIC);

    // 64B header with u32::MAX payload_len (must reject before allocating!)
    let mut huge_len = [0u8; 64];
    huge_len[0..16].copy_from_slice(&PQ_WIRE_MAGIC);
    huge_len[16..18].copy_from_slice(&1u16.to_be_bytes());
    huge_len[20..24].copy_from_slice(&u32::MAX.to_be_bytes());
    fuzz_multiplexed_server(&huge_len);

    // Non-zero flags and reserved bytes
    let mut bad_flags = [0u8; 64];
    bad_flags[0..16].copy_from_slice(&PQ_WIRE_MAGIC);
    bad_flags[16..18].copy_from_slice(&1u16.to_be_bytes());
    bad_flags[18..20].copy_from_slice(&1u16.to_be_bytes());
    fuzz_multiplexed_server(&bad_flags);

    // Truncated ML-KEM-768 and ML-KEM-1024 payloads
    let mut trunc768 = vec![0u8; 256];
    trunc768[0..16].copy_from_slice(&PQ_WIRE_MAGIC);
    trunc768[16..18].copy_from_slice(&1u16.to_be_bytes());
    trunc768[20..24].copy_from_slice(&3592u32.to_be_bytes());
    fuzz_multiplexed_server(&trunc768);

    let mut trunc1024 = vec![0u8; 256];
    trunc1024[0..16].copy_from_slice(&PQ_WIRE_MAGIC);
    trunc1024[16..18].copy_from_slice(&2u16.to_be_bytes());
    trunc1024[20..24].copy_from_slice(&4840u32.to_be_bytes());
    fuzz_multiplexed_server(&trunc1024);

    // Classical legacy init message through multiplexed server
    let (init_msg, _) = generate_first_two_messages();
    fuzz_multiplexed_server(&init_msg);
}

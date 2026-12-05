// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

use crate::{
    ml_kem::{PqNoiseSuite, PqPrivateKey},
    noise::{NoiseError, RemoteStaticKey},
    noise_pq::PqNoiseConfig,
    test_utils::TEST_SEED,
    x25519, Uniform,
};
use rand::{rngs::StdRng, SeedableRng};

fn run_pq_handshake(suite: PqNoiseSuite) {
    let mut rng = StdRng::from_seed(TEST_SEED);
    let init_x = x25519::PrivateKey::generate(&mut rng);
    let init_pq = PqPrivateKey::generate(suite, &mut rng);
    let resp_x = x25519::PrivateKey::generate(&mut rng);
    let resp_pq = PqPrivateKey::generate(suite, &mut rng);

    let init_x_pub = init_x.public_key();
    let init_pq_pub = init_pq.public_key();
    let resp_x_pub = resp_x.public_key();
    let resp_pq_pub = resp_pq.public_key();

    let initiator = PqNoiseConfig::new(init_x, init_pq);
    let responder = PqNoiseConfig::new(resp_x, resp_pq);

    let prologue = b"test-wire-header-and-peer-id";
    let ts_payload = 1_700_000_000_000u64.to_le_bytes();

    let (init_state, msg1) = initiator
        .initiate_connection(
            &mut rng,
            prologue,
            resp_x_pub,
            &resp_pq_pub,
            Some(&ts_payload),
        )
        .unwrap();
    // Exact wire size check (msg1 without 32B peer_id prefix)
    assert_eq!(msg1.len(), suite.expected_client_payload_len() - 32);

    let (got_x, got_pq, resp_state, got_payload) = responder
        .parse_client_init_message(prologue, &msg1)
        .unwrap();
    assert_eq!(got_x, init_x_pub);
    assert_eq!(got_pq, init_pq_pub);
    assert_eq!(got_payload, ts_payload);

    let (msg2, mut resp_session) = responder
        .respond_to_client(&mut rng, resp_state, None)
        .unwrap();
    assert_eq!(msg2.len(), suite.expected_server_response_len());

    let (resp_payload, mut init_session) =
        initiator.finalize_connection(init_state, &msg2).unwrap();
    assert!(resp_payload.is_empty());
    assert_eq!(init_session.get_remote_static(), resp_x_pub);
    assert_eq!(init_session.get_remote_pq_static(), Some(&resp_pq_pub));
    assert_eq!(init_session.pq_suite(), Some(suite));
    assert_eq!(
        init_session.remote_static_key(),
        RemoteStaticKey::Hybrid {
            x25519: resp_x_pub,
            pq: resp_pq_pub,
        }
    );
    assert_eq!(resp_session.get_remote_static(), init_x_pub);
    assert_eq!(resp_session.get_remote_pq_static(), Some(&init_pq_pub));

    // Bidirectional transport encryption parity via shared NoiseSession.
    let mut buf = b"hello post-quantum aptos".to_vec();
    let tag = init_session.write_message_in_place(&mut buf).unwrap();
    buf.extend_from_slice(&tag);
    let pt = resp_session.read_message_in_place(&mut buf).unwrap();
    assert_eq!(pt, b"hello post-quantum aptos");

    let mut reply = b"ack from responder".to_vec();
    let tag2 = resp_session.write_message_in_place(&mut reply).unwrap();
    reply.extend_from_slice(&tag2);
    let pt2 = init_session.read_message_in_place(&mut reply).unwrap();
    assert_eq!(pt2, b"ack from responder");
}

#[test]
fn test_pq_ik_mlkem768_and_1024_roundtrip() {
    run_pq_handshake(PqNoiseSuite::X25519MlKem768AesGcmSha256);
    run_pq_handshake(PqNoiseSuite::X25519MlKem1024AesGcmSha256);
}

#[test]
fn test_pq_ik_rejects_prologue_and_ciphertext_tampering() {
    let mut rng = StdRng::from_seed(TEST_SEED);
    let suite = PqNoiseSuite::X25519MlKem768AesGcmSha256;
    let initiator = PqNoiseConfig::new(
        x25519::PrivateKey::generate(&mut rng),
        PqPrivateKey::generate(suite, &mut rng),
    );
    let responder = PqNoiseConfig::new(
        x25519::PrivateKey::generate(&mut rng),
        PqPrivateKey::generate(suite, &mut rng),
    );
    let (init_state, msg1) = initiator
        .initiate_connection(
            &mut rng,
            b"prologue-a",
            responder.x25519_public_key(),
            responder.pq_public_key(),
            Some(&[1u8; 8]),
        )
        .unwrap();

    // Wrong prologue must fail AEAD authentication.
    assert!(responder
        .parse_client_init_message(b"prologue-b", &msg1)
        .is_err());

    // Tampered ct_es must fail AEAD authentication (implicit rejection yields wrong ss_es).
    let mut bad_msg1 = msg1.clone();
    bad_msg1[32 + 1184] ^= 0x80;
    assert!(responder
        .parse_client_init_message(b"prologue-a", &bad_msg1)
        .is_err());

    // Tampered encrypted static key must fail AEAD authentication.
    let mut bad_enc_s = msg1.clone();
    bad_enc_s[32 + 1184 + 1088] ^= 0x01;
    assert!(responder
        .parse_client_init_message(b"prologue-a", &bad_enc_s)
        .is_err());

    // Tampered ct_se in msg2 must fail initiator finalize_connection.
    let (_, _, resp_state, _) = responder
        .parse_client_init_message(b"prologue-a", &msg1)
        .unwrap();
    let (mut msg2, _) = responder
        .respond_to_client(&mut rng, resp_state, None)
        .unwrap();
    msg2[32 + 1088] ^= 0x01;
    assert!(initiator.finalize_connection(init_state, &msg2).is_err());
}

#[test]
fn test_pq_ik_rejects_suite_mismatch_and_truncated_messages() {
    let mut rng = StdRng::from_seed(TEST_SEED);
    let init768 = PqNoiseConfig::new(
        x25519::PrivateKey::generate(&mut rng),
        PqPrivateKey::generate(PqNoiseSuite::X25519MlKem768AesGcmSha256, &mut rng),
    );
    let resp1024 = PqNoiseConfig::new(
        x25519::PrivateKey::generate(&mut rng),
        PqPrivateKey::generate(PqNoiseSuite::X25519MlKem1024AesGcmSha256, &mut rng),
    );

    assert!(matches!(
        init768.initiate_connection(
            &mut rng,
            b"p",
            resp1024.x25519_public_key(),
            resp1024.pq_public_key(),
            None,
        ),
        Err(NoiseError::SuiteMismatch)
    ));

    // Truncated messages must return MsgTooShort rather than panicking.
    assert!(matches!(
        resp1024.parse_client_init_message(b"p", &[0u8; 10]),
        Err(NoiseError::MsgTooShort)
    ));
}

#[test]
fn test_pq_ik_rejects_low_order_x25519_point() {
    let mut rng = StdRng::from_seed(TEST_SEED);
    let suite = PqNoiseSuite::X25519MlKem768AesGcmSha256;
    let initiator = PqNoiseConfig::new(
        x25519::PrivateKey::generate(&mut rng),
        PqPrivateKey::generate(suite, &mut rng),
    );
    let responder = PqNoiseConfig::new(
        x25519::PrivateKey::generate(&mut rng),
        PqPrivateKey::generate(suite, &mut rng),
    );

    // Low-order all-zero X25519 public key must be rejected on initiate_connection.
    let zero_x = x25519::PublicKey::from([0u8; x25519::PUBLIC_KEY_SIZE]);
    assert!(matches!(
        initiator.initiate_connection(&mut rng, b"p", zero_x, responder.pq_public_key(), None),
        Err(NoiseError::WrongPublicKeyReceived)
    ));

    // Low-order all-zero ephemeral X25519 in Message 1 must be rejected by responder.
    let (_st, mut msg1) = initiator
        .initiate_connection(
            &mut rng,
            b"p",
            responder.x25519_public_key(),
            responder.pq_public_key(),
            None,
        )
        .unwrap();
    msg1[..x25519::PUBLIC_KEY_SIZE].fill(0);
    assert!(matches!(
        responder.parse_client_init_message(b"p", &msg1),
        Err(NoiseError::WrongPublicKeyReceived)
    ));
}

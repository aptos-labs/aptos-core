// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Hybrid post-quantum Noise `pqIK` handshake (X25519 + FIPS 203 ML-KEM, AES-256-GCM, SHA-256).
//!
//! Follows the KEM-based `pqIK` construction (Angel et al., *PQNoise*, CCS 2022) composed with
//! X25519 in a hybrid key schedule so confidentiality and mutual static authentication hold as
//! long as either X25519 or ML-KEM remains unbroken.

use crate::{
    hkdf::Hkdf,
    ml_kem::{
        compute_hybrid_key_id, PqCiphertext, PqDecapsulationKey, PqNoiseSuite, PqPrivateKey,
        PqPublicKey,
    },
    noise::{NoiseError, NoiseSession, AES_GCM_TAGLEN, MAX_SIZE_NOISE_MSG},
    x25519, Uniform,
};
use ring::aead::{self, LessSafeKey, UnboundKey};
use sha2::Digest;
use zeroize::{Zeroize, ZeroizeOnDrop};

/// Length of an AES-256-GCM nonce in bytes (4 zero bytes + 8-byte counter, 0 for handshake AEAD).
const HANDSHAKE_NONCE: [u8; 12] = [0u8; 12];

/// Execute X25519 DH and reject low-order points producing an all-zero shared secret
/// (RFC 7748 Section 6.1) in constant time so classical security cannot be stripped.
#[inline]
fn x25519_dh_checked(
    sk: &x25519::PrivateKey,
    pk: &x25519::PublicKey,
) -> Result<[u8; x25519::PUBLIC_KEY_SIZE], NoiseError> {
    let mut shared = sk.diffie_hellman(pk);
    let mut acc = 0u8;
    for byte in shared {
        acc |= byte;
    }
    if acc == 0 {
        shared.zeroize();
        return Err(NoiseError::WrongPublicKeyReceived);
    }
    Ok(shared)
}

/// Mix arbitrary data into the running Noise transcript hash `h`.
#[inline]
fn mix_hash(h: &mut [u8; 32], data: &[u8]) {
    let mut hasher = sha2::Sha256::new();
    hasher.update(*h);
    hasher.update(data);
    *h = hasher.finalize().into();
}

/// Absorb key material `ikm` into chaining key `ck` via HKDF-SHA256, returning a 32-byte AEAD key.
#[inline]
fn mix_key(ck: &mut [u8; 32], ikm: &[u8]) -> Result<[u8; 32], NoiseError> {
    let mut out = Hkdf::<sha2::Sha256>::extract_then_expand(Some(ck), ikm, None, 64)
        .map_err(|_| NoiseError::Hkdf)?;
    ck.copy_from_slice(&out[..32]);
    let mut key = [0u8; 32];
    key.copy_from_slice(&out[32..64]);
    out.zeroize();
    Ok(key)
}

/// Split chaining key `ck` into two 32-byte directional transport keys `(k1, k2)`.
#[inline]
fn split_keys(ck: &[u8; 32]) -> Result<(Vec<u8>, Vec<u8>), NoiseError> {
    let mut out = Hkdf::<sha2::Sha256>::extract_then_expand_no_ikm(Some(ck), None, 64)
        .map_err(|_| NoiseError::Hkdf)?;
    let k1 = out[..32].to_vec();
    let k2 = out[32..64].to_vec();
    out.zeroize();
    Ok((k1, k2))
}

#[inline]
fn aes_key(key: &[u8; 32]) -> LessSafeKey {
    LessSafeKey::new(
        UnboundKey::new(&aead::AES_256_GCM, key).expect("AES-256-GCM requires a 32-byte key"),
    )
}

/// AEAD-encrypt `plaintext` with associated data `ad` (nonce 0), returning `ciphertext || tag`.
fn aead_encrypt(key: &[u8; 32], ad: &[u8], plaintext: &[u8]) -> Result<Vec<u8>, NoiseError> {
    let cipher = aes_key(key);
    let nonce = aead::Nonce::assume_unique_for_key(HANDSHAKE_NONCE);
    let mut buf = Vec::with_capacity(plaintext.len() + AES_GCM_TAGLEN);
    buf.extend_from_slice(plaintext);
    let tag = cipher
        .seal_in_place_separate_tag(nonce, aead::Aad::from(ad), &mut buf)
        .map_err(|_| NoiseError::Encrypt)?;
    buf.extend_from_slice(tag.as_ref());
    Ok(buf)
}

/// AEAD-decrypt `ciphertext_and_tag` with associated data `ad` (nonce 0), returning plaintext.
fn aead_decrypt(
    key: &[u8; 32],
    ad: &[u8],
    ciphertext_and_tag: &[u8],
) -> Result<Vec<u8>, NoiseError> {
    if ciphertext_and_tag.len() < AES_GCM_TAGLEN {
        return Err(NoiseError::MsgTooShort);
    }
    let cipher = aes_key(key);
    let nonce = aead::Nonce::assume_unique_for_key(HANDSHAKE_NONCE);
    let mut buf = ciphertext_and_tag.to_vec();
    let pt_len = cipher
        .open_in_place(nonce, aead::Aad::from(ad), &mut buf)
        .map_err(|_| NoiseError::Decrypt)?
        .len();
    buf.truncate(pt_len);
    Ok(buf)
}

/// Configuration holding a node's static X25519 and cached ML-KEM keys for hybrid `pqIK`.
pub struct PqNoiseConfig {
    x25519_private_key: x25519::PrivateKey,
    x25519_public_key: x25519::PublicKey,
    pq_decapsulation_key: PqDecapsulationKey,
    key_id: [u8; 32],
}

/// Ephemeral initiator state retained between Message 1 and Message 2 of `pqIK`.
#[derive(ZeroizeOnDrop)]
pub struct PqInitiatorHandshakeState {
    #[zeroize(skip)]
    suite: PqNoiseSuite,
    h: [u8; 32],
    ck: [u8; 32],
    #[zeroize(skip)]
    e_x25519: x25519::PrivateKey,
    e_kem: PqDecapsulationKey,
    #[zeroize(skip)]
    remote_x25519: x25519::PublicKey,
    #[zeroize(skip)]
    remote_pq: PqPublicKey,
}

/// Ephemeral responder state retained between parsing Message 1 and generating Message 2 of `pqIK`.
#[derive(ZeroizeOnDrop)]
pub struct PqResponderHandshakeState {
    #[zeroize(skip)]
    suite: PqNoiseSuite,
    h: [u8; 32],
    ck: [u8; 32],
    #[zeroize(skip)]
    re_x25519: x25519::PublicKey,
    #[zeroize(skip)]
    re_kem: PqPublicKey,
    #[zeroize(skip)]
    rs_x25519: x25519::PublicKey,
    #[zeroize(skip)]
    rs_kem: PqPublicKey,
}

impl PqNoiseConfig {
    /// Create a hybrid `pqIK` configuration, expanding and caching the ML-KEM decapsulation key.
    pub fn new(x25519_sk: x25519::PrivateKey, pq_sk: PqPrivateKey) -> Self {
        let x25519_public_key = x25519_sk.public_key();
        let pq_decapsulation_key = pq_sk.decapsulation_key();
        let key_id = compute_hybrid_key_id(
            pq_decapsulation_key.suite(),
            &x25519_public_key,
            pq_decapsulation_key.public_key(),
        );
        Self {
            x25519_private_key: x25519_sk,
            x25519_public_key,
            pq_decapsulation_key,
            key_id,
        }
    }

    /// Return the post-quantum cipher suite for this configuration.
    pub fn suite(&self) -> PqNoiseSuite {
        self.pq_decapsulation_key.suite()
    }

    /// Return the static X25519 public key.
    pub fn x25519_public_key(&self) -> x25519::PublicKey {
        self.x25519_public_key
    }

    /// Return the static ML-KEM public key.
    pub fn pq_public_key(&self) -> &PqPublicKey {
        self.pq_decapsulation_key.public_key()
    }

    /// Return the precomputed 32-byte domain-separated hybrid key ID for wire demultiplexing.
    pub fn key_id(&self) -> [u8; 32] {
        self.key_id
    }

    /// Initiate a hybrid `pqIK` handshake (Message 1).
    ///
    /// Wire layout of returned Message 1:
    /// `e_x25519[32] || e_kem[pk_len] || ct_es[ct_len] || Enc(is_x25519 || is_kem)[32+pk_len+16] || Enc(payload)[payload_len+16]`
    pub fn initiate_connection(
        &self,
        rng: &mut (impl rand::RngCore + rand::CryptoRng),
        prologue: &[u8],
        remote_x25519: x25519::PublicKey,
        remote_pq: &PqPublicKey,
        payload: Option<&[u8]>,
    ) -> Result<(PqInitiatorHandshakeState, Vec<u8>), NoiseError> {
        let suite = self.suite();
        if remote_pq.suite() != suite {
            return Err(NoiseError::SuiteMismatch);
        }

        let payload = payload.unwrap_or(&[]);
        let pk_len = suite.public_key_len();
        let ct_len = suite.ciphertext_len();
        let fixed_overhead = x25519::PUBLIC_KEY_SIZE
            + pk_len
            + ct_len
            + (x25519::PUBLIC_KEY_SIZE + pk_len + AES_GCM_TAGLEN)
            + AES_GCM_TAGLEN;
        let msg_len = fixed_overhead
            .checked_add(payload.len())
            .ok_or(NoiseError::PayloadTooLarge)?;
        if msg_len > MAX_SIZE_NOISE_MSG {
            return Err(NoiseError::PayloadTooLarge);
        }

        // 1. Initialize h = SHA256(protocol_name), ck = h; mix prologue and pre-message responder static keys.
        let mut h: [u8; 32] = sha2::Sha256::digest(suite.protocol_name()).into();
        let mut ck = h;
        mix_hash(&mut h, prologue);
        mix_hash(&mut h, remote_x25519.as_slice());
        mix_hash(&mut h, remote_pq.as_bytes());

        // 2. Generate ephemeral X25519 + ML-KEM keypairs.
        let e_x25519 = x25519::PrivateKey::generate(rng);
        let e_x25519_pub = e_x25519.public_key();
        let e_kem_seed = PqPrivateKey::generate(suite, rng);
        let e_kem = e_kem_seed.decapsulation_key();
        let e_kem_pub_bytes = e_kem.public_key().as_bytes();

        let mut msg1 = Vec::with_capacity(msg_len);
        msg1.extend_from_slice(e_x25519_pub.as_slice());
        mix_hash(&mut h, e_x25519_pub.as_slice());
        msg1.extend_from_slice(e_kem_pub_bytes);
        mix_hash(&mut h, e_kem_pub_bytes);

        // 3. Hybrid es: X25519 DH + ML-KEM encaps to responder static KEM key.
        let mut es_dh = x25519_dh_checked(&e_x25519, &remote_x25519)?;
        let mut unused_k = mix_key(&mut ck, &es_dh)?;
        es_dh.zeroize();
        unused_k.zeroize();

        let (ct_es, ss_es) = remote_pq
            .encapsulate(rng)
            .map_err(|_| NoiseError::Encrypt)?;
        msg1.extend_from_slice(ct_es.as_bytes());
        mix_hash(&mut h, ct_es.as_bytes());
        let mut k = mix_key(&mut ck, ss_es.as_bytes())?;

        // 4. Encrypt initiator static hybrid public keys (is_x25519 || is_kem).
        let mut s_plain = Vec::with_capacity(x25519::PUBLIC_KEY_SIZE + pk_len);
        s_plain.extend_from_slice(self.x25519_public_key.as_slice());
        s_plain.extend_from_slice(self.pq_public_key().as_bytes());
        let enc_s = aead_encrypt(&k, &h, &s_plain)?;
        k.zeroize();
        msg1.extend_from_slice(&enc_s);
        mix_hash(&mut h, &enc_s);

        // 5. Classical ss_dh for immediate Message 1 static binding + encrypt payload (anti-replay timestamp).
        let mut ss_dh = x25519_dh_checked(&self.x25519_private_key, &remote_x25519)?;
        let mut k = mix_key(&mut ck, &ss_dh)?;
        ss_dh.zeroize();

        let enc_payload = aead_encrypt(&k, &h, payload)?;
        k.zeroize();
        msg1.extend_from_slice(&enc_payload);
        mix_hash(&mut h, &enc_payload);

        let state = PqInitiatorHandshakeState {
            suite,
            h,
            ck,
            e_x25519,
            e_kem,
            remote_x25519,
            remote_pq: remote_pq.clone(),
        };
        Ok((state, msg1))
    }

    /// Finalize a hybrid `pqIK` handshake upon receiving Message 2 from the responder.
    pub fn finalize_connection(
        &self,
        mut state: PqInitiatorHandshakeState,
        received_message: &[u8],
    ) -> Result<(Vec<u8>, NoiseSession), NoiseError> {
        let suite = self.suite();
        if state.suite != suite {
            return Err(NoiseError::SuiteMismatch);
        }
        if received_message.len() > MAX_SIZE_NOISE_MSG {
            return Err(NoiseError::ReceivedMsgTooLarge);
        }

        let ct_len = suite.ciphertext_len();
        let min_len = x25519::PUBLIC_KEY_SIZE + 2 * ct_len + AES_GCM_TAGLEN;
        if received_message.len() < min_len {
            return Err(NoiseError::MsgTooShort);
        }

        // 1. Responder ephemeral X25519 public key.
        let mut off = 0;
        let re_x25519_bytes = &received_message[off..off + x25519::PUBLIC_KEY_SIZE];
        let re_x25519 = x25519::PublicKey::try_from(re_x25519_bytes)
            .map_err(|_| NoiseError::WrongPublicKeyReceived)?;
        mix_hash(&mut state.h, re_x25519_bytes);
        off += x25519::PUBLIC_KEY_SIZE;

        // 2. Hybrid ee: X25519 DH + ML-KEM decaps with initiator ephemeral KEM key.
        let mut ee_dh = x25519_dh_checked(&state.e_x25519, &re_x25519)?;
        let mut k_tmp = mix_key(&mut state.ck, &ee_dh)?;
        ee_dh.zeroize();
        k_tmp.zeroize();

        let ct_ee_bytes = &received_message[off..off + ct_len];
        mix_hash(&mut state.h, ct_ee_bytes);
        off += ct_len;
        let ct_ee = PqCiphertext::from_bytes(suite, ct_ee_bytes)
            .map_err(|_| NoiseError::Decrypt)?;
        let ss_ee = state
            .e_kem
            .decapsulate(&ct_ee)
            .map_err(|_| NoiseError::Decrypt)?;
        let mut k_tmp = mix_key(&mut state.ck, ss_ee.as_bytes())?;
        k_tmp.zeroize();

        // 3. Hybrid se: X25519 DH + ML-KEM decaps with initiator static KEM key.
        let mut se_dh = x25519_dh_checked(&self.x25519_private_key, &re_x25519)?;
        let mut k_tmp = mix_key(&mut state.ck, &se_dh)?;
        se_dh.zeroize();
        k_tmp.zeroize();

        let ct_se_bytes = &received_message[off..off + ct_len];
        mix_hash(&mut state.h, ct_se_bytes);
        off += ct_len;
        let ct_se = PqCiphertext::from_bytes(suite, ct_se_bytes)
            .map_err(|_| NoiseError::Decrypt)?;
        let ss_se = self
            .pq_decapsulation_key
            .decapsulate(&ct_se)
            .map_err(|_| NoiseError::Decrypt)?;
        let mut k = mix_key(&mut state.ck, ss_se.as_bytes())?;

        // 4. Decrypt responder payload and split transport keys.
        let enc_payload = &received_message[off..];
        let payload = aead_decrypt(&k, &state.h, enc_payload)?;
        k.zeroize();
        mix_hash(&mut state.h, enc_payload);

        let (k1, k2) = split_keys(&state.ck)?;
        let session = NoiseSession::new_hybrid(
            k1,
            k2,
            state.remote_x25519,
            state.remote_pq.clone(),
        );
        Ok((payload, session))
    }

    /// Parse Message 1 on the responder side, returning the initiator's static keys, state, and payload.
    pub fn parse_client_init_message(
        &self,
        prologue: &[u8],
        received_message: &[u8],
    ) -> Result<
        (
            x25519::PublicKey,
            PqPublicKey,
            PqResponderHandshakeState,
            Vec<u8>,
        ),
        NoiseError,
    > {
        let suite = self.suite();
        if received_message.len() > MAX_SIZE_NOISE_MSG {
            return Err(NoiseError::ReceivedMsgTooLarge);
        }

        let pk_len = suite.public_key_len();
        let ct_len = suite.ciphertext_len();
        let enc_s_len = x25519::PUBLIC_KEY_SIZE + pk_len + AES_GCM_TAGLEN;
        let min_len = x25519::PUBLIC_KEY_SIZE + pk_len + ct_len + enc_s_len + AES_GCM_TAGLEN;
        if received_message.len() < min_len {
            return Err(NoiseError::MsgTooShort);
        }

        // 1. Initialize h = SHA256(protocol_name), ck = h; mix prologue and local responder static keys.
        let mut h: [u8; 32] = sha2::Sha256::digest(suite.protocol_name()).into();
        let mut ck = h;
        mix_hash(&mut h, prologue);
        mix_hash(&mut h, self.x25519_public_key.as_slice());
        mix_hash(&mut h, self.pq_public_key().as_bytes());

        // 2. Parse initiator ephemeral X25519 + ML-KEM public keys (validating ML-KEM modulus).
        let mut off = 0;
        let re_x25519_bytes = &received_message[off..off + x25519::PUBLIC_KEY_SIZE];
        let re_x25519 = x25519::PublicKey::try_from(re_x25519_bytes)
            .map_err(|_| NoiseError::WrongPublicKeyReceived)?;
        mix_hash(&mut h, re_x25519_bytes);
        off += x25519::PUBLIC_KEY_SIZE;

        let re_kem_bytes = &received_message[off..off + pk_len];
        let re_kem = PqPublicKey::from_bytes(suite, re_kem_bytes)
            .map_err(|_| NoiseError::WrongPublicKeyReceived)?;
        mix_hash(&mut h, re_kem_bytes);
        off += pk_len;

        // 3. Hybrid es: X25519 DH + ML-KEM decaps using cached responder static decapsulation key.
        let mut es_dh = x25519_dh_checked(&self.x25519_private_key, &re_x25519)?;
        let mut k_tmp = mix_key(&mut ck, &es_dh)?;
        es_dh.zeroize();
        k_tmp.zeroize();

        let ct_es_bytes = &received_message[off..off + ct_len];
        mix_hash(&mut h, ct_es_bytes);
        off += ct_len;
        let ct_es = PqCiphertext::from_bytes(suite, ct_es_bytes)
            .map_err(|_| NoiseError::Decrypt)?;
        let ss_es = self
            .pq_decapsulation_key
            .decapsulate(&ct_es)
            .map_err(|_| NoiseError::Decrypt)?;
        let mut k = mix_key(&mut ck, ss_es.as_bytes())?;

        // 4. Decrypt and validate initiator static hybrid public keys (is_x25519 || is_kem).
        let enc_s = &received_message[off..off + enc_s_len];
        let s_plain = aead_decrypt(&k, &h, enc_s)?;
        k.zeroize();
        mix_hash(&mut h, enc_s);
        off += enc_s_len;

        if s_plain.len() != x25519::PUBLIC_KEY_SIZE + pk_len {
            return Err(NoiseError::WrongPublicKeyReceived);
        }
        let rs_x25519 = x25519::PublicKey::try_from(&s_plain[..x25519::PUBLIC_KEY_SIZE])
            .map_err(|_| NoiseError::WrongPublicKeyReceived)?;
        let rs_kem = PqPublicKey::from_bytes(suite, &s_plain[x25519::PUBLIC_KEY_SIZE..])
            .map_err(|_| NoiseError::WrongPublicKeyReceived)?;

        // 5. Classical ss_dh + decrypt payload (anti-replay timestamp).
        let mut ss_dh = x25519_dh_checked(&self.x25519_private_key, &rs_x25519)?;
        let mut k = mix_key(&mut ck, &ss_dh)?;
        ss_dh.zeroize();

        let enc_payload = &received_message[off..];
        let payload = aead_decrypt(&k, &h, enc_payload)?;
        k.zeroize();
        mix_hash(&mut h, enc_payload);

        let state = PqResponderHandshakeState {
            suite,
            h,
            ck,
            re_x25519,
            re_kem,
            rs_x25519,
            rs_kem: rs_kem.clone(),
        };
        Ok((rs_x25519, rs_kem, state, payload))
    }

    /// Generate Message 2 and derive the post-handshake [`NoiseSession`] on the responder side.
    ///
    /// Wire layout of returned Message 2:
    /// `re_x25519[32] || ct_ee[ct_len] || ct_se[ct_len] || Enc(payload)[payload_len+16]`
    pub fn respond_to_client(
        &self,
        rng: &mut (impl rand::RngCore + rand::CryptoRng),
        mut state: PqResponderHandshakeState,
        payload: Option<&[u8]>,
    ) -> Result<(Vec<u8>, NoiseSession), NoiseError> {
        let suite = self.suite();
        if state.suite != suite {
            return Err(NoiseError::SuiteMismatch);
        }

        let payload = payload.unwrap_or(&[]);
        let ct_len = suite.ciphertext_len();
        let msg_len = (x25519::PUBLIC_KEY_SIZE + 2 * ct_len + AES_GCM_TAGLEN)
            .checked_add(payload.len())
            .ok_or(NoiseError::PayloadTooLarge)?;
        if msg_len > MAX_SIZE_NOISE_MSG {
            return Err(NoiseError::PayloadTooLarge);
        }

        // 1. Generate responder ephemeral X25519 keypair.
        let e_x25519 = x25519::PrivateKey::generate(rng);
        let e_x25519_pub = e_x25519.public_key();
        let mut msg2 = Vec::with_capacity(msg_len);
        msg2.extend_from_slice(e_x25519_pub.as_slice());
        mix_hash(&mut state.h, e_x25519_pub.as_slice());

        // 2. Hybrid ee: X25519 DH + ML-KEM encaps to initiator ephemeral KEM key.
        let mut ee_dh = x25519_dh_checked(&e_x25519, &state.re_x25519)?;
        let mut k_tmp = mix_key(&mut state.ck, &ee_dh)?;
        ee_dh.zeroize();
        k_tmp.zeroize();

        let (ct_ee, ss_ee) = state
            .re_kem
            .encapsulate(rng)
            .map_err(|_| NoiseError::Encrypt)?;
        msg2.extend_from_slice(ct_ee.as_bytes());
        mix_hash(&mut state.h, ct_ee.as_bytes());
        let mut k_tmp = mix_key(&mut state.ck, ss_ee.as_bytes())?;
        k_tmp.zeroize();

        // 3. Hybrid se: X25519 DH + ML-KEM encaps to initiator static KEM key.
        let mut se_dh = x25519_dh_checked(&e_x25519, &state.rs_x25519)?;
        let mut k_tmp = mix_key(&mut state.ck, &se_dh)?;
        se_dh.zeroize();
        k_tmp.zeroize();

        let (ct_se, ss_se) = state
            .rs_kem
            .encapsulate(rng)
            .map_err(|_| NoiseError::Encrypt)?;
        msg2.extend_from_slice(ct_se.as_bytes());
        mix_hash(&mut state.h, ct_se.as_bytes());
        let mut k = mix_key(&mut state.ck, ss_se.as_bytes())?;

        // 4. Encrypt responder payload and split transport keys (reversed k2/k1 for responder).
        let enc_payload = aead_encrypt(&k, &state.h, payload)?;
        k.zeroize();
        msg2.extend_from_slice(&enc_payload);
        mix_hash(&mut state.h, &enc_payload);

        let (k1, k2) = split_keys(&state.ck)?;
        let session = NoiseSession::new_hybrid(
            k2,
            k1,
            state.rs_x25519,
            state.rs_kem.clone(),
        );
        Ok((msg2, session))
    }
}

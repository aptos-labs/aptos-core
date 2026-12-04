# Post-Quantum Networking Stack Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Implement an algorithm-agile hybrid X25519 + ML-KEM (`pqIK`) handshake, same-port wire multiplexing, separate zero-breakage Move on-chain PQ key discovery, CLI/genesis tooling, and mixed-version E2E verification for the Aptos Core networking stack.

**Architecture:** Keep classical `Noise_IK_25519_AESGCM_SHA256`, `stake::ValidatorConfig`, and `NetworkAddress` BCS serialization completely intact so un-upgraded nodes never break. Add a parallel `pqIK` state machine in `crates/aptos-crypto` (sharing `NoiseSession`/`NoiseStream`), demultiplex inbound connections on the existing TCP port via an unambiguous 64-byte header, publish validators' PQ public keys in a separate feature-gated Move resource (`pq_network_config::ValidatorPqNetworkSet`), and enforce strict no-downgrade selection policies (`ClassicalOnly`, `PreferHybrid`, `RequireHybrid`).

**Tech Stack:** Rust (`libcrux-ml-kem`, `x25519-dalek`, `ring`, `sha2`, `sha3`, `hkdf`, `zeroize`, `bcs`, `serde`), Move (`aptos-framework`, `move-stdlib`), `cargo test`, `cargo xclippy`, `scripts/cargo_build_aptos_cached_packages.sh`.

## Global Constraints

- Design spec: `docs/superpowers/specs/2026-12-03-pq-networking-design.md` (benchmark evidence: `docs/superpowers/specs/2026-12-03-pq-noise-benchmark-report.md`).
- `crates/aptos-crypto` enforces `#![forbid(unsafe_code)]` and `#![deny(missing_docs)]`; every new public item must have doc comments and zero `unsafe` code.
- Never modify `stake::ValidatorConfig`, `stake::ValidatorSet`, or `types::network_address::Protocol` enum variants; legacy BCS serialization must remain 100% invariant.
- Initial default cipher suite is `PqNoiseSuite::X25519MlKem768AesGcmSha256 = 0x0001` (FIPS 203 ML-KEM-768, 1184B public key, 1088B ciphertext); `PqNoiseSuite::X25519MlKem1024AesGcmSha256 = 0x0002` (1568B public key, 1568B ciphertext) must also be supported behind the same enum.
- Private ML-KEM static keys serialize as 64-byte FIPS 203 seeds `(d, z)` tagged with `suite_id`, implement `ZeroizeOnDrop`, and use `SilentDebug`/`SilentDisplay`.
- Wire envelope magic is exact 16 bytes `b"APTOS_PQ_NOISE\x00\x01"`; hybrid responder key ID is `SHA3-256("APTOS_PQ_KEY_ID_V1" || suite_id_be || rs_x25519 || rs_kem)`.
- No silent downgrade: outbound hybrid failures never retry with classical `Noise_IK_25519`; inbound connections starting with `PQ_MAGIC` never fall through to classical `Noise_IK_25519`.
- Anti-replay timestamps in hybrid `Mutual` mode are checked in Message 1 and committed only after encrypted `HandshakeMsg` v1 decrypts successfully.
- Any Move file change under `aptos-move/framework/` requires running `scripts/cargo_build_aptos_cached_packages.sh` and committing regenerated `head.mrb` / SDK builder files.
- Do not modify `crates/aptos-telemetry`, `crates/aptos-telemetry-service`, `consensus/safety-rules/`, or `crates/aptos-crypto/src/noise.rs` legacy wire behavior.
- Commit messages follow `[area] Brief description` with no AI attribution trailers.

---

## File Structure Map

| File | Action | Responsibility |
|------|--------|----------------|
| `Cargo.toml`, `crates/aptos-crypto/Cargo.toml` | Modify | Pin formally verified FIPS 203 `libcrux-ml-kem` (`simd128`/`simd256` target-gated) and `zeroize` |
| `crates/aptos-crypto/src/ml_kem.rs` | Create | Algorithm-agile `PqNoiseSuite`, `PqPrivateKey` (64B seed, zeroizing), `PqPublicKey`, `PqCiphertext`, `PqSharedSecret`, encaps/decaps, key ID derivation |
| `crates/aptos-crypto/src/noise_pq.rs` | Create | Hybrid `pqIK` state machine (`PqNoiseConfig`, `PqInitiatorHandshakeState`, `PqResponderHandshakeState`), transcript/hybrid key schedule, `NoiseSession` construction |
| `crates/aptos-crypto/src/noise.rs` | Modify | Add `RemoteStaticKey` (`Classical` / `Hybrid`) and `NoiseSession::new_hybrid(...)` while keeping `get_remote_static() -> x25519::PublicKey` backwards-compatible |
| `crates/aptos-crypto/src/lib.rs` | Modify | Export `ml_kem` and `noise_pq` modules |
| `crates/aptos-crypto/src/unit_tests/noise_pq_test.rs` | Create | FIPS 203 KATs, `pqIK` round-trip, transcript tamper tests, `NoiseSession` parity |
| `aptos-move/framework/move-stdlib/sources/configs/features.move` | Modify | Add `const PQ_NETWORK_CONFIG: u64 = 133` + `is_pq_network_config_enabled()` |
| `aptos-move/framework/aptos-framework/sources/pq_network_config.move` | Create | `PqNetworkPublicKey`, `ValidatorPqNetworkConfig`, `ValidatorPqNetworkSet`, `update_pq_network_keys`, `initialize_if_needed`, `on_new_epoch`, Move unit tests |
| `aptos-move/framework/aptos-framework/sources/stake.move` | Modify | Expose friend/package helper for operator check & active/pending validator addresses if not already visible to `pq_network_config` |
| `aptos-move/framework/aptos-framework/sources/reconfiguration.move`, `reconfiguration_with_dkg.move`, `genesis.move` | Modify | Initialize `ValidatorPqNetworkSet` and refresh on epoch boundary when feature flag is enabled |
| `aptos-move/framework/cached-packages/src/head.mrb` (and generated SDK builders) | Regenerate | Rebuilt via `scripts/cargo_build_aptos_cached_packages.sh` |
| `types/src/on_chain_config/aptos_features.rs` | Modify | Add `FeatureFlag::PQ_NETWORK_CONFIG = 133` |
| `types/src/on_chain_config/validator_pq_network_set.rs` | Create | Rust `OnChainConfig` mirror of `ValidatorPqNetworkSet` + BCS unit tests |
| `types/src/on_chain_config/mod.rs` | Modify | Export `ValidatorPqNetworkSet` |
| `config/src/config/identity_config.rs` | Modify | Optional `#[serde(default)]` `pq_network_private_keys` on `IdentityBlob`, `IdentityFromConfig`, `IdentityFromStorage` |
| `config/src/config/network_config.rs` | Modify | `PqHandshakePolicy`, `pq_handshake_policy`, `pq_preferred_suites`, `Peer.pq_keys`, helper accessors |
| `network/framework/src/noise/error.rs` | Modify | Add PQ/downgrade error variants (`ClassicalHandshakeRejected`, `UnsupportedPqSuite`, `InvalidPqHeader`, `UnauthenticatedClientPqPubkey`, `PqKeyMissing`) |
| `network/framework/src/noise/handshake.rs` | Modify | Same-port 64B header wire multiplexing, `NoiseUpgrader` hybrid support, pre-crypto `trusted_peers` DoS gate, deferred `AntiReplayCommit` |
| `network/framework/src/noise/stream.rs` | Modify | Expose `get_remote_pq_static()` and `handshake_suite()` on `NoiseStream` |
| `network/framework/src/transport/mod.rs` | Modify | Wire deferred anti-replay commit after `HandshakeMsg` v1, pass `Option<PqPublicKey>` on outbound dial, add `handshake_suite` to `ConnectionMetadata` |
| `network/framework/src/connectivity_manager/mod.rs` | Modify | Track `PqPublicKeys` per `DiscoverySource`, deterministic suite selection & rotation round-robin |
| `network/framework/src/counters.rs`, `network/discovery/src/counters.rs` | Modify | `handshake_suite` label & `NETWORK_PQ_KEY_MISMATCH` gauge |
| `network/discovery/src/validator_set.rs` | Modify | Optionally read `ValidatorPqNetworkSet`, attach PQ keys to `Peer` (including `enable_validator_pfn_connections` union), check local PQ key mismatch |
| `network/builder/src/builder.rs`, `network/framework/src/peer_manager/builder.rs` | Modify | Pass local PQ keys and `PqHandshakePolicy` into `AptosNetTransport` / `NoiseUpgrader` / `ValidatorSetStream` |
| `crates/aptos/src/op/key.rs`, `crates/aptos/src/node/mod.rs` | Modify | CLI key generation/extraction for ML-KEM-768/1024 and `aptos node update-pq-network-keys` |
| `crates/aptos-genesis/src/keys.rs`, `crates/aptos-network-checker/src/check_endpoint.rs` | Modify | Optional genesis PQ keys & hybrid endpoint health check |
| `network/framework/src/noise/fuzzing.rs`, `testsuite/smoke-test/src/network_pq.rs` | Modify / Create | Wire-multiplexer fuzzing and 2×2 mixed-version / key-rotation E2E smoke tests |

---

### Task 1: FIPS 203 ML-KEM Cryptographic Primitive (`crates/aptos-crypto`)

**Files:**
- Modify: `Cargo.toml` (workspace dependencies)
- Modify: `crates/aptos-crypto/Cargo.toml`
- Create: `crates/aptos-crypto/src/ml_kem.rs`
- Modify: `crates/aptos-crypto/src/lib.rs`
- Test: `crates/aptos-crypto/src/ml_kem.rs` (`#[cfg(test)] mod tests`)

**Interfaces:**
- Consumes: `x25519::PublicKey`, `sha3::Sha3_256`, `zeroize::ZeroizeOnDrop`, `libcrux_ml_kem::{mlkem768, mlkem1024}`.
- Produces:
  - `pub enum PqNoiseSuite { X25519MlKem768AesGcmSha256 = 1, X25519MlKem1024AesGcmSha256 = 2 }`
  - `impl PqNoiseSuite`: `pub fn from_u16(id: u16) -> Option<Self>`, `pub fn as_u16(self) -> u16`, `pub fn protocol_name(self) -> &'static [u8]`, `pub fn public_key_len(self) -> usize`, `pub fn ciphertext_len(self) -> usize`, `pub fn expected_client_payload_len(self) -> usize`, `pub fn expected_server_response_len(self) -> usize`
  - `pub struct PqPrivateKey` (64-byte FIPS 203 seed + `PqNoiseSuite`, `ZeroizeOnDrop`, `SilentDebug`, `SilentDisplay`, `Serialize`/`Deserialize` via hex or BCS)
  - `impl PqPrivateKey`: `pub fn generate<R: RngCore + CryptoRng>(suite: PqNoiseSuite, rng: &mut R) -> Self`, `pub fn from_seed(suite: PqNoiseSuite, seed: [u8; 64]) -> Self`, `pub fn suite(&self) -> PqNoiseSuite`, `pub fn public_key(&self) -> PqPublicKey`, `pub fn decapsulate(&self, ct: &PqCiphertext) -> Result<PqSharedSecret, CryptoMaterialError>`
  - `pub struct PqPublicKey` (`Clone, Debug, Eq, Hash, PartialEq, Serialize, Deserialize`)
  - `impl PqPublicKey`: `pub fn from_bytes(suite: PqNoiseSuite, bytes: &[u8]) -> Result<Self, CryptoMaterialError>`, `pub fn suite(&self) -> PqNoiseSuite`, `pub fn as_bytes(&self) -> &[u8]`, `pub fn encapsulate<R: RngCore + CryptoRng>(&self, rng: &mut R) -> Result<(PqCiphertext, PqSharedSecret), CryptoMaterialError>`
  - `pub fn compute_hybrid_key_id(suite: PqNoiseSuite, x25519_pk: &x25519::PublicKey, pq_pk: &PqPublicKey) -> [u8; 32]`

- [ ] **Step 1: Add `libcrux-ml-kem` (target-gated SIMD) and `zeroize` to workspace `Cargo.toml` and `crates/aptos-crypto/Cargo.toml`**

In root `Cargo.toml` under `[workspace.dependencies]` (keep alphabetically sorted per `cargo sort`):
```toml
libcrux-ml-kem = { version = "=0.0.12" }
```
In `crates/aptos-crypto/Cargo.toml` under `[dependencies]` (keep alphabetically sorted) and target-specific SIMD sections:
```toml
[dependencies]
libcrux-ml-kem = { workspace = true }
zeroize = { workspace = true }

[target.'cfg(target_arch = "aarch64")'.dependencies]
libcrux-ml-kem = { workspace = true, features = ["simd128"] }

[target.'cfg(target_arch = "x86_64")'.dependencies]
libcrux-ml-kem = { workspace = true, features = ["simd256"] }
```
Verify crate resolution and workspace compatibility:
Run: `cargo check -p aptos-crypto`
Expected: Compiles cleanly with zero `pkcs8` or `slh-dsa` conflicts.

- [ ] **Step 2: Write the failing unit tests in `crates/aptos-crypto/src/ml_kem.rs` and export module in `crates/aptos-crypto/src/lib.rs`**

Add `pub mod ml_kem;` (alphabetical, between `input_secret` and `multi_ed25519`) in `crates/aptos-crypto/src/lib.rs`.

Create `crates/aptos-crypto/src/ml_kem.rs` with stub types and failing tests covering:
```rust
#[cfg(test)]
mod tests {
    use super::*;
    use crate::{test_utils::TEST_SEED, Uniform};
    use rand::{rngs::StdRng, SeedableRng};

    #[test]
    fn test_ml_kem_768_roundtrip_and_seed_determinism() {
        let mut rng = StdRng::from_seed(TEST_SEED);
        let sk = PqPrivateKey::generate(PqNoiseSuite::X25519MlKem768AesGcmSha256, &mut rng);
        let pk = sk.public_key();
        assert_eq!(pk.as_bytes().len(), 1184);

        // Seed serialization round-trip preserves identical public key and decapsulation.
        let bytes = bcs::to_bytes(&sk).unwrap();
        let sk2: PqPrivateKey = bcs::from_bytes(&bytes).unwrap();
        assert_eq!(sk2.public_key(), pk);

        let (ct, ss_enc) = pk.encapsulate(&mut rng).unwrap();
        assert_eq!(ct.as_bytes().len(), 1088);
        let ss_dec = sk2.decapsulate(&ct).unwrap();
        assert_eq!(ss_enc.as_bytes(), ss_dec.as_bytes());
    }

    #[test]
    fn test_ml_kem_1024_roundtrip() {
        let mut rng = StdRng::from_seed(TEST_SEED);
        let sk = PqPrivateKey::generate(PqNoiseSuite::X25519MlKem1024AesGcmSha256, &mut rng);
        let pk = sk.public_key();
        assert_eq!(pk.as_bytes().len(), 1568);

        let (ct, ss_enc) = pk.encapsulate(&mut rng).unwrap();
        assert_eq!(ct.as_bytes().len(), 1568);
        let ss_dec = sk.decapsulate(&ct).unwrap();
        assert_eq!(ss_enc.as_bytes(), ss_dec.as_bytes());
    }

    #[test]
    fn test_implicit_rejection_on_tampered_ciphertext() {
        let mut rng = StdRng::from_seed(TEST_SEED);
        let sk = PqPrivateKey::generate(PqNoiseSuite::X25519MlKem768AesGcmSha256, &mut rng);
        let pk = sk.public_key();
        let (mut ct_bytes, ss_enc) = {
            let (ct, ss) = pk.encapsulate(&mut rng).unwrap();
            (ct.as_bytes().to_vec(), ss)
        };
        ct_bytes[0] ^= 0x01;
        let bad_ct = PqCiphertext::from_bytes(pk.suite(), &ct_bytes).unwrap();
        let ss_dec = sk.decapsulate(&bad_ct).unwrap();
        assert_ne!(ss_enc.as_bytes(), ss_dec.as_bytes());
    }

    #[test]
    fn test_suite_mismatch_length_and_modulus_validation() {
        let err = PqPublicKey::from_bytes(PqNoiseSuite::X25519MlKem768AesGcmSha256, &[0u8; 32]);
        assert!(err.is_err());

        // FIPS 203 Section 7.2 modulus check: all-0xFF coefficients (>= q=3329) must be rejected.
        let invalid_mod = PqPublicKey::from_bytes(
            PqNoiseSuite::X25519MlKem768AesGcmSha256,
            &[0xFFu8; 1184],
        );
        assert!(invalid_mod.is_err());

        let mut rng = StdRng::from_seed(TEST_SEED);
        let sk768 = PqPrivateKey::generate(PqNoiseSuite::X25519MlKem768AesGcmSha256, &mut rng);
        let sk1024 = PqPrivateKey::generate(PqNoiseSuite::X25519MlKem1024AesGcmSha256, &mut rng);
        let (ct1024, _) = sk1024.public_key().encapsulate(&mut rng).unwrap();
        assert!(sk768.decapsulate(&ct1024).is_err());
    }

    #[test]
    fn test_hybrid_key_id_domain_separation() {
        let mut rng = StdRng::from_seed(TEST_SEED);
        let x_pk = x25519::PrivateKey::generate(&mut rng).public_key();
        let pq_pk = PqPrivateKey::generate(PqNoiseSuite::X25519MlKem768AesGcmSha256, &mut rng)
            .public_key();
        let id1 = compute_hybrid_key_id(pq_pk.suite(), &x_pk, &pq_pk);
        let id2 = compute_hybrid_key_id(pq_pk.suite(), &x_pk, &pq_pk);
        assert_eq!(id1, id2);
        assert_ne!(&id1, x_pk.as_slice());
    }
}
```

- [ ] **Step 3: Run tests to verify failure**

Run: `cargo test -p aptos-crypto ml_kem`
Expected: FAIL (unimplemented stubs / compilation failure).

- [ ] **Step 4: Implement `crates/aptos-crypto/src/ml_kem.rs`**

Implement full FIPS 203 wrapper using `libcrux_ml_kem::{mlkem768, mlkem1024}` (`generate_key_pair`, `validate_public_key`, `encapsulate`, `decapsulate`) with:
- Exact doc comments on every public symbol (`#![deny(missing_docs)]`) and zero `unsafe` code inside `aptos-crypto`.
- `PqPrivateKey` storing `{ suite: PqNoiseSuite, seed: [u8; 64] }` with `#[derive(ZeroizeOnDrop)]`, `SilentDebug`, `SilentDisplay`, human-readable hex encoding (`pq-priv-<suite_hex>-<seed_hex>`) and BCS encoding. Note: expand the decapsulation key via `generate_key_pair(seed)` (or cache it inside `PqNoiseConfig` at startup so `decapsulate` does not re-run `generate_key_pair` per handshake!).
- `PqPublicKey` storing `{ suite: PqNoiseSuite, bytes: Vec<u8> }` validating exact `suite.public_key_len()` AND calling `validate_public_key` (FIPS 203 Section 7.2 modulus check) on `from_bytes` and `Deserialize`, human-readable encoding (`pq-pub-<suite_hex>-<bytes_hex>`).
- `PqSharedSecret([u8; 32])` with `ZeroizeOnDrop`.
- `compute_hybrid_key_id`:
```rust
pub fn compute_hybrid_key_id(
    suite: PqNoiseSuite,
    x25519_pk: &x25519::PublicKey,
    pq_pk: &PqPublicKey,
) -> [u8; 32] {
    use sha3::{Digest, Sha3_256};
    let mut hasher = Sha3_256::new();
    hasher.update(b"APTOS_PQ_KEY_ID_V1");
    hasher.update(suite.as_u16().to_be_bytes());
    hasher.update(x25519_pk.as_slice());
    hasher.update(pq_pk.as_bytes());
    hasher.finalize().into()
}
```
- Add a NIST FIPS 203 official deterministic KeyGen+Encaps+Decaps KAT test vector for ML-KEM-768 and ML-KEM-1024.

- [ ] **Step 5: Run tests and clippy**

Run: `cargo test -p aptos-crypto ml_kem && cargo xclippy -p aptos-crypto`
Expected: All `ml_kem` tests PASS, zero clippy or missing-docs warnings.

- [ ] **Step 6: Commit**

```bash
git add Cargo.toml Cargo.lock crates/aptos-crypto/Cargo.toml crates/aptos-crypto/src/lib.rs crates/aptos-crypto/src/ml_kem.rs
git commit -m "[crypto] Add algorithm-agile FIPS 203 ML-KEM primitive"
```

---

### Task 2: Hybrid PQNoise `pqIK` Handshake & `NoiseSession` Extension (`crates/aptos-crypto`)

**Files:**
- Modify: `crates/aptos-crypto/src/noise.rs:584-630`
- Create: `crates/aptos-crypto/src/noise_pq.rs`
- Modify: `crates/aptos-crypto/src/lib.rs`
- Create: `crates/aptos-crypto/src/unit_tests/noise_pq_test.rs`
- Modify: `crates/aptos-crypto/src/unit_tests/mod.rs`
- Modify: `crates/aptos-crypto/benches/noise.rs` (add `pqIK` ML-KEM-768 and ML-KEM-1024 handshake benchmark groups)

**Interfaces:**
- Consumes: `crate::ml_kem::{PqNoiseSuite, PqPrivateKey, PqPublicKey, PqCiphertext, PqSharedSecret}`, `crate::x25519`, `crate::noise::{NoiseError, NoiseSession, AES_GCM_TAGLEN, AES_NONCE_SIZE}`, `crate::hkdf::Hkdf`.
- Produces:
  - `noise::RemoteStaticKey`: `pub enum RemoteStaticKey { Classical(x25519::PublicKey), Hybrid { x25519: x25519::PublicKey, pq: PqPublicKey } }`
  - `NoiseSession::get_remote_static(&self) -> x25519::PublicKey` (unchanged signature for all existing callers)
  - `NoiseSession::get_remote_pq_static(&self) -> Option<&PqPublicKey>`
  - `NoiseSession::pq_suite(&self) -> Option<PqNoiseSuite>`
  - `noise_pq::PqNoiseConfig`: `new(x25519_sk: x25519::PrivateKey, pq_sk: PqPrivateKey) -> Self`, `suite()`, `x25519_public_key()`, `pq_public_key()`, `key_id() -> [u8; 32]`
  - `PqNoiseConfig::initiate_connection(&self, rng, prologue: &[u8], remote_x25519: x25519::PublicKey, remote_pq: &PqPublicKey, payload: Option<&[u8]>) -> Result<(PqInitiatorHandshakeState, Vec<u8>), NoiseError>`
  - `PqNoiseConfig::finalize_connection(&self, state: PqInitiatorHandshakeState, received_message: &[u8]) -> Result<(Vec<u8>, NoiseSession), NoiseError>`
  - `PqNoiseConfig::parse_client_init_message(&self, prologue: &[u8], received_message: &[u8]) -> Result<(x25519::PublicKey, PqPublicKey, PqResponderHandshakeState, Vec<u8>), NoiseError>`
  - `PqNoiseConfig::respond_to_client(&self, rng, state: PqResponderHandshakeState, payload: Option<&[u8]>) -> Result<(Vec<u8>, NoiseSession), NoiseError>`

- [ ] **Step 1: Write failing tests in `crates/aptos-crypto/src/unit_tests/noise_pq_test.rs`**

Register `mod noise_pq_test;` in `crates/aptos-crypto/src/unit_tests/mod.rs` and write tests:
```rust
use crate::{
    ml_kem::{PqNoiseSuite, PqPrivateKey},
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
        .initiate_connection(&mut rng, prologue, resp_x_pub, &resp_pq_pub, Some(&ts_payload))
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

    let (resp_payload, mut init_session) = initiator
        .finalize_connection(init_state, &msg2)
        .unwrap();
    assert!(resp_payload.is_empty());
    assert_eq!(init_session.get_remote_static(), resp_x_pub);
    assert_eq!(init_session.get_remote_pq_static(), Some(&resp_pq_pub));
    assert_eq!(init_session.pq_suite(), Some(suite));
    assert_eq!(resp_session.get_remote_static(), init_x_pub);
    assert_eq!(resp_session.get_remote_pq_static(), Some(&init_pq_pub));

    // Bidirectional transport encryption parity via shared NoiseSession.
    let mut buf = b"hello post-quantum aptos".to_vec();
    let tag = init_session.write_message_in_place(&mut buf).unwrap();
    buf.extend_from_slice(&tag);
    let pt = resp_session.read_message_in_place(&mut buf).unwrap();
    assert_eq!(pt, b"hello post-quantum aptos");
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
    assert!(responder.parse_client_init_message(b"prologue-b", &msg1).is_err());

    // Tampered ct_es must fail AEAD authentication (implicit rejection yields wrong ss_es).
    let mut bad_msg1 = msg1.clone();
    bad_msg1[32 + 1184] ^= 0x80;
    assert!(responder.parse_client_init_message(b"prologue-a", &bad_msg1).is_err());

    // Tampered ct_se in msg2 must fail initiator finalize_connection.
    let (_, _, resp_state, _) = responder.parse_client_init_message(b"prologue-a", &msg1).unwrap();
    let (mut msg2, _) = responder.respond_to_client(&mut rng, resp_state, None).unwrap();
    msg2[32 + 1088] ^= 0x01;
    assert!(initiator.finalize_connection(init_state, &msg2).is_err());
}
```

- [ ] **Step 2: Run test to verify failure**

Run: `cargo test -p aptos-crypto noise_pq_test`
Expected: FAIL (`noise_pq` module not found).

- [ ] **Step 3: Extend `NoiseSession` in `crates/aptos-crypto/src/noise.rs` and implement `crates/aptos-crypto/src/noise_pq.rs`**

In `crates/aptos-crypto/src/noise.rs`:
- Add `remote_pq_public_key: Option<crate::ml_kem::PqPublicKey>` field to `NoiseSession`.
- Keep `NoiseSession::new(...)` setting `remote_pq_public_key: None`.
- Add `pub(crate) fn new_hybrid(write_key: Vec<u8>, read_key: Vec<u8>, remote_x25519: x25519::PublicKey, remote_pq: crate::ml_kem::PqPublicKey) -> Self`.
- Add `pub fn get_remote_pq_static(&self) -> Option<&crate::ml_kem::PqPublicKey>` and `pub fn pq_suite(&self) -> Option<crate::ml_kem::PqNoiseSuite>`.

In `crates/aptos-crypto/src/noise_pq.rs`:
- Implement exact PQNoise `pqIK` hybrid transcript per Spec Section 3.2:
  1. `h = SHA256(suite.protocol_name())`, `ck = h`.
  2. `MixHash(prologue)`, `MixHash(rs_x25519.as_slice())`, `MixHash(rs_kem.as_bytes())`.
  3. Msg 1 (`I -> R`):
     - Generate `e_x25519` and ephemeral `e_kem = PqPrivateKey::generate(suite, rng)` -> `e_kem_pub = e_kem.public_key()`.
     - Write `e_x25519` (32B), `MixHash(e_x25519)`; write `e_kem_pub` (`pk_len`), `MixHash(e_kem_pub)`.
     - Compute `es_dh = e_x25519.diffie_hellman(&rs_x25519)`, `MixKey(es_dh)`.
     - Compute `(ct_es, ss_es) = rs_kem.encapsulate(rng)`, write `ct_es` (`ct_len`), `MixHash(ct_es)`, `MixKey(ss_es)` -> AEAD key `k`.
     - Encrypt `is_x25519 || is_kem` with `(k, nonce=0, ad=h)` -> `enc_s` (`32 + pk_len + 16`), write `enc_s`, `MixHash(enc_s)`.
     - Compute `ss_dh = is_x25519.diffie_hellman(&rs_x25519)`, `MixKey(ss_dh)` -> AEAD key `k`.
     - Encrypt `payload` with `(k, nonce=0, ad=h)` -> `enc_payload`, write `enc_payload`, `MixHash(enc_payload)`.
  4. Msg 2 (`R -> I`):
     - Generate `re_x25519`; write `re_x25519` (32B), `MixHash(re_x25519)`.
     - `ee_dh = re_x25519.diffie_hellman(&e_x25519)`, `MixKey(ee_dh)`.
     - `(ct_ee, ss_ee) = e_kem_pub.encapsulate(rng)`, write `ct_ee`, `MixHash(ct_ee)`, `MixKey(ss_ee)`.
     - `se_dh = re_x25519.diffie_hellman(&is_x25519)`, `MixKey(se_dh)`.
     - `(ct_se, ss_se) = is_kem.encapsulate(rng)`, write `ct_se`, `MixHash(ct_se)`, `MixKey(ss_se)` -> AEAD key `k`.
     - Encrypt `payload` (empty) with `(k, nonce=0, ad=h)` -> `enc_payload` (16B), write `enc_payload`, `MixHash(enc_payload)`.
     - Split `(k1, k2) = HKDF_no_ikm(ck)` -> `NoiseSession::new_hybrid(...)`.
- Export `pub mod noise_pq;` in `crates/aptos-crypto/src/lib.rs`.
- Add `pqIK` ML-KEM-768 and ML-KEM-1024 handshake benchmarks in `crates/aptos-crypto/benches/noise.rs` alongside existing `Noise_IK` benchmarks.

- [ ] **Step 4: Run tests and clippy**

Run: `cargo test -p aptos-crypto noise && cargo xclippy -p aptos-crypto`
Expected: Both legacy `noise_test` and new `noise_pq_test` PASS, zero warnings.

- [ ] **Step 5: Commit**

```bash
git add crates/aptos-crypto/src/lib.rs crates/aptos-crypto/src/noise.rs crates/aptos-crypto/src/noise_pq.rs crates/aptos-crypto/src/unit_tests/mod.rs crates/aptos-crypto/src/unit_tests/noise_pq_test.rs crates/aptos-crypto/benches/noise.rs
git commit -m "[crypto] Implement hybrid PQNoise pqIK handshake"
```

---

### Task 3: Move Framework Feature Flag & `pq_network_config.move`

**Files:**
- Modify: `aptos-move/framework/move-stdlib/sources/configs/features.move:995-1010`
- Create: `aptos-move/framework/aptos-framework/sources/pq_network_config.move`
- Modify: `aptos-move/framework/aptos-framework/sources/stake.move` (add `friend aptos_framework::pq_network_config;` and read-only helper for operator verification + active/pending validator addresses)
- Modify: `aptos-move/framework/aptos-framework/sources/genesis.move`, `reconfiguration.move`, `reconfiguration_with_dkg.move`
- Regenerate: `aptos-move/framework/cached-packages/src/head.mrb` and generated SDK builders

**Interfaces:**
- Consumes: `std::features::is_pq_network_config_enabled()`, `aptos_framework::stake` operator check & validator set address lists.
- Produces:
  - Move `0x1::features::PQ_NETWORK_CONFIG = 133` and `public fun is_pq_network_config_enabled(): bool`
  - Move `0x1::pq_network_config::ValidatorPqNetworkSet` (OnChainConfig resource at `@aptos_framework`)
  - Move entry `0x1::pq_network_config::update_pq_network_keys(operator: &signer, pool_address: address, validator_pq_keys: vector<PqNetworkPublicKey>, fullnode_pq_keys: vector<PqNetworkPublicKey>)`
  - Move friend hooks `initialize_if_needed(framework: &signer)` and `on_new_epoch()`

- [ ] **Step 1: Add feature flag `PQ_NETWORK_CONFIG = 133` in `features.move`**

In `aptos-move/framework/move-stdlib/sources/configs/features.move`:
```move
    /// Whether validators may publish post-quantum networking keys in `pq_network_config`.
    /// Lifetime: transient
    const PQ_NETWORK_CONFIG: u64 = 133;

    public fun get_pq_network_config_feature(): u64 {
        PQ_NETWORK_CONFIG
    }

    public fun is_pq_network_config_enabled(): bool {
        is_enabled(PQ_NETWORK_CONFIG)
    }
```

- [ ] **Step 2: Create `aptos-move/framework/aptos-framework/sources/pq_network_config.move` with Move unit tests first**

Write `pq_network_config.move` with:
- Structs `PqNetworkPublicKey { suite_id: u16, public_key: vector<u8> }`, `ValidatorPqNetworkConfig`, `ValidatorPqInfo`, `ValidatorPqNetworkSet`, and `#[event] struct UpdatePqNetworkKeys`.
- Constants: `SUITE_X25519_MLKEM768: u16 = 1` (`LEN = 1184`), `SUITE_X25519_MLKEM1024: u16 = 2` (`LEN = 1568`), `MAX_KEYS_PER_ROLE: u64 = 2`.
- Error codes: `EFEATURE_NOT_ENABLED`, `ENOT_OPERATOR`, `ETOO_MANY_KEYS`, `EINVALID_SUITE_ID`, `EINVALID_KEY_LENGTH`, `EDUPLICATE_KEY`.
- Entry function `update_pq_network_keys(...)` validating feature flag, operator authorization via `stake::assert_operator(operator, pool_address)`, bounds, suite/length match, and uniqueness.
- `public(friend) fun initialize_if_needed(framework: &signer)` moving an empty `ValidatorPqNetworkSet` to `@aptos_framework` if not present.
- `public(friend) fun on_new_epoch()` snapshotting published `ValidatorPqNetworkConfig` entries for `active_validators`, `pending_inactive`, and `pending_active` into `ValidatorPqNetworkSet` when `features::is_pq_network_config_enabled() && exists<ValidatorPqNetworkSet>(@aptos_framework)`.
- Inline `#[test]` unit tests covering:
  1. Rejects `update_pq_network_keys` when feature flag is OFF.
  2. Rejects non-operator signer.
  3. Rejects invalid `suite_id`, wrong key length (e.g. 1183 or 1185 for suite 1), > 2 keys, duplicate keys.
  4. Accepts valid ML-KEM-768 and ML-KEM-1024 keys (including 2-key rotation set) and snapshots them into `ValidatorPqNetworkSet` on `on_new_epoch()`.

- [ ] **Step 3: Wire `stake.move`, `genesis.move`, `reconfiguration.move`, and `reconfiguration_with_dkg.move`**

- In `stake.move`: add `friend aptos_framework::pq_network_config;`, expose `public(friend) fun assert_operator(operator: &signer, pool_address: address)` and `public(friend) fun get_validator_set_addresses(): (vector<address>, vector<address>, vector<address>)`.
- In `genesis.move` and `reconfiguration_with_dkg.move::finish(framework)`: call `pq_network_config::initialize_if_needed(framework);`.
- In `reconfiguration.move::reconfigure()`: call `pq_network_config::on_new_epoch();` right after `stake::on_new_epoch();`.

- [ ] **Step 4: Run Move framework tests and rebuild cached packages**

Run:
```bash
cargo test -p aptos-framework -- pq_network_config
scripts/cargo_build_aptos_cached_packages.sh
git status aptos-move/framework/cached-packages/
```
Expected: All Move unit tests PASS, `head.mrb` (and any generated SDK builders) regenerated cleanly.

- [ ] **Step 5: Commit**

```bash
git add aptos-move/framework/move-stdlib/sources/configs/features.move \
  aptos-move/framework/aptos-framework/sources/pq_network_config.move \
  aptos-move/framework/aptos-framework/sources/stake.move \
  aptos-move/framework/aptos-framework/sources/genesis.move \
  aptos-move/framework/aptos-framework/sources/reconfiguration.move \
  aptos-move/framework/aptos-framework/sources/reconfiguration_with_dkg.move \
  aptos-move/framework/cached-packages/
git commit -m "[framework] Add feature-gated pq_network_config module for PQ keys"
```

---

### Task 4: Rust `FeatureFlag` & `ValidatorPqNetworkSet` `OnChainConfig` (`types/`)

**Files:**
- Modify: `types/src/on_chain_config/aptos_features.rs`
- Create: `types/src/on_chain_config/validator_pq_network_set.rs`
- Modify: `types/src/on_chain_config/mod.rs`

**Interfaces:**
- Consumes: `aptos_crypto::ml_kem::{PqNoiseSuite, PqPublicKey}`, `OnChainConfig` trait.
- Produces:
  - `FeatureFlag::PQ_NETWORK_CONFIG = 133` (off by default in `default_features()` for Phase 0/1)
  - `ValidatorPqNetworkSet` implementing `OnChainConfig` (`MODULE_IDENTIFIER = "pq_network_config"`, `TYPE_IDENTIFIER = "ValidatorPqNetworkSet"`)
  - `ValidatorPqNetworkConfig::validator_pq_public_keys(&self) -> Vec<PqPublicKey>` and `fullnode_pq_public_keys(&self) -> Vec<PqPublicKey>` (skips unknown future `suite_id`s gracefully for forward compatibility!)

- [ ] **Step 1: Write failing unit tests in `types/src/on_chain_config/validator_pq_network_set.rs`**

```rust
#[cfg(test)]
mod tests {
    use super::*;
    use aptos_crypto::ml_kem::{PqNoiseSuite, PqPrivateKey};
    use aptos_crypto::test_utils::TEST_SEED;
    use rand::{rngs::StdRng, SeedableRng};

    #[test]
    fn test_bcs_roundtrip_and_unknown_suite_ignored() {
        let mut rng = StdRng::from_seed(TEST_SEED);
        let pk768 = PqPrivateKey::generate(PqNoiseSuite::X25519MlKem768AesGcmSha256, &mut rng)
            .public_key();
        let cfg = ValidatorPqNetworkConfig {
            validator_pq_keys: vec![
                OnChainPqNetworkPublicKey {
                    suite_id: pk768.suite().as_u16(),
                    public_key: pk768.as_bytes().to_vec(),
                },
                // Unknown future suite must be ignored rather than failing deserialization.
                OnChainPqNetworkPublicKey {
                    suite_id: 99,
                    public_key: vec![0xAA; 64],
                },
            ],
            fullnode_pq_keys: vec![],
        };
        let set = ValidatorPqNetworkSet {
            active_validators: vec![ValidatorPqInfo {
                addr: AccountAddress::ONE,
                config: cfg,
            }],
            pending_inactive: vec![],
            pending_active: vec![],
        };
        let bytes = bcs::to_bytes(&set).unwrap();
        let decoded = ValidatorPqNetworkSet::deserialize_into_config(&bytes).unwrap();
        assert_eq!(decoded, set);
        assert_eq!(
            decoded.active_validators[0].config.validator_pq_public_keys(),
            vec![pk768]
        );
    }
}
```

- [ ] **Step 2: Run test to verify failure**

Run: `cargo test -p aptos-types validator_pq_network_set`
Expected: FAIL (module not defined).

- [ ] **Step 3: Implement `FeatureFlag::PQ_NETWORK_CONFIG = 133` and `validator_pq_network_set.rs`**

- Add `PQ_NETWORK_CONFIG = 133` to `FeatureFlag` in `types/src/on_chain_config/aptos_features.rs` (do NOT add to `default_features()`, so Phase 0/1 keeps it disabled by default).
- Implement `OnChainPqNetworkPublicKey`, `ValidatorPqNetworkConfig`, `ValidatorPqInfo`, `ValidatorPqNetworkSet` matching the exact Move BCS field layout from Task 3, plus `impl OnChainConfig for ValidatorPqNetworkSet`.
- Export from `types/src/on_chain_config/mod.rs`.

- [ ] **Step 4: Run tests and clippy**

Run: `cargo test -p aptos-types validator_pq_network_set && cargo test -p aptos-types aptos_features && cargo xclippy -p aptos-types`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add types/src/on_chain_config/aptos_features.rs types/src/on_chain_config/validator_pq_network_set.rs types/src/on_chain_config/mod.rs
git commit -m "[types] Add PQ_NETWORK_CONFIG flag and ValidatorPqNetworkSet on-chain config"
```

---

### Task 5: Config, `PqHandshakePolicy`, `Peer.pq_keys`, and Identity Extensions (`config/`)

**Files:**
- Modify: `config/src/config/identity_config.rs`
- Modify: `config/src/config/network_config.rs`

**Interfaces:**
- Consumes: `aptos_crypto::ml_kem::{PqNoiseSuite, PqPrivateKey, PqPublicKey}`.
- Produces:
  - `PqHandshakePolicy` (`ClassicalOnly`, `PreferHybrid` [default], `RequireHybrid`)
  - `NetworkConfig.pq_handshake_policy: PqHandshakePolicy` (default `PreferHybrid`)
  - `NetworkConfig.pq_preferred_suites: Vec<PqNoiseSuite>` (default `[X25519MlKem768AesGcmSha256, X25519MlKem1024AesGcmSha256]`)
  - `NetworkConfig::pq_identity_keys(&self) -> Vec<PqPrivateKey>`
  - `Peer.pq_keys: HashSet<PqPublicKey>` (`#[serde(default)]`)
  - `IdentityBlob.pq_network_private_keys: Option<Vec<PqPrivateKey>>` (`#[serde(default, skip_serializing_if = "Option::is_none")]`)
  - `IdentityFromConfig.pq_keys: Vec<ConfigKey<PqPrivateKey>>` (`#[serde(default, skip_serializing_if = "Vec::is_empty")]`)
  - `IdentityFromStorage.pq_key_names: Vec<String>` (`#[serde(default, skip_serializing_if = "Vec::is_empty")]`)

- [ ] **Step 1: Write failing backwards-compatibility YAML deserialization tests in `config/src/config/network_config.rs`**

Add unit tests verifying:
1. Legacy `NetworkConfig`, `Peer`, and `IdentityBlob` YAML without any PQ fields deserialize cleanly (`pq_handshake_policy == PreferHybrid`, `pq_keys.is_empty()`, `pq_network_private_keys.is_none()`).
2. Updated YAML with `pq_handshake_policy: require_hybrid`, `Peer.pq_keys`, and `IdentityBlob.pq_network_private_keys` round-trips cleanly.
3. Rejects configuring > 2 local PQ keys in `NetworkConfig::sanitize`.

- [ ] **Step 2: Run test to verify failure**

Run: `cargo test -p aptos-config network_config::tests::test_pq_`
Expected: FAIL (fields/types missing).

- [ ] **Step 3: Implement identity and network config additions**

- Update `IdentityBlob`, `IdentityFromConfig`, `IdentityFromStorage` in `config/src/config/identity_config.rs` using `#[serde(default)]` so `#[serde(deny_unknown_fields)]` remains strict while legacy YAML files stay valid.
- Update `NetworkConfig` and `Peer` in `config/src/config/network_config.rs`. Add `NetworkConfig::pq_identity_keys(&self) -> Vec<PqPrivateKey>` reading from `FromConfig`, `FromFile` (`IdentityBlob`), or `FromStorage` (returning `vec![]` when absent).

- [ ] **Step 4: Run tests and clippy**

Run: `cargo test -p aptos-config && cargo xclippy -p aptos-config`
Expected: PASS (all existing config snapshot/YAML tests continue passing!).

- [ ] **Step 5: Commit**

```bash
git add config/src/config/identity_config.rs config/src/config/network_config.rs
git commit -m "[config] Add PQ handshake policy, Peer PQ keys, and IdentityBlob PQ key support"
```

---

### Task 6: Same-Port Wire Multiplexing, Pre-Crypto DoS Gate & Deferred Anti-Replay (`network/framework/src/noise/`)

**Files:**
- Modify: `network/framework/src/noise/mod.rs`
- Modify: `network/framework/src/noise/error.rs`
- Modify: `network/framework/src/noise/stream.rs`
- Modify: `network/framework/src/noise/handshake.rs`

**Interfaces:**
- Consumes: `aptos_crypto::{ml_kem::*, noise_pq::*, x25519}`, `aptos_config::config::PqHandshakePolicy`.
- Produces:
  - `noise::HandshakeSuite`: `pub enum HandshakeSuite { ClassicalX25519, HybridX25519MlKem768, HybridX25519MlKem1024 }` (with `as_str(&self) -> &'static str` for Prometheus labels)
  - `PQ_WIRE_MAGIC: [u8; 16] = *b"APTOS_PQ_NOISE\x00\x01"`
  - `PendingAntiReplayCommit`: RAII/explicit handle returned by `NoiseUpgrader::upgrade_inbound` with `pub fn commit(self)` called by `transport::upgrade_inbound` only after encrypted `HandshakeMsg` v1 succeeds.
  - `NoiseUpgrader::new_with_pq(network_context, x25519_key, pq_keys: Vec<PqPrivateKey>, policy: PqHandshakePolicy, preferred_suites: Vec<PqNoiseSuite>, auth_mode)` (keep `NoiseUpgrader::new(...)` delegating with `pq_keys = vec![]`, `policy = PreferHybrid` for existing callers/tests!).
  - `NoiseUpgrader::upgrade_outbound` accepting `remote_pq_pubkey: Option<&PqPublicKey>` (or a dedicated `upgrade_outbound_with_pq` helper) enforcing strict no-downgrade rules.
  - `NoiseStream::get_remote_pq_static(&self) -> Option<&PqPublicKey>` and `NoiseStream::handshake_suite(&self) -> HandshakeSuite`.

- [ ] **Step 1: Write failing unit tests in `network/framework/src/noise/handshake.rs`**

Write tests covering:
1. `test_same_port_multiplexing_classical_and_hybrid`: A single hybrid-enabled listener accepts a legacy `Noise_IK` dialer AND a hybrid `pqIK` (ML-KEM-768 and ML-KEM-1024) dialer on the same `NoiseUpgrader`.
2. `test_require_hybrid_rejects_classical_inbound_and_outbound`: Listener with `RequireHybrid` rejects classical client with `ClassicalHandshakeRejected`; dialer with `RequireHybrid` fails when `remote_pq_pubkey` is `None`.
3. `test_no_fallthrough_on_malformed_pq_magic`: Sending `PQ_WIRE_MAGIC` with bad `suite_id`, non-zero `flags`, wrong `payload_len`, or wrong `expected_responder_key_id` returns a PQ error and never attempts classical `Noise_IK`.
4. `test_mutual_mode_pre_crypto_rejection_and_pq_key_auth`: Unknown `PeerId` or mismatched PQ public key is rejected in `Mutual` mode.
5. `test_deferred_anti_replay_commit`: Dropping `PendingAntiReplayCommit` without calling `.commit()` does NOT advance `AntiReplayTimestamps`; calling `.commit()` advances it and blocks replay of the same/older timestamp.
6. `test_dual_local_pq_keys_rotation`: Listener configured with 2 local PQ keys dispatches correctly to either key based on `expected_responder_key_id`.

- [ ] **Step 2: Run test to verify failure**

Run: `cargo test -p aptos-network noise::handshake::test::test_same_port_`
Expected: FAIL.

- [ ] **Step 3: Implement wire multiplexing, `AntiReplayTimestamps` 32-byte key ID, and `PendingAntiReplayCommit`**

- Update `AntiReplayTimestamps` (`network/framework/src/noise/handshake.rs:41`) from `HashMap<x25519::PublicKey, u64>` to `HashMap<[u8; 32], u64>` (using `x25519_pk.to_bytes()` for classical, `compute_hybrid_key_id(...)` for hybrid).
- Add error variants to `network/framework/src/noise/error.rs` and include downgrade/tamper variants in `should_security_log()`.
- Implement the 64-byte header dispatch tree from Spec Section 4.3 in `NoiseUpgrader::upgrade_inbound`, enforcing pre-decapsulation `trusted_peers` check in `Mutual` mode and returning `(NoiseStream<TSocket>, PeerId, PeerRole, Option<PendingAntiReplayCommit>)`.
- Implement `NoiseUpgrader::upgrade_outbound_with_pq` enforcing Spec Section 4.4 (never retrying classical on hybrid error).
- Expose `get_remote_pq_static` and `handshake_suite` on `NoiseStream`.

- [ ] **Step 4: Run tests and clippy**

Run: `cargo test -p aptos-network noise && cargo xclippy -p aptos-network`
Expected: All existing and new Noise handshake/stream tests PASS.

- [ ] **Step 5: Commit**

```bash
git add network/framework/src/noise/mod.rs network/framework/src/noise/error.rs network/framework/src/noise/handshake.rs network/framework/src/noise/stream.rs
git commit -m "[network] Add same-port hybrid pqIK wire multiplexing and deferred anti-replay"
```

---

### Task 7: `AptosNetTransport`, `ConnectionMetadata`, `ConnectivityManager` & Metrics (`network/framework/`)

**Files:**
- Modify: `network/framework/src/transport/mod.rs`
- Modify: `network/framework/src/connectivity_manager/mod.rs`
- Modify: `network/framework/src/counters.rs`

**Interfaces:**
- Consumes: `NoiseUpgrader::new_with_pq`, `PendingAntiReplayCommit::commit`, `Peer.pq_keys`, `PqHandshakePolicy`.
- Produces:
  - `ConnectionMetadata.handshake_suite: HandshakeSuite` (`ClassicalX25519`, `HybridX25519MlKem768`, `HybridX25519MlKem1024`)
  - `transport::upgrade_inbound` commits `PendingAntiReplayCommit` strictly after `exchange_handshake` succeeds.
  - `transport::upgrade_outbound` selects the peer's PQ key from `trusted_peers` / `ConnectivityManager` using `select_pq_key(...)` (highest-priority locally supported suite; round-robin on multiple keys of same suite during rotation; never falls back to classical on failure).
  - Prometheus handshake/connection counters labelled with `handshake_suite`.

- [ ] **Step 1: Write failing unit tests in `network/framework/src/transport/test.rs` and `network/framework/src/connectivity_manager/test.rs`**

Add tests verifying:
1. Full `AptosNetTransport` inbound/outbound upgrade over `MemoryTransport` reports `ConnectionMetadata.handshake_suite == HandshakeSuite::HybridX25519MlKem768` for hybrid pairs and `ClassicalX25519` for classical pairs.
2. Aborting the socket right after `pqIK` Msg 2 (before `HandshakeMsg` v1) leaves `AntiReplayTimestamps` uncommitted so the legitimate peer can still reconnect with the same timestamp.
3. `ConnectivityManager` stores/merges `PqPublicKeys` per `DiscoverySource`, propagates `pq_keys` into `PeersAndMetadata::set_trusted_peers`, and round-robins across 2 PQ keys during rotation.

- [ ] **Step 2: Run test to verify failure**

Run: `cargo test -p aptos-network transport::test && cargo test -p aptos-network connectivity_manager::test`
Expected: FAIL.

- [ ] **Step 3: Implement transport, connectivity manager, and counter updates**

- In `network/framework/src/transport/mod.rs`:
  - Re-export `crate::noise::HandshakeSuite` and add `handshake_suite: HandshakeSuite` field on `ConnectionMetadata` (defaulting to `ClassicalX25519` in `mock_*` helpers).
  - In `upgrade_inbound`: call `if let Some(commit) = pending_commit { commit.commit(); }` only AFTER `exchange_handshake` and `perform_handshake` succeed!
  - In `upgrade_outbound`: look up the peer's PQ keys for `remote_peer_id` (passed from `ConnectivityManager` / `trusted_peers`), select key deterministically by `pq_preferred_suites`, and pass `Option<&PqPublicKey>` to `ctxt.noise.upgrade_outbound_with_pq(...)`.
- In `network/framework/src/connectivity_manager/mod.rs`:
  - Add `struct PqPublicKeys([HashSet<PqPublicKey>; DiscoverySource::NUM_VARIANTS])` mirroring `PublicKeys` (lines 345-346, 1355-1393).
  - Track `pq_key_idx: usize` in `DialState` for rotation round-robin when a peer has 2 PQ keys for the chosen suite.
- In `network/framework/src/counters.rs`: add `handshake_suite` counter/gauge tracking active connections by suite.

- [ ] **Step 4: Run full `aptos-network` tests and clippy**

Run: `cargo test -p aptos-network && cargo xclippy -p aptos-network`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add network/framework/src/transport/mod.rs network/framework/src/transport/test.rs \
  network/framework/src/connectivity_manager/mod.rs network/framework/src/connectivity_manager/test.rs \
  network/framework/src/counters.rs
git commit -m "[network] Wire PQ suite selection, deferred anti-replay, and metrics into transport"
```

---

### Task 8: On-Chain PQ Discovery & `NetworkBuilder` Wiring (`network/discovery/`, `network/builder/`)

**Files:**
- Modify: `network/discovery/src/validator_set.rs`
- Modify: `network/discovery/src/counters.rs`
- Modify: `network/discovery/src/lib.rs`
- Modify: `network/framework/src/peer_manager/builder.rs`
- Modify: `network/builder/src/builder.rs`

**Interfaces:**
- Consumes: `aptos_types::on_chain_config::ValidatorPqNetworkSet`, `NetworkConfig::pq_identity_keys()`, `NetworkConfig.pq_handshake_policy`, `NetworkConfig.pq_preferred_suites`.
- Produces:
  - `ValidatorSetStream` merges optional `ValidatorPqNetworkSet` into `PeerSet` (including the union of validator + fullnode PQ keys when `base_config.enable_validator_pfn_connections` is true).
  - `NETWORK_PQ_KEY_MISMATCH` gauge in `network/discovery/src/counters.rs`.
  - `NetworkBuilder` threads local PQ keys and policy from `NetworkConfig` into `PeerManagerBuilder`, `AptosNetTransport`, and `ValidatorSetStream`.

- [ ] **Step 1: Write failing unit tests in `network/discovery/src/validator_set.rs`**

Add tests verifying:
1. `ValidatorSetStream` succeeds with empty `pq_keys` when `ValidatorPqNetworkSet` is absent from `OnChainConfigPayload` (Phase 0/1 backwards compatibility).
2. When `ValidatorPqNetworkSet` is present, validator network receives `validator_pq_keys`, VFN/PFN receives `fullnode_pq_keys`, and PFN with `enable_validator_pfn_connections = true` receives the union of both.
3. `find_pq_key_mismatches` sets `NETWORK_PQ_KEY_MISMATCH` to `1` when on-chain PQ keys exist for self and do not contain any local PQ key, and `0` when matched or unpublished.

- [ ] **Step 2: Run test to verify failure**

Run: `cargo test -p aptos-network-discovery validator_set`
Expected: FAIL.

- [ ] **Step 3: Implement `ValidatorSetStream` PQ merging and `NetworkBuilder` wiring**

- Update `extract_validator_set_updates` in `network/discovery/src/validator_set.rs` to accept `pq_set: Option<ValidatorPqNetworkSet>`.
- Add `NETWORK_PQ_KEY_MISMATCH` gauge in `network/discovery/src/counters.rs` and `find_pq_key_mismatches` in `ValidatorSetStream`.
- Thread `pq_identity_keys`, `pq_handshake_policy`, and `pq_preferred_suites` through `PeerManagerBuilder` (`network/framework/src/peer_manager/builder.rs`) and `NetworkBuilder` (`network/builder/src/builder.rs`).

- [ ] **Step 4: Run tests and clippy**

Run: `cargo test -p aptos-network-discovery -p aptos-network-builder && cargo xclippy -p aptos-network-discovery -p aptos-network-builder`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add network/discovery/src/validator_set.rs network/discovery/src/counters.rs network/discovery/src/lib.rs \
  network/framework/src/peer_manager/builder.rs network/builder/src/builder.rs
git commit -m "[network] Integrate ValidatorPqNetworkSet discovery and NetworkBuilder PQ wiring"
```

---

### Task 9: CLI, Genesis, and Network Checker Tooling (`crates/aptos/`, `crates/aptos-genesis/`, `crates/aptos-network-checker/`)

**Files:**
- Modify: `crates/aptos/src/op/key.rs`
- Modify: `crates/aptos/src/node/mod.rs`
- Modify: `crates/aptos-genesis/src/keys.rs`
- Modify: `crates/aptos-network-checker/src/check_endpoint.rs`

**Interfaces:**
- Consumes: `aptos_crypto::ml_kem::{PqNoiseSuite, PqPrivateKey, PqPublicKey}`, generated `aptos_cached_packages::aptos_stdlib::pq_network_config_update_pq_network_keys`.
- Produces:
  - `aptos key generate --key-type pq-network-mlkem768` (and `pq-network-mlkem1024`) + `aptos key extract-peer` / `extract-public-key` support.
  - `aptos node update-pq-network-keys --pool-address <ADDR> --validator-pq-public-keys <KEYS>... --fullnode-pq-public-keys <KEYS>...`.
  - Optional PQ key generation in `aptos-genesis` (controlled by flag so existing genesis tests stay unchanged).
  - Hybrid PQ endpoint probe option in `aptos-network-checker`.

- [ ] **Step 1: Write failing tests in `crates/aptos/src/op/key.rs` and `crates/aptos-genesis/src/keys.rs`**

Add tests for generating & extracting ML-KEM-768 and ML-KEM-1024 keys via CLI structs and serializing them into `IdentityBlob`.

- [ ] **Step 2: Run test to verify failure**

Run: `cargo test -p aptos op::key && cargo test -p aptos-genesis keys`
Expected: FAIL.

- [ ] **Step 3: Implement CLI, genesis, and network-checker support**

- Add `KeyType::PqNetworkMlKem768` and `KeyType::PqNetworkMlKem1024` in `crates/aptos/src/op/key.rs`.
- Add `UpdatePqNetworkKeys` subcommand in `crates/aptos/src/node/mod.rs` invoking the Move entry function `0x1::pq_network_config::update_pq_network_keys` with `(suite_id, key_bytes)` vectors.
- Add optional `validator_pq_network_private_key` / `fullnode_pq_network_private_key` generation helper in `crates/aptos-genesis/src/keys.rs`.
- Add optional `--pq-public-key` flag to `crates/aptos-network-checker/src/check_endpoint.rs` that dials using `NoiseUpgrader::new_with_pq` and reports the negotiated `HandshakeSuite`.

- [ ] **Step 4: Run tests and clippy**

Run: `cargo test -p aptos op::key && cargo test -p aptos-genesis && cargo check -p aptos-network-checker`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/aptos/src/op/key.rs crates/aptos/src/node/mod.rs crates/aptos-genesis/src/keys.rs crates/aptos-network-checker/src/check_endpoint.rs
git commit -m "[cli] Add PQ network key generation, on-chain update command, and checker support"
```

---

### Task 10: Wire Fuzzing Targets & Mixed-Version / Key-Rotation E2E Smoke Tests

**Files:**
- Modify: `network/framework/src/noise/fuzzing.rs`
- Create: `testsuite/smoke-test/src/network_pq.rs`
- Modify: `testsuite/smoke-test/src/lib.rs`

**Interfaces:**
- Consumes: Full Phase 0 stack (Tasks 1–9).
- Produces:
  - Fuzz harnesses `fuzz_pq_server` and `fuzz_multiplexed_server` testing arbitrary 0–8 KB inputs against `NoiseUpgrader::upgrade_inbound` (must never panic or OOM).
  - E2E smoke tests covering:
    1. **2×2 Mixed-Fleet Interop:** 4-validator swarm where 2 validators publish PQ keys (`PreferHybrid`) and 2 have no PQ keys (simulating un-upgraded peers). Assert consensus commits blocks, upgraded↔upgraded connections report `HybridX25519MlKem768`, and upgraded↔legacy connections report `ClassicalX25519`.
    2. **Epoch Activation & Enforcement:** Enable `PQ_NETWORK_CONFIG` via governance, publish PQ keys for all validators, advance epoch, verify 100% hybrid connections and `NETWORK_PQ_KEY_MISMATCH == 0`, restart with `RequireHybrid`, verify classical dial is rejected while swarm keeps committing blocks.
    3. **Zero-Downtime Key & Suite Rotation:** Validator publishes a second PQ key (ML-KEM-1024 alongside ML-KEM-768), advances epoch, switches local primary key, advances epoch, removes old key — zero dropped consensus rounds.

- [ ] **Step 1: Add wire-multiplexing fuzz test in `network/framework/src/noise/fuzzing.rs`**

Add `fuzz_multiplexed_server(data: &[u8])` exercising `NoiseUpgrader::new_with_pq` with `PreferHybrid` and `RequireHybrid` on arbitrary byte slices, plus a unit test feeding boundary inputs (0B, 16B magic-only, 64B bad-len, 64B max-u32-len, truncated ML-KEM-768/1024 frames).

- [ ] **Step 2: Write E2E smoke tests in `testsuite/smoke-test/src/network_pq.rs`**

Register `mod network_pq;` in `testsuite/smoke-test/src/lib.rs` and implement `test_pq_mixed_fleet_migration`, `test_pq_require_hybrid_enforcement`, and `test_pq_zero_downtime_key_rotation` using `SwarmBuilder` / `LocalSwarm`.

- [ ] **Step 3: Run fuzz unit tests, benchmarks, smoke tests, and repo lint check**

Run:
```bash
cargo test -p aptos-network noise::fuzzing
cargo bench -p aptos-crypto --bench noise -- --test
cargo test -p smoke-test network_pq
./scripts/rust_lint.sh --check
```
Expected: All unit, fuzz, smoke, and lint checks PASS.

- [ ] **Step 4: Commit**

```bash
git add network/framework/src/noise/fuzzing.rs testsuite/smoke-test/src/network_pq.rs testsuite/smoke-test/src/lib.rs
git commit -m "[test] Add PQ networking wire fuzzers and mixed-fleet migration smoke tests"
```

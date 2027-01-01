# Post-Quantum Networking Stack Design for Aptos Core

**Date:** 2026-12-03
**Status:** Draft (Approved in design review; ready for spec review and implementation planning)
**Scope:** Aptos Core P2P networking stack (`crates/aptos-crypto`, `types`, `config`, `network/*`, `aptos-move/framework/aptos-framework`, `crates/aptos`, `crates/aptos-genesis`, `crates/aptos-network-checker`)

---

## 1. Context & Problem Statement

Aptos Core's peer-to-peer networking stack authenticates and encrypts all validator, VFN, and PFN connections using a custom stripped-down `Noise_IK_25519_AESGCM_SHA256` handshake (`crates/aptos-crypto/src/noise.rs`, `network/framework/src/noise/handshake.rs`).

Although sometimes referred to informally as "X25519 signatures," X25519 in AptosNet is elliptic-curve Diffie-Hellman (ECDH) key agreement providing two security properties simultaneously:

1. **Confidentiality and forward secrecy** via ephemeral-ephemeral (`ee`) and ephemeral-static (`es`, `se`) X25519 DH exchanges.
2. **Peer authentication** (mutual for validators; server-only or maybe-mutual for VFNs/PFNs) via static-static (`ss`) and ephemeral-static (`es`, `se`) DH exchanges bound to long-term X25519 static keys discovered on-chain (`stake::ValidatorConfig`) or from seed configs (`NetworkConfig`).

Symmetric transport encryption (AES-256-GCM) and transcript hashing (SHA-256) already retain ~128-bit post-quantum security against Grover's algorithm. However, X25519 is broken by Shor's algorithm, exposing AptosNet to:

- **Harvest-Now-Decrypt-Later (HNDL):** Passive recording of validator/fullnode traffic today for later decryption.
- **Future Quantum MITM / Impersonation:** Active impersonation of validators or fullnodes once a cryptographically relevant quantum computer (CRQC) can recover X25519 static private keys from public keys advertised on-chain.

### Constraints Observed in the Existing Codebase

1. **Fixed unversioned wire framing (`network/framework/src/noise/handshake.rs:155-204`):** `NoiseUpgrader` sends a raw 168-byte client init message (`PeerId[32] || expected_responder_x25519_pk[32] || Noise_IK_init[104]`) with no protocol version or length prefix. Legacy listeners call `read_exact` for 168 bytes and reject any message whose `[32..64]` slice does not equal their X25519 public key.
2. **Strict on-chain `Vec<NetworkAddress>` BCS parsing (`types/src/validator_config.rs:58-65`, `types/src/network_address/mod.rs:111-125, 529-568`):** Although `stake::ValidatorConfig` stores `network_addresses` and `fullnode_addresses` as opaque `vector<u8>` in Move, every existing node calls `bcs::from_bytes::<Vec<NetworkAddress>>`. Introducing a new `Protocol` enum variant inside `ValidatorConfig` while any legacy node is running breaks deserialization of that validator's entire address list on legacy nodes.
3. **Existing non-network consumers of `aptos_crypto::noise`:** `crates/aptos-telemetry` and `crates/aptos-telemetry-service` also use `aptos_crypto::noise::NoiseConfig` directly. They must remain source- and wire-compatible.
4. **Existing PQ primitives:** `crates/aptos-crypto` currently includes `slh_dsa_sha2_128s` (FIPS 205, transaction authentication) gated via `AptosFeatureFlag`. No ML-KEM (FIPS 203) crate exists in the workspace yet.

---

## 2. Goals and Non-Goals

### Goals

- **Hybrid Post-Quantum Confidentiality + Static Authentication:** Security holds as long as *either* X25519 or ML-KEM remains unbroken (both HNDL and active quantum impersonation resistance).
- **Algorithm Agility:** Wire framing, on-chain storage, and local configs carry explicit cipher-suite identifiers. Initial default is **Hybrid X25519 + ML-KEM-768** (NIST Level 3), with clean extensibility to **Hybrid X25519 + ML-KEM-1024** (NIST Level 5 / CNSA 2.0) and future KEMs without protocol redesign.
- **Zero-Breakage Backwards-Compatible Migration:** Un-upgraded validators, VFNs, and PFNs must continue operating without interruption even if early-adopter validators publish PQ keys and upgrade first.
- **Same-Port Operation:** No new TCP listening ports or firewall rule changes; ProxyProtocol v2 support remains unchanged.
- **1-RTT Handshake & Unchanged Data Plane:** Keep AptosNet's 1-RTT connection setup latency and reuse `NoiseSession` / `NoiseStream` (AES-256-GCM, 64 KB framed records) and `HandshakeMsg` v1 unchanged after handshake completion.
- **Downgrade Resistance:** Prevent silent fallback from hybrid PQ to classical X25519 once a peer advertises a PQ key or local policy enforces PQ.

### Non-Goals

- Post-quantum consensus signatures (BLS12-381 replacement in `consensus/`).
- Post-quantum transaction authentication (handled separately via `slh_dsa_sha2_128s`).
- Migrating `aptos-telemetry` / `aptos-telemetry-service` in the initial rollout (they continue using classical `NoiseConfig`).
- Removing classical X25519 support immediately (remains available until Phase 3+ enforcement and future pure-PQ deprecation).

---

## 3. Cryptographic Architecture

### 3.1 Cipher Suites & ML-KEM Dependency

Introduce an explicit cipher-suite registry in `crates/aptos-crypto/src/noise_pq.rs` (keeping `crates/aptos-crypto/src/noise.rs` intact for legacy callers):

```rust
#[repr(u16)]
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, Serialize, Deserialize)]
pub enum PqNoiseSuite {
    /// Hybrid X25519 + FIPS 203 ML-KEM-768, AES-256-GCM, SHA-256 (default)
    X25519MlKem768AesGcmSha256 = 0x0001,
    /// Hybrid X25519 + FIPS 203 ML-KEM-1024, AES-256-GCM, SHA-256 (CNSA 2.0)
    X25519MlKem1024AesGcmSha256 = 0x0002,
}
```

- **ML-KEM Crate Selection:** Use Cryspen's formally verified FIPS 203 `libcrux-ml-kem` crate (pinned `=0.0.12` in workspace `Cargo.toml` and `crates/aptos-crypto/Cargo.toml`), with target-gated hardware SIMD (`simd128` on `aarch64` NEON, `simd256` on `x86_64` AVX2 with automatic runtime CPU dispatch). Benchmark evaluation (`docs/superpowers/specs/2026-12-03-pq-noise-benchmark-report.md`) confirmed that `libcrux-ml-kem`:
  - Is **2.5–3.6× faster** than pure-Rust `ml-kem` / `fips203` and PQClean C (full hybrid `pqIK` ML-KEM-768 = **337.7 µs**, +46% over classical 231.6 µs; ML-KEM-1024 = **384.3 µs**, +66%).
  - Is formally verified via Hax/F* for functional correctness, panic freedom, and secret independence, while keeping `crates/aptos-crypto`'s own `#![forbid(unsafe_code)]` intact.
  - Integrates with zero workspace conflicts (whereas RustCrypto `ml-kem 0.3.x` pulls `pkcs8 ^0.11`, breaking Aptos's existing `slh-dsa 0.2.0-rc.4`; `clatter` was also ruled out due to 10–33× slower steady-state transport, +1.2 KB S→C wire bloat, and lack of audit).
  - If a future policy requires a zero-`unsafe` dependency crate over SIMD + formal verification, `fips203` (`0.5.0`) is the clean drop-in fallback behind the same `crates/aptos-crypto/src/ml_kem.rs` abstraction.
- **Public Key Validation:** Call `libcrux_ml_kem::mlkem{768,1024}::validate_public_key` inside `PqPublicKey::from_bytes` and `Deserialize` to enforce FIPS 203 Section 7.2 encapsulation key modulus checks at parse time.
- **Private Key Format (64-Byte Seed):** Follow FIPS 203's seed representation (`(d, z)`, 64 bytes) for serialized static ML-KEM private keys (`PqPrivateKey`), expanding to the decapsulation key in memory via `libcrux_ml_kem::mlkem{768,1024}::generate_key_pair(seed)`. This keeps YAML identity files and secure-storage/Vault entries compact (64 bytes + 2-byte suite tag rather than 2.4–3.2 KB) and matches IETF LAMPS seed key encoding.
- **Key Hygiene:** Ephemeral and static ML-KEM private keys and shared secrets implement `ZeroizeOnDrop` and `SilentDebug`/`SilentDisplay` (never logged).

### 3.2 Hybrid `pqIK` Handshake Construction

Follow the peer-reviewed KEM-based Noise `pqIK` pattern (Angel et al., *PQNoise*, CCS 2022) composed with X25519 in a hybrid combiner:

```text
Protocol Name (hashed into initial ck and h):
  suite 0x0001: "Noise_pqIK_X25519MLKEM768_AESGCM_SHA256"
  suite 0x0002: "Noise_pqIK_X25519MLKEM1024_AESGCM_SHA256"

Pre-message (known out-of-band by initiator):
  <- rs_x25519, rs_kem

Message 1 (Initiator -> Responder):
  -> e_x25519, e_kem,
     es_dh(e_x25519, rs_x25519), ct_es = Encaps(rs_kem),
     Enc(is_x25519 || is_kem),
     ss_dh(is_x25519, rs_x25519),
     Enc(anti_replay_timestamp[8])

Message 2 (Responder -> Initiator):
  <- re_x25519,
     ee_dh(re_x25519, e_x25519), ct_ee = Encaps(e_kem),
     se_dh(re_x25519, is_x25519), ct_se = Encaps(is_kem),
     Enc(empty)
```

**Transcript and Hybrid Key-Schedule Rules:**

1. **Initialization:** Because protocol names exceed 32 bytes, `h = SHA256(protocol_name)` and `ck = h` (standard Noise rule), then `MixHash(prologue)` where `prologue = wire_header[0..64] || initiator_peer_id[0..32]` binds the wire version, `suite_id`, flags, expected responder key ID, and `initiator_peer_id` into the transcript.
2. **Pre-message mixing:** `MixHash(rs_x25519)` then `MixHash(rs_kem)`.
3. **Hybrid MixKey:** Every hybrid step mixes the public/ciphertext bytes into `h` (`MixHash(pub_or_ct)`) and absorbs both the classical DH shared secret and KEM shared secret into `ck` via `Hkdf<Sha256>` (separate `MixKey(dh_ss)` followed by `MixKey(kem_ss)`, matching PQNoise's sequential KEM/DH key absorption so compromise of either primitive leaves `ck` indistinguishable from random).
4. **Post-Handshake Session:** `Split()` derives two 32-byte AES-256-GCM directional keys (`k1`, `k2`) and returns the exact same `NoiseSession` abstraction (extended to store `RemoteStaticKey` supporting both `Classical(x25519::PublicKey)` and `Hybrid { x25519, pq }`). `NoiseStream` framing and encryption remain unchanged.

### 3.3 Key Confirmation & Anti-Replay Interaction

In `pqIK`, the responder proves possession of `(rs_x25519, rs_kem)` upon sending Message 2, and the initiator proves possession of `is_x25519` in Message 1 (`ss_dh`). However, the initiator's proof of possession of `is_kem` (decapsulating `ct_se` from Message 2) completes only when the initiator encrypts its first transport message using the split session keys.

In AptosNet (`network/framework/src/transport/mod.rs:299-319`), both peers immediately exchange encrypted `HandshakeMsg` v1 frames inside `upgrade_inbound` / `upgrade_outbound` before returning `Ok(Connection)`. Therefore:

- **Zero extra RTTs:** Receiving and decrypting the initiator's `HandshakeMsg` v1 inside `upgrade_inbound` provides explicit PQ key confirmation of `is_kem` before any application protocol runs.
- **Quantum-safe anti-replay timestamp update:** Key `AntiReplayTimestamps` by a 32-byte key identifier (`x25519::PublicKey` bytes for classical sessions; `SHA3-256("APTOS_PQ_KEY_ID_V1" || suite_id_be || is_x25519 || is_kem)` for hybrid sessions) so classical and hybrid sessions do not collide during migration. In `Mutual` mode, the responder checks `anti_replay_timestamps.is_replay(...)` during Message 1 to reject classical replays early, **but delays calling `store_timestamp(...)` until the initiator's encrypted `HandshakeMsg` v1 decrypts successfully**. This prevents a quantum adversary (who could break `ss_dh` in Message 1 without knowing `is_kem`) from advancing a victim peer's stored anti-replay timestamp to cause a denial-of-service lockout.

---

## 4. Same-Port Wire Protocol & Multiplexing

### 4.1 Hybrid Wire Envelope (64-Byte Header)

Every hybrid client init message starts with a fixed 64-byte header matching the exact length of the legacy Noise IK prologue (`PeerId[32] || expected_x25519_pk[32]`):

| Offset | Length | Field | Description |
|--------|--------|-------|-------------|
| `0..16` | 16 B | `magic` | Fixed bytes `b"APTOS_PQ_NOISE\x00\x01"` (final byte = envelope version `1`) |
| `16..18` | 2 B | `suite_id` | Big-endian `u16` (`PqNoiseSuite`) |
| `18..20` | 2 B | `flags` | Big-endian `u16` (must be `0x0000` in v1) |
| `20..24` | 4 B | `payload_len` | Big-endian `u32` (exact byte length of `initiator_peer_id || pqIK_msg1`) |
| `24..32` | 8 B | `reserved` | All zeros (`[0u8; 8]`) in v1 |
| `32..64` | 32 B | `expected_responder_key_id` | `SHA3-256("APTOS_PQ_KEY_ID_V1" \|\| suite_id_be \|\| rs_x25519 \|\| rs_kem)` |

Followed immediately by `payload_len` bytes: `initiator_peer_id[32] || pqIK_msg1`.

### 4.2 Exact Handshake Sizes

| Suite | Client Header | Client Payload (`payload_len`) | Total C → S | Total S → C |
|-------|---------------|--------------------------------|-------------|-------------|
| Legacy `Noise_IK_25519` | 64 B (prologue) | 104 B | 168 B | 48 B |
| `0x0001` (`X25519 + ML-KEM-768`) | 64 B | 3,592 B | 3,656 B | 2,224 B |
| `0x0002` (`X25519 + ML-KEM-1024`) | 64 B | 4,840 B | 4,904 B | 3,184 B |

*(Breakdown for `0x0001`: Client payload = `32 (peer_id) + 32 (e_x25519) + 1184 (e_kem) + 1088 (ct_es) + 1232 (Enc(32+1184)) + 24 (Enc(8)) = 3,592 B`. Server response = `32 (re_x25519) + 1088 (ct_ee) + 1088 (ct_se) + 16 (Enc(0)) = 2,224 B`.)*

### 4.3 Unambiguous Inbound Dispatch & Pre-Crypto DoS Filtering

`NoiseUpgrader::upgrade_inbound` executes the following strict decision tree after reading the initial 64 bytes (`read_exact(&mut header)`):

1. **Hybrid branch (`header[0..16] == PQ_MAGIC`):**
   - Never falls through to classical `Noise_IK`, even on error.
   - Reject immediately if local node has no PQ key configured, `suite_id` is unsupported or disabled by policy, `flags != 0`, `reserved != [0; 8]`, or `payload_len != suite.expected_client_payload_len()`.
   - Reject immediately if `header[32..64]` does not match any active local `expected_responder_key_id` (constant-time compare).
   - Read exact `payload_len` bytes (strictly bounded, max ≤ 5 KB).
   - Extract `initiator_peer_id = payload[0..32]`. Reject self-dial (`initiator_peer_id == self.peer_id`).
   - **Pre-decapsulation auth gate (Mutual mode):** Look up `initiator_peer_id` in `trusted_peers` *before* running ML-KEM decapsulation or X25519 DH. Reject immediately if absent or if the peer has no trusted PQ keys for `suite_id`.
   - Execute `pqIK` Msg 1 parse, verify `is_x25519 ∈ peer.keys` AND `is_kem ∈ peer.pq_keys` (or in `MaybeMutual` for unknown peers, verify `from_identity_public_key(is_x25519) == initiator_peer_id`), check `anti_replay_timestamps.is_replay(...)`, send Msg 2, return stream + deferred anti-replay commit handle triggered after `HandshakeMsg` v1 succeeds.
2. **Legacy branch (`header[0..16] != PQ_MAGIC`):**
   - If local policy is `RequireHybrid`, reject immediately with `NoiseHandshakeError::ClassicalHandshakeRejected`.
   - Otherwise verify `header[32..64] == self_x25519_pubkey` (if not, reject with `ClientExpectingDifferentPubkey`), read remaining `104` bytes, and run existing legacy `Noise_IK_25519` handshake unchanged.

*(Note: Because `expected_responder_key_id` is a domain-separated SHA3-256 digest and `PQ_MAGIC` is a 16-byte fixed prefix, the collision probability between a legacy `PeerId` + X25519 pubkey and a valid hybrid header is negligible ($< 2^{-128}$), and `PQ_MAGIC` is checked first with no fallback.)*

### 4.4 Outbound Handshake Selection & Downgrade Policy

Add `PqHandshakePolicy` to `NetworkConfig` (`config/src/config/network_config.rs`):

```rust
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PqHandshakePolicy {
    /// Only use legacy Noise_IK_25519 (safe rollback switch).
    ClassicalOnly,
    /// Prefer hybrid pqIK whenever the peer has a published/configured PQ key
    /// and local node has a matching PQ key; otherwise use legacy Noise_IK_25519.
    /// NEVER downgrades on hybrid handshake failure.
    #[default]
    PreferHybrid,
    /// Require hybrid pqIK for all inbound and outbound connections;
    /// reject classical handshakes and peers missing PQ keys.
    RequireHybrid,
}
```

**No-Downgrade Invariant & Multi-Key Rotation:**
- When dialing peer `P` in `PreferHybrid` mode: filter `P.pq_keys` to suites enabled locally and select the highest-priority suite (default preference order: `[X25519MlKem768AesGcmSha256, X25519MlKem1024AesGcmSha256]`). If `P` advertises 2 keys for that suite (mid-rotation), `ConnectivityManager` round-robins across those PQ keys on retry just as `DialState::next_addr` cycles through addresses.
- If the `pqIK` handshake fails (network error, wrong key, malformed response), the dialer returns an error and triggers normal `ConnectivityManager` backoff — it **never** retries with classical `Noise_IK_25519`.
- In `PreferHybrid` mode, a node only dials hybrid using a local PQ key that peers can already authenticate, i.e., one that discovery currently publishes for the local node. Until then it dials classically, so configuring a key before publishing it (or listing a new key first during a rotation) doesn't make peers unreachable. On `MaybeMutual` networks, nodes that don't appear in discovery (e.g., PFNs) may use any configured key, because responders accept unknown peers.
- If both peers have published PQ keys but are connected classically, the peer with the lower `PeerId` reconnects to upgrade the connection. Attempts back off per peer (10 minutes, doubling up to 4 hours), so a peer that was rolled back to `ClassicalOnly` isn't repeatedly disconnected.
- On the inbound side, a node holding up to 2 local PQ private keys (old + new during rotation) precomputes `expected_responder_key_id` for each `(local_x25519_pk, local_pq_pk)` pair and matches `header[32..64]` against that bounded set to dispatch to the corresponding decapsulation key.
- Classical `Noise_IK_25519` is used on outbound dials *only* when (a) local policy is `ClassicalOnly`, or (b) local policy is `PreferHybrid` and no PQ key is published/configured for `P` (or local node has no PQ key configured yet).

---

## 5. On-Chain Discovery, Move Framework & Config Design

### 5.1 Separate Move Resource (`pq_network_config.move`)

To guarantee **zero breakage** for un-upgraded validators and fullnodes, `stake::ValidatorConfig` and `stake::ValidatorSet` are **not modified** in layout or BCS serialization. Legacy `validator_network_addresses` and `fullnode_network_addresses` continue carrying pure `/.../noise-ik/<x25519>/handshake/0` entries.

Add `aptos-move/framework/aptos-framework/sources/pq_network_config.move` under `@aptos_framework`, gated by a new `AptosFeatureFlag::PQ_NETWORK_CONFIG`:

```move
module aptos_framework::pq_network_config {
    struct PqNetworkPublicKey has copy, drop, store {
        suite_id: u16,
        public_key: vector<u8>,
    }

    /// Stored at each validator's pool_address.
    struct ValidatorPqNetworkConfig has key, copy, drop, store {
        /// Max 2 entries to allow zero-downtime key/suite rotation.
        validator_pq_keys: vector<PqNetworkPublicKey>,
        fullnode_pq_keys: vector<PqNetworkPublicKey>,
    }

    struct ValidatorPqInfo has copy, drop, store {
        addr: address,
        config: ValidatorPqNetworkConfig,
    }

    /// Epoch-synchronized OnChainConfig stored at @aptos_framework.
    /// Refreshed in stake::on_new_epoch alongside ValidatorSet.
    struct ValidatorPqNetworkSet has key, copy, drop, store {
        active_validators: vector<ValidatorPqInfo>,
        pending_inactive: vector<ValidatorPqInfo>,
        pending_active: vector<ValidatorPqInfo>,
    }
}
```

**Move Entry Points & Validation:**
- `public entry fun update_pq_network_keys(operator: &signer, pool_address: address, validator_pq_keys: vector<PqNetworkPublicKey>, fullnode_pq_keys: vector<PqNetworkPublicKey>)`:
  - Checks `features::is_pq_network_config_enabled()`.
  - Authorizes `operator` using the exact same `stake::assert_operator` check as `stake::update_network_and_fullnode_addresses`.
  - Validates `vector::length <= 2` per role, valid `suite_id` (`1` for ML-KEM-768 -> exact length `1184`; `2` for ML-KEM-1024 -> exact length `1568`), and no duplicate keys.
  - Emits `UpdatePqNetworkKeys` event.
- `public(friend) fun on_new_epoch(...)`: Called from `stake::on_new_epoch` when the feature flag is enabled; snapshots `ValidatorPqNetworkConfig` (if published at `pool_address`) for active/pending validators into `ValidatorPqNetworkSet`.
- **Size Limit:** `ValidatorPqNetworkSet` is a single resource and is subject to the 1 MiB limit per write op, which also applies to epoch changes. The snapshot is capped at `MAX_PQ_NETWORK_SET_BYTES` (164 validators with 4 ML-KEM-1024 keys each, or 431 with a single ML-KEM-768 key per role). Validators that don't fit are left out and remain on classical handshakes, so the set must be split into multiple resources before `RequireHybrid` is enforced on a larger validator set.
- **Framework Build Rule:** Any Move change under `aptos-move/framework/` requires running `scripts/cargo_build_aptos_cached_packages.sh` and committing the regenerated `head.mrb` and SDK builder files.

### 5.2 Rust `OnChainConfig` & `ValidatorSetStream`

- Add `types/src/on_chain_config/validator_pq_network_set.rs` implementing `OnChainConfig` for `ValidatorPqNetworkSet` (`MODULE_IDENTIFIER = "pq_network_config"`, `TYPE_IDENTIFIER = "ValidatorPqNetworkSet"`) and register it in `types/src/on_chain_config/mod.rs` and the reconfiguration config list.
- In `network/discovery/src/validator_set.rs`:
  - `ValidatorSetStream::extract_updates` continues loading `ValidatorSet` as required, and loads `ValidatorPqNetworkSet` **optionally** (`payload.get::<ValidatorPqNetworkSet>().ok()`). If absent (before governance enables the feature), discovery behaves identically to today.
  - When present, map `addr -> ValidatorPqNetworkConfig` and attach the role-appropriate `validator_pq_keys` (validator network) or `fullnode_pq_keys` (VFN/PFN network) onto each `Peer`. For PFNs with `base_config.enable_validator_pfn_connections` enabled (which dial validator addresses on the public port and fall back to fullnode addresses), attach the union of both key sets so either endpoint authenticates cleanly.
  - Extend `ValidatorSetStream::find_key_mismatches` to also check that the local node's configured PQ public key is present in its own on-chain `pq_keys` when published, updating `NETWORK_KEY_MISMATCH` (with a suite/key-type label or dedicated `NETWORK_PQ_KEY_MISMATCH` gauge).

### 5.3 Off-Chain Configs, Identity Files & `Peer` Model

1. **`Peer` (`config/src/config/network_config.rs`):**
   - Add `#[serde(default)] pub pq_keys: HashSet<PqPublicKey>` to `Peer`. Existing YAML seed configs deserialize cleanly with an empty `pq_keys` set.
   - `ConnectivityManager` (`network/framework/src/connectivity_manager/mod.rs`) adds a matching `PqPublicKeys([HashSet<PqPublicKey>; DiscoverySource::NUM_VARIANTS])` alongside `PublicKeys`, merged into `Peer` when updating `PeersAndMetadata::set_trusted_peers`.
   - `NetworkAddress` (`types/src/network_address/mod.rs`): Do **not** modify the `Protocol` enum or `NetworkAddress` BCS serialization in this design. All off-chain seed/file/REST PQ keys live in `Peer.pq_keys`, keeping `NetworkAddress` wire and config formats 100% invariant across all node versions.
2. **Local Identity (`config/src/config/identity_config.rs`):**
   - Extend `IdentityBlob` with `#[serde(default, skip_serializing_if = "Option::is_none")] pub pq_network_private_keys: Option<Vec<PqPrivateKey>>` (supporting up to 2 local keys simultaneously during rotation).
   - Extend `IdentityFromConfig` and `IdentityFromStorage` with optional PQ key fields (`pq_identity_keys` / storage key name) using `#[serde(default)]` so existing `validator.yaml` / `fullnode.yaml` / `validator-identity.yaml` files work with zero edits.
3. **`PeerId` Stability (`types/src/account_address.rs`):**
   - **Validators:** `PeerId` is the validator's on-chain `AccountAddress` (unchanged).
   - **VFNs & PFNs (`MaybeMutual`):** `PeerId` continues to be derived via `from_identity_public_key(x25519_pubkey)` during the hybrid era, ensuring zero `PeerId` churn for fullnodes and seed configs. (A future pure-PQ mode will introduce domain-separated `SHA3-256("APTOS_PQ_PEER_ID_V1" || suite_id || pq_pubkey)`.)
4. **CLI & Genesis Tooling:**
   - `crates/aptos/src/op/key.rs`: Add `pq-network-mlkem768` (and `pq-network-mlkem1024`) key type support to `GenerateKey` and `ExtractPublicKey`.
   - `crates/aptos/src/node/mod.rs`: Add `aptos node update-pq-network-keys` command to submit `pq_network_config::update_pq_network_keys`.
   - `crates/aptos-genesis/`: Optionally generate PQ identity keys for testnets/Forge clusters.
   - `crates/aptos-network-checker/`: Support checking both classical and hybrid endpoints and reporting the negotiated suite.

---

## 6. Backwards-Compatible Migration Roadmap

| Phase | Action | Network State & Compatibility | Rollback Path |
|-------|--------|-------------------------------|---------------|
| **Phase 0: Foundation** | Land ML-KEM + `pqIK` in `aptos-crypto`, `pq_network_config.move` + `AptosFeatureFlag::PQ_NETWORK_CONFIG`, cached packages (`head.mrb`), Rust discovery/transport/config changes, CLI tooling, and full test/fuzz suite. | No live behavior change; feature flag is OFF. | Standard code revert. |
| **Phase 1: Passive Release** | Roll out upgraded node binaries across validators, VFNs, and PFNs with `PqHandshakePolicy::PreferHybrid` and no PQ keys configured yet. | 100% legacy `Noise_IK_25519` traffic; nodes can parse `ValidatorPqNetworkSet` and demultiplex wire headers on the same port. | Downgrade binary normally. |
| **Phase 2: Opt-In Adoption** | Enable `PQ_NETWORK_CONFIG` via governance. Operators generate local PQ keys, add to `IdentityBlob`/config, restart (still accepting legacy), and submit `update_pq_network_keys`. Effective at next epoch. | Mixed fleet works seamlessly: upgraded↔upgraded pairs with PQ keys use `pqIK`; any pair missing a PQ key or un-upgraded uses legacy `Noise_IK_25519`. Legacy nodes ignore the new Move resource completely. | Remove on-chain PQ key (takes effect next epoch) or set local policy to `ClassicalOnly`. |
| **Phase 3: Validator Enforcement** | Once Prometheus metrics (`aptos_network_connections` by `handshake_suite`) confirm 100% hybrid adoption across the active validator set and zero `NETWORK_PQ_KEY_MISMATCH` alerts, set `pq_handshake_policy: require_hybrid` on validator networks (followed later by VFN networks). | Validator network is fully protected against HNDL and active quantum downgrade/impersonation. Public PFN networks remain `PreferHybrid` while external fullnode operators migrate. | Revert config to `PreferHybrid`. This must be done on **all** `RequireHybrid` nodes *before* governance disables `PQ_NETWORK_CONFIG`: disabling the flag clears all on-chain PQ keys at the next epoch, after which `RequireHybrid` nodes can't establish new connections. |
| **Phase 4: Suite Agility / Rotation** | Operators wishing to upgrade to ML-KEM-1024 (or rotate ML-KEM-768 keys) publish both old and new keys on-chain (max 2 slots), wait one epoch, switch local primary key, wait one epoch, remove old key. | Zero-downtime key and cipher-suite rotation. | Keep previous key in slot 2. |

---

## 7. Security Considerations & Metrics

### Security Invariants & Mitigations

1. **No Silent Downgrade:** Outbound dialers never fall back to `Noise_IK_25519` when a hybrid handshake fails for a peer with a trusted PQ key. Inbound listeners never fall through to `Noise_IK_25519` once `PQ_MAGIC` is observed. **Limitation:** under `PreferHybrid`, listeners still accept classical handshakes from peers that have published PQ keys, because peers may legitimately dial classically (before their key is published, or after rolling back to `ClassicalOnly`). An adversary that can break X25519 can therefore still impersonate such a peer. Only `RequireHybrid` (Phase 3) closes this gap.
2. **Pre-Crypto DoS Bound:** Exact `payload_len` validation per `suite_id` prevents unbounded allocation (`Vec::with_capacity` is strictly capped by known suite size, ≤ 5 KB). In `Mutual` mode, `expected_responder_key_id` and `trusted_peers` lookup precede any ML-KEM decapsulation or X25519 scalar multiplication.
3. **Deferred Anti-Replay Commit:** `AntiReplayTimestamps` is checked in Message 1 (blocking classical replays before responder keygen/encaps) and updated only after encrypted `HandshakeMsg` v1 succeeds (preventing quantum Message 1 forgery from poisoning the anti-replay cache).
4. **Key Isolation:** Separate X25519 and ML-KEM keys are generated independently (never reusing Ed25519 consensus/account keys for networking).
5. **Auditability:** All new crypto code lives in isolated, well-scoped modules (`crates/aptos-crypto/src/ml_kem.rs`, `crates/aptos-crypto/src/noise_pq.rs`) with explicit FIPS 203 KATs and external security audit gate prior to Phase 2 mainnet activation.

### Observability

- Add `handshake_suite` label (`classical_x25519`, `hybrid_x25519_mlkem768`, `hybrid_x25519_mlkem1024`) to connection/handshake counters in `network/framework/src/counters.rs`.
- Add `NETWORK_PQ_KEY_MISMATCH` metric in `network/discovery/src/counters.rs`.
- Add `handshake_suite: HandshakeSuite` to `ConnectionMetadata` (`network/framework/src/transport/mod.rs`) so peer monitoring and REST inspection endpoints can report PQ adoption status.

---

## 8. Testing & Verification Plan

1. **Cryptographic Unit & Vector Tests (`crates/aptos-crypto`):**
   - NIST FIPS 203 ML-KEM-768 and ML-KEM-1024 Known Answer Tests (KeyGen from seed, Encaps, Decaps, implicit rejection on tampered ciphertext).
   - `pqIK` handshake round-trip, transcript binding tests (bit-flip in header, `suite_id`, `flags`, `initiator_peer_id`, `ct_es`, `ct_ee`, `ct_se`, or encrypted static key must fail).
   - Session key parity tests confirming `pqIK`-produced `NoiseSession` encrypts/decrypts identically via `NoiseStream`.
   - Benchmarks in `crates/aptos-crypto/benches/noise.rs` comparing classical `Noise_IK` vs `pqIK` (ML-KEM-768 & ML-KEM-1024) latency and throughput.
2. **Transport & Wire Multiplexing Unit/Fuzz Tests (`network/framework`):**
   - Same-port demultiplexing tests for `ClassicalOnly`, `PreferHybrid`, and `RequireHybrid`.
   - Explicit downgrade-rejection tests: tampered `PQ_MAGIC` frame never falls through; outbound failure against peer with PQ key never retries classical.
   - Deferred anti-replay timestamp test: aborted handshake before `HandshakeMsg` does not advance stored timestamp; completed handshake does.
   - Fuzz targets in `network/framework/src/noise/fuzzing.rs` covering arbitrary 0–8 KB inputs into `upgrade_inbound`.
3. **Move Framework Tests (`aptos-move/framework/aptos-framework`):**
   - Operator authorization, key length validation per `suite_id`, max-2 key bound, feature-flag gating, and `on_new_epoch` snapshot propagation into `ValidatorPqNetworkSet`.
   - Verify `scripts/cargo_build_aptos_cached_packages.sh` updates `head.mrb` cleanly.
4. **Mixed-Version E2E & Smoke Tests (`testsuite/smoke-test`):**
   - 2×2 interoperability matrix (`legacy` vs `upgraded` binaries) verifying full consensus & state sync under mixed fleets.
   - Live epoch-boundary activation: start cluster in Phase 1, enable `PQ_NETWORK_CONFIG`, publish PQ keys on subset of validators, verify hybrid connections form for upgraded pairs while un-migrated validators stay connected on classical, then complete migration and enforce `RequireHybrid`.
   - Zero-downtime PQ key rotation test across two epochs using the 2-slot key vector.

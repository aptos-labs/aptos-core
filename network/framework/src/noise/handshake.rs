// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! The handshake module implements the handshake part of the protocol.
//! This module also implements additional anti-DoS mitigation,
//! by including a timestamp in each handshake initialization message.
//! Refer to the module's documentation for more information.
//! A successful handshake returns a [`NoiseStream`] which is defined in the
//! [stream] module.
//!
//! [stream]: crate::noise::stream

use crate::{
    application::storage::PeersAndMetadata,
    logging::NetworkSchema,
    noise::{error::NoiseHandshakeError, stream::NoiseStream},
};
use aptos_config::{
    config::{Peer, PeerRole, PqHandshakePolicy},
    network_id::{NetworkContext, NetworkId},
};
use aptos_crypto::{
    ml_kem::{compute_hybrid_key_id, PqNoiseSuite, PqPrivateKey, PqPublicKey},
    noise, noise_pq, x25519,
};
use aptos_infallible::{duration_since_epoch, RwLock};
use aptos_logger::{error, trace};
use aptos_short_hex_str::{AsShortHexStr, ShortHexStr};
use aptos_types::PeerId;
use futures::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use std::{
    collections::{HashMap, HashSet},
    convert::TryFrom as _,
    fmt::Debug,
    sync::Arc,
};

/// 16-byte fixed wire envelope magic for hybrid PQNoise handshakes (final byte = version 1).
pub const PQ_WIRE_MAGIC: [u8; 16] = *b"APTOS_PQ_NOISE\x00\x01";

/// Fixed size of the hybrid PQNoise wire envelope header (matches legacy `PROLOGUE_SIZE`).
const PQ_HEADER_SIZE: usize = 64;

/// Constant-time 32-byte equality helper for comparing responder key IDs.
fn ct_eq_32(a: &[u8], b: &[u8; 32]) -> bool {
    if a.len() != 32 {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// In a mutually authenticated network, a client message is accompanied with a timestamp.
/// This is in order to prevent replay attacks, where the attacker does not know the client's static key,
/// but can still replay a handshake message in order to force a peer into performing a few Diffie-Hellman key exchange operations.
///
/// Thus, to prevent replay attacks a responder will always check if the timestamp is strictly increasing,
/// effectively considering it as a stateful counter.
///
/// If the client timestamp has been seen before, or is not strictly increasing,
/// we can abort the handshake early and avoid heavy Diffie-Hellman computations.
/// If the client timestamp is valid, we store it.
///
/// Keyed by a 32-byte identifier (`x25519::PublicKey` bytes for classical sessions, or
/// `compute_hybrid_key_id(...)` for hybrid sessions) so classical and hybrid replays are isolated.
#[derive(Default)]
pub struct AntiReplayTimestamps(HashMap<[u8; 32], u64>);

impl AntiReplayTimestamps {
    /// The timestamp is sent as a payload, so that it is encrypted.
    /// Note that a millisecond value is a 16-byte value in rust,
    /// but as we use it to store a duration since UNIX_EPOCH we will never use more than 8 bytes.
    pub const TIMESTAMP_SIZE: usize = 8;

    /// obtain the current timestamp
    pub fn now() -> [u8; Self::TIMESTAMP_SIZE] {
        let now: u64 = duration_since_epoch().as_millis() as u64; // (TIMESTAMP_SIZE)

        // e.g. [157, 126, 253, 97, 114, 1, 0, 0]
        now.to_le_bytes()
    }

    /// Returns true if the timestamp has already been observed for this key identifier
    /// or if it's an old timestamp.
    pub fn is_replay_key_id(&self, key_id: &[u8; 32], timestamp: u64) -> bool {
        if let Some(last_timestamp) = self.0.get(key_id) {
            &timestamp <= last_timestamp
        } else {
            false
        }
    }

    /// Stores the timestamp for this key identifier (monotonic; never regresses).
    pub fn store_timestamp_key_id(&mut self, key_id: [u8; 32], timestamp: u64) {
        self.0
            .entry(key_id)
            .and_modify(|last_timestamp| {
                if timestamp > *last_timestamp {
                    *last_timestamp = timestamp;
                }
            })
            .or_insert(timestamp);
    }

    /// Returns true if the timestamp has already been observed for this classical X25519 peer
    /// or if it's an old timestamp.
    pub fn is_replay(&self, pubkey: x25519::PublicKey, timestamp: u64) -> bool {
        let mut key_id = [0u8; 32];
        key_id.copy_from_slice(pubkey.as_slice());
        self.is_replay_key_id(&key_id, timestamp)
    }

    /// Stores the timestamp for this classical X25519 peer.
    pub fn store_timestamp(&mut self, pubkey: x25519::PublicKey, timestamp: u64) {
        let mut key_id = [0u8; 32];
        key_id.copy_from_slice(pubkey.as_slice());
        self.store_timestamp_key_id(key_id, timestamp);
    }
}

/// Deferred anti-replay timestamp commit handle for hybrid `pqIK` inbound handshakes.
///
/// In `pqIK`, the initiator's proof of possession of its static ML-KEM key completes when the
/// initiator encrypts its first transport message (`HandshakeMsg` v1). Calling [`Self::commit`]
/// only after `HandshakeMsg` v1 decrypts prevents a quantum adversary forging Message 1 from
/// advancing a victim peer's stored anti-replay timestamp.
pub struct PendingAntiReplayCommit {
    anti_replay_timestamps: Arc<RwLock<AntiReplayTimestamps>>,
    key_id: [u8; 32],
    timestamp: u64,
}

impl PendingAntiReplayCommit {
    /// Record the verified anti-replay timestamp after PQ key confirmation completes.
    pub fn commit(self) {
        self.anti_replay_timestamps
            .write()
            .store_timestamp_key_id(self.key_id, self.timestamp);
    }
}

/// Noise handshake authentication mode.
pub enum HandshakeAuthMode {
    /// In `Mutual` mode, both sides will authenticate each other with their
    /// `trusted_peers` set. We also include replay attack mitigation in this mode.
    ///
    /// For example, in the Aptos validator network, validator peers will only
    /// allow connections from other validator peers. They will use this mode to
    /// check that inbound connections authenticate to a network public key
    /// actually contained in the current validator set.
    Mutual {
        // Only use anti replay protection in mutual-auth scenarios. In theory,
        // this is applicable everywhere; however, we would need to spend some
        // time making this more sophisticated so it garbage collects old
        // timestamps and doesn't use unbounded space. These are not problems in
        // mutual-auth scenarios because we have a bounded set of trusted peers
        // that rarely changes.
        anti_replay_timestamps: Arc<RwLock<AntiReplayTimestamps>>,
        peers_and_metadata: Arc<PeersAndMetadata>,
    },
    /// In `MaybeMutual` mode, the dialer authenticates the server and the server will allow all
    /// inbound connections from any peer but will mark connections as `Trusted` if the incoming
    /// connection is apart of its trusted peers set.
    MaybeMutual(Arc<PeersAndMetadata>),
}

impl HandshakeAuthMode {
    pub fn mutual(peers_and_metadata: Arc<PeersAndMetadata>) -> Self {
        HandshakeAuthMode::Mutual {
            anti_replay_timestamps: Arc::new(RwLock::new(AntiReplayTimestamps::default())),
            peers_and_metadata,
        }
    }

    pub fn maybe_mutual(peers_and_metadata: Arc<PeersAndMetadata>) -> Self {
        HandshakeAuthMode::MaybeMutual(peers_and_metadata)
    }

    pub fn server_only(network_ids: &[NetworkId]) -> Self {
        let peers_and_metadata = PeersAndMetadata::new(network_ids);
        HandshakeAuthMode::maybe_mutual(peers_and_metadata)
    }

    #[cfg(test)]
    pub fn server_only_with_metadata(peers_and_metadata: Arc<PeersAndMetadata>) -> Self {
        HandshakeAuthMode::maybe_mutual(peers_and_metadata)
    }

    fn anti_replay_timestamps(&self) -> Option<&Arc<RwLock<AntiReplayTimestamps>>> {
        match &self {
            HandshakeAuthMode::Mutual {
                anti_replay_timestamps,
                ..
            } => Some(anti_replay_timestamps),
            HandshakeAuthMode::MaybeMutual(_) => None,
        }
    }
}

// Noise Upgrader
// --------------
// Noise by default is not aware of the above or lower protocol layers,
// We thus need to build this wrapper around Noise to both:
//
// - fragment messages that need to be encrypted by noise (due to its maximum 65535-byte messages)
// - understand how long noise messages we send and receive are,
//   in order to pass them to the noise implementaiton
//

/// The Noise configuration to be used to perform a protocol upgrade on an underlying socket.
pub struct NoiseUpgrader {
    /// The validator's network context
    pub network_context: NetworkContext,
    /// Config for executing classical Noise_IK_25519 handshakes. Includes our static X25519 private key.
    noise_config: noise::NoiseConfig,
    /// Optional hybrid PQNoise `pqIK` configurations (up to 2 during zero-downtime key/suite rotation).
    pq_configs: Vec<noise_pq::PqNoiseConfig>,
    /// Post-quantum handshake policy (`ClassicalOnly`, `PreferHybrid`, `RequireHybrid`).
    pq_policy: PqHandshakePolicy,
    /// Ordered preference list of locally enabled PQ cipher suites.
    pq_preferred_suites: Vec<PqNoiseSuite>,
    /// Handshake authentication can be either mutual or server-only authentication.
    auth_mode: HandshakeAuthMode,
}

impl NoiseUpgrader {
    /// The client message consist of the prologue + a noise message with a timestamp as payload.
    const CLIENT_MESSAGE_SIZE: usize =
        Self::PROLOGUE_SIZE + noise::handshake_init_msg_len(AntiReplayTimestamps::TIMESTAMP_SIZE);
    /// The prologue is the client's peer_id and the remote's expected public key.
    const PROLOGUE_SIZE: usize = PeerId::LENGTH + x25519::PUBLIC_KEY_SIZE;
    /// The server's message contains no payload.
    const SERVER_MESSAGE_SIZE: usize = noise::handshake_resp_msg_len(0);

    /// Create a new NoiseUpgrader with the provided classical keypair and authentication mode.
    pub fn new(
        network_context: NetworkContext,
        key: x25519::PrivateKey,
        auth_mode: HandshakeAuthMode,
    ) -> Self {
        Self::new_with_pq(
            network_context,
            key,
            Vec::new(),
            PqHandshakePolicy::PreferHybrid,
            vec![
                PqNoiseSuite::X25519MlKem768AesGcmSha256,
                PqNoiseSuite::X25519MlKem1024AesGcmSha256,
            ],
            auth_mode,
        )
    }

    /// Create a new NoiseUpgrader with optional post-quantum ML-KEM static keys and policy.
    pub fn new_with_pq(
        network_context: NetworkContext,
        key: x25519::PrivateKey,
        pq_keys: Vec<PqPrivateKey>,
        pq_policy: PqHandshakePolicy,
        pq_preferred_suites: Vec<PqNoiseSuite>,
        auth_mode: HandshakeAuthMode,
    ) -> Self {
        let pq_configs = if pq_keys.is_empty() {
            Vec::new()
        } else {
            let mut key_bytes = aptos_crypto::ValidCryptoMaterial::to_bytes(&key);
            let configs = pq_keys
                .into_iter()
                .map(|pq_sk| {
                    let x_sk = x25519::PrivateKey::try_from(key_bytes.as_slice())
                        .expect("valid x25519 private key bytes");
                    noise_pq::PqNoiseConfig::new(x_sk, pq_sk)
                })
                .collect();
            key_bytes.fill(0);
            std::hint::black_box(&key_bytes);
            configs
        };
        Self {
            network_context,
            noise_config: noise::NoiseConfig::new(key),
            pq_configs,
            pq_policy,
            pq_preferred_suites,
            auth_mode,
        }
    }

    /// Return the configured post-quantum handshake policy.
    pub fn pq_policy(&self) -> PqHandshakePolicy {
        self.pq_policy
    }

    /// Return the ordered preference list of locally enabled PQ suites.
    pub fn pq_preferred_suites(&self) -> &[PqNoiseSuite] {
        &self.pq_preferred_suites
    }

    /// Return all locally configured PQ static public keys.
    pub fn pq_public_keys(&self) -> Vec<PqPublicKey> {
        self.pq_configs
            .iter()
            .map(|cfg| cfg.pq_public_key().clone())
            .collect()
    }

    /// Deterministically select the best remote PQ public key for `remote_peer_id` from
    /// `trusted_peers`, preferring the highest-priority suite supported by both peers and
    /// round-robining via `rotation_index` when the peer publishes 2 keys mid-rotation.
    ///
    /// Under `PreferHybrid`, a suite is only selected if the remote peer can authenticate our
    /// local key for it (see [`Self::can_dial_with_suite`]). Otherwise the responder would reject
    /// the handshake and, because hybrid dials never fall back, the peer would be unreachable
    /// between configuring a PQ key and that key being published.
    pub fn select_outbound_pq_key(
        &self,
        remote_peer_id: PeerId,
        rotation_index: usize,
    ) -> Option<PqPublicKey> {
        if self.pq_policy == PqHandshakePolicy::ClassicalOnly || self.pq_configs.is_empty() {
            return None;
        }
        let peers_and_metadata = match &self.auth_mode {
            HandshakeAuthMode::Mutual {
                peers_and_metadata, ..
            } => peers_and_metadata,
            HandshakeAuthMode::MaybeMutual(peers_and_metadata) => peers_and_metadata,
        };
        let trusted_peers = peers_and_metadata
            .get_trusted_peers(&self.network_context.network_id())
            .ok()?;
        let peer = trusted_peers.get(&remote_peer_id)?;
        if peer.pq_keys.is_empty() {
            return None;
        }

        for &suite in &self.pq_preferred_suites {
            if !self.can_dial_with_suite(suite) {
                continue;
            }
            let mut matching: Vec<&PqPublicKey> = peer
                .pq_keys
                .iter()
                .filter(|pk| pk.suite() == suite)
                .collect();
            if !matching.is_empty() {
                matching.sort();
                return Some(matching[rotation_index % matching.len()].clone());
            }
        }
        None
    }

    /// Return the local PQ keys that remote peers can discover (`None` if the local node does not
    /// appear in any discovery source).
    fn published_local_pq_keys(&self) -> Option<HashSet<PqPublicKey>> {
        let peers_and_metadata = match &self.auth_mode {
            HandshakeAuthMode::Mutual {
                peers_and_metadata, ..
            } => peers_and_metadata,
            HandshakeAuthMode::MaybeMutual(peers_and_metadata) => peers_and_metadata,
        };
        peers_and_metadata.get_published_local_pq_keys(&self.network_context.network_id())
    }

    /// Whether an outbound hybrid dial using `suite` can be authenticated by the remote peer.
    fn can_dial_with_suite(&self, suite: PqNoiseSuite) -> bool {
        let mut local_keys = self
            .pq_configs
            .iter()
            .filter(|cfg| cfg.suite() == suite)
            .map(|cfg| cfg.pq_public_key());
        if self.pq_policy == PqHandshakePolicy::RequireHybrid {
            // There is no classical alternative, so always attempt the hybrid handshake.
            return local_keys.next().is_some();
        }
        match (self.published_local_pq_keys(), &self.auth_mode) {
            (Some(published), _) => local_keys.any(|key| published.contains(key)),
            // Responders on mutually authenticated networks reject undiscoverable keys
            (None, HandshakeAuthMode::Mutual { .. }) => false,
            // Responders accept peers that they don't know about (e.g., PFNs dialing VFNs)
            (None, HandshakeAuthMode::MaybeMutual(_)) => local_keys.next().is_some(),
        }
    }

    /// Find the locally configured `PqNoiseConfig` to use for `suite` (if enabled by preference
    /// list). Keys that are already published are preferred, so that the order in which old and
    /// new keys are configured during a rotation doesn't matter.
    fn find_local_pq_config_for_suite(
        &self,
        suite: PqNoiseSuite,
    ) -> Option<&noise_pq::PqNoiseConfig> {
        if !self.pq_preferred_suites.contains(&suite) {
            return None;
        }
        let published = self.published_local_pq_keys().unwrap_or_default();
        let matches_suite = |cfg: &&noise_pq::PqNoiseConfig| cfg.suite() == suite;
        self.pq_configs
            .iter()
            .filter(matches_suite)
            .find(|cfg| published.contains(cfg.pq_public_key()))
            .or_else(|| self.pq_configs.iter().find(matches_suite))
    }

    /// Perform an outbound protocol upgrade on this connection (classical or policy-checked).
    pub async fn upgrade_outbound<TSocket, F>(
        &self,
        socket: TSocket,
        remote_peer_id: PeerId,
        remote_public_key: x25519::PublicKey,
        time_provider: F,
    ) -> Result<(NoiseStream<TSocket>, PeerRole), NoiseHandshakeError>
    where
        TSocket: AsyncRead + AsyncWrite + Debug + Unpin,
        F: Fn() -> [u8; AntiReplayTimestamps::TIMESTAMP_SIZE],
    {
        self.upgrade_outbound_with_pq(
            socket,
            remote_peer_id,
            remote_public_key,
            None,
            time_provider,
        )
        .await
    }

    /// Perform an outbound protocol upgrade with optional remote PQ public key.
    ///
    /// Enforces the strict no-downgrade invariant:
    /// - `ClassicalOnly`: always runs legacy `Noise_IK_25519`.
    /// - `PreferHybrid`: if `remote_pq_pubkey` is `Some` and matches a locally configured/enabled
    ///   `PqNoiseConfig`, runs hybrid `pqIK` and NEVER retries with classical on failure.
    /// - `RequireHybrid`: requires a matching local + remote PQ key and rejects classical fallback.
    pub async fn upgrade_outbound_with_pq<TSocket, F>(
        &self,
        socket: TSocket,
        remote_peer_id: PeerId,
        remote_public_key: x25519::PublicKey,
        remote_pq_pubkey: Option<&PqPublicKey>,
        time_provider: F,
    ) -> Result<(NoiseStream<TSocket>, PeerRole), NoiseHandshakeError>
    where
        TSocket: AsyncRead + AsyncWrite + Debug + Unpin,
        F: Fn() -> [u8; AntiReplayTimestamps::TIMESTAMP_SIZE],
    {
        match self.pq_policy {
            PqHandshakePolicy::ClassicalOnly => {
                self.upgrade_outbound_classical(
                    socket,
                    remote_peer_id,
                    remote_public_key,
                    time_provider,
                )
                .await
            },
            PqHandshakePolicy::PreferHybrid => {
                if let Some((remote_pq, local_pq_cfg)) = remote_pq_pubkey.and_then(|remote_pq| {
                    self.find_local_pq_config_for_suite(remote_pq.suite())
                        .map(|cfg| (remote_pq, cfg))
                }) {
                    // Strict no-downgrade: once hybrid is selected, never fall back on error.
                    return self
                        .upgrade_outbound_hybrid(
                            socket,
                            remote_peer_id,
                            remote_public_key,
                            remote_pq,
                            local_pq_cfg,
                            time_provider,
                        )
                        .await;
                }
                self.upgrade_outbound_classical(
                    socket,
                    remote_peer_id,
                    remote_public_key,
                    time_provider,
                )
                .await
            },
            PqHandshakePolicy::RequireHybrid => {
                let remote_pq = remote_pq_pubkey
                    .ok_or_else(|| NoiseHandshakeError::PqKeyMissing(remote_peer_id.short_str()))?;
                let local_pq_cfg = self
                    .find_local_pq_config_for_suite(remote_pq.suite())
                    .ok_or_else(|| {
                        NoiseHandshakeError::PqPolicyViolation(format!(
                            "no local enabled PQ key for remote suite {:?}",
                            remote_pq.suite()
                        ))
                    })?;
                self.upgrade_outbound_hybrid(
                    socket,
                    remote_peer_id,
                    remote_public_key,
                    remote_pq,
                    local_pq_cfg,
                    time_provider,
                )
                .await
            },
        }
    }

    async fn upgrade_outbound_classical<TSocket, F>(
        &self,
        mut socket: TSocket,
        remote_peer_id: PeerId,
        remote_public_key: x25519::PublicKey,
        time_provider: F,
    ) -> Result<(NoiseStream<TSocket>, PeerRole), NoiseHandshakeError>
    where
        TSocket: AsyncRead + AsyncWrite + Debug + Unpin,
        F: Fn() -> [u8; AntiReplayTimestamps::TIMESTAMP_SIZE],
    {
        // buffer to hold prologue + first noise handshake message
        let mut client_message = [0; Self::CLIENT_MESSAGE_SIZE];

        // craft prologue = self_peer_id | expected_public_key
        client_message[..PeerId::LENGTH].copy_from_slice(self.network_context.peer_id().as_ref());
        client_message[PeerId::LENGTH..Self::PROLOGUE_SIZE]
            .copy_from_slice(remote_public_key.as_slice());

        let (prologue_msg, client_noise_msg) = client_message.split_at_mut(Self::PROLOGUE_SIZE);

        // craft 8-byte payload as current timestamp (in milliseconds)
        let payload = time_provider();

        // craft first handshake message  (-> e, es, s, ss)
        let mut rng = rand::rngs::OsRng;
        let initiator_state = self
            .noise_config
            .initiate_connection(
                &mut rng,
                prologue_msg,
                remote_public_key,
                Some(&payload),
                client_noise_msg,
            )
            .map_err(NoiseHandshakeError::BuildClientHandshakeMessageFailed)?;

        // send the first handshake message
        trace!(
            "{} noise client: handshake write: remote_public_key: {}",
            self.network_context,
            remote_public_key,
        );
        socket
            .write_all(&client_message)
            .await
            .map_err(NoiseHandshakeError::ClientWriteFailed)?;
        socket
            .flush()
            .await
            .map_err(NoiseHandshakeError::ClientFlushFailed)?;

        // receive the server's response (<- e, ee, se)
        trace!(
            "{} noise client: handshake read: remote_public_key: {}",
            self.network_context,
            remote_public_key,
        );
        let mut server_response = [0u8; Self::SERVER_MESSAGE_SIZE];
        socket
            .read_exact(&mut server_response)
            .await
            .map_err(NoiseHandshakeError::ClientReadFailed)?;

        // parse the server's response
        trace!(
            "{} noise client: handshake finalize: remote_public_key: {}",
            self.network_context,
            remote_public_key,
        );
        let (_, session) = self
            .noise_config
            .finalize_connection(initiator_state, &server_response)
            .map_err(NoiseHandshakeError::ClientFinalizeFailed)?;

        // finalize the connection
        let noise_stream = NoiseStream::new(socket, session);
        let peer_role = self.extract_peer_role_from_trusted_peers(remote_peer_id);

        Ok((noise_stream, peer_role))
    }

    async fn upgrade_outbound_hybrid<TSocket, F>(
        &self,
        mut socket: TSocket,
        remote_peer_id: PeerId,
        remote_public_key: x25519::PublicKey,
        remote_pq_pubkey: &PqPublicKey,
        local_pq_cfg: &noise_pq::PqNoiseConfig,
        time_provider: F,
    ) -> Result<(NoiseStream<TSocket>, PeerRole), NoiseHandshakeError>
    where
        TSocket: AsyncRead + AsyncWrite + Debug + Unpin,
        F: Fn() -> [u8; AntiReplayTimestamps::TIMESTAMP_SIZE],
    {
        let suite = local_pq_cfg.suite();
        let payload_len = suite.expected_client_payload_len();
        let expected_responder_key_id =
            compute_hybrid_key_id(suite, &remote_public_key, remote_pq_pubkey);

        // Build 64-byte hybrid wire header:
        // [0..16] magic | [16..18] suite_id | [18..20] flags(0) | [20..24] payload_len |
        // [24..32] reserved(0) | [32..64] expected_responder_key_id
        let mut header = [0u8; PQ_HEADER_SIZE];
        header[0..16].copy_from_slice(&PQ_WIRE_MAGIC);
        header[16..18].copy_from_slice(&suite.as_u16().to_be_bytes());
        // flags [18..20] = 0, reserved [24..32] = 0
        header[20..24].copy_from_slice(&(payload_len as u32).to_be_bytes());
        header[32..64].copy_from_slice(&expected_responder_key_id);

        // Bind full 64B header + 32B initiator PeerId into the pqIK transcript prologue.
        let mut prologue = [0u8; PQ_HEADER_SIZE + PeerId::LENGTH];
        prologue[..PQ_HEADER_SIZE].copy_from_slice(&header);
        prologue[PQ_HEADER_SIZE..].copy_from_slice(self.network_context.peer_id().as_ref());

        let timestamp_payload = time_provider();
        let mut rng = rand::rngs::OsRng;
        let (initiator_state, msg1) = local_pq_cfg
            .initiate_connection(
                &mut rng,
                &prologue,
                remote_public_key,
                remote_pq_pubkey,
                Some(&timestamp_payload),
            )
            .map_err(NoiseHandshakeError::BuildClientHandshakeMessageFailed)?;

        debug_assert_eq!(PeerId::LENGTH + msg1.len(), payload_len);

        let mut wire_msg = Vec::with_capacity(PQ_HEADER_SIZE + payload_len);
        wire_msg.extend_from_slice(&prologue);
        wire_msg.extend_from_slice(&msg1);

        socket
            .write_all(&wire_msg)
            .await
            .map_err(NoiseHandshakeError::ClientWriteFailed)?;
        socket
            .flush()
            .await
            .map_err(NoiseHandshakeError::ClientFlushFailed)?;

        let mut server_response = vec![0u8; suite.expected_server_response_len()];
        socket
            .read_exact(&mut server_response)
            .await
            .map_err(NoiseHandshakeError::ClientReadFailed)?;

        let (_, session) = local_pq_cfg
            .finalize_connection(initiator_state, &server_response)
            .map_err(NoiseHandshakeError::ClientFinalizeFailed)?;

        let noise_stream = NoiseStream::new(socket, session);
        let peer_role = self.extract_peer_role_from_trusted_peers(remote_peer_id);
        Ok((noise_stream, peer_role))
    }

    /// Returns the peer role for the remote peer based on the trusted peer set.
    /// If the trusted peers is not found, or the trusted peers doesn't contain
    /// the remote peer, an error is logged and we return an unknown peer role.
    fn extract_peer_role_from_trusted_peers(&self, remote_peer_id: PeerId) -> PeerRole {
        // Get the peers and metadata struct
        let peers_and_metadata = match &self.auth_mode {
            HandshakeAuthMode::Mutual {
                peers_and_metadata, ..
            } => peers_and_metadata.clone(),
            HandshakeAuthMode::MaybeMutual(peers_and_metadata) => peers_and_metadata.clone(),
        };

        // Determine the peer role
        match peers_and_metadata.get_trusted_peers(&self.network_context.network_id()) {
            Ok(trusted_peers) => {
                match trusted_peers.get(&remote_peer_id) {
                    Some(trusted_peer) => {
                        return trusted_peer.role; // We've found the peer!
                    },
                    None => {
                        error!(NetworkSchema::new(&self.network_context).message(format!(
                            "{} Outbound connection made with unknown peer (not in the trusted peers set)! Missing peer: {:?}",
                            self.network_context, remote_peer_id

                        )));
                    },
                }
            },
            Err(error) => {
                error!(NetworkSchema::new(&self.network_context).message(format!(
                    "Failed to get trusted peers for network context: {:?}, error: {:?}",
                    self.network_context, error
                )));
            },
        };

        // If we couldn't determine the peer role, return an unknown peer role
        PeerRole::Unknown
    }

    /// Perform an inbound protocol upgrade on this connection.
    ///
    /// Legacy convenience wrapper around [`Self::upgrade_inbound_with_commit`] that commits any
    /// deferred anti-replay timestamp immediately. Transport code should prefer
    /// [`Self::upgrade_inbound_with_commit`] and call `commit()` only after `HandshakeMsg` v1
    /// decrypts successfully (providing PQ key confirmation).
    pub async fn upgrade_inbound<TSocket>(
        &self,
        socket: TSocket,
    ) -> Result<(NoiseStream<TSocket>, PeerId, PeerRole), NoiseHandshakeError>
    where
        TSocket: AsyncRead + AsyncWrite + Debug + Unpin,
    {
        let (stream, peer_id, peer_role, pending_commit) =
            self.upgrade_inbound_with_commit(socket).await?;
        if let Some(commit) = pending_commit {
            commit.commit();
        }
        Ok((stream, peer_id, peer_role))
    }

    /// Perform an inbound protocol upgrade with same-port classical / hybrid `pqIK` demultiplexing.
    ///
    /// Reads the initial 64 bytes (`PROLOGUE_SIZE == PQ_HEADER_SIZE`):
    /// - If `header[0..16] == PQ_WIRE_MAGIC`, dispatches strictly to hybrid `pqIK` (never falls
    ///   through to classical `Noise_IK_25519` on error) and returns a [`PendingAntiReplayCommit`]
    ///   handle in `Mutual` mode so callers commit the anti-replay timestamp only after the
    ///   initiator's first encrypted transport message (`HandshakeMsg` v1) decrypts.
    /// - Otherwise, rejects if `pq_policy == RequireHybrid`, else reads the remaining 104 bytes
    ///   and runs legacy `Noise_IK_25519` unchanged.
    pub async fn upgrade_inbound_with_commit<TSocket>(
        &self,
        mut socket: TSocket,
    ) -> Result<
        (
            NoiseStream<TSocket>,
            PeerId,
            PeerRole,
            Option<PendingAntiReplayCommit>,
        ),
        NoiseHandshakeError,
    >
    where
        TSocket: AsyncRead + AsyncWrite + Debug + Unpin,
    {
        // Read initial 64 bytes (exact size of both legacy prologue and hybrid PQ header).
        trace!("{} noise server: handshake read", self.network_context);
        let mut header = [0u8; PQ_HEADER_SIZE];
        socket
            .read_exact(&mut header)
            .await
            .map_err(NoiseHandshakeError::ServerReadFailed)?;

        if header[0..16] == PQ_WIRE_MAGIC {
            return self.upgrade_inbound_hybrid(socket, header).await;
        }

        // Legacy classical Noise_IK_25519 branch.
        let (remote_peer_id_bytes, self_expected_public_key) = header.split_at(PeerId::LENGTH);
        let remote_peer_id = PeerId::try_from(remote_peer_id_bytes).map_err(|_| {
            NoiseHandshakeError::InvalidClientPeerId(hex::encode(remote_peer_id_bytes))
        })?;
        let remote_peer_short = remote_peer_id.short_str();

        if self.pq_policy == PqHandshakePolicy::RequireHybrid {
            return Err(NoiseHandshakeError::ClassicalHandshakeRejected(
                remote_peer_short,
            ));
        }

        if remote_peer_id == self.network_context.peer_id() {
            return Err(NoiseHandshakeError::SelfDialDetected);
        }

        // Read the remaining 104 bytes of the legacy 168-byte client init message.
        let mut client_message = [0u8; Self::CLIENT_MESSAGE_SIZE];
        client_message[..Self::PROLOGUE_SIZE].copy_from_slice(&header);
        socket
            .read_exact(&mut client_message[Self::PROLOGUE_SIZE..])
            .await
            .map_err(NoiseHandshakeError::ServerReadFailed)?;

        // verify that this is indeed our public key
        let actual_public_key = self.noise_config.public_key();
        if self_expected_public_key != actual_public_key.as_slice() {
            return Err(NoiseHandshakeError::ClientExpectingDifferentPubkey(
                remote_peer_short,
                hex::encode(self_expected_public_key),
                hex::encode(actual_public_key.as_slice()),
            ));
        }

        // parse it
        let (prologue, client_init_message) = client_message.split_at(Self::PROLOGUE_SIZE);
        let (remote_public_key, handshake_state, payload) = self
            .noise_config
            .parse_client_init_message(prologue, client_init_message)
            .map_err(|err| NoiseHandshakeError::ServerParseClient(remote_peer_short, err))?;

        // if mutual auth mode, verify the remote pubkey is in our set of trusted peers
        let network_id = self.network_context.network_id();
        let peer_role = match &self.auth_mode {
            HandshakeAuthMode::Mutual {
                peers_and_metadata, ..
            } => {
                let trusted_peers = peers_and_metadata.get_trusted_peers(&network_id)?;
                let trusted_peer = trusted_peers.get(&remote_peer_id).cloned();
                match trusted_peer {
                    Some(peer) => {
                        Self::authenticate_inbound(remote_peer_short, &peer, &remote_public_key)
                    },
                    None => Err(NoiseHandshakeError::UnauthenticatedClient(
                        remote_peer_short,
                        remote_peer_id,
                    )),
                }
            },
            HandshakeAuthMode::MaybeMutual(peers_and_metadata) => {
                let trusted_peers = peers_and_metadata.get_trusted_peers(&network_id)?;
                let trusted_peer = trusted_peers.get(&remote_peer_id).cloned();
                match trusted_peer {
                    Some(peer) => {
                        Self::authenticate_inbound(remote_peer_short, &peer, &remote_public_key)
                    },
                    None => {
                        // The peer is not in the trusted peer set. Verify that the Peer ID is
                        // constructed correctly from the public key.
                        let derived_remote_peer_id =
                            aptos_types::account_address::from_identity_public_key(
                                remote_public_key,
                            );
                        if derived_remote_peer_id != remote_peer_id {
                            // The peer ID is not constructed correctly from the public key
                            Err(NoiseHandshakeError::ClientPeerIdMismatch(
                                remote_peer_short,
                                remote_peer_id,
                                derived_remote_peer_id,
                            ))
                        } else {
                            // Try to infer the role from the network context
                            if self.network_context.role().is_validator() {
                                if network_id.is_vfn_network() {
                                    // Inbound connections to validators on the VFN network must be VFNs
                                    Ok(PeerRole::ValidatorFullNode)
                                } else {
                                    // Otherwise, they're unknown. Validators will connect through
                                    // authenticated channels (on the validator network) so shouldn't hit
                                    // this, and PFNs will connect on public networks (which aren't common).
                                    Ok(PeerRole::Unknown)
                                }
                            } else {
                                // We're a VFN or PFN. VFNs get no inbound connections on the vfn network
                                // (so the peer won't be a validator). Thus, we're on the public network
                                // so mark the peer as unknown.
                                Ok(PeerRole::Unknown)
                            }
                        }
                    },
                }
            },
        }?;

        // if on a mutually authenticated network,
        // the payload should contain a u64 client timestamp
        if let Some(anti_replay_timestamps) = self.auth_mode.anti_replay_timestamps() {
            // check that the payload received as the client timestamp (in milliseconds)
            if payload.len() != AntiReplayTimestamps::TIMESTAMP_SIZE {
                return Err(NoiseHandshakeError::MissingAntiReplayTimestamp(
                    remote_peer_short,
                ));
            }

            let mut client_timestamp = [0u8; AntiReplayTimestamps::TIMESTAMP_SIZE];
            client_timestamp.copy_from_slice(&payload);
            let client_timestamp = u64::from_le_bytes(client_timestamp);

            // check the timestamp is not a replay
            let mut anti_replay_timestamps = anti_replay_timestamps.write();
            if anti_replay_timestamps.is_replay(remote_public_key, client_timestamp) {
                return Err(NoiseHandshakeError::ServerReplayDetected(
                    remote_peer_short,
                    client_timestamp,
                ));
            }

            // store the timestamp
            anti_replay_timestamps.store_timestamp(remote_public_key, client_timestamp);
        }

        // construct the response
        let mut rng = rand::rngs::OsRng;
        let mut server_response = [0u8; Self::SERVER_MESSAGE_SIZE];
        let session = self
            .noise_config
            .respond_to_client(&mut rng, handshake_state, None, &mut server_response)
            .map_err(|err| {
                NoiseHandshakeError::BuildServerHandshakeMessageFailed(remote_peer_short, err)
            })?;

        // send the response
        trace!(
            "{} noise server: handshake write: remote_peer_id: {}",
            self.network_context,
            remote_peer_short,
        );
        socket
            .write_all(&server_response)
            .await
            .map_err(|err| NoiseHandshakeError::ServerWriteFailed(remote_peer_short, err))?;

        // finalize the connection
        trace!(
            "{} noise server: handshake finalize: remote_peer_id: {}",
            self.network_context,
            remote_peer_short,
        );

        let noise_stream = NoiseStream::new(socket, session);
        Ok((noise_stream, remote_peer_id, peer_role, None))
    }

    async fn upgrade_inbound_hybrid<TSocket>(
        &self,
        mut socket: TSocket,
        header: [u8; PQ_HEADER_SIZE],
    ) -> Result<
        (
            NoiseStream<TSocket>,
            PeerId,
            PeerRole,
            Option<PendingAntiReplayCommit>,
        ),
        NoiseHandshakeError,
    >
    where
        TSocket: AsyncRead + AsyncWrite + Debug + Unpin,
    {
        // Reject hybrid handshakes if policy is ClassicalOnly or no local PQ keys exist.
        if self.pq_policy == PqHandshakePolicy::ClassicalOnly || self.pq_configs.is_empty() {
            return Err(NoiseHandshakeError::PqPolicyViolation(
                "hybrid PQ handshake received but local node is classical-only".to_string(),
            ));
        }

        // Validate header fields strictly BEFORE allocating/reading payload.
        let suite_id = u16::from_be_bytes([header[16], header[17]]);
        let suite = PqNoiseSuite::from_u16(suite_id)
            .ok_or(NoiseHandshakeError::UnsupportedPqSuite(suite_id))?;
        if !self.pq_preferred_suites.contains(&suite) {
            return Err(NoiseHandshakeError::UnsupportedPqSuite(suite_id));
        }

        let flags = u16::from_be_bytes([header[18], header[19]]);
        if flags != 0 {
            return Err(NoiseHandshakeError::InvalidPqHeader(format!(
                "non-zero flags: {:#06x}",
                flags
            )));
        }

        if header[24..32] != [0u8; 8] {
            return Err(NoiseHandshakeError::InvalidPqHeader(
                "non-zero reserved bytes".to_string(),
            ));
        }

        let payload_len =
            u32::from_be_bytes([header[20], header[21], header[22], header[23]]) as usize;
        let expected_payload_len = suite.expected_client_payload_len();
        if payload_len != expected_payload_len {
            return Err(NoiseHandshakeError::InvalidPqHeader(format!(
                "unexpected payload_len {} (expected {} for suite {:?})",
                payload_len, expected_payload_len, suite
            )));
        }

        // Match expected_responder_key_id against bounded local PQ configs (max 2) in constant time.
        let expected_key_id = &header[32..64];
        let local_pq_cfg = self
            .pq_configs
            .iter()
            .find(|cfg| cfg.suite() == suite && ct_eq_32(expected_key_id, &cfg.key_id()))
            .ok_or(NoiseHandshakeError::PqKeyIdMismatch)?;

        // Read bounded exact payload (`initiator_peer_id[32] || pqIK_msg1`).
        let mut payload_buf = vec![0u8; expected_payload_len];
        socket
            .read_exact(&mut payload_buf)
            .await
            .map_err(NoiseHandshakeError::ServerReadFailed)?;

        let (remote_peer_id_bytes, client_init_message) = payload_buf.split_at(PeerId::LENGTH);
        let remote_peer_id = PeerId::try_from(remote_peer_id_bytes).map_err(|_| {
            NoiseHandshakeError::InvalidClientPeerId(hex::encode(remote_peer_id_bytes))
        })?;
        let remote_peer_short = remote_peer_id.short_str();

        if remote_peer_id == self.network_context.peer_id() {
            return Err(NoiseHandshakeError::SelfDialDetected);
        }

        // Pre-decapsulation DoS gate in Mutual mode: verify peer_id exists and has a trusted PQ key
        // for `suite` BEFORE executing ML-KEM decapsulation or X25519 DH.
        let network_id = self.network_context.network_id();
        let prechecked_peer = match &self.auth_mode {
            HandshakeAuthMode::Mutual {
                peers_and_metadata, ..
            } => {
                let trusted_peers = peers_and_metadata.get_trusted_peers(&network_id)?;
                let peer = trusted_peers.get(&remote_peer_id).cloned().ok_or(
                    NoiseHandshakeError::UnauthenticatedClient(remote_peer_short, remote_peer_id),
                )?;
                if !peer.pq_keys.iter().any(|k| k.suite() == suite) {
                    return Err(NoiseHandshakeError::UnauthenticatedClientPqPubkey(
                        remote_peer_short,
                    ));
                }
                Some(peer)
            },
            HandshakeAuthMode::MaybeMutual(peers_and_metadata) => {
                let trusted_peers = peers_and_metadata.get_trusted_peers(&network_id)?;
                trusted_peers.get(&remote_peer_id).cloned()
            },
        };

        // Reconstruct bound 96-byte prologue (`header[64] || remote_peer_id[32]`).
        let mut prologue = [0u8; PQ_HEADER_SIZE + PeerId::LENGTH];
        prologue[..PQ_HEADER_SIZE].copy_from_slice(&header);
        prologue[PQ_HEADER_SIZE..].copy_from_slice(remote_peer_id_bytes);

        let (remote_x25519_pk, remote_pq_pk, handshake_state, payload) = local_pq_cfg
            .parse_client_init_message(&prologue, client_init_message)
            .map_err(|err| NoiseHandshakeError::ServerParseClient(remote_peer_short, err))?;

        // Authenticate both X25519 and ML-KEM static public keys.
        let peer_role = match (&self.auth_mode, prechecked_peer) {
            (HandshakeAuthMode::Mutual { .. }, Some(peer)) => Self::authenticate_inbound_hybrid(
                remote_peer_short,
                &peer,
                &remote_x25519_pk,
                &remote_pq_pk,
            ),
            (HandshakeAuthMode::Mutual { .. }, None) => Err(
                NoiseHandshakeError::UnauthenticatedClient(remote_peer_short, remote_peer_id),
            ),
            (HandshakeAuthMode::MaybeMutual(_), Some(peer)) => Self::authenticate_inbound_hybrid(
                remote_peer_short,
                &peer,
                &remote_x25519_pk,
                &remote_pq_pk,
            ),
            (HandshakeAuthMode::MaybeMutual(_), None) => {
                let derived_remote_peer_id =
                    aptos_types::account_address::from_identity_public_key(remote_x25519_pk);
                if derived_remote_peer_id != remote_peer_id {
                    Err(NoiseHandshakeError::ClientPeerIdMismatch(
                        remote_peer_short,
                        remote_peer_id,
                        derived_remote_peer_id,
                    ))
                } else if self.network_context.role().is_validator() && network_id.is_vfn_network()
                {
                    Ok(PeerRole::ValidatorFullNode)
                } else {
                    Ok(PeerRole::Unknown)
                }
            },
        }?;

        // Check anti-replay timestamp in Mutual mode, but DEFER storing it until encrypted
        // HandshakeMsg v1 provides PQ key confirmation.
        let pending_commit =
            if let Some(anti_replay_timestamps) = self.auth_mode.anti_replay_timestamps() {
                if payload.len() != AntiReplayTimestamps::TIMESTAMP_SIZE {
                    return Err(NoiseHandshakeError::MissingAntiReplayTimestamp(
                        remote_peer_short,
                    ));
                }
                let mut ts_bytes = [0u8; AntiReplayTimestamps::TIMESTAMP_SIZE];
                ts_bytes.copy_from_slice(&payload);
                let client_timestamp = u64::from_le_bytes(ts_bytes);
                let client_key_id = compute_hybrid_key_id(suite, &remote_x25519_pk, &remote_pq_pk);

                if anti_replay_timestamps
                    .read()
                    .is_replay_key_id(&client_key_id, client_timestamp)
                {
                    return Err(NoiseHandshakeError::ServerReplayDetected(
                        remote_peer_short,
                        client_timestamp,
                    ));
                }
                Some(PendingAntiReplayCommit {
                    anti_replay_timestamps: anti_replay_timestamps.clone(),
                    key_id: client_key_id,
                    timestamp: client_timestamp,
                })
            } else {
                None
            };

        let mut rng = rand::rngs::OsRng;
        let (server_response, session) = local_pq_cfg
            .respond_to_client(&mut rng, handshake_state, None)
            .map_err(|err| {
                NoiseHandshakeError::BuildServerHandshakeMessageFailed(remote_peer_short, err)
            })?;

        socket
            .write_all(&server_response)
            .await
            .map_err(|err| NoiseHandshakeError::ServerWriteFailed(remote_peer_short, err))?;
        socket
            .flush()
            .await
            .map_err(|err| NoiseHandshakeError::ServerWriteFailed(remote_peer_short, err))?;

        let noise_stream = NoiseStream::new(socket, session);
        Ok((noise_stream, remote_peer_id, peer_role, pending_commit))
    }

    fn authenticate_inbound(
        remote_peer_short: ShortHexStr,
        peer: &Peer,
        remote_public_key: &x25519::PublicKey,
    ) -> Result<PeerRole, NoiseHandshakeError> {
        if !peer.keys.contains(remote_public_key) {
            return Err(NoiseHandshakeError::UnauthenticatedClientPubkey(
                remote_peer_short,
                hex::encode(remote_public_key.as_slice()),
            ));
        }
        Ok(peer.role)
    }

    fn authenticate_inbound_hybrid(
        remote_peer_short: ShortHexStr,
        peer: &Peer,
        remote_x25519_pk: &x25519::PublicKey,
        remote_pq_pk: &PqPublicKey,
    ) -> Result<PeerRole, NoiseHandshakeError> {
        Self::authenticate_inbound(remote_peer_short, peer, remote_x25519_pk)?;
        if !peer.pq_keys.contains(remote_pq_pk) {
            return Err(NoiseHandshakeError::UnauthenticatedClientPqPubkey(
                remote_peer_short,
            ));
        }
        Ok(peer.role)
    }
}

//
// Tests
// -----
//

#[cfg(test)]
mod test {
    use super::*;
    use crate::{testutils, testutils::fake_socket::ReadWriteTestSocket};
    use aptos_config::config::{Peer, PeerRole, RoleType};
    use aptos_crypto::{
        test_utils::TEST_SEED,
        traits::Uniform as _,
        x25519::{PrivateKey, PublicKey},
    };
    use aptos_memsocket::MemorySocket;
    use aptos_types::account_address::AccountAddress;
    use futures::{executor::block_on, future::join};
    use rand::{prelude::StdRng, SeedableRng as _};

    const TEST_SEED_2: [u8; 32] = [42; 32];

    /// helper to setup two testing peers
    fn build_peers(
        is_mutual_auth: bool,
        peers_and_metadata: Option<Arc<PeersAndMetadata>>,
    ) -> (
        (NoiseUpgrader, x25519::PublicKey),
        (NoiseUpgrader, x25519::PublicKey),
    ) {
        // Create a client and server keypair
        let mut rng = ::rand::rngs::StdRng::from_seed(TEST_SEED);
        let (client_private_key, client_public_key) = create_key_pair(&mut rng);
        let (server_private_key, server_public_key) = create_key_pair(&mut rng);

        let (client_auth, server_auth, client_network_context, server_network_context) =
            if is_mutual_auth {
                // Create the client and server network context
                let insert_trusted_peers = peers_and_metadata.is_none();
                let (client_network_context, server_network_context, peers_and_metadata) =
                    testutils::create_client_server_network_context(None, None, peers_and_metadata);

                // Update the trusted peers with the client and server
                // iff we're not using a provided peers_and_metadata struct.
                if insert_trusted_peers {
                    let peer_role = PeerRole::Validator;
                    let client = (
                        client_network_context.peer_id(),
                        Peer::new(vec![], [client_public_key].into_iter().collect(), peer_role),
                    );
                    let server = (
                        server_network_context.peer_id(),
                        Peer::new(vec![], [server_public_key].into_iter().collect(), peer_role),
                    );
                    insert_new_trusted_peers(
                        &peers_and_metadata,
                        client_network_context.network_id(),
                        vec![client, server],
                    );
                }

                (
                    HandshakeAuthMode::mutual(peers_and_metadata.clone()),
                    HandshakeAuthMode::mutual(peers_and_metadata),
                    client_network_context,
                    server_network_context,
                )
            } else {
                // Create the client and server network context
                let (client_network_context, server_network_context, peers_and_metadata) =
                    testutils::create_client_server_network_context(
                        Some(client_public_key),
                        Some(server_public_key),
                        peers_and_metadata,
                    );

                (
                    HandshakeAuthMode::server_only_with_metadata(peers_and_metadata.clone()),
                    HandshakeAuthMode::server_only_with_metadata(peers_and_metadata),
                    client_network_context,
                    server_network_context,
                )
            };

        let client = NoiseUpgrader::new(client_network_context, client_private_key, client_auth);
        let server = NoiseUpgrader::new(server_network_context, server_private_key, server_auth);

        ((client, client_public_key), (server, server_public_key))
    }

    /// Creates a key pair using the given RNG
    fn create_key_pair(mut rng: &mut StdRng) -> (PrivateKey, PublicKey) {
        let client_private_key = x25519::PrivateKey::generate(&mut rng);
        let client_public_key = client_private_key.public_key();
        (client_private_key, client_public_key)
    }

    /// helper to perform a noise handshake with two peers
    fn perform_handshake(
        client: &NoiseUpgrader,
        server: &NoiseUpgrader,
        server_public_key: x25519::PublicKey,
    ) -> (
        Result<(NoiseStream<MemorySocket>, PeerRole), NoiseHandshakeError>,
        Result<(NoiseStream<MemorySocket>, PeerId, PeerRole), NoiseHandshakeError>,
    ) {
        // create an in-memory socket for testing
        let (dialer_socket, listener_socket) = MemorySocket::new_pair();

        // perform the handshake
        block_on(join(
            client.upgrade_outbound(
                dialer_socket,
                server.network_context.peer_id(),
                server_public_key,
                AntiReplayTimestamps::now,
            ),
            server.upgrade_inbound(listener_socket),
        ))
    }

    /// provide a function that will return the same given value as a timestamp
    fn bad_timestamp(value: u64) -> impl Fn() -> [u8; AntiReplayTimestamps::TIMESTAMP_SIZE] {
        move || value.to_le_bytes()
    }

    #[test]
    fn test_timestamp_replay() {
        // 1. generate peers
        let ((client, _), (server, server_public_key)) = build_peers(true, None);
        let server_peer_id = server.network_context.peer_id();

        // 2. perform the handshake with some timestamp, it should work
        let (dialer_socket, listener_socket) = MemorySocket::new_pair();
        let (client_session, server_session) = block_on(join(
            client.upgrade_outbound(
                dialer_socket,
                server_peer_id,
                server_public_key,
                bad_timestamp(1),
            ),
            server.upgrade_inbound(listener_socket),
        ));

        client_session.unwrap();
        server_session.unwrap();

        // 3. perform the handshake again with timestamp in the past, it should fail
        let (dialer_socket, listener_socket) = MemorySocket::new_pair();
        let (client_session, server_session) = block_on(join(
            client.upgrade_outbound(
                dialer_socket,
                server_peer_id,
                server_public_key,
                bad_timestamp(0),
            ),
            server.upgrade_inbound(listener_socket),
        ));

        client_session.unwrap_err();
        server_session.unwrap_err();

        // 4. perform the handshake again with the same timestamp, it should fail
        let (dialer_socket, listener_socket) = MemorySocket::new_pair();
        let (client_session, server_session) = block_on(join(
            client.upgrade_outbound(
                dialer_socket,
                server_peer_id,
                server_public_key,
                bad_timestamp(1),
            ),
            server.upgrade_inbound(listener_socket),
        ));

        client_session.unwrap_err();
        server_session.unwrap_err();

        // 5. perform the handshake again with a valid timestamp in the future, it should work
        let (dialer_socket, listener_socket) = MemorySocket::new_pair();
        let (client_session, server_session) = block_on(join(
            client.upgrade_outbound(
                dialer_socket,
                server_peer_id,
                server_public_key,
                bad_timestamp(2),
            ),
            server.upgrade_inbound(listener_socket),
        ));

        client_session.unwrap();
        server_session.unwrap();
    }

    fn test_handshake_success(is_mutual_auth: bool) {
        // perform handshake with two testing peers
        let ((client, client_public_key), (server, server_public_key)) =
            build_peers(is_mutual_auth, None);

        let (client_res, server_res) = perform_handshake(&client, &server, server_public_key);
        let (client_stream, _) = client_res.unwrap();
        let (server_stream, _, _) = server_res.unwrap();

        assert_eq!(client_stream.get_remote_static(), server_public_key);
        assert_eq!(server_stream.get_remote_static(), client_public_key);
    }

    #[test]
    fn test_handshake_success_server_only_auth() {
        test_handshake_success(false /* is_mutual_auth */);
    }

    #[test]
    fn test_handshake_success_mutual_auth() {
        test_handshake_success(true /* is_mutual_auth */);
    }

    fn test_handshake_self_fails(is_mutual_auth: bool) {
        let (_, (server, server_public_key)) = build_peers(is_mutual_auth, None);
        let (client_res, server_res) = perform_handshake(&server, &server, server_public_key);

        client_res.unwrap_err();
        server_res.unwrap_err();
    }

    #[test]
    fn test_handshake_self_fails_server_only_auth() {
        test_handshake_self_fails(false /* is_mutual_auth */);
    }

    #[test]
    fn test_handshake_self_fails_mutual_auth() {
        test_handshake_self_fails(true /* is_mutual_auth */);
    }

    #[test]
    fn test_handshake_unauthed_keypair_fails_mutual_auth() {
        let mut rng = ::rand::rngs::StdRng::from_seed(TEST_SEED_2);
        let client_private_key = x25519::PrivateKey::generate(&mut rng);

        let ((mut client, _), (server, server_public_key)) = build_peers(true, None);

        // swap in a different keypair, so the connection will be unauthenticated
        client.noise_config = noise::NoiseConfig::new(client_private_key);
        let (client_res, server_res) = perform_handshake(&client, &server, server_public_key);

        client_res.unwrap_err();
        server_res.unwrap_err();
    }

    #[test]
    fn test_handshake_unauthed_peerid_fails_mutual_auth() {
        let mut rng = ::rand::rngs::StdRng::from_seed(TEST_SEED_2);
        let client_private_key = x25519::PrivateKey::generate(&mut rng);

        // build a client with an unrecognized peer id, so the connection will be
        // unauthenticated
        let client_peer_id = PeerId::random();
        let client = NoiseUpgrader::new(
            NetworkContext::mock_with_peer_id(client_peer_id),
            client_private_key,
            HandshakeAuthMode::mutual(PeersAndMetadata::new(&[])),
        );

        let (_, (server, server_public_key)) = build_peers(true, None);
        let (client_res, server_res) = perform_handshake(&client, &server, server_public_key);

        client_res.unwrap_err();
        server_res.unwrap_err();
    }

    #[test]
    fn test_handshake_client_peerid_mismatch_fails_server_only_auth() {
        ::aptos_logger::Logger::init_for_testing();

        let ((mut client, _), (server, server_public_key)) = build_peers(false, None);
        client.network_context = NetworkContext::mock_with_peer_id(PeerId::random());
        let (client_res, server_res) = perform_handshake(&client, &server, server_public_key);

        client_res.unwrap_err();
        server_res.unwrap_err();
    }

    #[test]
    fn test_handshake_fragmented_reads() {
        // create an in-memory socket for testing
        let (mut dialer_socket, mut listener_socket) = ReadWriteTestSocket::new_pair();

        // fragment reads
        dialer_socket.set_fragmented_read();
        listener_socket.set_fragmented_read();

        // get peers
        let ((client, _client_public_key), (server, server_public_key)) = build_peers(false, None);
        let server_peer_id = server.network_context.peer_id();

        // perform the handshake
        let (client_session, server_session) = block_on(join(
            client.upgrade_outbound(
                dialer_socket,
                server_peer_id,
                server_public_key,
                AntiReplayTimestamps::now,
            ),
            server.upgrade_inbound(listener_socket),
        ));

        client_session.unwrap();
        server_session.unwrap();
    }

    #[test]
    fn test_handshake_peer_roles_pfn_dials_vfn() {
        // Initialize the logger
        ::aptos_logger::Logger::init_for_testing();

        // Create a peers and metadata struct
        let network_ids = vec![NetworkId::Vfn, NetworkId::Public];
        let peers_and_metadata = PeersAndMetadata::new(&network_ids);

        // Create a client and server with mutual auth disabled
        let ((mut client, _), (mut server, server_public_key)) =
            build_peers(false, Some(peers_and_metadata.clone()));

        // Update the client network context
        let client_peer_id = client.network_context.peer_id();
        let client_network_context =
            NetworkContext::new(RoleType::FullNode, NetworkId::Public, client_peer_id);
        client.network_context = client_network_context;

        // Update the server network context
        let server_peer_id = server.network_context.peer_id();
        let server_network_context =
            NetworkContext::new(RoleType::FullNode, NetworkId::Public, server_peer_id);
        server.network_context = server_network_context;

        // Add the VFN to the trusted peers set
        let server_peer = (
            server_peer_id,
            Peer::new(
                vec![],
                [server_public_key].into_iter().collect(),
                PeerRole::ValidatorFullNode,
            ),
        );
        insert_new_trusted_peers(&peers_and_metadata, NetworkId::Public, vec![server_peer]);

        // Create an in-memory socket for testing
        let (dialer_socket, listener_socket) = MemorySocket::new_pair();

        // Create the client connection task
        let client_connection_task = async move {
            let (_, peer_role) = client
                .upgrade_outbound(
                    dialer_socket,
                    server_peer_id,
                    server_public_key,
                    AntiReplayTimestamps::now,
                )
                .await
                .unwrap();
            assert_eq!(peer_role, PeerRole::ValidatorFullNode);
        };

        // Create the server connection task
        let server_connection_task = async move {
            let (_, peer_id, peer_role) = server.upgrade_inbound(listener_socket).await.unwrap();
            assert_eq!(peer_id, client_peer_id);
            assert_eq!(peer_role, PeerRole::Unknown);
        };

        // Perform the handshake
        block_on(join(client_connection_task, server_connection_task));
    }

    #[test]
    fn test_handshake_peer_roles_validator_dials_validator() {
        // Initialize the logger
        ::aptos_logger::Logger::init_for_testing();

        // Create a client and server with mutual auth enabled
        let ((client, _), (server, server_public_key)) = build_peers(true, None);
        let server_peer_id = server.network_context.peer_id();

        // Create an in-memory socket for testing
        let (dialer_socket, listener_socket) = MemorySocket::new_pair();

        // Create the client connection task
        let client_peer_id = client.network_context.peer_id();
        let client_connection_task = async move {
            let (_, peer_role) = client
                .upgrade_outbound(
                    dialer_socket,
                    server_peer_id,
                    server_public_key,
                    AntiReplayTimestamps::now,
                )
                .await
                .unwrap();
            assert_eq!(peer_role, PeerRole::Validator);
        };

        // Create the server connection task
        let server_connection_task = async move {
            let (_, peer_id, peer_role) = server.upgrade_inbound(listener_socket).await.unwrap();
            assert_eq!(peer_id, client_peer_id);
            assert_eq!(peer_role, PeerRole::Validator);
        };

        // Perform the handshake
        block_on(join(client_connection_task, server_connection_task));
    }

    #[test]
    fn test_handshake_peer_roles_vfn_dials_validator() {
        // Initialize the logger
        ::aptos_logger::Logger::init_for_testing();

        // Create a peers and metadata struct with no trusted peers
        let network_ids = vec![NetworkId::Validator, NetworkId::Vfn];
        let peers_and_metadata = PeersAndMetadata::new(&network_ids);

        // Create a client and server with mutual auth disabled
        let ((mut client, _), (mut server, server_public_key)) =
            build_peers(false, Some(peers_and_metadata.clone()));

        // Update the client network context
        let client_peer_id = client.network_context.peer_id();
        let client_network_context =
            NetworkContext::new(RoleType::FullNode, NetworkId::Vfn, client_peer_id);
        client.network_context = client_network_context;

        // Update the server network context
        let server_peer_id = server.network_context.peer_id();
        let server_network_context =
            NetworkContext::new(RoleType::Validator, NetworkId::Vfn, server_peer_id);
        server.network_context = server_network_context;

        // Add the validator to the trusted peers set
        let server_peer = (
            server_peer_id,
            Peer::new(
                vec![],
                [server_public_key].into_iter().collect(),
                PeerRole::Validator,
            ),
        );
        insert_new_trusted_peers(&peers_and_metadata, NetworkId::Vfn, vec![server_peer]);

        // Create an in-memory socket for testing
        let (dialer_socket, listener_socket) = MemorySocket::new_pair();

        // Create the client connection task
        let client_connection_task = async move {
            let (_, peer_role) = client
                .upgrade_outbound(
                    dialer_socket,
                    server_peer_id,
                    server_public_key,
                    AntiReplayTimestamps::now,
                )
                .await
                .unwrap();
            assert_eq!(peer_role, PeerRole::Validator);
        };

        // Create the server connection task
        let server_connection_task = async move {
            let (_, peer_id, peer_role) = server.upgrade_inbound(listener_socket).await.unwrap();
            assert_eq!(peer_id, client_peer_id);
            assert_eq!(peer_role, PeerRole::ValidatorFullNode);
        };

        // Perform the handshake
        block_on(join(client_connection_task, server_connection_task));
    }

    #[test]
    fn test_handshake_peer_roles_vfn_dials_vfn() {
        // Initialize the logger
        ::aptos_logger::Logger::init_for_testing();

        // Create a peers and metadata struct with no trusted peers
        let network_ids = vec![NetworkId::Vfn, NetworkId::Public];
        let peers_and_metadata = PeersAndMetadata::new(&network_ids);

        // Create a client and server with mutual auth disabled
        let ((mut client, client_public_key), (mut server, server_public_key)) =
            build_peers(false, Some(peers_and_metadata.clone()));

        // Update the client network context
        let client_peer_id = client.network_context.peer_id();
        let client_network_context =
            NetworkContext::new(RoleType::FullNode, NetworkId::Public, client_peer_id);
        client.network_context = client_network_context;

        // Update the server network context
        let server_peer_id = server.network_context.peer_id();
        let server_network_context =
            NetworkContext::new(RoleType::FullNode, NetworkId::Public, server_peer_id);
        server.network_context = server_network_context;

        // Add the client VFN and server VFN to the trusted peers set
        let client_peer = (
            client_peer_id,
            Peer::new(
                vec![],
                [client_public_key].into_iter().collect(),
                PeerRole::ValidatorFullNode,
            ),
        );
        let server_peer = (
            server_peer_id,
            Peer::new(
                vec![],
                [server_public_key].into_iter().collect(),
                PeerRole::ValidatorFullNode,
            ),
        );
        insert_new_trusted_peers(&peers_and_metadata, NetworkId::Public, vec![
            client_peer,
            server_peer,
        ]);

        // Create an in-memory socket for testing
        let (dialer_socket, listener_socket) = MemorySocket::new_pair();

        // Create the client connection task
        let client_connection_task = async move {
            let (_, peer_role) = client
                .upgrade_outbound(
                    dialer_socket,
                    server_peer_id,
                    server_public_key,
                    AntiReplayTimestamps::now,
                )
                .await
                .unwrap();
            assert_eq!(peer_role, PeerRole::ValidatorFullNode);
        };

        // Create the server connection task
        let server_connection_task = async move {
            let (_, peer_id, peer_role) = server.upgrade_inbound(listener_socket).await.unwrap();
            assert_eq!(peer_id, client_peer_id);
            assert_eq!(peer_role, PeerRole::ValidatorFullNode);
        };

        // Perform the handshake
        block_on(join(client_connection_task, server_connection_task));
    }

    /// Inserts the given peers into the trusted peer set for the specified network
    fn insert_new_trusted_peers(
        peers_and_metadata: &Arc<PeersAndMetadata>,
        network_id: NetworkId,
        peers: Vec<(AccountAddress, Peer)>,
    ) {
        // Get a copy of the trusted peers
        let mut trusted_peers = peers_and_metadata.get_trusted_peers(&network_id).unwrap();

        // Insert the new peers
        for (peer_address, peer) in peers {
            trusted_peers.insert(peer_address, peer);
        }

        // Update the trusted peers
        peers_and_metadata
            .set_trusted_peers(&network_id, trusted_peers)
            .unwrap();
    }

    fn build_pq_pair(
        client_suites: Vec<PqNoiseSuite>,
        server_suites: Vec<PqNoiseSuite>,
        client_policy: PqHandshakePolicy,
        server_policy: PqHandshakePolicy,
    ) -> (
        NoiseUpgrader,
        NoiseUpgrader,
        x25519::PublicKey,
        Vec<PqPublicKey>,
        Arc<PeersAndMetadata>,
    ) {
        let mut rng = StdRng::from_seed(TEST_SEED);
        let client_x = PrivateKey::generate(&mut rng);
        let client_x_pub = client_x.public_key();
        let client_pq: Vec<PqPrivateKey> = client_suites
            .iter()
            .map(|&s| PqPrivateKey::generate(s, &mut rng))
            .collect();
        let client_pq_pubs: Vec<PqPublicKey> = client_pq.iter().map(|k| k.public_key()).collect();

        let server_x = PrivateKey::generate(&mut rng);
        let server_x_pub = server_x.public_key();
        let server_pq: Vec<PqPrivateKey> = server_suites
            .iter()
            .map(|&s| PqPrivateKey::generate(s, &mut rng))
            .collect();
        let server_pq_pubs: Vec<PqPublicKey> = server_pq.iter().map(|k| k.public_key()).collect();

        let client_id = PeerId::random();
        let server_id = PeerId::random();
        let network_id = NetworkId::Validator;
        let peers_and_metadata = PeersAndMetadata::new(&[network_id]);
        insert_new_trusted_peers(&peers_and_metadata, network_id, vec![
            (
                client_id,
                Peer::new_with_pq(
                    vec![],
                    [client_x_pub].into_iter().collect(),
                    client_pq_pubs.into_iter().collect(),
                    PeerRole::Validator,
                ),
            ),
            (
                server_id,
                Peer::new_with_pq(
                    vec![],
                    [server_x_pub].into_iter().collect(),
                    server_pq_pubs.iter().cloned().collect(),
                    PeerRole::Validator,
                ),
            ),
        ]);

        let all_suites = vec![
            PqNoiseSuite::X25519MlKem768AesGcmSha256,
            PqNoiseSuite::X25519MlKem1024AesGcmSha256,
        ];
        let client = NoiseUpgrader::new_with_pq(
            NetworkContext::new(RoleType::Validator, network_id, client_id),
            client_x,
            client_pq,
            client_policy,
            all_suites.clone(),
            HandshakeAuthMode::mutual(peers_and_metadata.clone()),
        );
        let server = NoiseUpgrader::new_with_pq(
            NetworkContext::new(RoleType::Validator, network_id, server_id),
            server_x,
            server_pq,
            server_policy,
            all_suites,
            HandshakeAuthMode::mutual(peers_and_metadata.clone()),
        );
        (
            client,
            server,
            server_x_pub,
            server_pq_pubs,
            peers_and_metadata,
        )
    }

    #[test]
    fn test_same_port_multiplexing_classical_and_hybrid() {
        use crate::noise::HandshakeSuite;

        let (client, server, server_x_pub, server_pq_pubs, _) = build_pq_pair(
            vec![
                PqNoiseSuite::X25519MlKem768AesGcmSha256,
                PqNoiseSuite::X25519MlKem1024AesGcmSha256,
            ],
            vec![
                PqNoiseSuite::X25519MlKem768AesGcmSha256,
                PqNoiseSuite::X25519MlKem1024AesGcmSha256,
            ],
            PqHandshakePolicy::PreferHybrid,
            PqHandshakePolicy::PreferHybrid,
        );
        let server_id = server.network_context.peer_id();

        // 1. Classical client handshake on the same server listener.
        let (dial, listen) = MemorySocket::new_pair();
        let (c_res, s_res) = block_on(join(
            client.upgrade_outbound(dial, server_id, server_x_pub, || 10u64.to_le_bytes()),
            server.upgrade_inbound(listen),
        ));
        let (c_stream, _) = c_res.unwrap();
        let (s_stream, _, _) = s_res.unwrap();
        assert_eq!(c_stream.handshake_suite(), HandshakeSuite::ClassicalX25519);
        assert_eq!(s_stream.handshake_suite(), HandshakeSuite::ClassicalX25519);

        // 2. Hybrid ML-KEM-768 handshake on the exact same server listener.
        let (dial, listen) = MemorySocket::new_pair();
        let (c_res, s_res) = block_on(join(
            client.upgrade_outbound_with_pq(
                dial,
                server_id,
                server_x_pub,
                Some(&server_pq_pubs[0]),
                || 20u64.to_le_bytes(),
            ),
            server.upgrade_inbound(listen),
        ));
        let (mut c_stream, _) = c_res.unwrap();
        let (mut s_stream, _, _) = s_res.unwrap();
        assert_eq!(
            c_stream.handshake_suite(),
            HandshakeSuite::HybridX25519MlKem768
        );
        assert_eq!(
            s_stream.handshake_suite(),
            HandshakeSuite::HybridX25519MlKem768
        );
        assert_eq!(c_stream.get_remote_pq_static(), Some(&server_pq_pubs[0]));

        // Verify post-handshake encrypted stream data exchange.
        block_on(join(
            async {
                c_stream.write_all(b"pq-hello").await.unwrap();
                c_stream.flush().await.unwrap();
            },
            async {
                let mut buf = [0u8; 8];
                s_stream.read_exact(&mut buf).await.unwrap();
                assert_eq!(&buf, b"pq-hello");
            },
        ));

        // 3. Hybrid ML-KEM-1024 (dual local key rotation) on the same server listener.
        let (dial, listen) = MemorySocket::new_pair();
        let (c_res, s_res) = block_on(join(
            client.upgrade_outbound_with_pq(
                dial,
                server_id,
                server_x_pub,
                Some(&server_pq_pubs[1]),
                || 30u64.to_le_bytes(),
            ),
            server.upgrade_inbound(listen),
        ));
        let (c_stream, _) = c_res.unwrap();
        let (s_stream, _, _) = s_res.unwrap();
        assert_eq!(
            c_stream.handshake_suite(),
            HandshakeSuite::HybridX25519MlKem1024
        );
        assert_eq!(
            s_stream.handshake_suite(),
            HandshakeSuite::HybridX25519MlKem1024
        );
    }

    #[test]
    fn test_require_hybrid_rejects_classical_inbound_and_outbound() {
        let (client, server, server_x_pub, _server_pq_pubs, _) = build_pq_pair(
            vec![PqNoiseSuite::X25519MlKem768AesGcmSha256],
            vec![PqNoiseSuite::X25519MlKem768AesGcmSha256],
            PqHandshakePolicy::ClassicalOnly,
            PqHandshakePolicy::RequireHybrid,
        );
        let server_id = server.network_context.peer_id();

        // Classical inbound to RequireHybrid server must fail with ClassicalHandshakeRejected.
        let (dial, listen) = MemorySocket::new_pair();
        let (_c_res, s_res) = block_on(join(
            client.upgrade_outbound(dial, server_id, server_x_pub, AntiReplayTimestamps::now),
            server.upgrade_inbound(listen),
        ));
        assert!(matches!(
            s_res,
            Err(NoiseHandshakeError::ClassicalHandshakeRejected(_))
        ));

        // RequireHybrid outbound with no remote PQ key must fail with PqKeyMissing.
        let (dial, _listen) = MemorySocket::new_pair();
        let out_res = block_on(server.upgrade_outbound(
            dial,
            client.network_context.peer_id(),
            client.noise_config.public_key(),
            AntiReplayTimestamps::now,
        ));
        assert!(matches!(out_res, Err(NoiseHandshakeError::PqKeyMissing(_))));
    }

    #[test]
    fn test_no_fallthrough_on_malformed_pq_magic() {
        let (_client, server, _, _, _) = build_pq_pair(
            vec![PqNoiseSuite::X25519MlKem768AesGcmSha256],
            vec![PqNoiseSuite::X25519MlKem768AesGcmSha256],
            PqHandshakePolicy::PreferHybrid,
            PqHandshakePolicy::PreferHybrid,
        );

        // Send PQ_WIRE_MAGIC with invalid suite_id = 0xFFFF -> UnsupportedPqSuite (never falls through).
        let (mut dial, listen) = MemorySocket::new_pair();
        let mut bad_hdr = [0u8; PQ_HEADER_SIZE];
        bad_hdr[0..16].copy_from_slice(&PQ_WIRE_MAGIC);
        bad_hdr[16..18].copy_from_slice(&0xFFFFu16.to_be_bytes());
        let (_, s_res) = block_on(join(
            async move {
                dial.write_all(&bad_hdr).await.unwrap();
                dial.flush().await.unwrap();
            },
            server.upgrade_inbound(listen),
        ));
        assert!(matches!(
            s_res,
            Err(NoiseHandshakeError::UnsupportedPqSuite(0xFFFF))
        ));

        // Send PQ_WIRE_MAGIC with valid suite_id=1 but bad payload_len -> InvalidPqHeader.
        let (mut dial, listen) = MemorySocket::new_pair();
        let mut bad_len_hdr = [0u8; PQ_HEADER_SIZE];
        bad_len_hdr[0..16].copy_from_slice(&PQ_WIRE_MAGIC);
        bad_len_hdr[16..18].copy_from_slice(&1u16.to_be_bytes());
        bad_len_hdr[20..24].copy_from_slice(&999_999u32.to_be_bytes());
        let (_, s_res) = block_on(join(
            async move {
                dial.write_all(&bad_len_hdr).await.unwrap();
                dial.flush().await.unwrap();
            },
            server.upgrade_inbound(listen),
        ));
        assert!(matches!(
            s_res,
            Err(NoiseHandshakeError::InvalidPqHeader(_))
        ));
    }

    #[test]
    fn test_deferred_anti_replay_commit_on_hybrid_inbound() {
        let (client, server, server_x_pub, server_pq_pubs, _) = build_pq_pair(
            vec![PqNoiseSuite::X25519MlKem768AesGcmSha256],
            vec![PqNoiseSuite::X25519MlKem768AesGcmSha256],
            PqHandshakePolicy::RequireHybrid,
            PqHandshakePolicy::RequireHybrid,
        );
        let server_id = server.network_context.peer_id();
        let ts = 100u64.to_le_bytes();

        // First attempt: drop PendingAntiReplayCommit without committing (simulating aborted HandshakeMsg).
        let (dial, listen) = MemorySocket::new_pair();
        let (c_res, s_res) = block_on(join(
            client.upgrade_outbound_with_pq(
                dial,
                server_id,
                server_x_pub,
                Some(&server_pq_pubs[0]),
                || ts,
            ),
            server.upgrade_inbound_with_commit(listen),
        ));
        c_res.unwrap();
        let (_, _, _, pending_commit) = s_res.unwrap();
        assert!(pending_commit.is_some());
        drop(pending_commit);

        // Second attempt with the SAME timestamp must still succeed because commit was never called.
        let (dial, listen) = MemorySocket::new_pair();
        let (c_res, s_res) = block_on(join(
            client.upgrade_outbound_with_pq(
                dial,
                server_id,
                server_x_pub,
                Some(&server_pq_pubs[0]),
                || ts,
            ),
            server.upgrade_inbound_with_commit(listen),
        ));
        c_res.unwrap();
        let (_, _, _, pending_commit) = s_res.unwrap();
        pending_commit.unwrap().commit();

        // Third attempt with the SAME timestamp must now be rejected as a replay!
        let (dial, listen) = MemorySocket::new_pair();
        let (_c_res, s_res) = block_on(join(
            client.upgrade_outbound_with_pq(
                dial,
                server_id,
                server_x_pub,
                Some(&server_pq_pubs[0]),
                || ts,
            ),
            server.upgrade_inbound_with_commit(listen),
        ));
        assert!(matches!(
            s_res,
            Err(NoiseHandshakeError::ServerReplayDetected(_, 100))
        ));
    }

    #[test]
    fn test_mutual_mode_rejects_untrusted_client_pq_key() {
        let (client, server, server_x_pub, server_pq_pubs, peers_and_metadata) = build_pq_pair(
            vec![PqNoiseSuite::X25519MlKem768AesGcmSha256],
            vec![PqNoiseSuite::X25519MlKem768AesGcmSha256],
            PqHandshakePolicy::RequireHybrid,
            PqHandshakePolicy::RequireHybrid,
        );
        let client_id = client.network_context.peer_id();
        let server_id = server.network_context.peer_id();

        // Replace client's trusted PQ key with a DIFFERENT ML-KEM-768 key.
        let mut rng = StdRng::from_seed(TEST_SEED_2);
        let wrong_pq_pk =
            PqPrivateKey::generate(PqNoiseSuite::X25519MlKem768AesGcmSha256, &mut rng).public_key();
        let mut trusted = peers_and_metadata
            .get_trusted_peers(&NetworkId::Validator)
            .unwrap();
        trusted.get_mut(&client_id).unwrap().pq_keys = [wrong_pq_pk].into_iter().collect();
        peers_and_metadata
            .set_trusted_peers(&NetworkId::Validator, trusted)
            .unwrap();

        let (dial, listen) = MemorySocket::new_pair();
        let (_c_res, s_res) = block_on(join(
            client.upgrade_outbound_with_pq(
                dial,
                server_id,
                server_x_pub,
                Some(&server_pq_pubs[0]),
                AntiReplayTimestamps::now,
            ),
            server.upgrade_inbound(listen),
        ));
        assert!(matches!(
            s_res,
            Err(NoiseHandshakeError::UnauthenticatedClientPqPubkey(_))
        ));
    }

    #[test]
    fn test_legacy_wire_format_byte_exact_compatibility() {
        use crate::noise::HandshakeSuite;

        // Build a PreferHybrid node with ML-KEM-768 configured AND a raw legacy peer speaking
        // only aptos_crypto::noise::NoiseConfig directly over raw bytes (no NoiseUpgrader).
        let mut rng = StdRng::from_seed(TEST_SEED);
        let legacy_x = PrivateKey::generate(&mut rng);
        let legacy_x_pub = legacy_x.public_key();
        let legacy_id = PeerId::random();
        let legacy_noise = noise::NoiseConfig::new(legacy_x);

        let hybrid_x = PrivateKey::generate(&mut rng);
        let hybrid_x_pub = hybrid_x.public_key();
        let hybrid_pq = PqPrivateKey::generate(PqNoiseSuite::X25519MlKem768AesGcmSha256, &mut rng);
        let hybrid_id = PeerId::random();

        let network_id = NetworkId::Validator;
        let peers_and_metadata = PeersAndMetadata::new(&[network_id]);
        insert_new_trusted_peers(&peers_and_metadata, network_id, vec![
            (
                legacy_id,
                Peer::new(
                    vec![],
                    [legacy_x_pub].into_iter().collect(),
                    PeerRole::Validator,
                ),
            ),
            (
                hybrid_id,
                Peer::new_with_pq(
                    vec![],
                    [hybrid_x_pub].into_iter().collect(),
                    [hybrid_pq.public_key()].into_iter().collect(),
                    PeerRole::Validator,
                ),
            ),
        ]);

        let hybrid_node = NoiseUpgrader::new_with_pq(
            NetworkContext::new(RoleType::Validator, network_id, hybrid_id),
            hybrid_x,
            vec![hybrid_pq],
            PqHandshakePolicy::PreferHybrid,
            vec![PqNoiseSuite::X25519MlKem768AesGcmSha256],
            HandshakeAuthMode::mutual(peers_and_metadata),
        );

        // Direction 1: Raw 168-byte legacy client -> hybrid PreferHybrid listener.
        let (mut raw_client_sock, listen_sock) = MemorySocket::new_pair();
        let raw_client_task = async {
            let mut client_msg = [0u8; NoiseUpgrader::CLIENT_MESSAGE_SIZE];
            assert_eq!(client_msg.len(), 168);
            client_msg[..PeerId::LENGTH].copy_from_slice(legacy_id.as_ref());
            client_msg[PeerId::LENGTH..NoiseUpgrader::PROLOGUE_SIZE]
                .copy_from_slice(hybrid_x_pub.as_slice());
            let (prologue, noise_buf) = client_msg.split_at_mut(NoiseUpgrader::PROLOGUE_SIZE);
            let ts = 1000u64.to_le_bytes();
            let mut init_rng = StdRng::from_seed(TEST_SEED_2);
            let st = legacy_noise
                .initiate_connection(&mut init_rng, prologue, hybrid_x_pub, Some(&ts), noise_buf)
                .unwrap();
            raw_client_sock.write_all(&client_msg).await.unwrap();
            raw_client_sock.flush().await.unwrap();

            // Must receive exact 48-byte legacy Noise IK response.
            let mut server_resp = [0u8; NoiseUpgrader::SERVER_MESSAGE_SIZE];
            assert_eq!(server_resp.len(), 48);
            raw_client_sock.read_exact(&mut server_resp).await.unwrap();
            let (_pt, session) = legacy_noise.finalize_connection(st, &server_resp).unwrap();
            let mut stream = NoiseStream::new(raw_client_sock, session);
            stream.write_all(b"legacy->hybrid").await.unwrap();
            stream.flush().await.unwrap();
        };
        let hybrid_server_task = async {
            let (mut stream, peer_id, role) =
                hybrid_node.upgrade_inbound(listen_sock).await.unwrap();
            assert_eq!(peer_id, legacy_id);
            assert_eq!(role, PeerRole::Validator);
            assert_eq!(stream.handshake_suite(), HandshakeSuite::ClassicalX25519);
            let mut buf = [0u8; 14];
            stream.read_exact(&mut buf).await.unwrap();
            assert_eq!(&buf, b"legacy->hybrid");
        };
        block_on(join(raw_client_task, hybrid_server_task));

        // Direction 2: Hybrid PreferHybrid dialer -> raw legacy 168B/48B server (no PQ key for legacy peer).
        let (dial_sock, mut raw_server_sock) = MemorySocket::new_pair();
        let hybrid_dial_task = async {
            let (mut stream, role) = hybrid_node
                .upgrade_outbound(dial_sock, legacy_id, legacy_x_pub, || 2000u64.to_le_bytes())
                .await
                .unwrap();
            assert_eq!(role, PeerRole::Validator);
            assert_eq!(stream.handshake_suite(), HandshakeSuite::ClassicalX25519);
            stream.write_all(b"hybrid->legacy").await.unwrap();
            stream.flush().await.unwrap();
        };
        let raw_server_task = async {
            let mut client_msg = [0u8; NoiseUpgrader::CLIENT_MESSAGE_SIZE];
            raw_server_sock.read_exact(&mut client_msg).await.unwrap();
            assert_eq!(&client_msg[..PeerId::LENGTH], hybrid_id.as_ref());
            assert_eq!(
                &client_msg[PeerId::LENGTH..NoiseUpgrader::PROLOGUE_SIZE],
                legacy_x_pub.as_slice()
            );
            let (prologue, noise_init) = client_msg.split_at(NoiseUpgrader::PROLOGUE_SIZE);
            let (got_pk, st, payload) = legacy_noise
                .parse_client_init_message(prologue, noise_init)
                .unwrap();
            assert_eq!(got_pk, hybrid_x_pub);
            assert_eq!(payload, 2000u64.to_le_bytes());

            let mut resp_rng = StdRng::from_seed(TEST_SEED_2);
            let mut resp_msg = [0u8; NoiseUpgrader::SERVER_MESSAGE_SIZE];
            let session = legacy_noise
                .respond_to_client(&mut resp_rng, st, None, &mut resp_msg)
                .unwrap();
            raw_server_sock.write_all(&resp_msg).await.unwrap();
            raw_server_sock.flush().await.unwrap();

            let mut stream = NoiseStream::new(raw_server_sock, session);
            let mut buf = [0u8; 14];
            stream.read_exact(&mut buf).await.unwrap();
            assert_eq!(&buf, b"hybrid->legacy");
        };
        block_on(join(hybrid_dial_task, raw_server_task));
    }

    #[test]
    fn test_hybrid_wire_envelope_exact_layout() {
        for (suite, expected_c2s, expected_s2c) in [
            (
                PqNoiseSuite::X25519MlKem768AesGcmSha256,
                3656usize,
                2224usize,
            ),
            (
                PqNoiseSuite::X25519MlKem1024AesGcmSha256,
                4904usize,
                3184usize,
            ),
        ] {
            let (client, server, server_x_pub, server_pq_pubs, _) = build_pq_pair(
                vec![suite],
                vec![suite],
                PqHandshakePolicy::RequireHybrid,
                PqHandshakePolicy::RequireHybrid,
            );
            let client_id = client.network_context.peer_id();
            let server_id = server.network_context.peer_id();
            let server_pq_pub = &server_pq_pubs[0];

            // Tap raw bytes by wiring client -> proxy -> server over two MemorySocket pairs.
            let (c_sock, mut proxy_c) = MemorySocket::new_pair();
            let (mut proxy_s, s_sock) = MemorySocket::new_pair();

            let proxy_task = async {
                let mut c2s = vec![0u8; expected_c2s];
                proxy_c.read_exact(&mut c2s).await.unwrap();

                // Verify exact 64-byte hybrid wire envelope header + 32-byte initiator PeerId.
                assert_eq!(&c2s[0..16], &PQ_WIRE_MAGIC);
                assert_eq!(&c2s[16..18], &suite.as_u16().to_be_bytes());
                assert_eq!(&c2s[18..20], &[0u8; 2]);
                assert_eq!(
                    &c2s[20..24],
                    &(suite.expected_client_payload_len() as u32).to_be_bytes()
                );
                assert_eq!(&c2s[24..32], &[0u8; 8]);
                assert_eq!(
                    &c2s[32..64],
                    &compute_hybrid_key_id(suite, &server_x_pub, server_pq_pub)
                );
                assert_eq!(&c2s[64..96], client_id.as_ref());

                proxy_s.write_all(&c2s).await.unwrap();
                proxy_s.flush().await.unwrap();

                let mut s2c = vec![0u8; expected_s2c];
                proxy_s.read_exact(&mut s2c).await.unwrap();
                proxy_c.write_all(&s2c).await.unwrap();
                proxy_c.flush().await.unwrap();
            };

            let (c_res, (s_res, ())) = block_on(join(
                client.upgrade_outbound_with_pq(
                    c_sock,
                    server_id,
                    server_x_pub,
                    Some(server_pq_pub),
                    AntiReplayTimestamps::now,
                ),
                join(server.upgrade_inbound(s_sock), proxy_task),
            ));
            c_res.unwrap();
            s_res.unwrap();
        }
    }

    /// Nodes must only dial hybrid using keys that the remote peer can authenticate.
    #[test]
    fn test_outbound_pq_key_selection_requires_published_local_key() {
        let mut rng = StdRng::from_seed(TEST_SEED);
        let suite = PqNoiseSuite::X25519MlKem768AesGcmSha256;
        let network_id = NetworkId::Validator;
        let remote_peer_id = PeerId::random();
        let remote_pq = PqPrivateKey::generate(suite, &mut rng).public_key();
        let old_key = PqPrivateKey::generate(suite, &mut rng);
        let new_key = PqPrivateKey::generate(suite, &mut rng);

        let peers_and_metadata = PeersAndMetadata::new(&[network_id]);
        let remote_peer = Peer::new_with_pq(
            vec![],
            HashSet::new(),
            [remote_pq.clone()].into_iter().collect(),
            PeerRole::Validator,
        );
        peers_and_metadata
            .set_trusted_peers(&network_id, [(remote_peer_id, remote_peer)].into())
            .unwrap();
        let publish = |keys: Option<Vec<PqPublicKey>>| {
            peers_and_metadata
                .set_published_local_pq_keys(
                    &network_id,
                    keys.map(|keys| keys.into_iter().collect()),
                )
                .unwrap()
        };

        // The new key is configured first, as in the middle of a rotation
        let x25519_key = PrivateKey::generate(&mut rng);
        let create_upgrader = |policy, auth_mode| {
            NoiseUpgrader::new_with_pq(
                NetworkContext::new(RoleType::Validator, network_id, PeerId::random()),
                x25519_key.clone(),
                vec![new_key.clone(), old_key.clone()],
                policy,
                vec![suite],
                auth_mode,
            )
        };
        let mutual = || HandshakeAuthMode::mutual(peers_and_metadata.clone());
        let maybe_mutual = || HandshakeAuthMode::maybe_mutual(peers_and_metadata.clone());
        let prefer = create_upgrader(PqHandshakePolicy::PreferHybrid, mutual());
        let require = create_upgrader(PqHandshakePolicy::RequireHybrid, mutual());
        let prefer_maybe = create_upgrader(PqHandshakePolicy::PreferHybrid, maybe_mutual());
        let select = |upgrader: &NoiseUpgrader| upgrader.select_outbound_pq_key(remote_peer_id, 0);
        let local_key = |upgrader: &NoiseUpgrader| {
            upgrader
                .find_local_pq_config_for_suite(suite)
                .unwrap()
                .pq_public_key()
                .clone()
        };

        // Not in discovery: only unauthenticated networks (and RequireHybrid) can use hybrid
        assert_eq!(select(&prefer), None);
        assert_eq!(select(&require), Some(remote_pq.clone()));
        assert_eq!(select(&prefer_maybe), Some(remote_pq.clone()));

        // In discovery without any (matching) keys: responders would reject our key
        for keys in [vec![], vec![remote_pq.clone()]] {
            publish(Some(keys));
            assert_eq!(select(&prefer), None);
            assert_eq!(select(&require), Some(remote_pq.clone()));
            assert_eq!(select(&prefer_maybe), None);
        }

        // Only the old key is published: it must be used even though it's configured last
        publish(Some(vec![old_key.public_key()]));
        for upgrader in [&prefer, &require, &prefer_maybe] {
            assert_eq!(select(upgrader), Some(remote_pq.clone()));
            assert_eq!(local_key(upgrader), old_key.public_key());
        }

        // Both keys are published
        publish(Some(vec![old_key.public_key(), new_key.public_key()]));
        assert_eq!(select(&prefer), Some(remote_pq));
        assert_eq!(local_key(&prefer), new_key.public_key());
    }

    #[test]
    fn test_prefer_hybrid_never_downgrades_on_hybrid_failure() {
        // Client is PreferHybrid and has server's PQ key in trusted_peers,
        // but server is ClassicalOnly -> handshake must fail (never silently downgrade).
        let (client, server, server_x_pub, server_pq_pubs, _) = build_pq_pair(
            vec![PqNoiseSuite::X25519MlKem768AesGcmSha256],
            vec![PqNoiseSuite::X25519MlKem768AesGcmSha256],
            PqHandshakePolicy::PreferHybrid,
            PqHandshakePolicy::ClassicalOnly,
        );
        let server_id = server.network_context.peer_id();
        let (dial, listen) = MemorySocket::new_pair();
        let (c_res, s_res) = block_on(join(
            client.upgrade_outbound_with_pq(
                dial,
                server_id,
                server_x_pub,
                Some(&server_pq_pubs[0]),
                AntiReplayTimestamps::now,
            ),
            server.upgrade_inbound(listen),
        ));
        assert!(
            c_res.is_err(),
            "PreferHybrid must never fall back to classical on failure"
        );
        assert!(matches!(
            s_res,
            Err(NoiseHandshakeError::PqPolicyViolation(_))
        ));
    }

    #[test]
    fn test_maybe_mutual_hybrid_and_legacy_unknown_peer() {
        use crate::noise::HandshakeSuite;

        let mut rng = StdRng::from_seed(TEST_SEED);
        let server_x = PrivateKey::generate(&mut rng);
        let server_x_pub = server_x.public_key();
        let server_pq = PqPrivateKey::generate(PqNoiseSuite::X25519MlKem768AesGcmSha256, &mut rng);
        let server_pq_pub = server_pq.public_key();
        let server_id = aptos_types::account_address::from_identity_public_key(server_x_pub);

        let pfn_x = PrivateKey::generate(&mut rng);
        let pfn_x_pub = pfn_x.public_key();
        let pfn_pq = PqPrivateKey::generate(PqNoiseSuite::X25519MlKem768AesGcmSha256, &mut rng);
        let pfn_id = aptos_types::account_address::from_identity_public_key(pfn_x_pub);

        let network_id = NetworkId::Public;
        let server_pam = PeersAndMetadata::new(&[network_id]);
        let client_pam = PeersAndMetadata::new(&[network_id]);

        let server = NoiseUpgrader::new_with_pq(
            NetworkContext::new(RoleType::FullNode, network_id, server_id),
            server_x,
            vec![server_pq],
            PqHandshakePolicy::PreferHybrid,
            vec![PqNoiseSuite::X25519MlKem768AesGcmSha256],
            HandshakeAuthMode::maybe_mutual(server_pam),
        );
        let client = NoiseUpgrader::new_with_pq(
            NetworkContext::new(RoleType::FullNode, network_id, pfn_id),
            pfn_x,
            vec![pfn_pq],
            PqHandshakePolicy::PreferHybrid,
            vec![PqNoiseSuite::X25519MlKem768AesGcmSha256],
            HandshakeAuthMode::maybe_mutual(client_pam),
        );

        // 1. Unknown PFN connects over hybrid pqIK -> PeerId stays derived from x25519_pub.
        let (dial, listen) = MemorySocket::new_pair();
        let (c_res, s_res) = block_on(join(
            client.upgrade_outbound_with_pq(
                dial,
                server_id,
                server_x_pub,
                Some(&server_pq_pub),
                AntiReplayTimestamps::now,
            ),
            server.upgrade_inbound(listen),
        ));
        let (c_stream, _) = c_res.unwrap();
        let (s_stream, got_id, got_role) = s_res.unwrap();
        assert_eq!(got_id, pfn_id);
        assert_eq!(got_role, PeerRole::Unknown);
        assert_eq!(
            c_stream.handshake_suite(),
            HandshakeSuite::HybridX25519MlKem768
        );
        assert_eq!(
            s_stream.handshake_suite(),
            HandshakeSuite::HybridX25519MlKem768
        );

        // 2. Same unknown PFN connects over legacy Noise_IK -> same PeerId, ClassicalX25519.
        let (dial, listen) = MemorySocket::new_pair();
        let (c_res, s_res) = block_on(join(
            client.upgrade_outbound(dial, server_id, server_x_pub, AntiReplayTimestamps::now),
            server.upgrade_inbound(listen),
        ));
        let (c_stream, _) = c_res.unwrap();
        let (s_stream, got_id, got_role) = s_res.unwrap();
        assert_eq!(got_id, pfn_id);
        assert_eq!(got_role, PeerRole::Unknown);
        assert_eq!(c_stream.handshake_suite(), HandshakeSuite::ClassicalX25519);
        assert_eq!(s_stream.handshake_suite(), HandshakeSuite::ClassicalX25519);
    }
}

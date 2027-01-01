// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

use crate::{
    config::{
        identity_config::{Identity, IdentityFromStorage},
        Error, IdentityBlob,
    },
    network_id::NetworkId,
    utils,
};
use aptos_crypto::{
    ml_kem::{PqNoiseSuite, PqPrivateKey, PqPublicKey},
    x25519, Uniform,
};
use aptos_secure_storage::{CryptoStorage, KVStorage, Storage};
use aptos_short_hex_str::AsShortHexStr;
use aptos_types::{
    account_address::from_identity_public_key, network_address::NetworkAddress,
    transaction::authenticator::AuthenticationKey, PeerId,
};
use rand::{
    rngs::{OsRng, StdRng},
    Rng, SeedableRng,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    convert::TryFrom,
    fmt,
    path::PathBuf,
    string::ToString,
};

// TODO: We could possibly move these constants somewhere else, but since they are defaults for the
//   configurations of the system, we'll leave it here for now.
/// Current supported protocol negotiation handshake version. See
/// [`aptos_network::protocols::wire::v1`](../../network/protocols/wire/handshake/v1/index.html).
pub const HANDSHAKE_VERSION: u8 = 0;
pub const NETWORK_CHANNEL_SIZE: usize = 1024;
pub const PING_INTERVAL_MS: u64 = 10_000;
pub const PING_TIMEOUT_MS: u64 = 20_000;
pub const PING_FAILURES_TOLERATED: u64 = 3;
pub const CONNECTIVITY_CHECK_INTERVAL_MS: u64 = 5000;
pub const MAX_CONNECTION_DELAY_MS: u64 = 60_000; /* 1 minute */
pub const MAX_FULLNODE_OUTBOUND_CONNECTIONS: usize = 5;
pub const MAX_INBOUND_CONNECTIONS: usize = 50;
pub const MAX_MESSAGE_METADATA_SIZE: usize = 128 * 1024; /* 128 KiB: a buffer for metadata that might be added to messages by networking */
pub const MESSAGE_PADDING_SIZE: usize = 2 * 1024 * 1024; /* 2 MiB: a safety buffer to allow messages to get larger during serialization */
pub const MAX_APPLICATION_MESSAGE_SIZE: usize =
    (MAX_MESSAGE_SIZE - MAX_MESSAGE_METADATA_SIZE) - MESSAGE_PADDING_SIZE; /* The message size that applications should check against */
pub const MAX_FRAME_SIZE: usize = 4 * 1024 * 1024; /* 4 MiB large messages will be chunked into multiple frames and streamed */
pub const MAX_MESSAGE_SIZE: usize = 64 * 1024 * 1024; /* 64 MiB */
pub const CONNECTION_BACKOFF_BASE: u64 = 2;
pub const DEFAULT_PUBLIC_NETWORK_PORT: u16 = 6182;
pub const DEFAULT_VALIDATOR_NETWORK_PORT: u16 = 6180;
/// Maximum number of local post-quantum static private keys active simultaneously (rotation).
pub const MAX_LOCAL_PQ_KEYS: usize = 2;

/// Post-quantum handshake negotiation and enforcement policy.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PqHandshakePolicy {
    /// Only use legacy `Noise_IK_25519` (rollback switch).
    ClassicalOnly,
    /// Prefer hybrid `pqIK` whenever both peers have a matching PQ key; otherwise use legacy
    /// `Noise_IK_25519`. Never downgrades to classical on a hybrid handshake failure.
    #[default]
    PreferHybrid,
    /// Require hybrid `pqIK` for all inbound and outbound connections; reject classical
    /// handshakes and peers missing PQ keys. All nodes must leave this policy before governance
    /// disables `PQ_NETWORK_CONFIG`: that removes all on-chain PQ keys, and nodes using this
    /// policy can't establish any new connections without them.
    RequireHybrid,
}

fn default_pq_preferred_suites() -> Vec<PqNoiseSuite> {
    vec![
        PqNoiseSuite::X25519MlKem768AesGcmSha256,
        PqNoiseSuite::X25519MlKem1024AesGcmSha256,
    ]
}

/// Access control policy for peer connections.
/// Determines which peers are allowed or blocked from connecting.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AccessControlPolicy {
    /// Only allow connections from peers in this list. All others are blocked.
    AllowList(HashSet<PeerId>),
    /// Block connections from peers in this list. All others are allowed.
    BlockList(HashSet<PeerId>),
}

impl AccessControlPolicy {
    /// Check if a peer is allowed based on this access control policy.
    /// Returns true if the peer should be allowed, false if blocked.
    pub fn is_peer_allowed(&self, peer_id: &PeerId) -> bool {
        match self {
            AccessControlPolicy::AllowList(allowed_peers) => allowed_peers.contains(peer_id),
            AccessControlPolicy::BlockList(blocked_peers) => !blocked_peers.contains(peer_id),
        }
    }
}

/// Rate limiting configuration for inbound network traffic
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct RateLimitConfig {
    /// Max inbound bytes/sec per peer. None = unlimited.
    pub inbound_bytes_per_second: Option<u64>,
    /// Max inbound messages/sec per peer. None = unlimited.
    pub inbound_messages_per_second: Option<u64>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct NetworkConfig {
    /// Maximum backoff delay for connecting outbound to peers
    pub max_connection_delay_ms: u64,
    /// Base for outbound connection backoff
    pub connection_backoff_base: u64,
    /// Rate to check connectivity to connected peers
    pub connectivity_check_interval_ms: u64,
    /// Size of all network channels
    pub network_channel_size: usize,
    /// Choose a protocol to discover and dial out to other peers on this network.
    /// `DiscoveryMethod::None` disables discovery and dialing out (unless you have
    /// seed peers configured).
    pub discovery_method: DiscoveryMethod,
    /// Same as `discovery_method` but allows for multiple
    pub discovery_methods: Vec<DiscoveryMethod>,
    /// Identity of this network
    pub identity: Identity,
    // TODO: Add support for multiple listen/advertised addresses in config.
    /// The address that this node is listening on for new connections.
    pub listen_address: NetworkAddress,
    /// Select this to enforce that both peers should authenticate each other, otherwise
    /// authentication only occurs for outgoing connections.
    pub mutual_authentication: bool,
    /// ID of the network to differentiate between networks
    pub network_id: NetworkId,
    /// Number of threads to run for networking
    pub runtime_threads: Option<usize>,
    /// Overrides for the size of the inbound and outbound buffers for each peer.
    /// NOTE: The defaults are None, so socket options are not called. Change to Some values with
    /// caution. Experiments have shown that relying on Linux's default tcp auto-tuning can perform
    /// better than setting these. In particular, for larger values to take effect, the
    /// `net.core.rmem_max` and `net.core.wmem_max` sysctl values may need to be increased. On a
    /// vanilla GCP machine, these are set to 212992. Without increasing the sysctl values and
    /// setting a value will constrain the buffer size to the sysctl value. (In contrast, default
    /// auto-tuning can increase beyond these values.)
    pub inbound_rx_buffer_size_bytes: Option<u32>,
    pub inbound_tx_buffer_size_bytes: Option<u32>,
    pub outbound_rx_buffer_size_bytes: Option<u32>,
    pub outbound_tx_buffer_size_bytes: Option<u32>,
    /// Addresses of initial peers to connect to. In a mutual_authentication network,
    /// we will extract the public keys from these addresses to set our initial
    /// trusted peers set.  TODO: Replace usage in configs with `seeds` this is for backwards compatibility
    pub seed_addrs: HashMap<PeerId, Vec<NetworkAddress>>,
    /// The initial peers to connect to prior to onchain discovery
    pub seeds: PeerSet,
    /// The maximum size of an inbound or outbound request frame
    pub max_frame_size: usize,
    /// Enables proxy protocol on incoming connections to get original source addresses
    pub enable_proxy_protocol: bool,
    /// Interval to send healthcheck pings to peers
    pub ping_interval_ms: u64,
    /// Timeout until a healthcheck ping is rejected
    pub ping_timeout_ms: u64,
    /// Number of failed healthcheck pings until a peer is marked unhealthy
    pub ping_failures_tolerated: u64,
    /// Whether to disconnect from peers on health check failures
    pub disconnect_on_health_check_failure: bool,
    /// Maximum number of outbound connections, limited by ConnectivityManager
    pub max_outbound_connections: usize,
    /// Maximum number of outbound connections, limited by PeerManager
    pub max_inbound_connections: usize,
    /// The maximum size of an inbound or outbound message (it may be divided into multiple frame)
    pub max_message_size: usize,
    /// The maximum number of parallel message deserialization tasks that can run (per application)
    pub max_parallel_deserialization_tasks: Option<usize>,
    /// Whether or not to enable latency aware peer dialing
    pub enable_latency_aware_dialing: bool,
    /// Access control policy for peer connections. If not specified, all
    /// peers are allowed. Otherwise, the specified policy is enforced.
    pub access_control_policy: Option<AccessControlPolicy>,
    /// Priority inbound peers that can bypass connection limits
    pub priority_inbound_peers: Vec<PeerId>,
    /// Rate limiting configuration for inbound network traffic (per peer).
    /// If None, inbound rate limiting is disabled.
    pub inbound_rate_limit_config: Option<RateLimitConfig>,
    /// The minimum number of dial attempts before a peer is put into backoff mode
    pub num_dials_before_backoff: usize,
    /// The maximum number of addresses to ping in parallel per peer (for latency aware dialing)
    pub max_parallel_peer_latency_pings: usize,
    /// Post-quantum handshake policy (`classical_only`, `prefer_hybrid`, `require_hybrid`).
    #[serde(default)]
    pub pq_handshake_policy: PqHandshakePolicy,
    /// Ordered preference list of enabled post-quantum cipher suites.
    #[serde(default = "default_pq_preferred_suites")]
    pub pq_preferred_suites: Vec<PqNoiseSuite>,
}

impl Default for NetworkConfig {
    fn default() -> Self {
        NetworkConfig::network_with_id(NetworkId::default())
    }
}

impl NetworkConfig {
    pub fn network_with_id(network_id: NetworkId) -> NetworkConfig {
        let mutual_authentication = network_id.is_validator_network();
        let listen_address = format!("/ip4/0.0.0.0/tcp/{}", DEFAULT_VALIDATOR_NETWORK_PORT)
            .parse()
            .unwrap();

        let mut config = Self {
            discovery_method: DiscoveryMethod::None,
            discovery_methods: Vec::new(),
            identity: Identity::None,
            listen_address,
            mutual_authentication,
            network_id,
            runtime_threads: None,
            seed_addrs: HashMap::new(),
            seeds: PeerSet::default(),
            max_frame_size: MAX_FRAME_SIZE,
            enable_proxy_protocol: false,
            max_connection_delay_ms: MAX_CONNECTION_DELAY_MS,
            connectivity_check_interval_ms: CONNECTIVITY_CHECK_INTERVAL_MS,
            network_channel_size: NETWORK_CHANNEL_SIZE,
            connection_backoff_base: CONNECTION_BACKOFF_BASE,
            ping_interval_ms: PING_INTERVAL_MS,
            ping_timeout_ms: PING_TIMEOUT_MS,
            ping_failures_tolerated: PING_FAILURES_TOLERATED,
            disconnect_on_health_check_failure: false, // Disabled by default
            max_outbound_connections: MAX_FULLNODE_OUTBOUND_CONNECTIONS,
            max_inbound_connections: MAX_INBOUND_CONNECTIONS,
            max_message_size: MAX_MESSAGE_SIZE,
            inbound_rx_buffer_size_bytes: None,
            inbound_tx_buffer_size_bytes: None,
            outbound_rx_buffer_size_bytes: None,
            outbound_tx_buffer_size_bytes: None,
            max_parallel_deserialization_tasks: None,
            enable_latency_aware_dialing: true,
            access_control_policy: None,
            priority_inbound_peers: Vec::new(),
            inbound_rate_limit_config: None,
            num_dials_before_backoff: 2, // Attempt at least 2 dials before backing off
            max_parallel_peer_latency_pings: 3, // Ping up to 3 addresses in parallel
            pq_handshake_policy: PqHandshakePolicy::default(),
            pq_preferred_suites: default_pq_preferred_suites(),
        };

        // Configure the number of parallel deserialization tasks
        config.configure_num_deserialization_tasks();

        // Prepare the identity based on the identity format
        config.prepare_identity();

        config
    }

    /// Configures the number of parallel deserialization tasks
    /// based on the number of CPU cores of the machine. This is
    /// only done if the config does not specify a value.
    fn configure_num_deserialization_tasks(&mut self) {
        if self.max_parallel_deserialization_tasks.is_none() {
            self.max_parallel_deserialization_tasks = Some(num_cpus::get());
        }
    }

    pub fn identity_key(&self) -> x25519::PrivateKey {
        let key = match &self.identity {
            Identity::FromConfig(config) => Some(config.key.private_key()),
            Identity::FromStorage(config) => {
                let storage: Storage = (&config.backend).into();
                let key = storage
                    .export_private_key(&config.key_name)
                    .expect("Unable to read key");
                let key = x25519::PrivateKey::from_ed25519_private_bytes(&key.to_bytes())
                    .expect("Unable to convert key");
                Some(key)
            },
            Identity::FromFile(config) => {
                let identity_blob: IdentityBlob = IdentityBlob::from_file(&config.path).unwrap();
                Some(identity_blob.network_private_key)
            },
            Identity::None => None,
        };
        key.expect("identity key should be present")
    }

    /// Return all locally configured post-quantum ML-KEM static private keys (empty if not yet configured).
    pub fn pq_identity_keys(&self) -> Vec<PqPrivateKey> {
        match &self.identity {
            Identity::FromConfig(config) => {
                config.pq_keys.iter().map(|k| k.private_key()).collect()
            },
            Identity::FromStorage(config) => {
                if config.pq_key_names.is_empty() {
                    return Vec::new();
                }
                let storage: Storage = (&config.backend).into();
                config
                    .pq_key_names
                    .iter()
                    .map(|name| {
                        storage
                            .get::<PqPrivateKey>(name)
                            .expect("Unable to read PQ network private key from storage")
                            .value
                    })
                    .collect()
            },
            Identity::FromFile(config) => {
                let identity_blob: IdentityBlob = IdentityBlob::from_file(&config.path).unwrap();
                identity_blob.pq_network_private_keys.unwrap_or_default()
            },
            Identity::None => Vec::new(),
        }
    }

    /// Best-effort read of locally configured PQ keys without panicking if an external
    /// file/storage backend is unavailable during offline config sanitization.
    fn try_pq_identity_keys(&self) -> Option<Vec<PqPrivateKey>> {
        match &self.identity {
            Identity::FromConfig(config) => {
                Some(config.pq_keys.iter().map(|k| k.private_key()).collect())
            },
            Identity::FromStorage(config) => {
                if config.pq_key_names.is_empty() {
                    return Some(Vec::new());
                }
                let storage: Storage = (&config.backend).into();
                config
                    .pq_key_names
                    .iter()
                    .map(|name| storage.get::<PqPrivateKey>(name).ok().map(|r| r.value))
                    .collect()
            },
            Identity::FromFile(config) => IdentityBlob::from_file(&config.path)
                .ok()
                .map(|blob| blob.pq_network_private_keys.unwrap_or_default()),
            Identity::None => Some(Vec::new()),
        }
    }

    /// Validate post-quantum networking configuration bounds.
    pub fn verify_pq_config(&self) -> Result<(), Error> {
        if self.pq_handshake_policy == PqHandshakePolicy::RequireHybrid
            && self.pq_preferred_suites.is_empty()
        {
            return Err(Error::InvariantViolation(
                "pq_handshake_policy=require_hybrid requires non-empty pq_preferred_suites"
                    .to_string(),
            ));
        }
        if let Some(pq_keys) = self.try_pq_identity_keys() {
            if pq_keys.len() > MAX_LOCAL_PQ_KEYS {
                return Err(Error::InvariantViolation(format!(
                    "Too many local PQ network private keys configured: {} (max {})",
                    pq_keys.len(),
                    MAX_LOCAL_PQ_KEYS
                )));
            }
            if self.pq_handshake_policy == PqHandshakePolicy::RequireHybrid && pq_keys.is_empty() {
                return Err(Error::InvariantViolation(
                    "pq_handshake_policy=require_hybrid requires at least one local PQ private key"
                        .to_string(),
                ));
            }
            if self.pq_handshake_policy == PqHandshakePolicy::RequireHybrid
                && !pq_keys
                    .iter()
                    .any(|key| self.pq_preferred_suites.contains(&key.suite()))
            {
                return Err(Error::InvariantViolation(
                    "pq_handshake_policy=require_hybrid requires a local PQ private key for one of the pq_preferred_suites"
                        .to_string(),
                ));
            }
        }
        Ok(())
    }

    pub fn identity_from_storage(&self) -> IdentityFromStorage {
        if let Identity::FromStorage(identity) = self.identity.clone() {
            identity
        } else {
            panic!("Invalid identity found, expected a storage identity.");
        }
    }

    pub fn discovery_methods(&self) -> Vec<&DiscoveryMethod> {
        // TODO: This is a backwards compatibility feature.  Deprecate discovery_method
        if self.discovery_method != DiscoveryMethod::None && !self.discovery_methods.is_empty() {
            panic!("Can't specify discovery_method and discovery_methods")
        } else if self.discovery_method != DiscoveryMethod::None {
            vec![&self.discovery_method]
        } else {
            self.discovery_methods
                .iter()
                .filter(|method| &&DiscoveryMethod::None != method)
                .collect()
        }
    }

    pub fn set_listen_address_and_prepare_identity(&mut self) -> Result<(), Error> {
        // Set the listen address to the local IP if it is not specified
        if self.listen_address.to_string().is_empty() {
            self.listen_address = utils::get_local_ip().ok_or_else(|| {
                Error::InvariantViolation("Failed to get the Local IP".to_string())
            })?;
        }

        // Prepare the identity
        self.prepare_identity();

        Ok(())
    }

    pub fn peer_id(&self) -> PeerId {
        match &self.identity {
            Identity::FromConfig(config) => Some(config.peer_id),
            Identity::FromStorage(config) => {
                let storage: Storage = (&config.backend).into();
                let peer_id = storage
                    .get::<PeerId>(&config.peer_id_name)
                    .expect("Unable to read peer id")
                    .value;
                Some(peer_id)
            },
            Identity::FromFile(config) => {
                let identity_blob: IdentityBlob = IdentityBlob::from_file(&config.path).unwrap();

                // If account is not specified, generate peer id from public key
                if let Some(address) = identity_blob.account_address {
                    Some(address)
                } else {
                    Some(from_identity_public_key(
                        identity_blob.network_private_key.public_key(),
                    ))
                }
            },
            Identity::None => None,
        }
        .expect("peer id should be present")
    }

    fn prepare_identity(&mut self) {
        match &mut self.identity {
            Identity::FromStorage(_) => (),
            Identity::None => {
                let mut rng = StdRng::from_seed(OsRng.r#gen());
                let key = x25519::PrivateKey::generate(&mut rng);
                let peer_id = from_identity_public_key(key.public_key());
                self.identity = Identity::from_config_auto_generated(key, peer_id);
            },
            Identity::FromConfig(config) => {
                if config.peer_id == PeerId::ZERO {
                    config.peer_id = from_identity_public_key(config.key.public_key());
                }
            },
            Identity::FromFile(_) => (),
        };
    }

    pub fn random(&mut self, rng: &mut StdRng) {
        self.random_with_peer_id(rng, None);
    }

    pub fn random_with_peer_id(&mut self, rng: &mut StdRng, peer_id: Option<PeerId>) {
        let identity_key = x25519::PrivateKey::generate(rng);
        let peer_id = if let Some(peer_id) = peer_id {
            peer_id
        } else {
            AuthenticationKey::try_from(identity_key.public_key().as_slice())
                .unwrap()
                .account_address()
        };
        self.identity = Identity::from_config(identity_key, peer_id);
    }

    fn verify_address(peer_id: &PeerId, addr: &NetworkAddress) -> Result<(), Error> {
        if !addr.is_aptosnet_addr() {
            return Err(Error::InvariantViolation(format!(
                "Unexpected seed peer address format: peer_id: {}, addr: '{}'",
                peer_id.short_str(),
                addr,
            )));
        }

        Ok(())
    }

    // Verifies both the `seed_addrs` and `seeds` before they're merged
    pub fn verify_seeds(&self) -> Result<(), Error> {
        for (peer_id, addrs) in self.seed_addrs.iter() {
            for addr in addrs {
                Self::verify_address(peer_id, addr)?;
            }
        }

        for (peer_id, seed) in self.seeds.iter() {
            for addr in seed.addresses.iter() {
                Self::verify_address(peer_id, addr)?;
            }

            // Require there to be a pubkey somewhere, either in the address (assumed by `is_aptosnet_addr`)
            if seed.keys.is_empty() && seed.addresses.is_empty() {
                return Err(Error::InvariantViolation(format!(
                    "Seed peer {} has no pubkeys",
                    peer_id.short_str(),
                )));
            }
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DiscoveryMethod {
    Onchain,
    File(FileDiscovery),
    Rest(RestDiscovery),
    None,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub struct FileDiscovery {
    pub path: PathBuf,
    pub interval_secs: u64,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub struct RestDiscovery {
    pub url: url::Url,
    pub interval_secs: u64,
}

pub type PeerSet = HashMap<PeerId, Peer>;

// TODO: Combine with RoleType?
/// Represents the Role that a peer plays in the network ecosystem rather than the type of node.
/// Determines how nodes are connected to other nodes, and how discovery views them.
///
/// Rules for upstream nodes via Peer Role:
///
/// Validator -> Always upstream if not Validator else P2P
/// PreferredUpstream -> Always upstream, overriding any other discovery
/// ValidatorFullNode -> Always upstream for incoming connections (including other ValidatorFullNodes)
/// Upstream -> Upstream, if no ValidatorFullNode or PreferredUpstream.  Useful for initial seed discovery
/// Downstream -> Downstream, defining a controlled downstream that I always want to connect
/// Known -> A known peer, but it has no particular role assigned to it
/// Unknown -> Undiscovered peer, likely due to a non-mutually authenticated connection always downstream
#[derive(Clone, Copy, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
pub enum PeerRole {
    Validator = 0,
    PreferredUpstream,
    Upstream,
    ValidatorFullNode,
    Downstream,
    Known,
    Unknown,
}

impl PeerRole {
    pub fn is_validator(self) -> bool {
        self == PeerRole::Validator
    }

    pub fn is_vfn(self) -> bool {
        self == PeerRole::ValidatorFullNode
    }

    pub fn as_str(self) -> &'static str {
        match self {
            PeerRole::Validator => "validator",
            PeerRole::PreferredUpstream => "preferred_upstream_peer",
            PeerRole::Upstream => "upstream_peer",
            PeerRole::ValidatorFullNode => "validator_fullnode",
            PeerRole::Downstream => "downstream_peer",
            PeerRole::Known => "known_peer",
            PeerRole::Unknown => "unknown_peer",
        }
    }
}

impl Default for PeerRole {
    /// Default to least trusted
    fn default() -> Self {
        PeerRole::Unknown
    }
}

impl fmt::Debug for PeerRole {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "{}", self)
    }
}

impl fmt::Display for PeerRole {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "{}", self.as_str())
    }
}

/// Represents a single seed configuration for a seed peer
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(default)]
pub struct Peer {
    pub addresses: Vec<NetworkAddress>,
    pub keys: HashSet<x25519::PublicKey>,
    #[serde(default, skip_serializing_if = "HashSet::is_empty")]
    pub pq_keys: HashSet<PqPublicKey>,
    pub role: PeerRole,
}

impl Peer {
    /// Combines `Vec<NetworkAddress>` keys with the `HashSet` given
    pub fn new(
        addresses: Vec<NetworkAddress>,
        mut keys: HashSet<x25519::PublicKey>,
        role: PeerRole,
    ) -> Peer {
        let addr_keys = addresses
            .iter()
            .filter_map(NetworkAddress::find_noise_proto);
        keys.extend(addr_keys);
        Peer {
            addresses,
            keys,
            pq_keys: HashSet::new(),
            role,
        }
    }

    /// Combines `Vec<NetworkAddress>`, classical X25519 keys, and post-quantum ML-KEM public keys.
    pub fn new_with_pq(
        addresses: Vec<NetworkAddress>,
        mut keys: HashSet<x25519::PublicKey>,
        pq_keys: HashSet<PqPublicKey>,
        role: PeerRole,
    ) -> Peer {
        let addr_keys = addresses
            .iter()
            .filter_map(NetworkAddress::find_noise_proto);
        keys.extend(addr_keys);
        Peer {
            addresses,
            keys,
            pq_keys,
            role,
        }
    }

    /// Combines two `Peer`.  Note: Does not merge duplicate addresses
    /// TODO: Instead of rejecting, maybe pick one of the roles?
    pub fn extend(&mut self, other: Peer) -> Result<(), Error> {
        if self.role == other.role {
            return Err(Error::InvariantViolation(format!(
                "Roles don't match self {:?} vs other {:?}",
                self.role, other.role
            )));
        }
        self.addresses.extend(other.addresses);
        self.keys.extend(other.keys);
        self.pq_keys.extend(other.pq_keys);
        Ok(())
    }

    pub fn from_addrs(role: PeerRole, addresses: Vec<NetworkAddress>) -> Peer {
        let keys: HashSet<x25519::PublicKey> = addresses
            .iter()
            .filter_map(NetworkAddress::find_noise_proto)
            .collect();
        Peer::new(addresses, keys, role)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use maplit::hashset;

    #[test]
    fn test_num_parallel_deserialization_tasks() {
        // Create a default network config and verify the number of deserialization tasks
        let network_config = NetworkConfig::default();
        assert_eq!(
            network_config.max_parallel_deserialization_tasks,
            Some(num_cpus::get())
        );

        // Create a network config with the number of deserialization tasks set to 1
        let mut network_config = NetworkConfig {
            max_parallel_deserialization_tasks: Some(1),
            ..NetworkConfig::default()
        };

        // Configure the number of deserialization tasks and verify that it is not overridden
        network_config.configure_num_deserialization_tasks();
        assert_eq!(network_config.max_parallel_deserialization_tasks, Some(1));
    }

    #[test]
    fn test_access_control_policy_default() {
        // Default config should have no access control policy
        let network_config = NetworkConfig::default();
        assert!(network_config.access_control_policy.is_none());
    }

    #[test]
    fn test_access_control_policy_allow_list_serialization() {
        // Create peer IDs for testing
        let peer_1 = PeerId::random();
        let peer_2 = PeerId::random();

        // Create an access control policy with an allow list
        let access_control_policy_yaml = format!(
            r#"
            allow_list:
              - "{}"
              - "{}"
            "#,
            peer_1, peer_2
        );
        let access_control_policy: AccessControlPolicy =
            serde_yaml::from_str(&access_control_policy_yaml).unwrap();

        // Verify the access control policy is correctly parsed
        match access_control_policy {
            AccessControlPolicy::AllowList(peers) => {
                assert_eq!(peers.len(), 2);
                assert!(peers.contains(&peer_1));
                assert!(peers.contains(&peer_2));
            },
            _ => panic!("Expected allow list policy!"),
        }
    }

    #[test]
    fn test_access_control_policy_block_list_serialization() {
        // Create peer IDs for testing
        let peer_1 = PeerId::random();
        let peer_2 = PeerId::random();
        let peer_3 = PeerId::random();

        // Create an access control policy with a block list
        let access_control_policy_yaml = format!(
            r#"
            block_list:
              - "{}"
              - "{}"
              - "{}"
            "#,
            peer_1, peer_2, peer_3
        );
        let access_control_policy: AccessControlPolicy =
            serde_yaml::from_str(&access_control_policy_yaml).unwrap();

        // Verify the access control policy is correctly parsed
        match access_control_policy {
            AccessControlPolicy::BlockList(peers) => {
                assert_eq!(peers.len(), 3);
                assert!(peers.contains(&peer_1));
                assert!(peers.contains(&peer_2));
                assert!(peers.contains(&peer_3));
            },
            _ => panic!("Expected block list policy!"),
        }
    }

    #[test]
    fn test_access_control_policy_allow_list() {
        // Create an access control policy with an allow list
        let peer_1 = PeerId::random();
        let peer_2 = PeerId::random();
        let peer_3 = PeerId::random();
        let allow_list = hashset! {peer_1, peer_2};
        let access_control_policy = AccessControlPolicy::AllowList(allow_list);

        // Peers in the allow list should be allowed
        assert!(access_control_policy.is_peer_allowed(&peer_1));
        assert!(access_control_policy.is_peer_allowed(&peer_2));

        // Peer not in the allow list should be blocked
        assert!(!access_control_policy.is_peer_allowed(&peer_3));
    }

    #[test]
    fn test_access_control_policy_block_list() {
        // Create an access control policy with a block list
        let peer_1 = PeerId::random();
        let peer_2 = PeerId::random();
        let peer_3 = PeerId::random();
        let block_list = hashset! {peer_3};
        let access_control_policy = AccessControlPolicy::BlockList(block_list);

        // Peers not in the block list should be allowed
        assert!(access_control_policy.is_peer_allowed(&peer_1));
        assert!(access_control_policy.is_peer_allowed(&peer_2));

        // Peer in the block list should be blocked
        assert!(!access_control_policy.is_peer_allowed(&peer_3));
    }

    #[test]
    fn test_discovery_methods_singular_field() {
        // When only `discovery_method` is set (backwards compat), it should be returned
        let config = NetworkConfig {
            discovery_method: DiscoveryMethod::Onchain,
            discovery_methods: Vec::new(),
            ..NetworkConfig::default()
        };
        let methods = config.discovery_methods();
        assert_eq!(methods.len(), 1);
        assert_eq!(methods[0], &DiscoveryMethod::Onchain);
    }

    #[test]
    fn test_discovery_methods_plural_field() {
        // When `discovery_methods` is set (modern path), they are returned with None filtered out
        let config = NetworkConfig {
            discovery_method: DiscoveryMethod::None,
            discovery_methods: vec![
                DiscoveryMethod::Onchain,
                DiscoveryMethod::None,
                DiscoveryMethod::File(FileDiscovery {
                    path: PathBuf::from("/tmp/test"),
                    interval_secs: 1,
                }),
            ],
            ..NetworkConfig::default()
        };
        let methods = config.discovery_methods();
        assert_eq!(methods.len(), 2);
        assert_eq!(methods[0], &DiscoveryMethod::Onchain);
        assert!(matches!(methods[1], &DiscoveryMethod::File(_)));
    }

    #[test]
    #[should_panic(expected = "Can't specify discovery_method and discovery_methods")]
    fn test_discovery_methods_both_fields_panics() {
        // Setting both singular and plural should panic
        let config = NetworkConfig {
            discovery_method: DiscoveryMethod::Onchain,
            discovery_methods: vec![DiscoveryMethod::Onchain],
            ..NetworkConfig::default()
        };
        let _ = config.discovery_methods();
    }

    #[test]
    fn test_discovery_methods_all_none_returns_empty() {
        // When both fields are effectively None, returns empty
        let config = NetworkConfig {
            discovery_method: DiscoveryMethod::None,
            discovery_methods: vec![DiscoveryMethod::None, DiscoveryMethod::None],
            ..NetworkConfig::default()
        };
        let methods = config.discovery_methods();
        assert!(methods.is_empty());
    }

    #[test]
    fn test_max_inbound_connections_default() {
        let config = NetworkConfig::default();
        assert_eq!(config.max_inbound_connections, MAX_INBOUND_CONNECTIONS);
    }

    #[test]
    fn test_max_inbound_connections_zero() {
        // A config with max_inbound_connections=0 should be constructible
        // (used by smoke test_connection_limiting to reject all unknown inbound)
        let config = NetworkConfig {
            max_inbound_connections: 0,
            ..NetworkConfig::default()
        };
        assert_eq!(config.max_inbound_connections, 0);
    }

    #[test]
    fn test_rest_discovery_serialization() {
        // Verify RestDiscovery round-trips through YAML
        let rest_discovery = RestDiscovery {
            url: "http://localhost:8080".parse().unwrap(),
            interval_secs: 5,
        };
        let yaml = serde_yaml::to_string(&rest_discovery).unwrap();
        let deserialized: RestDiscovery = serde_yaml::from_str(&yaml).unwrap();
        assert_eq!(rest_discovery, deserialized);
    }

    #[test]
    fn test_file_discovery_serialization() {
        // Verify FileDiscovery round-trips through YAML
        let file_discovery = FileDiscovery {
            path: PathBuf::from("/tmp/peers.yaml"),
            interval_secs: 1,
        };
        let yaml = serde_yaml::to_string(&file_discovery).unwrap();
        let deserialized: FileDiscovery = serde_yaml::from_str(&yaml).unwrap();
        assert_eq!(file_discovery, deserialized);
    }

    #[test]
    fn test_pq_config_legacy_yaml_backwards_compat() {
        // Legacy NetworkConfig / Peer / IdentityBlob YAML without any PQ fields must deserialize cleanly.
        let legacy_net_yaml = "network_id: public\n";
        let net: NetworkConfig = serde_yaml::from_str(legacy_net_yaml).unwrap();
        assert_eq!(net.pq_handshake_policy, PqHandshakePolicy::PreferHybrid);
        assert_eq!(net.pq_preferred_suites, vec![
            PqNoiseSuite::X25519MlKem768AesGcmSha256,
            PqNoiseSuite::X25519MlKem1024AesGcmSha256,
        ]);
        assert!(net.pq_identity_keys().is_empty());

        let legacy_peer_yaml = "role: Validator\n";
        let peer: Peer = serde_yaml::from_str(legacy_peer_yaml).unwrap();
        assert!(peer.pq_keys.is_empty());

        let mut rng = StdRng::from_seed([7u8; 32]);
        let x_sk = x25519::PrivateKey::generate(&mut rng);
        let legacy_blob = IdentityBlob {
            account_address: None,
            account_private_key: None,
            consensus_private_key: None,
            network_private_key: x_sk.clone(),
            pq_network_private_keys: None,
        };
        let blob_yaml = serde_yaml::to_string(&legacy_blob).unwrap();
        assert!(!blob_yaml.contains("pq_network_private_keys"));
        let decoded_blob: IdentityBlob = serde_yaml::from_str(&blob_yaml).unwrap();
        assert!(decoded_blob.pq_network_private_keys.is_none());
    }

    #[test]
    fn test_pq_config_roundtrip_and_bounds() {
        let mut rng = StdRng::from_seed([8u8; 32]);
        let x_sk = x25519::PrivateKey::generate(&mut rng);
        let pq_sk_1 = PqPrivateKey::generate(PqNoiseSuite::X25519MlKem768AesGcmSha256, &mut rng);
        let pq_sk_2 = PqPrivateKey::generate(PqNoiseSuite::X25519MlKem1024AesGcmSha256, &mut rng);
        let pq_pk_1 = pq_sk_1.public_key();

        let peer = Peer::new_with_pq(
            vec![],
            HashSet::new(),
            hashset! {pq_pk_1.clone()},
            PeerRole::Validator,
        );
        let peer_yaml = serde_yaml::to_string(&peer).unwrap();
        let peer_decoded: Peer = serde_yaml::from_str(&peer_yaml).unwrap();
        assert_eq!(peer, peer_decoded);

        let mut net = NetworkConfig {
            pq_handshake_policy: PqHandshakePolicy::RequireHybrid,
            ..NetworkConfig::default()
        };
        // RequireHybrid without local PQ keys must fail verify_pq_config.
        assert!(net.verify_pq_config().is_err());

        net.identity = Identity::from_config_with_pq(
            x_sk.clone(),
            vec![pq_sk_1.clone(), pq_sk_2.clone()],
            PeerId::random(),
        );
        assert!(net.verify_pq_config().is_ok());

        // RequireHybrid without a local key for any preferred suite must fail verify_pq_config.
        let mut mismatched = net.clone();
        mismatched.identity =
            Identity::from_config_with_pq(x_sk.clone(), vec![pq_sk_1.clone()], PeerId::random());
        mismatched.pq_preferred_suites = vec![PqNoiseSuite::X25519MlKem1024AesGcmSha256];
        assert!(mismatched.verify_pq_config().is_err());
        assert_eq!(net.pq_identity_keys().len(), 2);

        // Round-trip NetworkConfig YAML with PQ fields.
        let net_yaml = serde_yaml::to_string(&net).unwrap();
        let net_decoded: NetworkConfig = serde_yaml::from_str(&net_yaml).unwrap();
        assert_eq!(
            net_decoded.pq_handshake_policy,
            PqHandshakePolicy::RequireHybrid
        );
        assert_eq!(net_decoded.pq_identity_keys(), vec![
            pq_sk_1.clone(),
            pq_sk_2.clone()
        ]);

        // More than MAX_LOCAL_PQ_KEYS (2) must fail verify_pq_config.
        let pq_sk_3 = PqPrivateKey::generate(PqNoiseSuite::X25519MlKem768AesGcmSha256, &mut rng);
        net.identity =
            Identity::from_config_with_pq(x_sk, vec![pq_sk_1, pq_sk_2, pq_sk_3], PeerId::random());
        assert!(net.verify_pq_config().is_err());
    }
}

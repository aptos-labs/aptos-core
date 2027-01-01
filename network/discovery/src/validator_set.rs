// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

use crate::{
    counters::{
        DISCOVERY_COUNTS, EVENT_PROCESSING_LOOP_BUSY_DURATION_S, NETWORK_KEY_MISMATCH,
        NETWORK_PQ_KEY_MISMATCH,
    },
    DiscoveryError,
};
use aptos_config::{
    config::{BaseConfig, NodeType, Peer, PeerRole, PeerSet, DEFAULT_PUBLIC_NETWORK_PORT},
    network_id::NetworkContext,
};
use aptos_crypto::{ml_kem::PqPublicKey, x25519};
use aptos_event_notifications::ReconfigNotificationListener;
use aptos_logger::prelude::*;
use aptos_network::{counters::inc_by_with_context, logging::NetworkSchema};
use aptos_short_hex_str::AsShortHexStr;
use aptos_types::{
    account_address::AccountAddress,
    network_address::{NetworkAddress, Protocol},
    on_chain_config::{
        FeatureFlag, Features, OnChainConfigDeserializationError, OnChainConfigPayload,
        OnChainConfigProvider, OnChainPqNetworkPublicKey, ValidatorPqNetworkSet, ValidatorSet,
    },
};
use futures::Stream;
use std::{
    collections::{HashMap, HashSet},
    pin::Pin,
    task::{Context, Poll},
};

pub struct ValidatorSetStream<P: OnChainConfigProvider> {
    pub(crate) network_context: NetworkContext,
    expected_pubkey: x25519::PublicKey,
    expected_pq_pubkeys: Vec<PqPublicKey>,
    reconfig_events: ReconfigNotificationListener<P>,
    node_type: NodeType,
    base_config: BaseConfig,
}

impl<P: OnChainConfigProvider> ValidatorSetStream<P> {
    pub(crate) fn new_with_pq(
        network_context: NetworkContext,
        expected_pubkey: x25519::PublicKey,
        expected_pq_pubkeys: Vec<PqPublicKey>,
        reconfig_events: ReconfigNotificationListener<P>,
        node_type: NodeType,
        base_config: BaseConfig,
    ) -> Self {
        Self {
            network_context,
            expected_pubkey,
            expected_pq_pubkeys,
            reconfig_events,
            node_type,
            base_config,
        }
    }

    fn find_key_mismatches(&self, onchain_keys: Option<&HashSet<x25519::PublicKey>>) {
        let mismatch = onchain_keys.map_or(0, |pubkeys| {
            if !pubkeys.contains(&self.expected_pubkey) {
                error!(
                    NetworkSchema::new(&self.network_context),
                    "Onchain pubkey {:?} differs from local pubkey {}",
                    pubkeys,
                    self.expected_pubkey
                );
                1
            } else {
                0
            }
        });

        NETWORK_KEY_MISMATCH
            .with_label_values(&[
                self.network_context.role().as_str(),
                self.network_context.network_id().as_str(),
                self.network_context.peer_id().short_str().as_str(),
            ])
            .set(mismatch);
    }

    fn find_pq_key_mismatches(&self, onchain_pq_keys: Option<&HashSet<PqPublicKey>>) {
        let mismatch = match onchain_pq_keys {
            Some(pubkeys) if !pubkeys.is_empty() => {
                if self
                    .expected_pq_pubkeys
                    .iter()
                    .any(|local_pk| pubkeys.contains(local_pk))
                {
                    0
                } else {
                    error!(
                        NetworkSchema::new(&self.network_context),
                        "Onchain PQ pubkeys do not match any local PQ pubkey"
                    );
                    1
                }
            },
            _ => 0,
        };

        NETWORK_PQ_KEY_MISMATCH
            .with_label_values(&[
                self.network_context.role().as_str(),
                self.network_context.network_id().as_str(),
                self.network_context.peer_id().short_str().as_str(),
            ])
            .set(mismatch);
    }

    fn extract_updates(
        &mut self,
        payload: OnChainConfigPayload<P>,
    ) -> Result<PeerSet, DiscoveryError> {
        let _process_timer = EVENT_PROCESSING_LOOP_BUSY_DURATION_S.start_timer();

        let node_set: ValidatorSet = payload
            .get()
            .expect("failed to get ValidatorSet from payload");

        // Load optional ValidatorPqNetworkSet. Only treat absence as None when PQ_NETWORK_CONFIG
        // is disabled and the failure is not a BCS deserialization error; propagate all other
        // errors so DiscoveryChangeListener preserves previously learned peer PQ keys.
        let pq_set: Option<ValidatorPqNetworkSet> = match payload.get::<ValidatorPqNetworkSet>() {
            Ok(pq_set) => Some(pq_set),
            Err(err) => {
                let pq_enabled = payload
                    .get::<Features>()
                    .is_ok_and(|f| f.is_enabled(FeatureFlag::PQ_NETWORK_CONFIG));
                let is_deserialize_err = err.is::<OnChainConfigDeserializationError>();
                if pq_enabled || is_deserialize_err {
                    return Err(DiscoveryError::Parsing(format!(
                        "failed to load ValidatorPqNetworkSet: {}",
                        err
                    )));
                }
                None
            },
        };

        let peer_set = extract_validator_set_updates_with_pq(
            self.network_context,
            node_set,
            pq_set,
            self.node_type,
            &self.base_config,
        );
        // Ensure that the public keys match what's onchain for this peer
        let self_peer = peer_set.get(&self.network_context.peer_id());
        self.find_key_mismatches(self_peer.map(|peer| &peer.keys));
        self.find_pq_key_mismatches(self_peer.map(|peer| &peer.pq_keys));

        inc_by_with_context(
            &DISCOVERY_COUNTS,
            &self.network_context,
            "new_nodes",
            peer_set.len() as u64,
        );

        Ok(peer_set)
    }
}

impl<P: OnChainConfigProvider> Stream for ValidatorSetStream<P> {
    type Item = Result<PeerSet, DiscoveryError>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        Pin::new(&mut self.reconfig_events)
            .poll_next(cx)
            .map(|maybe_notification| {
                maybe_notification
                    .map(|notification| self.extract_updates(notification.on_chain_configs))
            })
    }
}

/// Extracts a set of ConnectivityRequests from a ValidatorSet which are appropriate for a network with type role.
#[cfg(test)]
pub(crate) fn extract_validator_set_updates(
    network_context: NetworkContext,
    node_set: ValidatorSet,
    node_type: NodeType,
    base_config: &BaseConfig,
) -> PeerSet {
    extract_validator_set_updates_with_pq(network_context, node_set, None, node_type, base_config)
}

/// Extracts peer updates from `ValidatorSet` merged with optional `ValidatorPqNetworkSet`.
pub(crate) fn extract_validator_set_updates_with_pq(
    network_context: NetworkContext,
    node_set: ValidatorSet,
    pq_set: Option<ValidatorPqNetworkSet>,
    node_type: NodeType,
    base_config: &BaseConfig,
) -> PeerSet {
    let is_validator = network_context.network_id().is_validator_network();
    let is_pfn_with_validator_connections =
        node_type.is_public_fullnode() && base_config.enable_validator_pfn_connections;
    let pq_map: HashMap<AccountAddress, _> = pq_set.map(|s| s.into_map()).unwrap_or_default();

    // Decode addresses while ignoring bad addresses
    node_set
        .into_iter()
        .map(|info| {
            let peer_id = *info.account_address();
            let config = info.into_config();

            let (addrs, peer_role, pq_keys) = if is_validator {
                // Validators should connect to advertised validator addresses
                let addrs = extract_addresses(
                    config.validator_network_addresses(),
                    network_context,
                    peer_id,
                );
                let pq_keys: HashSet<PqPublicKey> = pq_map
                    .get(&peer_id)
                    .map(|cfg| extract_pq_keys(&cfg.validator_pq_keys, network_context, peer_id))
                    .unwrap_or_default();
                (addrs, PeerRole::Validator, pq_keys)
            } else if !is_pfn_with_validator_connections {
                // VFNs and PFNs should connect to advertised fullnode addresses
                let addrs = extract_addresses(
                    config.fullnode_network_addresses(),
                    network_context,
                    peer_id,
                );
                let pq_keys: HashSet<PqPublicKey> = pq_map
                    .get(&peer_id)
                    .map(|cfg| extract_pq_keys(&cfg.fullnode_pq_keys, network_context, peer_id))
                    .unwrap_or_default();
                (addrs, PeerRole::ValidatorFullNode, pq_keys)
            } else {
                // Otherwise, PFNs with validator connections enabled should connect
                // to validator addresses directly (on the default public port).
                // However, as a fallback, if the validator connection fails, they
                // can try to connect to the fullnode addresses.
                let modified_validator_addresses: Vec<NetworkAddress> = extract_addresses(
                    config.validator_network_addresses(),
                    network_context,
                    peer_id,
                )
                .into_iter()
                .filter_map(set_port_to_public_network)
                .collect();

                // Extract the fullnode addresses as a fallback
                let fullnode_network_addresses = extract_addresses(
                    config.fullnode_network_addresses(),
                    network_context,
                    peer_id,
                );

                let addrs: Vec<NetworkAddress> = modified_validator_addresses
                    .into_iter()
                    .chain(fullnode_network_addresses)
                    .collect();
                // Union of validator + fullnode PQ keys so either endpoint authenticates cleanly.
                // The transport cycles through these keys separately for each address.
                let pq_keys: HashSet<PqPublicKey> = pq_map
                    .get(&peer_id)
                    .map(|cfg| {
                        let mut keys =
                            extract_pq_keys(&cfg.validator_pq_keys, network_context, peer_id);
                        keys.extend(extract_pq_keys(
                            &cfg.fullnode_pq_keys,
                            network_context,
                            peer_id,
                        ));
                        keys
                    })
                    .unwrap_or_default();
                (addrs, PeerRole::Validator, pq_keys)
            };

            let mut peer = Peer::from_addrs(peer_role, addrs);
            peer.pq_keys = pq_keys;
            (peer_id, peer)
        })
        .collect()
}

/// Parses a list of network addresses, logging and counting any
/// failures, and returning an empty list if parsing fails.
fn extract_addresses<E: std::error::Error + Send + Sync + 'static>(
    result: Result<Vec<NetworkAddress>, E>,
    network_context: NetworkContext,
    peer_id: AccountAddress,
) -> Vec<NetworkAddress> {
    result
        .map_err(anyhow::Error::from)
        .map_err(|error| {
            inc_by_with_context(&DISCOVERY_COUNTS, &network_context, "read_failure", 1);
            warn!(
                NetworkSchema::new(&network_context),
                "OnChainDiscovery: Failed to parse network addresses: peer: {}, err: {}",
                peer_id,
                error
            )
        })
        .unwrap_or_default()
}

/// Parses a list of on-chain PQ keys, logging and counting any that can't be used. Move only checks
/// the key lengths, so without this a malformed key would silently leave the peer on classical.
fn extract_pq_keys(
    onchain_keys: &[OnChainPqNetworkPublicKey],
    network_context: NetworkContext,
    peer_id: AccountAddress,
) -> HashSet<PqPublicKey> {
    onchain_keys
        .iter()
        .filter_map(|onchain_key| {
            let key = onchain_key.to_pq_public_key();
            if key.is_none() {
                inc_by_with_context(&DISCOVERY_COUNTS, &network_context, "pq_key_invalid", 1);
                warn!(
                    NetworkSchema::new(&network_context),
                    "OnChainDiscovery: Ignoring unsupported or malformed PQ key: peer: {}, suite id: {}",
                    peer_id,
                    onchain_key.suite_id
                );
            }
            key
        })
        .collect()
}

/// Set the port in the given network address to the default public network port
fn set_port_to_public_network(addr: NetworkAddress) -> Option<NetworkAddress> {
    let protocols: Vec<Protocol> = addr
        .as_slice()
        .iter()
        .cloned()
        .map(|protocol| match protocol {
            Protocol::Tcp(_) => Protocol::Tcp(DEFAULT_PUBLIC_NETWORK_PORT),
            protocol => protocol,
        })
        .collect();
    NetworkAddress::from_protocols(protocols).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::DiscoveryChangeListener;
    use aptos_channels::{aptos_channel, message_queues::QueueStyle};
    use aptos_config::{
        config::{RoleType, HANDSHAKE_VERSION},
        network_id::NetworkId,
    };
    use aptos_crypto::{bls12381, x25519::PrivateKey, PrivateKey as PK, Uniform};
    use aptos_event_notifications::ReconfigNotification;
    use aptos_types::{
        account_address,
        network_address::NetworkAddress,
        on_chain_config::{InMemoryOnChainConfig, OnChainConfig},
        validator_config::ValidatorConfig,
        validator_info::ValidatorInfo,
        PeerId,
    };
    use futures::executor::block_on;
    use rand::{rngs::StdRng, SeedableRng};
    use std::{collections::HashMap, str::FromStr, time::Instant};
    use tokio::{
        runtime::Runtime,
        time::{timeout_at, Duration},
    };

    #[test]
    fn metric_if_key_mismatch() {
        aptos_logger::Logger::init_for_testing();
        let runtime = Runtime::new().unwrap();
        let consensus_private_key = bls12381::PrivateKey::generate_for_testing();
        let consensus_pubkey = consensus_private_key.public_key();
        let pubkey = test_pubkey([0u8; 32]);
        let different_pubkey = test_pubkey([1u8; 32]);
        let peer_id = aptos_types::account_address::from_identity_public_key(pubkey);

        // Build up the Reconfig Listener
        let (conn_mgr_reqs_tx, _rx) = aptos_channels::new_test(1);
        let (mut reconfig_sender, reconfig_events) = aptos_channel::new(QueueStyle::LIFO, 1, None);
        let reconfig_listener = ReconfigNotificationListener {
            notification_receiver: reconfig_events,
        };
        let network_context = NetworkContext::mock_with_peer_id(peer_id);
        let listener = DiscoveryChangeListener::validator_set(
            network_context,
            conn_mgr_reqs_tx,
            pubkey,
            reconfig_listener,
            NodeType::Validator,
            BaseConfig::default(),
        );

        // Build up and send an update with a different pubkey
        send_pubkey_update(
            peer_id,
            consensus_pubkey,
            different_pubkey,
            &mut reconfig_sender,
        );

        let listener_future = async move {
            // Run the test, ensuring we actually stop after a couple seconds in case it fails to fail
            timeout_at(
                tokio::time::Instant::from(Instant::now() + Duration::from_secs(1)),
                Box::pin(listener).run(),
            )
            .await
            .expect_err("Expect timeout");
        };

        // Ensure the metric is updated
        check_network_key_mismatch_metric(0, &network_context);
        block_on(runtime.spawn(listener_future)).unwrap();
        check_network_key_mismatch_metric(1, &network_context);
    }

    #[test]
    fn test_extract_validator_set_updates_pfn_connections() {
        // Build a test validator set
        let validator_port = 1000;
        let fullnode_port = 2000;
        let (validator_peer_id, validator_set) =
            build_test_validator_set([0u8; 32], validator_port, fullnode_port);

        // Extract validator set updates with validator-PFN connections on a PFN
        let pfn_context =
            NetworkContext::new(RoleType::FullNode, NetworkId::Public, validator_peer_id);
        let base_config = BaseConfig {
            enable_validator_pfn_connections: true,
            ..BaseConfig::default()
        };
        let peer_set = extract_validator_set_updates(
            pfn_context,
            validator_set.clone(),
            NodeType::PublicFullnode,
            &base_config,
        );

        // Verify that the peer is classified as a validator
        let validator_peer = peer_set.get(&validator_peer_id).unwrap();
        assert_eq!(validator_peer.role, PeerRole::Validator);

        // Verify that the primary validator address uses the default public network port
        let primary = &validator_peer.addresses[0];
        let has_public_network_port = primary
            .as_slice()
            .iter()
            .any(|protocol| matches!(protocol, Protocol::Tcp(DEFAULT_PUBLIC_NETWORK_PORT)));
        assert!(
            has_public_network_port,
            "Primary address should use the default public network port!"
        );

        // Fallback (fullnode) address should also be present
        assert!(
            validator_peer.addresses.len() >= 2,
            "Should have both primary and fallback addresses!"
        );

        // Extract validator set updates with validator-PFN connections disabled on a PFN
        let peer_set = extract_validator_set_updates(
            pfn_context,
            validator_set.clone(),
            NodeType::PublicFullnode,
            &BaseConfig::default(),
        );

        // Verify that the peer is classified as a VFN
        let vfn_peer = peer_set.get(&validator_peer_id).unwrap();
        assert_eq!(vfn_peer.role, PeerRole::ValidatorFullNode);

        // Verify that the primary address uses fullnode addresses
        let primary = &vfn_peer.addresses[0];
        let has_fullnode_addr = primary
            .as_slice()
            .iter()
            .any(|protocol| protocol == &Protocol::Tcp(fullnode_port));
        assert!(has_fullnode_addr, "Primary address should be the fullnode address when validator-PFN connections are disabled!");
    }

    #[test]
    fn test_extract_validator_set_updates_validator() {
        // Build a test validator set
        let validator_port = 3000;
        let fullnode_port = 1234;
        let (validator_peer_id, validator_set) =
            build_test_validator_set([0u8; 32], validator_port, fullnode_port);

        // Extract validator set updates for a validator network
        let validator_context =
            NetworkContext::new(RoleType::Validator, NetworkId::Validator, validator_peer_id);
        let peer_set = extract_validator_set_updates(
            validator_context,
            validator_set.clone(),
            NodeType::Validator,
            &BaseConfig::default(),
        );

        // Verify that the peer is classified as a validator
        let validator_peer = peer_set.get(&validator_peer_id).unwrap();
        assert_eq!(validator_peer.role, PeerRole::Validator);

        // Verify that the primary address uses the validator port
        let has_validator_port = validator_peer.addresses[0]
            .as_slice()
            .iter()
            .any(|p| p == &Protocol::Tcp(validator_port));
        assert!(has_validator_port);

        // Extract validator set updates for a validator network (with validator-PFN connections enabled)
        let base_config = BaseConfig {
            enable_validator_pfn_connections: true,
            ..BaseConfig::default()
        };
        let peer_set = extract_validator_set_updates(
            validator_context,
            validator_set,
            NodeType::Validator,
            &base_config,
        );

        // Verify that the peer is still classified as a validator
        let peer = peer_set.get(&validator_peer_id).unwrap();
        assert_eq!(peer.role, PeerRole::Validator);

        // Verify that the primary address still uses the validator port
        let has_validator_port = peer.addresses[0]
            .as_slice()
            .iter()
            .any(|p| p == &Protocol::Tcp(validator_port));
        assert!(has_validator_port);
    }

    #[test]
    fn test_extract_validator_set_updates_vfn() {
        // Build a test validator set
        let validator_port = 9000;
        let fullnode_port = 5432;
        let (validator_peer_id, validator_set) =
            build_test_validator_set([0u8; 32], validator_port, fullnode_port);

        // Test both with validator-PFN connections enabled and disabled
        for enable_validator_pfn_connections in [false, true] {
            // Extract validator set updates for a VFN network
            let vfn_context =
                NetworkContext::new(RoleType::FullNode, NetworkId::Public, validator_peer_id);
            let base_config = BaseConfig {
                enable_validator_pfn_connections,
                ..BaseConfig::default()
            };
            let peer_set = extract_validator_set_updates(
                vfn_context,
                validator_set.clone(),
                NodeType::ValidatorFullnode,
                &base_config,
            );

            // Verify that the peer is classified as a VFN
            let peer = peer_set.get(&validator_peer_id).unwrap();
            assert_eq!(peer.role, PeerRole::ValidatorFullNode);

            // Verify that the primary address uses the fullnode port regardless of validator-PFN connections
            let has_fullnode_port = peer.addresses[0]
                .as_slice()
                .iter()
                .any(|p| p == &Protocol::Tcp(fullnode_port));
            assert!(has_fullnode_port);
        }
    }

    /// Builds a test validator set (containing a single validator and VFN pair)
    fn build_test_validator_set(
        pubkey_seed: [u8; 32],
        validator_port: u16,
        fullnode_port: u16,
    ) -> (PeerId, ValidatorSet) {
        // Create a validator peer ID
        let consensus_private_key = bls12381::PrivateKey::generate_for_testing();
        let pubkey = test_pubkey(pubkey_seed);
        let validator_peer_id = account_address::from_identity_public_key(pubkey);

        // Create network addresses for the validator and VFN
        let validator_addr =
            NetworkAddress::from_str(&format!("/ip4/1.2.3.4/tcp/{}", validator_port))
                .unwrap()
                .append_prod_protos(pubkey, HANDSHAKE_VERSION);
        let fullnode_addr =
            NetworkAddress::from_str(&format!("/ip4/1.3.6.9/tcp/{}", fullnode_port))
                .unwrap()
                .append_prod_protos(pubkey, HANDSHAKE_VERSION);

        // Create the validator set containing the single validator/VFN pair
        let validator_info = ValidatorInfo::new(
            validator_peer_id,
            0,
            ValidatorConfig::new(
                consensus_private_key.public_key(),
                bcs::to_bytes(&vec![validator_addr]).unwrap(),
                bcs::to_bytes(&vec![fullnode_addr]).unwrap(),
                0,
            ),
        );
        let validator_set = ValidatorSet::new(vec![validator_info.clone()]);

        (validator_peer_id, validator_set)
    }

    fn check_network_key_mismatch_metric(expected: i64, network_context: &NetworkContext) {
        assert_eq!(
            expected,
            NETWORK_KEY_MISMATCH
                .get_metric_with_label_values(&[
                    network_context.role().as_str(),
                    network_context.network_id().as_str(),
                    network_context.peer_id().short_str().as_str()
                ])
                .unwrap()
                .get()
        )
    }

    fn send_pubkey_update(
        peer_id: PeerId,
        consensus_pubkey: bls12381::PublicKey,
        pubkey: x25519::PublicKey,
        reconfig_tx: &mut aptos_channels::aptos_channel::Sender<
            (),
            ReconfigNotification<InMemoryOnChainConfig>,
        >,
    ) {
        let validator_address =
            NetworkAddress::mock().append_prod_protos(pubkey, HANDSHAKE_VERSION);
        let addresses = vec![validator_address];
        let validator_encoded_addresses = bcs::to_bytes(&addresses).unwrap();
        let fullnode_encoded_addresses = bcs::to_bytes(&addresses).unwrap();
        let validator = ValidatorInfo::new(
            peer_id,
            0,
            ValidatorConfig::new(
                consensus_pubkey,
                validator_encoded_addresses,
                fullnode_encoded_addresses,
                0,
            ),
        );
        let validator_set = ValidatorSet::new(vec![validator]);
        let mut configs = HashMap::new();
        configs.insert(
            ValidatorSet::CONFIG_ID,
            bcs::to_bytes(&validator_set).unwrap(),
        );
        let payload = OnChainConfigPayload::new(1, InMemoryOnChainConfig::new(configs));
        reconfig_tx
            .push((), ReconfigNotification {
                version: 1,
                on_chain_configs: payload,
            })
            .unwrap();
    }

    fn test_pubkey(seed: [u8; 32]) -> x25519::PublicKey {
        let mut rng: StdRng = SeedableRng::from_seed(seed);
        let private_key = PrivateKey::generate(&mut rng);
        private_key.public_key()
    }

    #[test]
    fn test_extract_validator_set_updates_with_pq_roles_and_union() {
        use aptos_crypto::ml_kem::{PqNoiseSuite, PqPrivateKey};
        use aptos_types::on_chain_config::{
            OnChainPqNetworkPublicKey, ValidatorPqInfo, ValidatorPqNetworkConfig,
        };

        let (validator_peer_id, validator_set) = build_test_validator_set([9u8; 32], 1000, 2000);
        let mut rng = StdRng::from_seed([10u8; 32]);
        let val_pq =
            PqPrivateKey::generate(PqNoiseSuite::X25519MlKem768AesGcmSha256, &mut rng).public_key();
        let fn_pq = PqPrivateKey::generate(PqNoiseSuite::X25519MlKem1024AesGcmSha256, &mut rng)
            .public_key();

        let pq_set = ValidatorPqNetworkSet {
            active_validators: vec![ValidatorPqInfo {
                addr: validator_peer_id,
                config: ValidatorPqNetworkConfig {
                    validator_pq_keys: vec![OnChainPqNetworkPublicKey {
                        suite_id: val_pq.suite().as_u16(),
                        public_key: val_pq.as_bytes().to_vec(),
                    }],
                    fullnode_pq_keys: vec![OnChainPqNetworkPublicKey {
                        suite_id: fn_pq.suite().as_u16(),
                        public_key: fn_pq.as_bytes().to_vec(),
                    }],
                },
            }],
            pending_inactive: vec![],
            pending_active: vec![],
        };

        // 1. Absent PQ set (Phase 0/1) -> empty pq_keys.
        let val_ctx =
            NetworkContext::new(RoleType::Validator, NetworkId::Validator, validator_peer_id);
        let peers_none = extract_validator_set_updates_with_pq(
            val_ctx,
            validator_set.clone(),
            None,
            NodeType::Validator,
            &BaseConfig::default(),
        );
        assert!(peers_none[&validator_peer_id].pq_keys.is_empty());

        // 2. Validator network gets validator_pq_keys only.
        let peers_val = extract_validator_set_updates_with_pq(
            val_ctx,
            validator_set.clone(),
            Some(pq_set.clone()),
            NodeType::Validator,
            &BaseConfig::default(),
        );
        assert_eq!(
            peers_val[&validator_peer_id].pq_keys,
            [val_pq.clone()].into_iter().collect()
        );

        // 3. Regular PFN gets fullnode_pq_keys only.
        let pfn_ctx = NetworkContext::new(RoleType::FullNode, NetworkId::Public, validator_peer_id);
        let peers_pfn = extract_validator_set_updates_with_pq(
            pfn_ctx,
            validator_set.clone(),
            Some(pq_set.clone()),
            NodeType::PublicFullnode,
            &BaseConfig {
                enable_validator_pfn_connections: false,
                ..BaseConfig::default()
            },
        );
        assert_eq!(
            peers_pfn[&validator_peer_id].pq_keys,
            [fn_pq.clone()].into_iter().collect()
        );

        // 4. PFN with enable_validator_pfn_connections gets union of both.
        let peers_pfn_union = extract_validator_set_updates_with_pq(
            pfn_ctx,
            validator_set,
            Some(pq_set),
            NodeType::PublicFullnode,
            &BaseConfig {
                enable_validator_pfn_connections: true,
                ..BaseConfig::default()
            },
        );
        assert_eq!(
            peers_pfn_union[&validator_peer_id].pq_keys,
            [val_pq, fn_pq].into_iter().collect()
        );
    }

    #[test]
    fn test_pq_key_mismatch_metric() {
        use aptos_crypto::ml_kem::{PqNoiseSuite, PqPrivateKey};

        let mut rng = StdRng::from_seed([11u8; 32]);
        let local_pq =
            PqPrivateKey::generate(PqNoiseSuite::X25519MlKem768AesGcmSha256, &mut rng).public_key();
        let other_pq =
            PqPrivateKey::generate(PqNoiseSuite::X25519MlKem768AesGcmSha256, &mut rng).public_key();
        let peer_id = PeerId::random();
        let network_context = NetworkContext::mock_with_peer_id(peer_id);
        let (_tx, rx) = aptos_channel::new(QueueStyle::LIFO, 1, None);
        let listener = ReconfigNotificationListener::<InMemoryOnChainConfig> {
            notification_receiver: rx,
        };
        let stream = ValidatorSetStream::new_with_pq(
            network_context,
            test_pubkey([12u8; 32]),
            vec![local_pq.clone()],
            listener,
            NodeType::Validator,
            BaseConfig::default(),
        );

        let read_metric = || {
            NETWORK_PQ_KEY_MISMATCH
                .with_label_values(&[
                    network_context.role().as_str(),
                    network_context.network_id().as_str(),
                    network_context.peer_id().short_str().as_str(),
                ])
                .get()
        };

        // Unpublished (empty) -> 0
        stream.find_pq_key_mismatches(Some(&HashSet::new()));
        assert_eq!(read_metric(), 0);

        // Mismatched on-chain key -> 1
        stream.find_pq_key_mismatches(Some(&[other_pq].into_iter().collect()));
        assert_eq!(read_metric(), 1);

        // Matched on-chain key -> 0
        stream.find_pq_key_mismatches(Some(&[local_pq].into_iter().collect()));
        assert_eq!(read_metric(), 0);
    }

    #[test]
    fn test_extract_updates_preserves_keys_on_pq_fetch_or_decode_error() {
        use aptos_crypto::ml_kem::{PqNoiseSuite, PqPrivateKey};
        use aptos_types::on_chain_config::{
            OnChainConfig, OnChainPqNetworkPublicKey, ValidatorPqInfo, ValidatorPqNetworkConfig,
        };

        let (validator_peer_id, validator_set) = build_test_validator_set([21u8; 32], 1000, 2000);
        let mut rng = StdRng::from_seed([22u8; 32]);
        let val_pq =
            PqPrivateKey::generate(PqNoiseSuite::X25519MlKem768AesGcmSha256, &mut rng).public_key();
        let pq_set = ValidatorPqNetworkSet {
            active_validators: vec![ValidatorPqInfo {
                addr: validator_peer_id,
                config: ValidatorPqNetworkConfig {
                    validator_pq_keys: vec![OnChainPqNetworkPublicKey {
                        suite_id: val_pq.suite().as_u16(),
                        public_key: val_pq.as_bytes().to_vec(),
                    }],
                    fullnode_pq_keys: vec![],
                },
            }],
            pending_inactive: vec![],
            pending_active: vec![],
        };

        let network_context =
            NetworkContext::new(RoleType::Validator, NetworkId::Validator, validator_peer_id);
        let (_tx, rx) = aptos_channel::new(QueueStyle::LIFO, 1, None);
        let listener = ReconfigNotificationListener::<InMemoryOnChainConfig> {
            notification_receiver: rx,
        };
        let mut stream = ValidatorSetStream::new_with_pq(
            network_context,
            test_pubkey([21u8; 32]),
            vec![val_pq.clone()],
            listener,
            NodeType::Validator,
            BaseConfig::default(),
        );

        let val_set_bytes = bcs::to_bytes(&validator_set).unwrap();

        // 1. Pre-PQ chain (Features disabled, ValidatorPqNetworkSet absent) -> Ok with empty pq_keys.
        let mut map = HashMap::new();
        map.insert(ValidatorSet::CONFIG_ID, val_set_bytes.clone());
        map.insert(
            Features::CONFIG_ID,
            bcs::to_bytes(&Features::default()).unwrap(),
        );
        let peer_set = stream
            .extract_updates(OnChainConfigPayload::new(
                1,
                InMemoryOnChainConfig::new(map),
            ))
            .unwrap();
        assert!(peer_set[&validator_peer_id].pq_keys.is_empty());

        // 2. PQ_NETWORK_CONFIG enabled + ValidatorPqNetworkSet present -> Ok with PQ keys.
        let mut enabled_features = Features::default();
        enabled_features.enable(FeatureFlag::PQ_NETWORK_CONFIG);
        let mut map = HashMap::new();
        map.insert(ValidatorSet::CONFIG_ID, val_set_bytes.clone());
        map.insert(
            Features::CONFIG_ID,
            bcs::to_bytes(&enabled_features).unwrap(),
        );
        map.insert(
            ValidatorPqNetworkSet::CONFIG_ID,
            bcs::to_bytes(&pq_set).unwrap(),
        );
        let peer_set = stream
            .extract_updates(OnChainConfigPayload::new(
                2,
                InMemoryOnChainConfig::new(map),
            ))
            .unwrap();
        assert_eq!(
            peer_set[&validator_peer_id].pq_keys,
            [val_pq].into_iter().collect()
        );

        // 3. PQ_NETWORK_CONFIG enabled + ValidatorPqNetworkSet missing/fetch failure -> Err (never clears keys).
        let mut map = HashMap::new();
        map.insert(ValidatorSet::CONFIG_ID, val_set_bytes.clone());
        map.insert(
            Features::CONFIG_ID,
            bcs::to_bytes(&enabled_features).unwrap(),
        );
        assert!(matches!(
            stream.extract_updates(OnChainConfigPayload::new(
                3,
                InMemoryOnChainConfig::new(map)
            )),
            Err(DiscoveryError::Parsing(_))
        ));

        // 4. Corrupt BCS bytes in ValidatorPqNetworkSet -> Err even if Features is disabled/absent.
        let mut map = HashMap::new();
        map.insert(ValidatorSet::CONFIG_ID, val_set_bytes);
        map.insert(ValidatorPqNetworkSet::CONFIG_ID, vec![0xFF, 0xFF, 0xFF]);
        assert!(matches!(
            stream.extract_updates(OnChainConfigPayload::new(
                4,
                InMemoryOnChainConfig::new(map)
            )),
            Err(DiscoveryError::Parsing(_))
        ));
    }
}

// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

use crate::on_chain_config::OnChainConfig;
use aptos_crypto::ml_kem::{PqNoiseSuite, PqPublicKey};
use move_core_types::account_address::AccountAddress;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// On-chain representation of `0x1::pq_network_config::PqNetworkPublicKey`.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct OnChainPqNetworkPublicKey {
    pub suite_id: u16,
    #[serde(with = "serde_bytes")]
    pub public_key: Vec<u8>,
}

impl OnChainPqNetworkPublicKey {
    /// Convert into a validated [`PqPublicKey`], returning `None` for unknown future suites
    /// or malformed keys so upgraded nodes remain forward-compatible with newer suites.
    pub fn to_pq_public_key(&self) -> Option<PqPublicKey> {
        let suite = PqNoiseSuite::from_u16(self.suite_id)?;
        PqPublicKey::from_bytes(suite, &self.public_key).ok()
    }
}

/// On-chain representation of `0x1::pq_network_config::ValidatorPqNetworkConfig`.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct ValidatorPqNetworkConfig {
    pub validator_pq_keys: Vec<OnChainPqNetworkPublicKey>,
    pub fullnode_pq_keys: Vec<OnChainPqNetworkPublicKey>,
}

impl ValidatorPqNetworkConfig {
    /// Return all locally supported and valid validator PQ public keys.
    pub fn validator_pq_public_keys(&self) -> Vec<PqPublicKey> {
        self.validator_pq_keys
            .iter()
            .filter_map(OnChainPqNetworkPublicKey::to_pq_public_key)
            .collect()
    }

    /// Return all locally supported and valid fullnode (VFN) PQ public keys.
    pub fn fullnode_pq_public_keys(&self) -> Vec<PqPublicKey> {
        self.fullnode_pq_keys
            .iter()
            .filter_map(OnChainPqNetworkPublicKey::to_pq_public_key)
            .collect()
    }
}

/// On-chain representation of `0x1::pq_network_config::ValidatorPqInfo`.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ValidatorPqInfo {
    pub addr: AccountAddress,
    pub config: ValidatorPqNetworkConfig,
}

/// On-chain representation of `0x1::pq_network_config::ValidatorPqNetworkSet`.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct ValidatorPqNetworkSet {
    pub active_validators: Vec<ValidatorPqInfo>,
    pub pending_inactive: Vec<ValidatorPqInfo>,
    pub pending_active: Vec<ValidatorPqInfo>,
}

impl ValidatorPqNetworkSet {
    /// Build a lookup map from validator `AccountAddress` (`PeerId`) to its PQ network config
    /// across active, pending-inactive, and pending-active validators.
    pub fn into_map(self) -> HashMap<AccountAddress, ValidatorPqNetworkConfig> {
        self.active_validators
            .into_iter()
            .chain(self.pending_inactive)
            .chain(self.pending_active)
            .map(|info| (info.addr, info.config))
            .collect()
    }
}

impl OnChainConfig for ValidatorPqNetworkSet {
    const MODULE_IDENTIFIER: &'static str = "pq_network_config";
    const TYPE_IDENTIFIER: &'static str = "ValidatorPqNetworkSet";
}

#[cfg(test)]
mod tests {
    use super::*;
    use aptos_crypto::{
        ml_kem::{PqNoiseSuite, PqPrivateKey},
        test_utils::TEST_SEED,
    };
    use rand::{rngs::StdRng, SeedableRng};

    #[test]
    fn test_bcs_roundtrip_and_unknown_or_invalid_keys_ignored() {
        let mut rng = StdRng::from_seed(TEST_SEED);
        let pk768 = PqPrivateKey::generate(PqNoiseSuite::X25519MlKem768AesGcmSha256, &mut rng)
            .public_key();
        let pk1024 = PqPrivateKey::generate(PqNoiseSuite::X25519MlKem1024AesGcmSha256, &mut rng)
            .public_key();

        let cfg = ValidatorPqNetworkConfig {
            validator_pq_keys: vec![
                OnChainPqNetworkPublicKey {
                    suite_id: pk768.suite().as_u16(),
                    public_key: pk768.as_bytes().to_vec(),
                },
                // Unknown future suite must be skipped rather than failing deserialization.
                OnChainPqNetworkPublicKey {
                    suite_id: 99,
                    public_key: vec![0xAA; 64],
                },
                // Invalid ML-KEM-768 modulus key must be skipped.
                OnChainPqNetworkPublicKey {
                    suite_id: 1,
                    public_key: vec![0xFF; 1184],
                },
            ],
            fullnode_pq_keys: vec![OnChainPqNetworkPublicKey {
                suite_id: pk1024.suite().as_u16(),
                public_key: pk1024.as_bytes().to_vec(),
            }],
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
            decoded.active_validators[0]
                .config
                .validator_pq_public_keys(),
            vec![pk768]
        );
        assert_eq!(
            decoded.active_validators[0]
                .config
                .fullnode_pq_public_keys(),
            vec![pk1024]
        );

        let map = decoded.into_map();
        assert!(map.contains_key(&AccountAddress::ONE));
    }
}

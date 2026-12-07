// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

use aptos_config::{config::IdentityBlob, keys::ConfigKey};
use aptos_crypto::{
    bls12381,
    ed25519::{Ed25519PrivateKey, Ed25519PublicKey},
    ml_kem::PqNoiseSuite,
    x25519, PrivateKey,
};
use aptos_keygen::KeyGen;
use aptos_types::{account_address::AccountAddress, transaction::authenticator::AuthenticationKey};
use serde::{Deserialize, Serialize};

/// Type for serializing private keys file
#[derive(Deserialize, Serialize)]
pub struct PrivateIdentity {
    pub account_address: AccountAddress,
    pub account_private_key: Ed25519PrivateKey,
    pub consensus_private_key: bls12381::PrivateKey,
    pub full_node_network_private_key: x25519::PrivateKey,
    pub validator_network_private_key: x25519::PrivateKey,
}

/// Type for serializing public keys file
#[derive(Debug, Deserialize, Serialize, Clone)]
pub struct PublicIdentity {
    pub account_address: AccountAddress,
    pub account_public_key: Ed25519PublicKey,
    pub consensus_public_key: Option<bls12381::PublicKey>,
    pub consensus_proof_of_possession: Option<bls12381::ProofOfPossession>,
    pub full_node_network_public_key: Option<x25519::PublicKey>,
    pub validator_network_public_key: Option<x25519::PublicKey>,
}

/// Generates objects used for a user in genesis
pub fn generate_key_objects(
    keygen: &mut KeyGen,
) -> anyhow::Result<(IdentityBlob, IdentityBlob, PrivateIdentity, PublicIdentity)> {
    generate_key_objects_with_pq(keygen, None)
}

/// Generates objects used for a user in genesis, optionally populating post-quantum ML-KEM keys
/// on the validator and VFN `IdentityBlob`s when `pq_suite` is `Some`.
pub fn generate_key_objects_with_pq(
    keygen: &mut KeyGen,
    pq_suite: Option<PqNoiseSuite>,
) -> anyhow::Result<(IdentityBlob, IdentityBlob, PrivateIdentity, PublicIdentity)> {
    let account_key = ConfigKey::new(keygen.generate_ed25519_private_key());
    let consensus_key = ConfigKey::new(keygen.generate_bls12381_private_key());
    let validator_network_key = ConfigKey::new(keygen.generate_x25519_private_key()?);
    let full_node_network_key = ConfigKey::new(keygen.generate_x25519_private_key()?);
    let validator_pq_keys = pq_suite.map(|s| vec![keygen.generate_pq_private_key(s)]);
    let vfn_pq_keys = pq_suite.map(|s| vec![keygen.generate_pq_private_key(s)]);

    let account_address = AuthenticationKey::ed25519(&account_key.public_key()).account_address();

    // Build these for use later as node identity
    let validator_blob = IdentityBlob {
        account_address: Some(account_address),
        account_private_key: Some(account_key.private_key()),
        consensus_private_key: Some(consensus_key.private_key()),
        network_private_key: validator_network_key.private_key(),
        pq_network_private_keys: validator_pq_keys,
    };
    let vfn_blob = IdentityBlob {
        account_address: Some(account_address),
        account_private_key: None,
        consensus_private_key: None,
        network_private_key: full_node_network_key.private_key(),
        pq_network_private_keys: vfn_pq_keys,
    };

    let private_identity = PrivateIdentity {
        account_address,
        account_private_key: account_key.private_key(),
        consensus_private_key: consensus_key.private_key(),
        full_node_network_private_key: full_node_network_key.private_key(),
        validator_network_private_key: validator_network_key.private_key(),
    };

    let public_identity = PublicIdentity {
        account_address,
        account_public_key: account_key.public_key(),
        consensus_public_key: Some(private_identity.consensus_private_key.public_key()),
        consensus_proof_of_possession: Some(bls12381::ProofOfPossession::create(
            &private_identity.consensus_private_key,
        )),
        full_node_network_public_key: Some(full_node_network_key.public_key()),
        validator_network_public_key: Some(validator_network_key.public_key()),
    };

    Ok((validator_blob, vfn_blob, private_identity, public_identity))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_generate_key_objects_with_pq() {
        let mut keygen = KeyGen::from_seed([42u8; 32]);
        let (val_blob, vfn_blob, _, _) = generate_key_objects(&mut keygen).unwrap();
        assert!(val_blob.pq_network_private_keys.is_none());
        assert!(vfn_blob.pq_network_private_keys.is_none());

        let (val_pq_blob, vfn_pq_blob, _, _) = generate_key_objects_with_pq(
            &mut keygen,
            Some(PqNoiseSuite::X25519MlKem768AesGcmSha256),
        )
        .unwrap();
        assert_eq!(
            val_pq_blob.pq_network_private_keys.as_ref().unwrap().len(),
            1
        );
        assert_eq!(
            vfn_pq_blob.pq_network_private_keys.as_ref().unwrap().len(),
            1
        );
        assert_ne!(
            val_pq_blob.pq_network_private_keys.unwrap()[0].public_key(),
            vfn_pq_blob.pq_network_private_keys.unwrap()[0].public_key()
        );
    }
}

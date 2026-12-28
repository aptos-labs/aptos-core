// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

use super::{hybrid_of, HybridVector, VECTOR_1, VECTOR_2};
use crate::{AccountPrivateKey, ProfileConfig, ProfileSignerSource};
use aptos_types::transaction::authenticator::{AuthenticationKey, MultiKey};
use indoc::indoc;
use move_core_types::account_address::AccountAddress;

/// The BCS of vector 1's `MultiKey`.
const VECTOR_1_MULTI_KEY: &str = "020020d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a0520f9076ffdf1b3aec423bb06c0a5685f9a317ca0cf9cdf05f92936e1a5e856edfd02";

/// The authentication key of vector 1's keys in the other order, the SLH-DSA-SHA2-128s key
/// first.
const VECTOR_1_OTHER_ORDER_AUTH_KEY: &str =
    "846e3cbfbbff5282c80da9bca15bace91237eb3362da6d69f29fec2be179007e";

/// Vector 1 as a profile in `config.yaml`, for the account of its Ed25519 key, upgraded.
const VECTOR_1_PROFILE: &str = indoc! {"
    authentication:
      type: multi_key
      public_keys:
        - ed25519-pub-0xd75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a
        - slh-dsa-sha2-128s-pub-0xf9076ffdf1b3aec423bb06c0a5685f9a317ca0cf9cdf05f92936e1a5e856edfd
      threshold: 2
    signers:
      - public_key_index: 0
        source:
          type: local_key
          private_key: ed25519-priv-0x9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60
      - public_key_index: 1
        source:
          type: local_key
          private_key: slh-dsa-sha2-128s-priv-0xa35c194aae6e93f525a3a7a13bff27273d58bfec7125e6d542f2023919e9883bf9076ffdf1b3aec423bb06c0a5685f9a
    account: 63c5215e87770d17b9f4cd47c777e322f4eb152cfd2054c1080fd9d57c48913b
"};

/// The SLH-DSA-SHA2-128s private key of the profile that `hybrid` signs with.
fn slh_dsa_private_key(vector: &HybridVector) -> String {
    let signers = hybrid_of(vector).into_signers();
    let ProfileSignerSource::LocalKey {
        private_key: AccountPrivateKey::SlhDsaSha2_128s(key),
    } = &signers[1].source
    else {
        panic!(
            "expected a local SLH-DSA-SHA2-128s key, got {:?}",
            signers[1]
        );
    };
    hex::encode(key.to_bytes())
}

#[test]
fn derivation_matches_petra_vectors() {
    for vector in [VECTOR_1, VECTOR_2] {
        let public_key = hybrid_of(&vector).public_key();

        assert_eq!(
            hex::encode(public_key.ed25519().to_bytes()),
            vector.ed25519_public_key
        );
        assert_eq!(
            hex::encode(public_key.slh_dsa().to_bytes()),
            vector.slh_dsa_public_key
        );
        assert_eq!(slh_dsa_private_key(&vector), vector.slh_dsa_private_key);
        let address = public_key.authentication_key().account_address();
        assert_eq!(address.to_hex(), vector.address);
    }
}

#[test]
fn multi_key_is_the_ed25519_key_then_the_slh_dsa_key_with_two_signatures_required() {
    let public_key = hybrid_of(&VECTOR_1).public_key();
    let multi_key = public_key.multi_key();

    assert_eq!(hex::encode(multi_key.to_bytes()), VECTOR_1_MULTI_KEY);
    assert_eq!(multi_key.signatures_required(), 2);
    assert_eq!(
        public_key.authentication().authentication_key().unwrap(),
        public_key.authentication_key()
    );

    let mut other_order = multi_key.public_keys().to_vec();
    other_order.reverse();
    let other_order = AuthenticationKey::multi_key(MultiKey::new(other_order, 2).unwrap());
    assert_eq!(
        hex::encode(other_order.to_vec()),
        VECTOR_1_OTHER_ORDER_AUTH_KEY
    );
}

#[test]
fn upgraded_profile_matches_golden_yaml() {
    let address = AccountAddress::from_hex_literal(
        "0x63c5215e87770d17b9f4cd47c777e322f4eb152cfd2054c1080fd9d57c48913b",
    )
    .unwrap();
    let mut profile = ProfileConfig::default();

    profile.set_hybrid_key(hybrid_of(&VECTOR_1), address);

    let golden: serde_yaml::Value = serde_yaml::from_str(VECTOR_1_PROFILE).unwrap();
    assert_eq!(serde_yaml::to_value(&profile).unwrap(), golden);
    let parsed: ProfileConfig = serde_yaml::from_str(VECTOR_1_PROFILE).unwrap();
    parsed.validate().unwrap();
    assert_eq!(
        serde_yaml::to_value(&parsed).unwrap(),
        serde_yaml::to_value(&profile).unwrap()
    );
}

#[test]
fn hybrid_key_replaces_the_legacy_key_fields_of_a_profile() {
    let ed25519_key = hybrid_of(&VECTOR_1).into_signers().remove(0).source;
    let ProfileSignerSource::LocalKey { private_key } = ed25519_key else {
        panic!("expected a local Ed25519 key, got {:?}", ed25519_key);
    };
    let mut profile = ProfileConfig {
        public_key: Some(private_key.public_key()),
        private_key: Some(private_key),
        derivation_path: Some("m/44'/637'/0'/0'/0'".to_string()),
        rest_url: Some("http://localhost:8080".to_string()),
        ..ProfileConfig::default()
    };
    let address = AccountAddress::from_hex_literal("0x5").unwrap();

    profile.set_hybrid_key(hybrid_of(&VECTOR_1), address);

    profile.validate().unwrap();
    assert!(profile.private_key.is_none());
    assert!(profile.public_key.is_none());
    assert!(profile.derivation_path.is_none());
    assert_eq!(profile.account, Some(address));
    assert_eq!(profile.rest_url.as_deref(), Some("http://localhost:8080"));
}

// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

use super::{
    hybrid_of, vector_1_address, HybridVector, VECTOR_1, VECTOR_1_LEGACY_PROFILE,
    VECTOR_1_MIGRATED_PROFILE, VECTOR_2,
};
use crate::{AccountPublicKey, ProfileAuthentication, ProfileConfig};
use aptos_types::transaction::authenticator::{AuthenticationKey, MultiKey};
use move_core_types::account_address::AccountAddress;

/// The BCS of vector 1's `MultiKey`.
const VECTOR_1_MULTI_KEY: &str = "020020d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a0520f9076ffdf1b3aec423bb06c0a5685f9a317ca0cf9cdf05f92936e1a5e856edfd02";

/// The authentication key of vector 1's keys in the other order, the SLH-DSA-SHA2-128s key
/// first.
const VECTOR_1_OTHER_ORDER_AUTH_KEY: &str =
    "846e3cbfbbff5282c80da9bca15bace91237eb3362da6d69f29fec2be179007e";

fn slh_dsa_private_key(vector: &HybridVector) -> String {
    hex::encode(hybrid_of(vector).slh_dsa().to_bytes())
}

fn parse(yaml: &str) -> ProfileConfig {
    serde_yaml::from_str(yaml).expect("The profile parses")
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
fn migrating_a_legacy_profile_adds_fields_and_keeps_the_legacy_ones() {
    let legacy = parse(VECTOR_1_LEGACY_PROFILE);
    let legacy_key = legacy.public_key.clone().unwrap();
    assert_eq!(legacy.account, Some(legacy_key.account_address()));
    let mut profile = parse(VECTOR_1_LEGACY_PROFILE);

    profile
        .add_hybrid_key(hybrid_of(&VECTOR_1), vector_1_address())
        .unwrap();

    let golden: serde_yaml::Value = serde_yaml::from_str(VECTOR_1_MIGRATED_PROFILE).unwrap();
    assert_eq!(serde_yaml::to_value(&profile).unwrap(), golden);
    let legacy_yaml = serde_yaml::to_value(&legacy).unwrap();
    for field in ["private_key", "public_key", "account"] {
        assert_eq!(golden[field], legacy_yaml[field], "{field}");
    }
    parse(VECTOR_1_MIGRATED_PROFILE).validate().unwrap();
}

#[test]
fn an_empty_profile_gets_the_legacy_fields_too() {
    let mut profile = ProfileConfig::default();

    profile
        .add_hybrid_key(hybrid_of(&VECTOR_1), vector_1_address())
        .unwrap();

    let golden: serde_yaml::Value = serde_yaml::from_str(VECTOR_1_MIGRATED_PROFILE).unwrap();
    assert_eq!(serde_yaml::to_value(&profile).unwrap(), golden);
}

#[test]
fn migrating_a_migrated_profile_changes_nothing() {
    let mut profile = parse(VECTOR_1_MIGRATED_PROFILE);

    profile
        .add_hybrid_key(hybrid_of(&VECTOR_1), vector_1_address())
        .unwrap();

    let golden: serde_yaml::Value = serde_yaml::from_str(VECTOR_1_MIGRATED_PROFILE).unwrap();
    assert_eq!(serde_yaml::to_value(&profile).unwrap(), golden);
}

#[test]
fn migrating_adds_a_missing_signer() {
    let mut profile = parse(VECTOR_1_MIGRATED_PROFILE);
    profile.signers.clear();

    profile
        .add_hybrid_key(hybrid_of(&VECTOR_1), vector_1_address())
        .unwrap();

    let golden: serde_yaml::Value = serde_yaml::from_str(VECTOR_1_MIGRATED_PROFILE).unwrap();
    assert_eq!(serde_yaml::to_value(&profile).unwrap(), golden);
}

#[test]
fn migrating_an_explicit_ed25519_profile_keeps_its_signer() {
    let mut legacy = parse(VECTOR_1_LEGACY_PROFILE);
    let private_key = legacy.private_key.take().unwrap();
    let mut profile = ProfileConfig {
        authentication: Some(ProfileAuthentication::Ed25519 {
            public_key: legacy.public_key.take().unwrap(),
        }),
        signers: vec![crate::ProfileSigner {
            public_key_index: 0,
            source: crate::ProfileSignerSource::LocalKey { private_key },
        }],
        ..legacy
    };

    profile
        .add_hybrid_key(hybrid_of(&VECTOR_1), vector_1_address())
        .unwrap();

    assert!(profile.private_key.is_none() && profile.public_key.is_none());
    let indices: Vec<_> = profile.signers.iter().map(|s| s.public_key_index).collect();
    assert_eq!(indices, vec![0, 1]);
    assert!(matches!(
        profile.authentication,
        Some(ProfileAuthentication::MultiKey { threshold: 2, .. })
    ));
}

#[test]
fn a_profile_with_other_keys_is_refused() {
    let other = hybrid_of(&VECTOR_2).public_key();
    let other_ed25519 = AccountPublicKey::Ed25519(other.ed25519().clone());
    let with_other_legacy_key = ProfileConfig {
        public_key: Some(other_ed25519.clone()),
        ..ProfileConfig::default()
    };
    let with_other_authentication = ProfileConfig {
        authentication: Some(other.authentication()),
        account: Some(AccountAddress::ONE),
        ..ProfileConfig::default()
    };
    let with_ledger = ProfileConfig {
        derivation_path: Some("m/44'/637'/0'/0'/0'".to_string()),
        ..ProfileConfig::default()
    };

    for mut profile in [
        with_other_legacy_key,
        with_other_authentication,
        with_ledger,
    ] {
        let error = profile
            .add_hybrid_key(hybrid_of(&VECTOR_1), vector_1_address())
            .unwrap_err()
            .to_string();
        assert!(error.contains("is not the Ed25519 key"), "{error}");
    }
}

#[test]
fn only_keys_that_follow_from_the_legacy_key_can_be_set_up_again() {
    let migrated = parse(VECTOR_1_MIGRATED_PROFILE);
    assert!(migrated.keys_follow_from_legacy_key().unwrap());
    assert!(parse(VECTOR_1_LEGACY_PROFILE)
        .keys_follow_from_legacy_key()
        .unwrap());

    let mut other_authentication = parse(VECTOR_1_MIGRATED_PROFILE);
    other_authentication.signers.clear();
    other_authentication.authentication = Some(hybrid_of(&VECTOR_2).public_key().authentication());
    let mut other_signer = parse(VECTOR_1_MIGRATED_PROFILE);
    other_signer.signers[0].public_key_index = 0;
    let mut without_private_key = parse(VECTOR_1_MIGRATED_PROFILE);
    without_private_key.private_key = None;
    for profile in [other_authentication, other_signer, without_private_key] {
        assert!(!profile.keys_follow_from_legacy_key().unwrap());
    }
}

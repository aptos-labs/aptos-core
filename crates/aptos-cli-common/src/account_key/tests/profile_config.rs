// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

use crate::{
    AccountPrivateKey, AccountPublicKey, ProfileAuthentication, ProfileConfig, ProfileSigner,
    ProfileSignerSource,
};
use aptos_crypto::{ed25519::Ed25519PrivateKey, PrivateKey, ValidCryptoMaterialStringExt};
use indoc::{formatdoc, indoc};
use move_core_types::account_address::AccountAddress;

/// The SLH-DSA-SHA2-128s key of `slh_dsa_sha2_128s_signed_txn_vectors.json` in
/// `types/test_vectors`, as a profile in `config.yaml`.
const SLH_DSA_PROFILE: &str = indoc! {"
    private_key: slh-dsa-sha2-128s-priv-0x000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f202122232425262728292a2b2c2d2e2f
    public_key: slh-dsa-sha2-128s-pub-0x202122232425262728292a2b2c2d2e2f990ce6298792b128846a8e4a3a68954c
    account: 3b1d2b05c33c7769bc4728a66ef23ed5ac3f50a08166a6bbecf73cc2856b2b22
"};

/// The vectors that hold the 1312-byte ML-DSA-44 public key.
const ML_DSA_44_VECTORS: &str =
    include_str!("../../../../../types/test_vectors/ml_dsa_44_signed_txn_vectors.json");

/// Parses the profile in `yaml`, checks that writing it gives back the same key
/// strings, and that its keys and account agree with each other and with
/// `address`. Returns its keys.
fn parse_golden_profile(yaml: &str, address: &str) -> (AccountPrivateKey, AccountPublicKey) {
    let profile: ProfileConfig = serde_yaml::from_str(yaml).unwrap();
    let golden: serde_yaml::Value = serde_yaml::from_str(yaml).unwrap();
    let written = serde_yaml::to_value(&profile).unwrap();
    for field in ["private_key", "public_key"] {
        assert_eq!(written[field], golden[field], "{field}");
    }

    let private_key = profile.private_key.unwrap();
    let public_key = profile.public_key.unwrap();
    assert_eq!(private_key.public_key(), public_key);
    let address = AccountAddress::from_hex_literal(address).unwrap();
    assert_eq!(profile.account, Some(address));
    assert_eq!(public_key.account_address(), address);
    (private_key, public_key)
}

#[test]
fn slh_dsa_profile_matches_golden_yaml() {
    let address = "0x3b1d2b05c33c7769bc4728a66ef23ed5ac3f50a08166a6bbecf73cc2856b2b22";

    let (private_key, public_key) = parse_golden_profile(SLH_DSA_PROFILE, address);

    assert!(matches!(private_key, AccountPrivateKey::SlhDsaSha2_128s(_)));
    assert!(matches!(public_key, AccountPublicKey::SlhDsaSha2_128s(_)));
}

#[test]
fn ml_dsa_44_profile_matches_golden_yaml() {
    let vectors: serde_json::Value = serde_json::from_str(ML_DSA_44_VECTORS).unwrap();
    let public_key_hex = vectors["keys"]["ml_dsa_public_key_hex"].as_str().unwrap();
    let yaml = formatdoc! {"
        private_key: ml-dsa-44-priv-0x000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f
        public_key: ml-dsa-44-pub-0x{public_key_hex}
        account: 044c40b6eb07f92061b21e81ccad59af7431cc5c16f9d87cc4f4a38bf8831373
    "};
    let address = "0x044c40b6eb07f92061b21e81ccad59af7431cc5c16f9d87cc4f4a38bf8831373";

    let (private_key, public_key) = parse_golden_profile(&yaml, address);

    assert!(matches!(private_key, AccountPrivateKey::MlDsa44(_)));
    assert!(matches!(public_key, AccountPublicKey::MlDsa44(_)));
}

#[test]
fn legacy_bare_hex_ed25519_profile_parses() {
    let private_key = Ed25519PrivateKey::try_from([1u8; 32].as_slice()).unwrap();
    let public_key = private_key.public_key();
    let account = AccountPublicKey::Ed25519(public_key.clone()).account_address();
    let yaml = format!(
        "private_key: \"{}\"\npublic_key: \"{}\"\naccount: {}\n",
        private_key.to_encoded_string().unwrap(),
        public_key.to_encoded_string().unwrap(),
        account.to_hex(),
    );

    let parsed: ProfileConfig = serde_yaml::from_str(&yaml).unwrap();

    assert!(matches!(
        parsed.private_key,
        Some(AccountPrivateKey::Ed25519(parsed)) if parsed.to_bytes() == private_key.to_bytes()
    ));
    assert_eq!(
        parsed.public_key,
        Some(AccountPublicKey::Ed25519(public_key))
    );
    assert_eq!(parsed.account, Some(account));
}

#[test]
fn documented_profile_examples_parse_validate_and_round_trip() {
    let yaml = include_str!("profile_examples.yaml");
    let config: crate::CliConfig = serde_yaml::from_str(yaml).unwrap();
    let profiles = config.profiles.as_ref().unwrap();
    assert_eq!(profiles.len(), 7);
    for profile in profiles.values() {
        profile.validate().unwrap();
    }
    let before = serde_yaml::to_value(&config).unwrap();
    let round_trip: crate::CliConfig =
        serde_yaml::from_str(&serde_yaml::to_string(&config).unwrap()).unwrap();
    assert_eq!(before, serde_yaml::to_value(&round_trip).unwrap());
}

#[test]
fn explicit_schemes_round_trip_with_partial_signers() {
    let mut generator = aptos_keygen::KeyGen::from_seed([9; 32]);
    let ed = AccountPrivateKey::Ed25519(generator.generate_ed25519_private_key());
    let ed_public = ed.public_key();
    let pq = AccountPrivateKey::SlhDsaSha2_128s(generator.generate_slh_dsa_sha2_128s_private_key());
    let pq_public = pq.public_key();
    let ed2 = AccountPrivateKey::Ed25519(generator.generate_ed25519_private_key());
    let legacy_auth = ProfileAuthentication::Ed25519 {
        public_key: ed_public.clone(),
    }
    .authentication_key()
    .unwrap();
    let single_auth = ProfileAuthentication::SingleKey {
        public_key: ed_public.clone(),
    }
    .authentication_key()
    .unwrap();
    assert_ne!(legacy_auth, single_auth);
    let schemes = vec![
        ProfileAuthentication::Ed25519 {
            public_key: ed_public.clone(),
        },
        ProfileAuthentication::SingleKey {
            public_key: ed_public.clone(),
        },
        ProfileAuthentication::MultiEd25519 {
            public_keys: vec![ed_public.clone(), ed2.public_key()],
            threshold: 2,
        },
        ProfileAuthentication::MultiKey {
            public_keys: vec![ed_public, pq_public],
            threshold: 2,
        },
    ];
    for authentication in schemes {
        let profile = ProfileConfig {
            account: Some(AccountAddress::ONE),
            authentication: Some(authentication),
            ..ProfileConfig::default()
        };
        profile.validate().unwrap();
        let yaml = serde_yaml::to_string(&profile).unwrap();
        let parsed: ProfileConfig = serde_yaml::from_str(&yaml).unwrap();
        parsed.validate().unwrap();
        assert_eq!(
            serde_yaml::to_value(&parsed).unwrap(),
            serde_yaml::to_value(&profile).unwrap()
        );
    }
    let profile = ProfileConfig {
        account: Some(AccountAddress::ONE),
        authentication: Some(ProfileAuthentication::MultiKey {
            public_keys: vec![ed.public_key(), pq.public_key()],
            threshold: 2,
        }),
        signers: vec![ProfileSigner {
            public_key_index: 0,
            source: ProfileSignerSource::LocalKey { private_key: ed },
        }],
        ..ProfileConfig::default()
    };
    profile.validate().unwrap(); // One local signer of a 2-of-2 account.
    assert!(!format!("{profile:?}").contains("ed25519-priv-"));
}

#[test]
fn explicit_profile_rejects_invalid_bindings_and_legacy_conflicts() {
    let mut generator = aptos_keygen::KeyGen::from_seed([10; 32]);
    let ed = AccountPrivateKey::Ed25519(generator.generate_ed25519_private_key());
    let other = AccountPrivateKey::Ed25519(generator.generate_ed25519_private_key());
    let third = AccountPrivateKey::Ed25519(generator.generate_ed25519_private_key());
    let mut profile = ProfileConfig {
        account: Some(AccountAddress::ONE),
        authentication: Some(ProfileAuthentication::Ed25519 {
            public_key: ed.public_key(),
        }),
        signers: vec![ProfileSigner {
            public_key_index: 0,
            source: ProfileSignerSource::LocalKey { private_key: other },
        }],
        ..ProfileConfig::default()
    };
    assert!(profile.validate().is_err());
    profile.signers.clear();
    profile.validate().unwrap();
    // A legacy key may stay next to the authentication only if it is one of its keys.
    profile.private_key = Some(third);
    assert!(profile.validate().is_err());
    profile.private_key = Some(ed);
    profile.validate().unwrap();
    profile.derivation_path = Some("m/44'/637'/0'/0'/0'".to_string());
    assert!(profile.validate().is_err());
}

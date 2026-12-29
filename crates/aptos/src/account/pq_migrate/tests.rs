// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

use super::{
    profile::{add_hybrid_authentication, check_signs_for_account},
    profile_ed25519_key, rotation_to_hybrid,
};
use aptos_cli_common::{AccountPrivateKey, HybridPrivateKey, ProfileConfig};
use aptos_crypto::{ed25519::Ed25519PrivateKey, Uniform};
use aptos_types::{account_address::AccountAddress, transaction::TransactionPayload};
use rand::rngs::OsRng;

/// A profile of the RFC 8032 test 1 Ed25519 key, as `aptos init` saves it.
const LEGACY_PROFILE: &str = r#"network: Devnet
private_key: ed25519-priv-0x9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60
public_key: ed25519-pub-0xd75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a
account: 63c5215e87770d17b9f4cd47c777e322f4eb152cfd2054c1080fd9d57c48913b
rest_url: "https://api.devnet.aptoslabs.com"
faucet_url: "https://faucet.devnet.aptoslabs.com"
"#;

/// `LEGACY_PROFILE` after `aptos account pq-migrate`.
const MIGRATED_PROFILE: &str = r#"network: Devnet
private_key: ed25519-priv-0x9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60
public_key: ed25519-pub-0xd75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a
account: 63c5215e87770d17b9f4cd47c777e322f4eb152cfd2054c1080fd9d57c48913b
authentication:
  type: hybrid
  derivation_scheme: ed25519-hkdf-sha512-v1
rest_url: "https://api.devnet.aptoslabs.com"
faucet_url: "https://faucet.devnet.aptoslabs.com"
"#;

fn parse(yaml: &str) -> ProfileConfig {
    serde_yaml::from_str(yaml).expect("The profile parses")
}

fn to_yaml(profile: &ProfileConfig) -> String {
    let yaml = serde_yaml::to_string(profile).expect("The profile serializes");
    yaml.trim_start_matches("---\n").to_string()
}

/// A legacy profile of a new Ed25519 key for the account at `address`.
fn new_legacy_profile(address: AccountAddress) -> ProfileConfig {
    let private_key = AccountPrivateKey::Ed25519(Ed25519PrivateKey::generate(&mut OsRng));
    ProfileConfig {
        public_key: Some(private_key.public_key()),
        private_key: Some(private_key),
        account: Some(address),
        ..ProfileConfig::default()
    }
}

fn hybrid_public_key_of(profile: &ProfileConfig) -> aptos_cli_common::HybridPublicKey {
    let Some(AccountPrivateKey::Ed25519(key)) = &profile.private_key else {
        panic!("The profile has an Ed25519 key");
    };
    HybridPrivateKey::derive(key).unwrap().public_key()
}

#[test]
fn migration_only_adds_authentication_after_account() {
    let mut profile = parse(LEGACY_PROFILE);
    let address = profile.account.unwrap();

    assert!(add_hybrid_authentication(&mut profile, address));
    assert_eq!(to_yaml(&profile), MIGRATED_PROFILE);
    assert!(!add_hybrid_authentication(&mut profile, address));
}

#[test]
fn migrated_profile_signs_only_for_its_own_keys_and_address() {
    let address = AccountAddress::random();
    let mut profile = new_legacy_profile(address);
    let public_key = hybrid_public_key_of(&profile);
    let not_rotated = |result: Result<(), _>| {
        let error = format!("{}", result.unwrap_err());
        assert!(error.contains("the account was not rotated"), "{error}");
    };
    not_rotated(check_signs_for_account(&profile, address, &public_key));

    add_hybrid_authentication(&mut profile, address);
    check_signs_for_account(&profile, address, &public_key).unwrap();
    let other_key = hybrid_public_key_of(&new_legacy_profile(address));
    not_rotated(check_signs_for_account(&profile, address, &other_key));
    let other_address = AccountAddress::random();
    not_rotated(check_signs_for_account(
        &profile,
        other_address,
        &public_key,
    ));
}

#[test]
fn the_ed25519_key_is_the_legacy_private_key_before_and_after_migration() {
    for yaml in [LEGACY_PROFILE, MIGRATED_PROFILE] {
        let profile = parse(yaml);
        let expected = (profile.public_key.clone(), profile.account);
        let (key, account) = profile_ed25519_key(profile).unwrap();
        assert_eq!((Some(key.public_key()), account), expected);
    }
}

#[test]
fn a_profile_without_a_local_key_is_refused() {
    let ledger = ProfileConfig {
        private_key: None,
        derivation_path: Some("m/44'/637'/0'/0'/0'".to_string()),
        ..parse(LEGACY_PROFILE)
    };
    let watch_only = ProfileConfig {
        private_key: None,
        ..parse(LEGACY_PROFILE)
    };
    for profile in [ledger, watch_only] {
        let error = profile_ed25519_key(profile).unwrap_err().to_string();
        assert!(
            error.contains("Ledger device cannot be migrated"),
            "{error}"
        );
    }
}

#[test]
fn rotation_gives_the_chain_the_multi_key_bcs() {
    let public_key = hybrid_public_key_of(&parse(LEGACY_PROFILE));

    let TransactionPayload::EntryFunction(function) = rotation_to_hybrid(&public_key) else {
        panic!("The rotation is an entry function");
    };
    assert_eq!(
        function.function().as_str(),
        "rotate_authentication_key_from_public_key"
    );
    // `Scheme::MultiKey`, then the BCS of the 2-of-2 MultiKey.
    assert_eq!(function.args(), [
        bcs::to_bytes(&3u8).unwrap(),
        bcs::to_bytes(&public_key.multi_key().to_bytes()).unwrap(),
    ]);
}

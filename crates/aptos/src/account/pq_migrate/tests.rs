// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

use super::profile_ed25519_key;
use crate::account::key_rotation::check_signs_for_account;
use aptos_cli_common::{AccountPrivateKey, HybridPrivateKey, ProfileConfig};
use aptos_crypto::{ed25519::Ed25519PrivateKey, Uniform};
use aptos_types::account_address::AccountAddress;
use rand::rngs::OsRng;

fn new_hybrid_key() -> HybridPrivateKey {
    HybridPrivateKey::derive(&Ed25519PrivateKey::generate(&mut OsRng))
        .expect("Deriving from a new Ed25519 key succeeds")
}

#[test]
fn migrated_profile_signs_only_for_its_own_keys_and_address() {
    let key = new_hybrid_key();
    let public_key = key.public_key();
    let address = AccountAddress::random();
    let mut profile = ProfileConfig::default();
    profile.add_hybrid_key(key, address).unwrap();

    check_signs_for_account(&profile, address, &public_key.multi_key()).unwrap();

    let other_public_key = new_hybrid_key().public_key();
    let error = check_signs_for_account(&profile, address, &other_public_key.multi_key())
        .unwrap_err()
        .to_string();
    assert!(error.contains("the account was not rotated"), "{error}");
    let error =
        check_signs_for_account(&profile, AccountAddress::random(), &public_key.multi_key())
            .unwrap_err()
            .to_string();
    assert!(error.contains("the account was not rotated"), "{error}");
}

fn ed25519_key(bytes: &[u8; 32]) -> Ed25519PrivateKey {
    Ed25519PrivateKey::try_from(bytes.as_slice()).expect("Valid key bytes")
}

/// A legacy profile of the Ed25519 key `bytes` for the account at `address`.
fn legacy_profile(bytes: &[u8; 32], address: AccountAddress) -> ProfileConfig {
    let private_key = AccountPrivateKey::Ed25519(ed25519_key(bytes));
    ProfileConfig {
        public_key: Some(private_key.public_key()),
        private_key: Some(private_key),
        account: Some(address),
        ..ProfileConfig::default()
    }
}

fn ed25519_bytes(key: AccountPrivateKey) -> [u8; 32] {
    key.try_into_ed25519("test")
        .expect("An Ed25519 key")
        .to_bytes()
}

#[test]
fn the_ed25519_key_is_the_legacy_private_key_before_and_after_migration() {
    let bytes = Ed25519PrivateKey::generate(&mut OsRng).to_bytes();
    let address = AccountAddress::random();
    let mut migrated = legacy_profile(&bytes, address);
    let hybrid_key = HybridPrivateKey::derive(&ed25519_key(&bytes)).unwrap();
    migrated.add_hybrid_key(hybrid_key, address).unwrap();

    for profile in [legacy_profile(&bytes, address), migrated] {
        let (key, key_address) = profile_ed25519_key(profile, None).unwrap();
        assert_eq!(ed25519_bytes(key), bytes);
        assert_eq!(key_address, address);
    }
    let other = AccountAddress::random();
    let profile = legacy_profile(&bytes, address);
    assert_eq!(profile_ed25519_key(profile, Some(other)).unwrap().1, other);
}

#[test]
fn a_profile_without_a_local_ed25519_key_is_refused() {
    let bytes = Ed25519PrivateKey::generate(&mut OsRng).to_bytes();
    let ledger = ProfileConfig {
        private_key: None,
        derivation_path: Some("m/44'/637'/0'/0'/0'".to_string()),
        ..legacy_profile(&bytes, AccountAddress::random())
    };
    let watch_only = ProfileConfig {
        private_key: None,
        ..legacy_profile(&bytes, AccountAddress::random())
    };

    for profile in [ledger, watch_only] {
        let error = profile_ed25519_key(profile, None).unwrap_err().to_string();
        assert!(
            error.contains("Ledger device cannot be migrated"),
            "{error}"
        );
    }
}

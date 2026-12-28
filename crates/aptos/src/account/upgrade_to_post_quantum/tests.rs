// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

use super::profile::check_signs_for_account;
use aptos_cli_common::{HybridPrivateKey, ProfileConfig};
use aptos_crypto::{ed25519::Ed25519PrivateKey, Uniform};
use aptos_types::account_address::AccountAddress;
use rand::rngs::OsRng;

fn new_hybrid_key() -> HybridPrivateKey {
    HybridPrivateKey::derive(&Ed25519PrivateKey::generate(&mut OsRng))
        .expect("Deriving from a new Ed25519 key succeeds")
}

#[test]
fn upgraded_profile_signs_only_for_its_own_keys_and_address() {
    let key = new_hybrid_key();
    let public_key = key.public_key();
    let address = AccountAddress::random();
    let mut profile = ProfileConfig::default();
    profile.set_hybrid_key(key, address);

    check_signs_for_account(&profile, address, &public_key).unwrap();

    let other_public_key = new_hybrid_key().public_key();
    let error = check_signs_for_account(&profile, address, &other_public_key)
        .unwrap_err()
        .to_string();
    assert!(error.contains("the account was not rotated"), "{error}");
    let error = check_signs_for_account(&profile, AccountAddress::random(), &public_key)
        .unwrap_err()
        .to_string();
    assert!(error.contains("the account was not rotated"), "{error}");
}

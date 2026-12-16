// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

use super::{assert_profile_round_trips, ml_dsa_key, slh_dsa_key};
use crate::{AccountPrivateKey, AccountPublicKey, ProfileConfig};
use aptos_crypto::{ed25519::Ed25519PrivateKey, PrivateKey, ValidCryptoMaterialStringExt};

#[test]
fn slh_dsa_profile_round_trips() {
    assert_profile_round_trips(AccountPrivateKey::SlhDsaSha2_128s(slh_dsa_key()));
}

#[test]
fn ml_dsa_44_profile_round_trips() {
    assert_profile_round_trips(AccountPrivateKey::MlDsa44(ml_dsa_key()));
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

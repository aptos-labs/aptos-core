// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

mod parse;
mod profile_config;

use crate::{AccountPrivateKey, AccountPublicKey, PrivateKeyInputOptions, ProfileConfig};
use aptos_crypto::{encoding_type::EncodingType, ml_dsa_44, slh_dsa_sha2_128s};
use aptos_types::transaction::authenticator::{AnyPublicKey, AuthenticationKey};

fn slh_dsa_key() -> slh_dsa_sha2_128s::PrivateKey {
    let bytes = [7u8; slh_dsa_sha2_128s::PRIVATE_KEY_LENGTH];
    slh_dsa_sha2_128s::PrivateKey::try_from(bytes.as_slice()).unwrap()
}

fn ml_dsa_key() -> ml_dsa_44::PrivateKey {
    let bytes = [7u8; ml_dsa_44::PRIVATE_KEY_LENGTH];
    ml_dsa_44::PrivateKey::try_from(bytes.as_slice()).unwrap()
}

/// Asserts that `--private-key` with the AIP-80 string of `key` parses to `key`.
fn assert_private_key_parses(key: AccountPrivateKey) {
    let aip_80 = key.to_aip_80_string().unwrap();
    let options = PrivateKeyInputOptions {
        private_key_file: None,
        private_key: Some(aip_80.clone()),
    };

    let parsed = options.extract_private_key_cli(EncodingType::Hex).unwrap();

    // The AIP-80 prefix names the key type, so equal strings mean equal keys.
    assert_eq!(parsed.unwrap().to_aip_80_string().unwrap(), aip_80);
}

/// Asserts that the AIP-80 string of `key` parses to `key`, whose address is
/// that of the `SingleKey` account of `any_public_key`.
fn assert_public_key_parses(key: AccountPublicKey, any_public_key: AnyPublicKey) {
    let parsed = AccountPublicKey::from_aip_80_str(&key.to_aip_80_string().unwrap());

    let parsed = parsed.unwrap();
    let auth_key = AuthenticationKey::any_key(any_public_key);
    assert_eq!(parsed.account_address(), auth_key.account_address());
    assert_eq!(parsed, key);
}

/// Asserts that a profile with `private_key` round trips through YAML in AIP-80 form.
fn assert_profile_round_trips(private_key: AccountPrivateKey) {
    let private_key_aip_80 = private_key.to_aip_80_string().unwrap();
    let public_key = private_key.public_key();
    let profile = ProfileConfig {
        private_key: Some(private_key),
        public_key: Some(public_key.clone()),
        account: Some(public_key.account_address()),
        ..ProfileConfig::default()
    };

    let yaml = serde_yaml::to_string(&profile).unwrap();
    let parsed: ProfileConfig = serde_yaml::from_str(&yaml).unwrap();

    assert!(yaml.contains(&private_key_aip_80));
    assert!(yaml.contains(&public_key.to_aip_80_string().unwrap()));
    let parsed_private_key = parsed.private_key.unwrap().to_aip_80_string().unwrap();
    assert_eq!(parsed_private_key, private_key_aip_80);
    assert_eq!(parsed.public_key, Some(public_key));
    assert_eq!(parsed.account, profile.account);
}

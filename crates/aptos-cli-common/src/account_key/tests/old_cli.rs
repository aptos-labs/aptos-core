// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! What a CLI from before aptos-labs/aptos-core#21279 reads from a migrated profile.

use super::{vector_1_address, VECTOR_1, VECTOR_1_MIGRATED_PROFILE};
use crate::{utils::deserialize_address_str, Network};
use aptos_crypto::{
    ed25519::{Ed25519PrivateKey, Ed25519PublicKey},
    PrivateKey, ValidCryptoMaterial, ValidCryptoMaterialStringExt,
};
use move_core_types::account_address::AccountAddress;
use serde::{Deserialize, Deserializer};
use std::collections::BTreeMap;

/// `CliConfig` of the CLI before #21279.
#[derive(Deserialize)]
struct OldCliConfig {
    profiles: Option<BTreeMap<String, OldProfileConfig>>,
}

/// `ProfileConfig` of the CLI before #21279: Ed25519 keys only, no `authentication` or
/// `signers`, and no `deny_unknown_fields`. `public_key` and `account` must be present.
#[derive(Deserialize)]
#[allow(dead_code)]
struct OldProfileConfig {
    network: Option<Network>,
    #[serde(default, deserialize_with = "deserialize_material_with_prefix")]
    private_key: Option<Ed25519PrivateKey>,
    #[serde(deserialize_with = "deserialize_material_with_prefix")]
    public_key: Option<Ed25519PublicKey>,
    #[serde(deserialize_with = "deserialize_address_str")]
    account: Option<AccountAddress>,
    rest_url: Option<String>,
    faucet_url: Option<String>,
    derivation_path: Option<String>,
}

/// The deserializer of keys in the CLI before #21279.
fn deserialize_material_with_prefix<'de, D: Deserializer<'de>, T: ValidCryptoMaterial>(
    deserializer: D,
) -> Result<Option<T>, D::Error> {
    use serde::de::Error;
    let encoded: Option<String> = Option::deserialize(deserializer)?;
    encoded.map_or(Ok(None), |encoded| {
        T::from_encoded_string(&encoded)
            .map(Some)
            .map_err(D::Error::custom)
    })
}

/// `profile` as the `default` profile of a `config.yaml`.
fn config_with_default_profile(profile: &str) -> String {
    let indented: String = profile
        .lines()
        .map(|line| format!("    {line}\n"))
        .collect();
    format!("---\nprofiles:\n  default:\n{indented}")
}

#[test]
fn old_cli_reads_the_ed25519_key_of_a_migrated_profile() {
    let config = config_with_default_profile(VECTOR_1_MIGRATED_PROFILE);

    let mut old: OldCliConfig = serde_yaml::from_str(&config).unwrap();

    let profile = old.profiles.as_mut().unwrap().remove("default").unwrap();
    let expected = Ed25519PrivateKey::from_encoded_string(VECTOR_1.ed25519_private_key).unwrap();
    let private_key = profile.private_key.unwrap();
    assert_eq!(private_key.to_bytes(), expected.to_bytes());
    assert_eq!(profile.public_key, Some(expected.public_key()));
    assert_eq!(profile.account, Some(vector_1_address()));
}

/// Why the migrated profile keeps the legacy `public_key`: without it, an older CLI fails to
/// load the whole file, with every profile in it.
#[test]
fn old_cli_cannot_load_a_profile_without_the_legacy_public_key() {
    let profile: String = VECTOR_1_MIGRATED_PROFILE
        .lines()
        .filter(|line| !line.starts_with("public_key:"))
        .map(|line| format!("{line}\n"))
        .collect();

    let result = serde_yaml::from_str::<OldCliConfig>(&config_with_default_profile(&profile));

    let error = result
        .err()
        .expect("The old CLI needs `public_key`")
        .to_string();
    assert!(error.contains("missing field `public_key`"), "{error}");
}

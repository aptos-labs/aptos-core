// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! `aptos account pq-migrate`, and signing with a profile for the post-quantum account that it
//! migrates an Ed25519 account to.
//!
//! The tests save profiles to `.aptos/config.yaml` in the current directory, as `aptos init`
//! does, each under a name of its own.

mod disabled;
mod migrate;

use super::single_key_account::generate_key;
use aptos_cli_common::{CliConfig, ConfigSearchMode, HybridPrivateKey, ProfileConfig};
use aptos_crypto::{ed25519::Ed25519PrivateKey, PrivateKey, ValidCryptoMaterialStringExt};
use aptos_forge::AptosPublicInfo;
use aptos_types::transaction::authenticator::AuthenticationKey;
use move_core_types::account_address::AccountAddress;
use tempfile::TempDir;

const TRANSFER_AMOUNT: u64 = 100;

/// An Ed25519 account that the tests migrate.
struct Ed25519Account {
    address: AccountAddress,
    /// The file with the Ed25519 private key.
    key_file: String,
    /// The authentication key of the account once migrated.
    migrated_auth_key: AuthenticationKey,
}

/// Generates an Ed25519 key pair with the CLI and funds its address, without creating its
/// `Account` resource, as for a stateless account (AIP-115).
async fn fund_ed25519_account(info: &mut AptosPublicInfo, key_dir: &TempDir) -> Ed25519Account {
    let key_file = key_dir.path().join("ed25519").display().to_string();
    generate_key("ed25519", &key_file).await;
    let encoded = std::fs::read_to_string(&key_file).unwrap();
    let ed25519_key = Ed25519PrivateKey::from_encoded_string(encoded.trim()).unwrap();
    let address = AuthenticationKey::ed25519(&ed25519_key.public_key()).account_address();
    info.mint(address, 10_000_000_000).await.unwrap();

    let hybrid_key = HybridPrivateKey::derive(&ed25519_key).unwrap();
    Ed25519Account {
        address,
        key_file,
        migrated_auth_key: hybrid_key.public_key().authentication_key(),
    }
}

/// The arguments of `aptos init` that save profile `profile` with the key in `key_file`.
fn init_args(info: &AptosPublicInfo, key_file: &str, profile: &str) -> String {
    format!(
        "init --network custom --rest-url {} --skip-faucet --private-key-file {key_file} \
         --profile {profile} --assume-yes",
        info.url()
    )
}

/// The arguments of `aptos account pq-migrate` with `account`'s key file.
fn key_file_migrate_args(info: &AptosPublicInfo, account: &Ed25519Account) -> String {
    format!(
        "account pq-migrate --private-key-file {} --url {} --assume-yes",
        account.key_file,
        info.url()
    )
}

/// The arguments of a transfer signed with `signer`.
fn transfer_args(signer: &str) -> String {
    format!(
        "account transfer --account {} --amount {TRANSFER_AMOUNT} {signer} --assume-yes",
        AccountAddress::random()
    )
}

/// Profile `name` as saved in `.aptos/config.yaml` in the current directory.
fn saved_profile(name: &str) -> ProfileConfig {
    CliConfig::load_profile(Some(name), ConfigSearchMode::CurrentDir)
        .unwrap()
        .unwrap_or_else(|| panic!("Profile {name} is saved"))
}

/// The YAML of `field` of profile `name`.
fn saved_field(name: &str, field: &str) -> serde_yaml::Value {
    serde_yaml::to_value(saved_profile(name)).unwrap()[field].clone()
}

async fn auth_key(info: &AptosPublicInfo, address: AccountAddress) -> AuthenticationKey {
    let account = info.client().get_account(address).await.unwrap();
    account.into_inner().authentication_key
}

async fn sequence_number(info: &AptosPublicInfo, address: AccountAddress) -> u64 {
    let account = info.client().get_account(address).await.unwrap();
    account.into_inner().sequence_number
}

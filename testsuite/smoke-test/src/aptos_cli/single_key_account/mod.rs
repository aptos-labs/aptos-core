// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

mod rotation;
mod transfer;

use aptos::Tool;
use aptos_crypto::{ml_dsa_44, slh_dsa_sha2_128s, ValidCryptoMaterialStringExt};
use aptos_types::{on_chain_config::FeatureFlag, transaction::authenticator::AnyPublicKey};
use clap::Parser;
use serde_json::Value;

/// A post-quantum key type that a `SingleKey` account can use.
struct PqKeyType {
    /// The `--key-type` of `aptos key generate`.
    name: &'static str,
    /// The feature flag that enables the key type.
    flag: FeatureFlag,
    /// Parses a public key that `aptos key generate` writes.
    parse_public_key: fn(&str) -> AnyPublicKey,
}

const PQ_KEY_TYPES: [PqKeyType; 2] = [
    PqKeyType {
        name: "slh-dsa-sha2-128s",
        flag: FeatureFlag::SLH_DSA_SHA2_128S_SIGNATURE,
        parse_public_key: |encoded| {
            AnyPublicKey::slh_dsa_sha2_128s(
                slh_dsa_sha2_128s::PublicKey::from_encoded_string(encoded).unwrap(),
            )
        },
    },
    PqKeyType {
        name: "ml-dsa-44",
        flag: FeatureFlag::ML_DSA_44_SIGNATURE,
        parse_public_key: |encoded| {
            AnyPublicKey::ml_dsa_44(ml_dsa_44::PublicKey::from_encoded_string(encoded).unwrap())
        },
    },
];

/// Generates a `key_type` key pair into `key_file` and `{key_file}.pub` with the CLI, and
/// returns the encoded public key.
pub(super) async fn generate_key(key_type: &str, key_file: &str) -> String {
    run(&format!(
        "key generate --key-type {key_type} --output-file {key_file} --assume-yes"
    ))
    .await;
    std::fs::read_to_string(format!("{key_file}.pub")).unwrap()
}

/// Runs `aptos <args>` and returns the `Result` of its JSON output.
pub(super) async fn run(args: &str) -> Value {
    try_run(args)
        .await
        .unwrap_or_else(|err| panic!("`aptos {args}` failed: {err}"))
}

/// Runs `aptos <args>` and returns the `Result` of its JSON output, or its error.
pub(super) async fn try_run(args: &str) -> Result<Value, String> {
    let tool = Tool::try_parse_from(["aptos"].into_iter().chain(args.split_whitespace())).unwrap();
    let output = tool.execute().await?;
    let mut output: Value = serde_json::from_str(&output).unwrap();
    Ok(output["Result"].take())
}

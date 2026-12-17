// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

mod rotation;
mod transfer;

use aptos::Tool;
use clap::Parser;
use serde_json::Value;

/// Generates a `key_type` key pair into `key_file` and `{key_file}.pub` with the CLI, and
/// returns the encoded public key.
async fn generate_key(key_type: &str, key_file: &str) -> String {
    run(&format!(
        "key generate --key-type {key_type} --output-file {key_file} --assume-yes"
    ))
    .await;
    std::fs::read_to_string(format!("{key_file}.pub")).unwrap()
}

/// Runs `aptos <args>` and returns the `Result` of its JSON output.
async fn run(args: &str) -> Value {
    try_run(args)
        .await
        .unwrap_or_else(|err| panic!("`aptos {args}` failed: {err}"))
}

/// Runs `aptos <args>` and returns the `Result` of its JSON output, or its error.
async fn try_run(args: &str) -> Result<Value, String> {
    let tool = Tool::try_parse_from(["aptos"].into_iter().chain(args.split_whitespace())).unwrap();
    let output = tool.execute().await?;
    let mut output: Value = serde_json::from_str(&output).unwrap();
    Ok(output["Result"].take())
}

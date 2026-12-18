// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Offline policy check for a typed unsigned REST entry-function request.
//! cargo run -p aptos --example entry_function_review -- request.json policy.json now_secs

use anyhow::{Context, Result, ensure};
use aptos_api_types::{Address, EntryFunctionPayload, TransactionPayload, UserTransactionRequest, VerifyInput};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{env, fs::File, io::Read};

const MAX_BYTES: usize = 1024 * 1024;

#[derive(Deserialize)]
struct Policy {
    sender: Address,
    approved_payload: EntryFunctionPayload,
    max_gas_cost_octas: String,
    max_validity_secs: u64,
}

fn review(request: &UserTransactionRequest, policy: &Policy, now: u64) -> Result<Value> {
    ensure!(request.sender == policy.sender, "unexpected sender");
    ensure!(request.signature.is_none(), "expected an unsigned request");
    ensure!(request.txn_limits_request.is_none(), "higher transaction limits require separate review");
    let TransactionPayload::EntryFunctionPayload(payload) = &request.payload else {
        anyhow::bail!("expected a single entry function");
    };
    payload.verify()?;
    ensure!(payload == &policy.approved_payload, "payload differs from approved payload");
    let expiry = request.expiration_timestamp_secs.0;
    ensure!(expiry > now && expiry - now <= policy.max_validity_secs, "expiration outside review window");
    let max_gas_cost = u128::from(request.max_gas_amount.0) * u128::from(request.gas_unit_price.0);
    let ceiling = policy.max_gas_cost_octas.parse::<u128>().context("invalid policy cost")?;
    ensure!(max_gas_cost <= ceiling, "gas cost exceeds review ceiling");

    Ok(json!({
        "version": 1,
        "status": "policy_match",
        "sender": request.sender,
        "payload": payload,
        "sequence_number": request.sequence_number.0.to_string(),
        "replay_protection_nonce": request.replay_protection_nonce.map(|nonce| nonce.0.to_string()),
        "expiration_timestamp_secs": expiry.to_string(),
        "maximum_gas_cost_octas": max_gas_cost.to_string(),
        "simulation": "not_performed",
        "authorization": "not_performed",
    }))
}

fn read<T: serde::de::DeserializeOwned>(path: &str) -> Result<T> {
    let mut bytes = Vec::new();
    File::open(path)?.take((MAX_BYTES + 1) as u64).read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= MAX_BYTES, "input too large");
    Ok(serde_json::from_slice(&bytes)?)
}

fn main() -> Result<()> {
    let args: Vec<String> = env::args().skip(1).collect();
    ensure!(args.len() == 3, "usage: entry_function_review request.json policy.json now_secs");
    let request = read(&args[0])?;
    let policy = read(&args[1])?;
    let now = args[2].parse::<u64>().context("invalid trusted current time")?;
    println!("{}", serde_json::to_string_pretty(&review(&request, &policy, now)?)?);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> (UserTransactionRequest, Policy) {
        let payload = json!({
            "type": "entry_function_payload",
            "function": "0x1::aptos_account::transfer",
            "type_arguments": [],
            "arguments": ["0x2", "10"]
        });
        let request = serde_json::from_value(json!({
            "sender": "0x1",
            "sequence_number": "5",
            "max_gas_amount": "100",
            "gas_unit_price": "2",
            "expiration_timestamp_secs": "110",
            "payload": payload,
            "replay_protection_nonce": null
        })).unwrap();
        let policy = serde_json::from_value(json!({
            "sender": "0x1",
            "approved_payload": payload,
            "max_gas_cost_octas": "200",
            "max_validity_secs": 10
        })).unwrap();
        (request, policy)
    }

    #[test]
    fn matches_exact_payload_cost_and_expiry() {
        let (mut request, policy) = fixture();
        assert_eq!(review(&request, &policy, 100).unwrap()["maximum_gas_cost_octas"], "200");
        assert!(review(&request, &policy, 99).is_err());
        assert!(review(&request, &policy, 110).is_err());
        request.gas_unit_price.0 = 3;
        assert!(review(&request, &policy, 100).is_err());
    }

    #[test]
    fn rejects_changed_arguments() {
        let (mut request, policy) = fixture();
        let TransactionPayload::EntryFunctionPayload(payload) = &mut request.payload else {
            panic!("fixture expected entry function");
        };
        payload.arguments[1] = json!("11");
        assert!(review(&request, &policy, 100).is_err());
    }
}

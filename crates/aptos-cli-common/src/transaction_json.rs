// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Reading the REST API's JSON for a transaction the CLI simulated or submitted.
//!
//! The API's JSON for a `single_sender` signature does not decode in the Rust
//! client, so for a `SingleKey` sender the CLI drops the `signature` field
//! before decoding. Everything else in the JSON is read as for other senders.
//!
//! This module works around that API JSON decoding bug, and can go once
//! aptos-labs/aptos-core#21285 is fixed.

use crate::{AccountPublicKey, CliError, CliTypedResult};
use aptos_rest_client::{aptos_api_types::UserTransaction, Client, Transaction};
use aptos_types::transaction::SignedTransaction;
use serde::de::DeserializeOwned;
use serde_json::Value;

/// Whether the JSON for transactions signed by `key` is decoded without its signature.
fn decodes_without_signature(key: &AccountPublicKey) -> bool {
    match key {
        AccountPublicKey::Ed25519(_) => false,
        AccountPublicKey::SlhDsaSha2_128s(_) | AccountPublicKey::MlDsa44(_) => true,
    }
}

/// Simulates `txn`, signed by `sender_key`, with an estimated max gas amount.
pub async fn simulate_with_gas_estimation(
    client: &Client,
    sender_key: &AccountPublicKey,
    txn: &SignedTransaction,
) -> CliTypedResult<Vec<UserTransaction>> {
    if !decodes_without_signature(sender_key) {
        let response = client.simulate_with_gas_estimation(txn, true, false);
        return Ok(response.await?.into_inner());
    }
    let response = client.simulate_with_gas_estimation_json(txn, true, false);
    decode_without_signature(response.await?.into_inner())
}

/// Waits for `txn`, signed by `sender_key`, to commit.
pub async fn wait_for_signed_transaction(
    client: &Client,
    sender_key: &AccountPublicKey,
    txn: &SignedTransaction,
) -> CliTypedResult<Transaction> {
    if !decodes_without_signature(sender_key) {
        return Ok(client.wait_for_signed_transaction(txn).await?.into_inner());
    }
    // Waiting reads BCS, which decodes; the result is then read once as JSON.
    let committed = client.wait_for_signed_transaction_bcs(txn).await?;
    let response = client.get_transaction_by_version_json(committed.inner().version);
    decode_without_signature(response.await?.into_inner())
}

/// Decodes the API's JSON for a transaction, or for a list of them, after
/// dropping each transaction's `signature`.
fn decode_without_signature<T: DeserializeOwned>(mut json: Value) -> CliTypedResult<T> {
    if let Some(txns) = json.as_array_mut() {
        txns.iter_mut().for_each(drop_signature);
    }
    drop_signature(&mut json);
    serde_json::from_value(json)
        .map_err(|err| CliError::UnableToParse("transaction JSON", err.to_string()))
}

fn drop_signature(txn: &mut Value) {
    if let Some(fields) = txn.as_object_mut() {
        fields.remove("signature");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// A committed transaction as the API returns it for an SLH-DSA-SHA2-128s
    /// sender, with the signature hex shortened.
    fn single_sender_txn() -> Value {
        json!({
            "type": "user_transaction",
            "version": "25",
            "hash": "0x39617c50f68ec2dcaf4dabdc2b783ae339fa74c52ceb64deaf058ffa7b474540",
            "state_change_hash": "0xcec2684b2dc24dc3b24269ae9809279d0d0bade77ac0c013f9fe5dcd0c9cdcb7",
            "event_root_hash": "0x2185356bf990efaf55467541fe0c16afab09fe84eaf34302d3751de6798e2e0a",
            "state_checkpoint_hash": null,
            "gas_used": "1000233",
            "success": true,
            "vm_status": "Executed successfully",
            "accumulator_root_hash": "0x6b7e908445182380981b238b6fe9ec5023375a9d10d3ece1d2039a12a349431f",
            "changes": [],
            "sender": "0x9c7e5f082dfb9a5c843f82206e59f32cd6d075cbdc79c338be6bb282a21bc772",
            "sequence_number": "0",
            "max_gas_amount": "1500349",
            "gas_unit_price": "100",
            "expiration_timestamp_secs": "1797532845",
            "payload": {
                "function": "0x1::aptos_account::transfer",
                "type_arguments": [],
                "arguments": ["0x56d67d5f3cfd1af7e4864f68f9d23a0f83186ca04029f8cdb33d940592649e54", "100"],
                "type": "entry_function_payload"
            },
            "signature": {
                "public_key": {
                    "value": "0x70f1bc2ea81491a4dc2821b1ec2a589b684981561d81b4b4a375029cc908c975",
                    "type": "slh_dsa__sha2_128s"
                },
                "signature": { "value": "0x73562e233bf584f7", "type": "slh_dsa__sha2_128s" },
                "type": "single_sender"
            },
            "replay_protection_nonce": null,
            "txn_limits_request": null,
            "events": [],
            "timestamp": "1797532818722936"
        })
    }

    #[test]
    fn decodes_single_sender_json_without_signature() {
        let txn = single_sender_txn();
        let err = serde_json::from_value::<Transaction>(txn.clone()).unwrap_err();
        assert!(err.to_string().contains("missing field `type`"), "{err}");

        let decoded: Transaction = decode_without_signature(txn.clone()).unwrap();
        let Transaction::UserTransaction(committed) = decoded else {
            panic!("expected a user transaction, got {decoded:?}");
        };
        assert!(committed.request.signature.is_none());
        assert_eq!(committed.request.max_gas_amount.0, 1_500_349);
        assert_eq!(committed.info.gas_used.0, 1_000_233);
        assert!(committed.info.success);

        // Simulation returns a list of user transactions without the `type` tag.
        let mut simulated = txn;
        simulated.as_object_mut().unwrap().remove("type");
        let simulated: Vec<UserTransaction> = decode_without_signature(json!([simulated])).unwrap();
        assert_eq!(simulated.len(), 1);
        assert!(simulated[0].request.signature.is_none());
        assert_eq!(simulated[0].info.gas_used.0, 1_000_233);
    }
}

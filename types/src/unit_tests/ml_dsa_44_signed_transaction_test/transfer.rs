// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! The fixed transfer that every vector signs, and its JSON description.

use crate::{
    chain_id::ChainId,
    transaction::{EntryFunction, RawTransaction},
};
use move_core_types::{
    account_address::AccountAddress, identifier::Identifier, language_storage::ModuleId,
};
use serde_json::{json, Value};

const MAX_GAS_AMOUNT: u64 = 200_000;
const GAS_UNIT_PRICE: u64 = 100;
const EXPIRATION_TIMESTAMP_SECS: u64 = 1_900_000_000;
const CHAIN_ID: u8 = 4;

pub(super) fn transfer_txn(sender: AccountAddress, sequence_number: u64) -> RawTransaction {
    let recipient = AccountAddress::from_hex_literal("0xb0b").expect("valid address");
    RawTransaction::new_entry_function(
        sender,
        sequence_number,
        EntryFunction::new(
            ModuleId::new(
                AccountAddress::ONE,
                Identifier::new("aptos_account").unwrap(),
            ),
            Identifier::new("transfer").unwrap(),
            vec![],
            vec![
                bcs::to_bytes(&recipient).unwrap(),
                bcs::to_bytes(&1_000u64).unwrap(),
            ],
        ),
        MAX_GAS_AMOUNT,
        GAS_UNIT_PRICE,
        EXPIRATION_TIMESTAMP_SECS,
        ChainId::new(CHAIN_ID),
    )
}

pub(super) fn txn_fields(raw: &RawTransaction, sequence_number: u64) -> Value {
    // Mirrors the constants in `transfer_txn`.
    json!({
        "sender": format!("0x{}", raw.sender().to_canonical_string()),
        "sequence_number": sequence_number,
        "payload": {
            "function": "0x1::aptos_account::transfer",
            "type_args": [],
            "args": { "recipient": "0xb0b", "amount_u64": 1000 },
        },
        "max_gas_amount": MAX_GAS_AMOUNT,
        "gas_unit_price": GAS_UNIT_PRICE,
        "expiration_timestamp_secs": EXPIRATION_TIMESTAMP_SECS,
        "chain_id": CHAIN_ID,
    })
}

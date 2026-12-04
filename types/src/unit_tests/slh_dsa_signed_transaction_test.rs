// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Cross-SDK signed-transaction vectors for SLH-DSA-SHA2-128s.
//!
//! `test_vectors/slh_dsa_sha2_128s_signed_txn_vectors.json` is produced by this file and is
//! shipped verbatim in the TypeScript, Go, Python, Rust and Java SDKs. It pins, for a fixed
//! transaction, the exact bytes of: the BCS `RawTransaction`, the signing message (domain
//! separator prefix + BCS), the deterministic SLH-DSA signature, the BCS `SignedTransaction`,
//! and the committed transaction hash, for a single-sender, a fee-payer and a MultiKey case.
//!
//! Regenerate (only when intentionally changing the vectors):
//! `UPDATE_SLH_DSA_TXN_VECTORS=1 cargo test -p aptos-types --lib slh_dsa_signed_transaction_vectors_match`

use crate::{
    chain_id::ChainId,
    transaction::{
        authenticator::{
            AccountAuthenticator, AnyPublicKey, AnySignature, AuthenticationKey, MultiKey,
            MultiKeyAuthenticator, SingleKeyAuthenticator, TransactionAuthenticator,
        },
        EntryFunction, RawTransaction, RawTransactionWithData, SignedTransaction,
    },
};
use aptos_crypto::{
    ed25519::{Ed25519PrivateKey, Ed25519PublicKey},
    signing_message, slh_dsa_sha2_128s, SigningKey, ValidCryptoMaterialStringExt,
};
use move_core_types::{
    account_address::AccountAddress, identifier::Identifier, language_storage::ModuleId,
};
use serde_json::{json, Value};

const VECTOR_PATH: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/test_vectors/slh_dsa_sha2_128s_signed_txn_vectors.json"
);

const MAX_GAS_AMOUNT: u64 = 200_000;
const GAS_UNIT_PRICE: u64 = 100;
const EXPIRATION_TIMESTAMP_SECS: u64 = 1_900_000_000;
const CHAIN_ID: u8 = 4;

/// Same seed as `seed_vector` in the shared `slh_dsa_sha2_128s_vectors.json`.
fn slh_key() -> slh_dsa_sha2_128s::PrivateKey {
    let seed: Vec<u8> = (0u8..48).collect();
    slh_dsa_sha2_128s::PrivateKey::try_from(seed.as_slice()).expect("valid 48-byte seed")
}

fn ed25519_key() -> Ed25519PrivateKey {
    let seed: Vec<u8> = (0x40u8..0x60).collect();
    Ed25519PrivateKey::try_from(seed.as_slice()).expect("valid 32-byte seed")
}

fn h(bytes: impl AsRef<[u8]>) -> String {
    hex::encode(bytes)
}

fn transfer_txn(sender: AccountAddress, sequence_number: u64) -> RawTransaction {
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

fn txn_fields(raw: &RawTransaction, sequence_number: u64) -> Value {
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

fn generate() -> Value {
    let slh_sk = slh_key();
    let slh_pk = slh_dsa_sha2_128s::PublicKey::from(&slh_sk);
    let ed_sk = ed25519_key();
    let ed_pk = Ed25519PublicKey::from(&ed_sk);

    let slh_any_pk = AnyPublicKey::slh_dsa_sha2_128s(slh_pk.clone());
    let slh_addr = AuthenticationKey::any_key(slh_any_pk.clone()).account_address();
    let ed_addr = AuthenticationKey::ed25519(&ed_pk).account_address();

    // 1. SingleSender / SingleKey(SLH-DSA).
    let raw = transfer_txn(slh_addr, 7);
    let msg = signing_message(&raw).unwrap();
    let sig = slh_sk.sign(&raw).unwrap();
    let auth = AccountAuthenticator::single_key(SingleKeyAuthenticator::new(
        slh_any_pk.clone(),
        AnySignature::slh_dsa_sha2_128s(sig.clone()),
    ));
    let signed = SignedTransaction::new_signed_transaction(
        raw.clone(),
        TransactionAuthenticator::single_sender(auth.clone()),
    );
    signed
        .verify_signature()
        .expect("single sender must verify");
    let single_sender = json!({
        "description": "SingleSender with a SingleKey SLH-DSA-SHA2-128s sender",
        "transaction": txn_fields(&raw, 7),
        "raw_txn_bcs_hex": h(bcs::to_bytes(&raw).unwrap()),
        "signing_message_hex": h(&msg),
        "sender_signature_hex": h(sig.to_bytes()),
        "account_authenticator_bcs_hex": h(bcs::to_bytes(&auth).unwrap()),
        "signed_txn_bcs_hex": h(bcs::to_bytes(&signed).unwrap()),
        "committed_hash_hex": signed.committed_hash().to_hex_literal(),
    });

    // 2. FeePayer: SLH-DSA sender, legacy Ed25519 fee payer.
    let raw = transfer_txn(slh_addr, 8);
    let with_data = RawTransactionWithData::new_fee_payer(raw.clone(), vec![], ed_addr);
    let msg = signing_message(&with_data).unwrap();
    let sender_sig = slh_sk.sign(&with_data).unwrap();
    let fee_payer_sig = ed_sk.sign(&with_data).unwrap();
    let sender_auth = AccountAuthenticator::single_key(SingleKeyAuthenticator::new(
        slh_any_pk.clone(),
        AnySignature::slh_dsa_sha2_128s(sender_sig.clone()),
    ));
    let fee_payer_auth = AccountAuthenticator::ed25519(ed_pk.clone(), fee_payer_sig.clone());
    let signed = SignedTransaction::new_fee_payer(
        raw.clone(),
        sender_auth.clone(),
        vec![],
        vec![],
        ed_addr,
        fee_payer_auth.clone(),
    );
    signed.verify_signature().expect("fee payer must verify");
    let fee_payer = json!({
        "description": "FeePayer: SingleKey SLH-DSA-SHA2-128s sender, Ed25519 fee payer, no secondary signers",
        "transaction": txn_fields(&raw, 8),
        "fee_payer_address": format!("0x{}", ed_addr.to_canonical_string()),
        "raw_txn_bcs_hex": h(bcs::to_bytes(&raw).unwrap()),
        "signing_message_hex": h(&msg),
        "sender_signature_hex": h(sender_sig.to_bytes()),
        "fee_payer_signature_hex": h(fee_payer_sig.to_bytes()),
        "sender_authenticator_bcs_hex": h(bcs::to_bytes(&sender_auth).unwrap()),
        "fee_payer_authenticator_bcs_hex": h(bcs::to_bytes(&fee_payer_auth).unwrap()),
        "signed_txn_bcs_hex": h(bcs::to_bytes(&signed).unwrap()),
        "committed_hash_hex": signed.committed_hash().to_hex_literal(),
    });

    // 3. SingleSender / MultiKey 2-of-2 [Ed25519, SLH-DSA].
    let multi_key = MultiKey::new(
        vec![AnyPublicKey::ed25519(ed_pk.clone()), slh_any_pk.clone()],
        2,
    )
    .unwrap();
    let mk_addr = AuthenticationKey::multi_key(multi_key.clone()).account_address();
    let raw = transfer_txn(mk_addr, 0);
    let msg = signing_message(&raw).unwrap();
    let ed_sig = ed_sk.sign(&raw).unwrap();
    let slh_sig = slh_sk.sign(&raw).unwrap();
    let mk_auth = MultiKeyAuthenticator::new(
        multi_key.clone(),
        vec![
            (0, AnySignature::ed25519(ed_sig.clone())),
            (1, AnySignature::slh_dsa_sha2_128s(slh_sig.clone())),
        ],
    )
    .unwrap();
    let auth = AccountAuthenticator::multi_key(mk_auth);
    let signed = SignedTransaction::new_signed_transaction(
        raw.clone(),
        TransactionAuthenticator::single_sender(auth.clone()),
    );
    signed.verify_signature().expect("multi key must verify");
    let multi_key_json = json!({
        "description": "SingleSender with a 2-of-2 MultiKey [Ed25519 (index 0), SLH-DSA-SHA2-128s (index 1)]",
        "transaction": txn_fields(&raw, 0),
        "multi_key_bcs_hex": h(bcs::to_bytes(&multi_key).unwrap()),
        "auth_key_hex": h(AuthenticationKey::multi_key(multi_key).to_vec()),
        "raw_txn_bcs_hex": h(bcs::to_bytes(&raw).unwrap()),
        "signing_message_hex": h(&msg),
        "ed25519_signature_hex": h(ed_sig.to_bytes()),
        "slh_dsa_signature_hex": h(slh_sig.to_bytes()),
        "account_authenticator_bcs_hex": h(bcs::to_bytes(&auth).unwrap()),
        "signed_txn_bcs_hex": h(bcs::to_bytes(&signed).unwrap()),
        "committed_hash_hex": signed.committed_hash().to_hex_literal(),
    });

    json!({
        "scheme": "slh-dsa-sha2-128s",
        "generated_by": "aptos-core types/src/unit_tests/slh_dsa_signed_transaction_test.rs",
        "notes": [
            "SLH-DSA signatures are FIPS 205 pure mode, empty context, deterministic (opt_rand = PK.seed).",
            "SDKs that can only sign randomized must still match every *_bcs_hex / signing_message_hex byte-for-byte when assembling with the vector signature, and must produce signatures that verify against the vector public key.",
            "Ed25519 signatures are deterministic (RFC 8032)."
        ],
        "keys": {
            "slh_dsa_seed_hex": h(slh_sk.to_bytes()),
            "slh_dsa_aip80_private_key": slh_sk.to_aip_80_string().unwrap(),
            "slh_dsa_public_key_hex": h(slh_pk.to_bytes()),
            "slh_dsa_address": format!("0x{}", slh_addr.to_canonical_string()),
            "ed25519_private_key_hex": h(ed_sk.to_bytes()),
            "ed25519_public_key_hex": h(ed_pk.to_bytes()),
            "ed25519_address": format!("0x{}", ed_addr.to_canonical_string()),
            "multi_key_address": format!("0x{}", mk_addr.to_canonical_string()),
        },
        "single_sender": single_sender,
        "fee_payer": fee_payer,
        "multi_key": multi_key_json,
    })
}

#[test]
fn slh_dsa_signed_transaction_vectors_match() {
    let generated = generate();
    if std::env::var("UPDATE_SLH_DSA_TXN_VECTORS").is_ok() {
        let mut out = serde_json::to_string_pretty(&generated).unwrap();
        out.push('\n');
        std::fs::write(VECTOR_PATH, out).expect("write vectors");
    }
    let on_disk: Value = serde_json::from_str(
        &std::fs::read_to_string(VECTOR_PATH).expect("vector file must exist"),
    )
    .expect("vector file must be valid JSON");
    assert_eq!(
        on_disk, generated,
        "signed-transaction vectors changed; if intentional, regenerate with UPDATE_SLH_DSA_TXN_VECTORS=1 and re-sync all SDKs"
    );
}

#[test]
fn slh_dsa_signed_transaction_vectors_deserialize_and_verify() {
    let v: Value = serde_json::from_str(&std::fs::read_to_string(VECTOR_PATH).unwrap()).unwrap();
    for case in ["single_sender", "fee_payer", "multi_key"] {
        let bytes = hex::decode(v[case]["signed_txn_bcs_hex"].as_str().unwrap()).unwrap();
        let txn: SignedTransaction = bcs::from_bytes(&bytes).unwrap();
        txn.verify_signature()
            .unwrap_or_else(|e| panic!("{case} must verify: {e}"));
        assert_eq!(
            txn.committed_hash().to_hex_literal(),
            v[case]["committed_hash_hex"].as_str().unwrap()
        );
        // Re-serialization is canonical.
        assert_eq!(bcs::to_bytes(&txn).unwrap(), bytes);
    }
}

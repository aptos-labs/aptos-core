// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Cross-SDK signed-transaction vectors for ML-DSA-44 (FIPS 204).
//!
//! `test_vectors/ml_dsa_44_signed_txn_vectors.json` is produced by this module, to be shipped
//! verbatim in the SDKs (mirroring `slh_dsa_sha2_128s_signed_txn_vectors.json`). It pins, for a
//! fixed transaction, the exact bytes of: the BCS `RawTransaction`, the signing message (domain
//! separator prefix + BCS), the deterministic ML-DSA-44 signature, the BCS `SignedTransaction`,
//! and the committed transaction hash, for a single-sender, a fee-payer and a MultiKey case.
//!
//! `aptos_crypto::ml_dsa_44` signing is *randomized* (fresh randomness per signature), so the
//! vector signatures are computed with mldsa-native, the backend of `aptos_crypto::ml_dsa_44`,
//! called through `aptos-mldsa-native` (a test-only dependency here) in FIPS 204's deterministic
//! variant (`rnd = 0^32`) over the exact signing messages, and are checked to verify under
//! `aptos_crypto::ml_dsa_44`.
//!
//! Regenerate (only when intentionally changing the vectors):
//! `UPDATE_ML_DSA_44_TXN_VECTORS=1 cargo test -p aptos-types --lib ml_dsa_44_signed_transaction_vectors_match`

mod fee_payer;
mod multi_key;
mod randomized_signing;
mod single_sender;
mod vectors_match;

use crate::{
    chain_id::ChainId,
    transaction::{
        authenticator::{AnyPublicKey, AuthenticationKey, MultiKey},
        EntryFunction, RawTransaction, SignedTransaction,
    },
};
use aptos_crypto::{
    ed25519::{Ed25519PrivateKey, Ed25519PublicKey},
    hash::CryptoHash,
    ml_dsa_44, signing_message,
};
use aptos_mldsa_native as mldsa;
use move_core_types::{
    account_address::AccountAddress, identifier::Identifier, language_storage::ModuleId,
};
use serde::Serialize;
use serde_json::{json, Value};

const VECTOR_PATH: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/test_vectors/ml_dsa_44_signed_txn_vectors.json"
);

const MAX_GAS_AMOUNT: u64 = 200_000;
const GAS_UNIT_PRICE: u64 = 100;
const EXPIRATION_TIMESTAMP_SECS: u64 = 1_900_000_000;
const CHAIN_ID: u8 = 4;

fn h(bytes: impl AsRef<[u8]>) -> String {
    hex::encode(bytes)
}

fn load_vectors() -> Value {
    serde_json::from_str(&std::fs::read_to_string(VECTOR_PATH).expect("vector file must exist"))
        .expect("vector file must be valid JSON")
}

fn hex_field(v: &Value, key: &str) -> Vec<u8> {
    hex::decode(
        v[key]
            .as_str()
            .unwrap_or_else(|| panic!("missing field {key}")),
    )
    .unwrap_or_else(|_| panic!("field {key} must be hex"))
}

/// The checked-in vector `case` deserializes, verifies, has the vector's committed hash, and
/// re-serializes to the same bytes.
fn assert_vector_verifies(case: &str) {
    let v = load_vectors();
    let bytes = hex_field(&v[case], "signed_txn_bcs_hex");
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

/// Same seed as `seed_vector` in aptos-crypto's `ml_dsa_44_vectors.json`.
fn ml_dsa_seed() -> [u8; ml_dsa_44::PRIVATE_KEY_LENGTH] {
    core::array::from_fn(|i| i as u8)
}

fn ml_dsa_key() -> ml_dsa_44::PrivateKey {
    ml_dsa_44::PrivateKey::try_from(ml_dsa_seed().as_slice()).expect("valid 32-byte seed")
}

fn ml_dsa_any_public_key() -> AnyPublicKey {
    AnyPublicKey::ml_dsa_44(ml_dsa_44::PublicKey::from(&ml_dsa_key()))
}

fn ml_dsa_address() -> AccountAddress {
    AuthenticationKey::any_key(ml_dsa_any_public_key()).account_address()
}

/// Same Ed25519 key as the SLH-DSA-SHA2-128s signed-transaction vectors.
fn ed25519_key() -> Ed25519PrivateKey {
    let seed: Vec<u8> = (0x40u8..0x60).collect();
    Ed25519PrivateKey::try_from(seed.as_slice()).expect("valid 32-byte seed")
}

fn ed25519_address() -> AccountAddress {
    AuthenticationKey::ed25519(&Ed25519PublicKey::from(&ed25519_key())).account_address()
}

/// 2-of-2 MultiKey [Ed25519 (index 0), ML-DSA-44 (index 1)].
fn ed25519_and_ml_dsa_multi_key() -> MultiKey {
    let ed_pk = Ed25519PublicKey::from(&ed25519_key());
    MultiKey::new(
        vec![AnyPublicKey::ed25519(ed_pk), ml_dsa_any_public_key()],
        2,
    )
    .unwrap()
}

/// FIPS 204 pure ML-DSA-44, empty context, deterministic (`rnd = 0^32`), computed with
/// mldsa-native over the Aptos signing message of `message`. Must verify under
/// `aptos_crypto::ml_dsa_44`.
fn ml_dsa_sign_deterministic<T: CryptoHash + Serialize>(message: &T) -> ml_dsa_44::Signature {
    let msg = signing_message(message).unwrap();
    let mut pk = [0u8; mldsa::PUBLIC_KEY_BYTES];
    let mut sk = [0u8; mldsa::SECRET_KEY_BYTES];
    mldsa::keypair_from_seed(&ml_dsa_seed(), &mut pk, &mut sk).expect("ML-DSA-44 key generation");
    assert_eq!(
        pk.as_slice(),
        ml_dsa_44::PublicKey::from(&ml_dsa_key())
            .to_bytes()
            .as_slice(),
        "mldsa-native and aptos-crypto must derive the same public key from the seed"
    );
    let mut sig = [0u8; mldsa::SIGNATURE_BYTES];
    mldsa::sign(&mut sig, &msg, b"", &[0u8; mldsa::RND_BYTES], &sk).expect("ML-DSA-44 signing");
    ml_dsa_44::Signature::try_from(sig.as_slice()).expect("2,420-byte signature")
}

/// The fixed transfer that every vector signs.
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

/// The JSON description of `raw`, a transfer from `transfer_txn`.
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

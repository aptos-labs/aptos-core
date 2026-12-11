// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Cross-SDK signed-transaction vectors for ML-DSA-44 (FIPS 204).
//!
//! `test_vectors/ml_dsa_44_signed_txn_vectors.json` is produced by this file, to be shipped
//! verbatim in the SDKs (mirroring `slh_dsa_sha2_128s_signed_txn_vectors.json`). It pins, for a
//! fixed transaction, the exact bytes of: the BCS `RawTransaction`, the signing message (domain
//! separator prefix + BCS), the deterministic ML-DSA-44 signature, the BCS `SignedTransaction`,
//! and the committed transaction hash, for a single-sender, a fee-payer and a MultiKey case.
//!
//! `aptos_crypto::ml_dsa_44` (AWS-LC) only signs *hedged* (fresh randomness per signature), so
//! the vector signatures are computed with libcrux's ML-DSA-44 (a test-only dependency) in FIPS
//! 204's deterministic variant (`rnd = 0^32`) over the exact signing messages, and are checked to
//! verify under `aptos_crypto::ml_dsa_44`.
//!
//! Regenerate (only when intentionally changing the vectors):
//! `UPDATE_ML_DSA_44_TXN_VECTORS=1 cargo test -p aptos-types --lib ml_dsa_44_signed_transaction_vectors_match`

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
    hash::CryptoHash,
    ml_dsa_44, signing_message, SigningKey, ValidCryptoMaterialStringExt,
};
use libcrux_ml_dsa::ml_dsa_44::portable as libcrux44;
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

/// Same seed as `seed_vector` in aptos-crypto's `ml_dsa_44_vectors.json`.
fn ml_dsa_seed() -> [u8; ml_dsa_44::PRIVATE_KEY_LENGTH] {
    core::array::from_fn(|i| i as u8)
}

fn ml_dsa_key() -> ml_dsa_44::PrivateKey {
    ml_dsa_44::PrivateKey::try_from(ml_dsa_seed().as_slice()).expect("valid 32-byte seed")
}

/// Same Ed25519 key as the SLH-DSA-SHA2-128s signed-transaction vectors.
fn ed25519_key() -> Ed25519PrivateKey {
    let seed: Vec<u8> = (0x40u8..0x60).collect();
    Ed25519PrivateKey::try_from(seed.as_slice()).expect("valid 32-byte seed")
}

/// FIPS 204 pure ML-DSA-44, empty context, deterministic (`rnd = 0^32`), computed by libcrux
/// over the Aptos signing message of `message`. Must verify under `aptos_crypto::ml_dsa_44`.
fn ml_dsa_sign_deterministic<T: CryptoHash + Serialize>(message: &T) -> ml_dsa_44::Signature {
    let msg = signing_message(message).unwrap();
    let kp = libcrux44::generate_key_pair(ml_dsa_seed());
    assert_eq!(
        kp.verification_key.as_slice(),
        ml_dsa_44::PublicKey::from(&ml_dsa_key())
            .to_bytes()
            .as_slice(),
        "libcrux and aptos-crypto must derive the same public key from the seed"
    );
    let sig =
        libcrux44::sign(&kp.signing_key, &msg, b"", [0u8; 32]).expect("libcrux ML-DSA-44 signing");
    ml_dsa_44::Signature::try_from(sig.as_ref().as_slice()).expect("2,420-byte signature")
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
    let ml_sk = ml_dsa_key();
    let ml_pk = ml_dsa_44::PublicKey::from(&ml_sk);
    let ed_sk = ed25519_key();
    let ed_pk = Ed25519PublicKey::from(&ed_sk);

    let ml_any_pk = AnyPublicKey::ml_dsa_44(ml_pk.clone());
    let ml_addr = AuthenticationKey::any_key(ml_any_pk.clone()).account_address();
    let ed_addr = AuthenticationKey::ed25519(&ed_pk).account_address();

    // 1. SingleSender / SingleKey(ML-DSA-44).
    let raw = transfer_txn(ml_addr, 7);
    let msg = signing_message(&raw).unwrap();
    let sig = ml_dsa_sign_deterministic(&raw);
    let auth = AccountAuthenticator::single_key(SingleKeyAuthenticator::new(
        ml_any_pk.clone(),
        AnySignature::ml_dsa_44(sig.clone()),
    ));
    let signed = SignedTransaction::new_signed_transaction(
        raw.clone(),
        TransactionAuthenticator::single_sender(auth.clone()),
    );
    signed
        .verify_signature()
        .expect("single sender must verify");
    let single_sender = json!({
        "description": "SingleSender with a SingleKey ML-DSA-44 sender",
        "transaction": txn_fields(&raw, 7),
        "raw_txn_bcs_hex": h(bcs::to_bytes(&raw).unwrap()),
        "signing_message_hex": h(&msg),
        "sender_signature_hex": h(sig.to_bytes()),
        "account_authenticator_bcs_hex": h(bcs::to_bytes(&auth).unwrap()),
        "signed_txn_bcs_hex": h(bcs::to_bytes(&signed).unwrap()),
        "committed_hash_hex": signed.committed_hash().to_hex_literal(),
    });

    // 2. FeePayer: ML-DSA-44 sender, legacy Ed25519 fee payer.
    let raw = transfer_txn(ml_addr, 8);
    let with_data = RawTransactionWithData::new_fee_payer(raw.clone(), vec![], ed_addr);
    let msg = signing_message(&with_data).unwrap();
    let sender_sig = ml_dsa_sign_deterministic(&with_data);
    let fee_payer_sig = ed_sk.sign(&with_data).unwrap();
    let sender_auth = AccountAuthenticator::single_key(SingleKeyAuthenticator::new(
        ml_any_pk.clone(),
        AnySignature::ml_dsa_44(sender_sig.clone()),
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
        "description": "FeePayer: SingleKey ML-DSA-44 sender, Ed25519 fee payer, no secondary signers",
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

    // 3. SingleSender / MultiKey 2-of-2 [Ed25519, ML-DSA-44].
    let multi_key = MultiKey::new(
        vec![AnyPublicKey::ed25519(ed_pk.clone()), ml_any_pk.clone()],
        2,
    )
    .unwrap();
    let mk_addr = AuthenticationKey::multi_key(multi_key.clone()).account_address();
    let raw = transfer_txn(mk_addr, 0);
    let msg = signing_message(&raw).unwrap();
    let ed_sig = ed_sk.sign(&raw).unwrap();
    let ml_sig = ml_dsa_sign_deterministic(&raw);
    let mk_auth = MultiKeyAuthenticator::new(multi_key.clone(), vec![
        (0, AnySignature::ed25519(ed_sig.clone())),
        (1, AnySignature::ml_dsa_44(ml_sig.clone())),
    ])
    .unwrap();
    let auth = AccountAuthenticator::multi_key(mk_auth);
    let signed = SignedTransaction::new_signed_transaction(
        raw.clone(),
        TransactionAuthenticator::single_sender(auth.clone()),
    );
    signed.verify_signature().expect("multi key must verify");
    let multi_key_json = json!({
        "description": "SingleSender with a 2-of-2 MultiKey [Ed25519 (index 0), ML-DSA-44 (index 1)]",
        "transaction": txn_fields(&raw, 0),
        "multi_key_bcs_hex": h(bcs::to_bytes(&multi_key).unwrap()),
        "auth_key_hex": h(AuthenticationKey::multi_key(multi_key).to_vec()),
        "raw_txn_bcs_hex": h(bcs::to_bytes(&raw).unwrap()),
        "signing_message_hex": h(&msg),
        "ed25519_signature_hex": h(ed_sig.to_bytes()),
        "ml_dsa_signature_hex": h(ml_sig.to_bytes()),
        "account_authenticator_bcs_hex": h(bcs::to_bytes(&auth).unwrap()),
        "signed_txn_bcs_hex": h(bcs::to_bytes(&signed).unwrap()),
        "committed_hash_hex": signed.committed_hash().to_hex_literal(),
    });

    json!({
        "scheme": "ml-dsa-44",
        "generated_by": "aptos-core types/src/unit_tests/ml_dsa_44_signed_transaction_test.rs",
        "notes": [
            "ML-DSA-44 signatures are FIPS 204 pure ML-DSA, empty context, deterministic variant (rnd = 32 zero bytes), over the Aptos signing message (signing_message_hex).",
            "Private keys are the 32-byte FIPS 204 key-generation seed; public keys (1312 bytes) and signatures (2420 bytes) are the raw FIPS 204 encodings.",
            "aptos-core signs ML-DSA-44 hedged (fresh randomness per signature). SDKs that sign hedged must still match every *_bcs_hex / signing_message_hex byte-for-byte when assembling with the vector signature, and must produce signatures that verify against the vector public key.",
            "BCS variant indices: AnyPublicKey::MlDsa44 = 6, AnySignature::MlDsa44 = 5.",
            "Ed25519 signatures are deterministic (RFC 8032)."
        ],
        "keys": {
            "ml_dsa_seed_hex": h(ml_sk.to_bytes()),
            "ml_dsa_aip80_private_key": ml_sk.to_aip_80_string().unwrap(),
            "ml_dsa_public_key_hex": h(ml_pk.to_bytes()),
            "ml_dsa_address": format!("0x{}", ml_addr.to_canonical_string()),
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

#[test]
fn ml_dsa_44_signed_transaction_vectors_match() {
    let generated = generate();
    if std::env::var("UPDATE_ML_DSA_44_TXN_VECTORS").is_ok() {
        let mut out = serde_json::to_string_pretty(&generated).unwrap();
        out.push('\n');
        std::fs::write(VECTOR_PATH, out).expect("write vectors");
    }
    assert_eq!(
        load_vectors(),
        generated,
        "signed-transaction vectors changed; if intentional, regenerate with UPDATE_ML_DSA_44_TXN_VECTORS=1 and re-sync all SDKs"
    );
}

#[test]
fn ml_dsa_44_signed_transaction_vectors_deserialize_and_verify() {
    let v = load_vectors();
    for case in ["single_sender", "fee_payer", "multi_key"] {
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
}

/// aptos-core's own (hedged) ML-DSA-44 signer produces different signature bytes than the
/// vectors, but over the same signing message, and they verify in place of the vector signature.
#[test]
fn ml_dsa_44_signed_transaction_vectors_accept_hedged_signatures() {
    let v = load_vectors();
    let ml_sk = ml_dsa_44::PrivateKey::from_encoded_string(
        v["keys"]["ml_dsa_aip80_private_key"].as_str().unwrap(),
    )
    .unwrap();
    let ml_pk = ml_dsa_44::PublicKey::from(&ml_sk);
    assert_eq!(
        ml_pk.to_bytes(),
        hex_field(&v["keys"], "ml_dsa_public_key_hex")
    );

    let case = &v["single_sender"];
    let raw: RawTransaction = bcs::from_bytes(&hex_field(case, "raw_txn_bcs_hex")).unwrap();
    assert_eq!(
        signing_message(&raw).unwrap(),
        hex_field(case, "signing_message_hex")
    );
    let hedged = raw
        .clone()
        .sign_ml_dsa_44(&ml_sk, ml_pk)
        .unwrap()
        .into_inner();
    let vector_sig = hex_field(case, "sender_signature_hex");
    let AccountAuthenticator::SingleKey { authenticator } = hedged.authenticator().sender() else {
        panic!("expected a SingleKey authenticator");
    };
    let AnySignature::MlDsa44 { signature } = authenticator.signature() else {
        panic!("expected an ML-DSA-44 signature");
    };
    assert_ne!(signature.to_bytes(), vector_sig);
    hedged.verify_signature().unwrap();

    // Swapping in the vector signature yields exactly the vector `SignedTransaction`.
    let vector_txn = SignedTransaction::new_ml_dsa_44(
        raw,
        ml_dsa_44::PublicKey::from(&ml_sk),
        ml_dsa_44::Signature::try_from(vector_sig.as_slice()).unwrap(),
    );
    assert_eq!(
        bcs::to_bytes(&vector_txn).unwrap(),
        hex_field(case, "signed_txn_bcs_hex")
    );
}

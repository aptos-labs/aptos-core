// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Vector case: FeePayer with a SingleKey ML-DSA-44 sender and a legacy Ed25519 fee payer.

use super::{
    assert_vector_verifies, ed25519_address, ed25519_key, h, ml_dsa_address, ml_dsa_any_public_key,
    ml_dsa_sign_deterministic, transfer_txn, txn_fields,
};
use crate::transaction::{
    authenticator::{AccountAuthenticator, AnySignature, SingleKeyAuthenticator},
    RawTransaction, RawTransactionWithData, SignedTransaction,
};
use aptos_crypto::{ed25519::Ed25519PublicKey, signing_message, SigningKey};
use serde_json::{json, Value};

pub(super) fn fee_payer_case() -> Value {
    let (ed_sk, ed_addr) = (ed25519_key(), ed25519_address());
    let raw = transfer_txn(ml_dsa_address(), 8);
    let with_data = RawTransactionWithData::new_fee_payer(raw.clone(), vec![], ed_addr);
    let msg = signing_message(&with_data).unwrap();
    let sender_sig = ml_dsa_sign_deterministic(&with_data);
    let fee_payer_sig = ed_sk.sign(&with_data).unwrap();
    let sender_auth = AccountAuthenticator::single_key(SingleKeyAuthenticator::new(
        ml_dsa_any_public_key(),
        AnySignature::ml_dsa_44(sender_sig.clone()),
    ));
    let fee_payer_auth =
        AccountAuthenticator::ed25519(Ed25519PublicKey::from(&ed_sk), fee_payer_sig.clone());
    let signed = signed_fee_payer_txn(&raw, &sender_auth, &fee_payer_auth);
    json!({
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
    })
}

/// The fee-payer transaction with no secondary signers; it must verify.
fn signed_fee_payer_txn(
    raw: &RawTransaction,
    sender_auth: &AccountAuthenticator,
    fee_payer_auth: &AccountAuthenticator,
) -> SignedTransaction {
    let signed = SignedTransaction::new_fee_payer(
        raw.clone(),
        sender_auth.clone(),
        vec![],
        vec![],
        ed25519_address(),
        fee_payer_auth.clone(),
    );
    signed.verify_signature().expect("fee payer must verify");
    signed
}

/// The checked-in case deserializes, verifies, has its committed hash, and re-serializes as is.
#[test]
fn ml_dsa_44_fee_payer_vector_verifies() {
    assert_vector_verifies("fee_payer");
}

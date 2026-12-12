// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Vector case: SingleSender with a 2-of-2 MultiKey [Ed25519, ML-DSA-44].

use super::{
    assert_vector_verifies, ed25519_and_ml_dsa_multi_key, ed25519_key, h,
    ml_dsa_sign_deterministic, transfer_txn, txn_fields,
};
use crate::transaction::{
    authenticator::{
        AccountAuthenticator, AnySignature, AuthenticationKey, MultiKeyAuthenticator,
        TransactionAuthenticator,
    },
    SignedTransaction,
};
use aptos_crypto::{signing_message, SigningKey};
use serde_json::{json, Value};

pub(super) fn multi_key_case() -> Value {
    let multi_key = ed25519_and_ml_dsa_multi_key();
    let mk_addr = AuthenticationKey::multi_key(multi_key.clone()).account_address();
    let raw = transfer_txn(mk_addr, 0);
    let msg = signing_message(&raw).unwrap();
    let ed_sig = ed25519_key().sign(&raw).unwrap();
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
    json!({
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
    })
}

/// The checked-in case deserializes, verifies, has its committed hash, and re-serializes as is.
#[test]
fn ml_dsa_44_multi_key_vector_verifies() {
    assert_vector_verifies("multi_key");
}

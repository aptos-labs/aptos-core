// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Vector case: SingleSender with a SingleKey ML-DSA-44 sender.

use super::{
    assert_vector_verifies, h, ml_dsa_address, ml_dsa_any_public_key, ml_dsa_sign_deterministic,
    transfer_txn, txn_fields,
};
use crate::transaction::{
    authenticator::{
        AccountAuthenticator, AnySignature, SingleKeyAuthenticator, TransactionAuthenticator,
    },
    SignedTransaction,
};
use aptos_crypto::signing_message;
use serde_json::{json, Value};

pub(super) fn single_sender_case() -> Value {
    let raw = transfer_txn(ml_dsa_address(), 7);
    let msg = signing_message(&raw).unwrap();
    let sig = ml_dsa_sign_deterministic(&raw);
    let auth = AccountAuthenticator::single_key(SingleKeyAuthenticator::new(
        ml_dsa_any_public_key(),
        AnySignature::ml_dsa_44(sig.clone()),
    ));
    let signed = SignedTransaction::new_signed_transaction(
        raw.clone(),
        TransactionAuthenticator::single_sender(auth.clone()),
    );
    signed
        .verify_signature()
        .expect("single sender must verify");
    json!({
        "description": "SingleSender with a SingleKey ML-DSA-44 sender",
        "transaction": txn_fields(&raw, 7),
        "raw_txn_bcs_hex": h(bcs::to_bytes(&raw).unwrap()),
        "signing_message_hex": h(&msg),
        "sender_signature_hex": h(sig.to_bytes()),
        "account_authenticator_bcs_hex": h(bcs::to_bytes(&auth).unwrap()),
        "signed_txn_bcs_hex": h(bcs::to_bytes(&signed).unwrap()),
        "committed_hash_hex": signed.committed_hash().to_hex_literal(),
    })
}

/// The checked-in case deserializes, verifies, has its committed hash, and re-serializes as is.
#[test]
fn ml_dsa_44_single_sender_vector_verifies() {
    assert_vector_verifies("single_sender");
}

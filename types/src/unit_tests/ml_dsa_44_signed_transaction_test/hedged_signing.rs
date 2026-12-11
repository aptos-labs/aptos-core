// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! aptos-crypto's hedged ML-DSA-44 signatures are interchangeable with the vector signatures.

use super::{hex_field, load_vectors};
use crate::transaction::{
    authenticator::{AccountAuthenticator, AnySignature},
    RawTransaction, SignedTransaction,
};
use aptos_crypto::{ml_dsa_44, signing_message, ValidCryptoMaterialStringExt};
use serde_json::Value;

/// aptos-core's own (hedged) ML-DSA-44 signer produces different signature bytes than the
/// vectors, but over the same signing message, and they verify in place of the vector signature.
#[test]
fn ml_dsa_44_signed_transaction_vectors_accept_hedged_signatures() {
    let v = load_vectors();
    let ml_sk = vector_private_key(&v);
    let ml_pk = ml_dsa_44::PublicKey::from(&ml_sk);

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
    assert_ne!(sender_ml_dsa_signature(&hedged), vector_sig);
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

/// The vector's ML-DSA-44 private key, checked against the vector's public key.
fn vector_private_key(v: &Value) -> ml_dsa_44::PrivateKey {
    let ml_sk = ml_dsa_44::PrivateKey::from_encoded_string(
        v["keys"]["ml_dsa_aip80_private_key"].as_str().unwrap(),
    )
    .unwrap();
    assert_eq!(
        ml_dsa_44::PublicKey::from(&ml_sk).to_bytes(),
        hex_field(&v["keys"], "ml_dsa_public_key_hex")
    );
    ml_sk
}

/// The ML-DSA-44 signature bytes of a SingleKey sender.
fn sender_ml_dsa_signature(txn: &SignedTransaction) -> Vec<u8> {
    let AccountAuthenticator::SingleKey { authenticator } = txn.authenticator().sender() else {
        panic!("expected a SingleKey authenticator");
    };
    let AnySignature::MlDsa44 { signature } = authenticator.signature() else {
        panic!("expected an ML-DSA-44 signature");
    };
    signature.to_bytes()
}

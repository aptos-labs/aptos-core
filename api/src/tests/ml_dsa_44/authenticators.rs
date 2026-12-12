// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Building and reading the ML-DSA-44 authenticators of the transfer.

use aptos_crypto::ml_dsa_44;
use aptos_sdk::types::transaction::{
    authenticator::{
        AccountAuthenticator, AnyPublicKey, AnySignature, MultiKey, MultiKeyAuthenticator,
    },
    RawTransaction, SignedTransaction,
};

/// The 1-of-1 MultiKey of `public_key`.
pub(super) fn multi_key(public_key: &ml_dsa_44::PublicKey) -> MultiKey {
    MultiKey::new(vec![AnyPublicKey::ml_dsa_44(public_key.clone())], 1).unwrap()
}

/// `raw_txn` with a MultiKey authenticator holding `signature` at index 0.
pub(super) fn sign_multi_key(
    raw_txn: RawTransaction,
    public_key: &ml_dsa_44::PublicKey,
    signature: ml_dsa_44::Signature,
) -> SignedTransaction {
    let authenticator = AccountAuthenticator::multi_key(
        MultiKeyAuthenticator::new(multi_key(public_key), vec![(
            0,
            AnySignature::ml_dsa_44(signature),
        )])
        .unwrap(),
    );
    SignedTransaction::new_single_sender(raw_txn, authenticator)
}

/// The ML-DSA-44 signature bytes of a SingleKey sender.
pub(super) fn sender_signature(txn: &SignedTransaction) -> Vec<u8> {
    let AccountAuthenticator::SingleKey { authenticator } = txn.authenticator().sender() else {
        panic!("expected a SingleKey authenticator");
    };
    let AnySignature::MlDsa44 { signature } = authenticator.signature() else {
        panic!("expected an ML-DSA-44 signature");
    };
    signature.to_bytes()
}

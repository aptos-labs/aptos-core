// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! A 2-of-2 MultiKey [Ed25519, ML-DSA-44] sender, which signs with both keys.

use super::{assert_accepted, assert_gated, fund_and_transfer_back, new_harness};
use crate::MoveHarness;
use aptos_crypto::{
    ed25519::{Ed25519PrivateKey, Ed25519PublicKey},
    ml_dsa_44, SigningKey, Uniform,
};
use aptos_types::transaction::{
    authenticator::{
        AccountAuthenticator, AnyPublicKey, AnySignature, AuthenticationKey, MultiKey,
        MultiKeyAuthenticator,
    },
    SignedTransaction,
};

/// Funds the account of a MultiKey of fixed Ed25519 and ML-DSA-44 keys, and returns its transfer,
/// signed with both keys.
fn multi_key_transfer(h: &mut MoveHarness) -> SignedTransaction {
    let ed25519_key = Ed25519PrivateKey::generate_for_testing();
    let ml_dsa_key = ml_dsa_44::PrivateKey::generate_for_testing();
    let public_keys = vec![
        AnyPublicKey::ed25519(Ed25519PublicKey::from(&ed25519_key)),
        AnyPublicKey::ml_dsa_44(ml_dsa_44::PublicKey::from(&ml_dsa_key)),
    ];
    let multi_key = MultiKey::new(public_keys, 2).expect("2-of-2 MultiKey must be valid");
    let sender = AuthenticationKey::multi_key(multi_key.clone()).account_address();
    let raw_txn = fund_and_transfer_back(h, sender);
    let ed25519_signature = ed25519_key
        .sign(&raw_txn)
        .expect("Ed25519 signing must succeed");
    let ml_dsa_signature = ml_dsa_key
        .sign(&raw_txn)
        .expect("ML-DSA-44 signing must succeed");
    let signatures = vec![
        (0, AnySignature::ed25519(ed25519_signature)),
        (1, AnySignature::ml_dsa_44(ml_dsa_signature)),
    ];
    let authenticator = MultiKeyAuthenticator::new(multi_key, signatures)
        .expect("both signatures must match the MultiKey");
    SignedTransaction::new_single_sender(raw_txn, AccountAuthenticator::multi_key(authenticator))
}

#[test]
fn feature_disabled() {
    let mut h = new_harness(false);
    let txn = multi_key_transfer(&mut h);
    assert_gated(&mut h, txn);
}

#[test]
fn feature_enabled() {
    let mut h = new_harness(true);
    let txn = multi_key_transfer(&mut h);
    assert_accepted(&mut h, txn);
}

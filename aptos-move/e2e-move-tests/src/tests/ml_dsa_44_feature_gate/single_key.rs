// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! A SingleKey ML-DSA-44 sender.

use super::{assert_accepted, assert_gated, fund_and_transfer_back, new_harness};
use crate::MoveHarness;
use aptos_crypto::{ml_dsa_44, Uniform};
use aptos_types::transaction::{
    authenticator::{AnyPublicKey, AuthenticationKey},
    SignedTransaction,
};

/// Funds the SingleKey account of a fixed ML-DSA-44 key, and returns its signed transfer.
fn single_key_transfer(h: &mut MoveHarness) -> SignedTransaction {
    let private_key = ml_dsa_44::PrivateKey::generate_for_testing();
    let public_key = ml_dsa_44::PublicKey::from(&private_key);
    let sender =
        AuthenticationKey::any_key(AnyPublicKey::ml_dsa_44(public_key.clone())).account_address();
    fund_and_transfer_back(h, sender)
        .sign_ml_dsa_44(&private_key, public_key)
        .expect("ML-DSA-44 signing must succeed")
        .into_inner()
}

#[test]
fn feature_disabled() {
    let mut h = new_harness(false);
    let txn = single_key_transfer(&mut h);
    assert_gated(&mut h, txn);
}

#[test]
fn feature_enabled() {
    let mut h = new_harness(true);
    let txn = single_key_transfer(&mut h);
    assert_accepted(&mut h, txn);
}

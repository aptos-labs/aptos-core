// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Rotating to a SingleKey ML-DSA-44 key.

use super::{
    new_harness_with_ml_dsa_44_signatures, rotate_auth_key_from_public_key, transfer_txn,
    SINGLE_KEY_SCHEME,
};
use crate::assert_success;
use aptos_crypto::{ml_dsa_44, Uniform};
use aptos_types::transaction::authenticator::{AnyPublicKey, AuthenticationKey};

#[test]
fn rotate_auth_key_from_public_key_to_ml_dsa_44() {
    let mut harness = new_harness_with_ml_dsa_44_signatures();
    let account = harness.new_account_with_key_pair();
    let recipient = harness.new_account_with_key_pair();

    let private_key = ml_dsa_44::PrivateKey::generate_for_testing();
    let public_key = ml_dsa_44::PublicKey::from(&private_key);
    let any_public_key = AnyPublicKey::ml_dsa_44(public_key.clone());
    rotate_auth_key_from_public_key(
        &mut harness,
        &account,
        SINGLE_KEY_SCHEME,
        any_public_key.to_bytes(),
        AuthenticationKey::any_key(any_public_key),
    );

    let raw_txn = transfer_txn(&mut harness, &account, &recipient);
    let txn = raw_txn
        .sign_ml_dsa_44(&private_key, public_key)
        .unwrap()
        .into_inner();
    assert_success!(harness.run(txn));
}

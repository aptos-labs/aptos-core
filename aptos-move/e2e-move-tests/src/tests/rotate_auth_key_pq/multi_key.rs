// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Rotating to a 2-of-2 [Ed25519, ML-DSA-44] MultiKey.

use super::{
    new_harness_with_pq_signatures,
    rotation::{rotate_auth_key_from_public_key, MULTI_KEY_SCHEME},
    transfer_txn,
};
use crate::assert_success;
use aptos_crypto::{ml_dsa_44, SigningKey, Uniform};
use aptos_types::transaction::{
    authenticator::{
        AccountAuthenticator, AnyPublicKey, AnySignature, AuthenticationKey, MultiKey,
        MultiKeyAuthenticator,
    },
    SignedTransaction,
};

/// Adds an ML-DSA-44 key to an Ed25519 account by rotating it to a 2-of-2 [Ed25519, ML-DSA-44] MultiKey.
#[test]
fn rotate_auth_key_from_public_key_to_ed25519_and_ml_dsa_44_multi_key() {
    let mut harness = new_harness_with_pq_signatures();
    let account = harness.new_account_with_key_pair();
    let recipient = harness.new_account_with_key_pair();

    let ml_dsa_private_key = ml_dsa_44::PrivateKey::generate_for_testing();
    let ml_dsa_public_key = ml_dsa_44::PublicKey::from(&ml_dsa_private_key);
    let multi_key = MultiKey::new(
        vec![
            AnyPublicKey::ed25519(account.pubkey.as_ed25519().unwrap()),
            AnyPublicKey::ml_dsa_44(ml_dsa_public_key),
        ],
        2,
    )
    .unwrap();
    rotate_auth_key_from_public_key(
        &mut harness,
        &account,
        MULTI_KEY_SCHEME,
        multi_key.to_bytes(),
        AuthenticationKey::multi_key(multi_key.clone()),
    );

    let raw_txn = transfer_txn(&mut harness, &account, &recipient);
    let authenticator = AccountAuthenticator::multi_key(
        MultiKeyAuthenticator::new(multi_key, vec![
            (
                0,
                AnySignature::ed25519(account.privkey.sign(&raw_txn).unwrap()),
            ),
            (
                1,
                AnySignature::ml_dsa_44(ml_dsa_private_key.sign(&raw_txn).unwrap()),
            ),
        ])
        .unwrap(),
    );
    let txn = SignedTransaction::new_single_sender(raw_txn, authenticator);
    assert_success!(harness.run(txn));
}

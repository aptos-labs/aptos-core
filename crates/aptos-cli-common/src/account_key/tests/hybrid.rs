// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

use super::{hybrid_of, raw_transaction, vector_1_address, VECTOR_1, VECTOR_2};
use aptos_types::transaction::authenticator::{AccountAuthenticator, AuthenticationKey, MultiKey};

/// The BCS of vector 1's `MultiKey`.
const VECTOR_1_MULTI_KEY: &str = "020020d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a0520f9076ffdf1b3aec423bb06c0a5685f9a317ca0cf9cdf05f92936e1a5e856edfd02";

/// The authentication key of vector 1's keys in the other order, the SLH-DSA-SHA2-128s key
/// first.
const VECTOR_1_OTHER_ORDER_AUTH_KEY: &str =
    "846e3cbfbbff5282c80da9bca15bace91237eb3362da6d69f29fec2be179007e";

#[test]
fn derivation_matches_petra_vectors() {
    for vector in [VECTOR_1, VECTOR_2] {
        let private_key = hybrid_of(&vector);
        let public_key = private_key.public_key();

        assert_eq!(
            hex::encode(public_key.ed25519().to_bytes()),
            vector.ed25519_public_key
        );
        let slh_dsa_private_key = hex::encode(private_key.slh_dsa().to_bytes());
        assert_eq!(slh_dsa_private_key, vector.slh_dsa_private_key);
        assert_eq!(
            hex::encode(public_key.slh_dsa().to_bytes()),
            vector.slh_dsa_public_key
        );
        let address = public_key.authentication_key().account_address();
        assert_eq!(address.to_hex(), vector.address);
    }
}

#[test]
fn multi_key_is_the_ed25519_key_then_the_slh_dsa_key_with_two_signatures_required() {
    let multi_key = hybrid_of(&VECTOR_1).public_key().multi_key();

    assert_eq!(hex::encode(multi_key.to_bytes()), VECTOR_1_MULTI_KEY);
    assert_eq!(multi_key.signatures_required(), 2);

    let mut other_order = multi_key.public_keys().to_vec();
    other_order.reverse();
    let other_order = AuthenticationKey::multi_key(MultiKey::new(other_order, 2).unwrap());
    assert_eq!(
        hex::encode(other_order.to_vec()),
        VECTOR_1_OTHER_ORDER_AUTH_KEY
    );
}

#[test]
fn both_keys_sign_as_the_multi_key() {
    let private_key = hybrid_of(&VECTOR_1);
    let auth_key = private_key.public_key().authentication_key();
    let raw_txn = || raw_transaction(vector_1_address());

    let signed = private_key.sign_transaction(raw_txn()).unwrap();
    signed.verify_signature().unwrap();
    let simulated = private_key
        .public_key()
        .simulation_transaction(raw_txn())
        .unwrap();
    assert!(simulated.verify_signature().is_err());

    for txn in [signed, simulated] {
        let sender = txn.authenticator_ref().sender();
        assert_eq!(sender.authentication_key(), Some(auth_key));
        let AccountAuthenticator::MultiKey { authenticator } = &sender else {
            panic!("expected a MultiKey authenticator, got {:?}", sender);
        };
        let indices: Vec<_> = authenticator.signatures().iter().map(|(i, _)| *i).collect();
        assert_eq!(indices, vec![0, 1]);
    }
}

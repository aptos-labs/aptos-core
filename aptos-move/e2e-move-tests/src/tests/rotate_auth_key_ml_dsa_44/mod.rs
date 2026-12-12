// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Rotating an Ed25519 account to ML-DSA-44 keys with
//! `account::rotate_authentication_key_from_public_key`.
//!
//! After each rotation, a transaction signed with the new key(s) must run. The VM checks its
//! authenticator against the authentication key that Move stored, so this checks that Move and
//! Rust derive the same authentication key.

mod feature_gate;
mod multi_key;
mod single_key;

use crate::{assert_success, MoveHarness};
use aptos_cached_packages::aptos_stdlib;
use aptos_language_e2e_tests::account::Account;
use aptos_types::{
    account_config::AccountResource,
    on_chain_config::FeatureFlag,
    transaction::{authenticator::AuthenticationKey, RawTransaction},
};
use move_core_types::parser::parse_struct_tag;

/// `scheme` value of `account::rotate_authentication_key_from_public_key` for a `single_key::AnyPublicKey`.
const SINGLE_KEY_SCHEME: u8 = 2;
/// `scheme` value of `account::rotate_authentication_key_from_public_key` for a `multi_key::MultiKey`.
const MULTI_KEY_SCHEME: u8 = 3;

fn new_harness_with_ml_dsa_44_signatures() -> MoveHarness {
    MoveHarness::new_with_features(vec![FeatureFlag::ML_DSA_44_SIGNATURE], vec![])
}

fn transfer_txn(
    harness: &mut MoveHarness,
    sender: &Account,
    recipient: &Account,
) -> RawTransaction {
    harness
        .create_transaction_without_sign(
            sender,
            aptos_stdlib::aptos_account_transfer(*recipient.address(), 1),
        )
        .raw()
}

/// Rotates `account`, signing with its current Ed25519 key, via
/// `account::rotate_authentication_key_from_public_key`. Then checks that the authentication key that Move derived
/// from `public_key_bytes` equals `expected_auth_key`, which Rust derived.
fn rotate_auth_key_from_public_key(
    harness: &mut MoveHarness,
    account: &Account,
    scheme: u8,
    public_key_bytes: Vec<u8>,
    expected_auth_key: AuthenticationKey,
) {
    assert_success!(harness.run_transaction_payload(
        account,
        aptos_stdlib::account_rotate_authentication_key_from_public_key(scheme, public_key_bytes),
    ));
    assert_eq!(
        on_chain_auth_key(harness, account),
        expected_auth_key.to_vec()
    );
}

/// The authentication key that Move stored for `account`.
fn on_chain_auth_key(harness: &MoveHarness, account: &Account) -> Vec<u8> {
    harness
        .read_resource::<AccountResource>(
            account.address(),
            parse_struct_tag("0x1::account::Account").unwrap(),
        )
        .unwrap()
        .authentication_key()
        .to_vec()
}

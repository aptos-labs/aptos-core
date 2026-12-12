// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Rotating with `account::rotate_authentication_key_from_public_key`, and reading back the
//! authentication key that Move stored.

use crate::{assert_success, MoveHarness};
use aptos_cached_packages::aptos_stdlib;
use aptos_language_e2e_tests::account::Account;
use aptos_types::{account_config::AccountResource, transaction::authenticator::AuthenticationKey};
use move_core_types::parser::parse_struct_tag;

/// `scheme` value of `account::rotate_authentication_key_from_public_key` for a `single_key::AnyPublicKey`.
pub(super) const SINGLE_KEY_SCHEME: u8 = 2;
/// `scheme` value of `account::rotate_authentication_key_from_public_key` for a `multi_key::MultiKey`.
pub(super) const MULTI_KEY_SCHEME: u8 = 3;

/// Rotates `account`, signing with its current Ed25519 key, via
/// `account::rotate_authentication_key_from_public_key`. Then checks that the authentication key that Move derived
/// from `public_key_bytes` equals `expected_auth_key`, which Rust derived.
pub(super) fn rotate_auth_key_from_public_key(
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

pub(super) fn on_chain_auth_key(harness: &MoveHarness, account: &Account) -> Vec<u8> {
    harness
        .read_resource::<AccountResource>(
            account.address(),
            parse_struct_tag("0x1::account::Account").unwrap(),
        )
        .unwrap()
        .authentication_key()
        .to_vec()
}

// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

use super::{assert_private_key_parses, assert_public_key_parses, ml_dsa_key, slh_dsa_key};
use crate::{AccountPrivateKey, AccountPublicKey, CliError};
use aptos_crypto::PrivateKey;
use aptos_types::transaction::authenticator::AnyPublicKey;

#[test]
fn slh_dsa_private_key_parses_by_aip_80_prefix() {
    assert_private_key_parses(AccountPrivateKey::SlhDsaSha2_128s(slh_dsa_key()));
}

#[test]
fn slh_dsa_public_key_parses_by_aip_80_prefix() {
    let public_key = slh_dsa_key().public_key();
    assert_public_key_parses(
        AccountPublicKey::SlhDsaSha2_128s(public_key.clone()),
        AnyPublicKey::slh_dsa_sha2_128s(public_key),
    );
}

#[test]
fn ml_dsa_44_private_key_parses_by_aip_80_prefix() {
    assert_private_key_parses(AccountPrivateKey::MlDsa44(ml_dsa_key()));
}

#[test]
fn ml_dsa_44_public_key_parses_by_aip_80_prefix() {
    let public_key = ml_dsa_key().public_key();
    assert_public_key_parses(
        AccountPublicKey::MlDsa44(public_key.clone()),
        AnyPublicKey::ml_dsa_44(public_key),
    );
}

#[test]
fn slh_dsa_key_is_rejected_where_ed25519_is_required() {
    let key = AccountPrivateKey::SlhDsaSha2_128s(slh_dsa_key());

    let error = key.try_into_ed25519("Key rotation").unwrap_err();

    assert!(matches!(
        error,
        CliError::CommandArgumentError(message)
            if message == "Key rotation only supports ed25519 keys, but the given key is slh-dsa-sha2-128s"
    ));
}

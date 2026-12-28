// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

use super::{hybrid_of, hybrid_profile, VECTOR_1};
use crate::{
    AccountPrivateKey, ProfileAuthentication, ProfileConfig, ProfileSigner, ProfileSignerSource,
    SenderPrivateKey, SenderPublicKey,
};
use aptos_types::{
    chain_id::ChainId,
    transaction::{
        authenticator::AccountAuthenticator, RawTransaction, Script, TransactionPayload,
    },
};
use move_core_types::account_address::AccountAddress;

fn local_signer(public_key_index: u8, private_key: AccountPrivateKey) -> ProfileSigner {
    ProfileSigner {
        public_key_index,
        source: ProfileSignerSource::LocalKey { private_key },
    }
}

/// A profile with explicit `authentication`, whose signers are the `keys` at `signer_indices`,
/// in that order.
fn explicit_profile(
    authentication: ProfileAuthentication,
    keys: Vec<AccountPrivateKey>,
    signer_indices: &[u8],
) -> ProfileConfig {
    let mut keys: Vec<_> = keys.into_iter().map(Some).collect();
    let signers = signer_indices
        .iter()
        .map(|index| {
            let key = keys[usize::from(*index)].take().expect("Each index once");
            local_signer(*index, key)
        })
        .collect();
    ProfileConfig {
        authentication: Some(authentication),
        signers,
        account: Some(AccountAddress::from_hex_literal("0x5").unwrap()),
        ..ProfileConfig::default()
    }
}

/// The same `count` Ed25519 keys on every call.
fn ed25519_keys(count: usize) -> Vec<AccountPrivateKey> {
    let mut generator = aptos_keygen::KeyGen::from_seed([7; 32]);
    (0..count)
        .map(|_| AccountPrivateKey::Ed25519(generator.generate_ed25519_private_key()))
        .collect()
}

fn private_key_indices(key: SenderPrivateKey) -> Vec<u8> {
    match key {
        SenderPrivateKey::MultiKey { private_keys, .. } => {
            private_keys.into_iter().map(|(index, _)| index).collect()
        },
        SenderPrivateKey::Single(key) => panic!("expected a MultiKey, got {:?}", key),
    }
}

fn raw_transaction(sender: AccountAddress) -> RawTransaction {
    let payload = TransactionPayload::Script(Script::new(vec![], vec![], vec![]));
    RawTransaction::new(sender, 0, payload, 0, 0, 0, ChainId::test())
}

#[test]
fn hybrid_profile_signs_with_both_local_keys() {
    let profile = hybrid_profile();
    let ProfileAuthentication::MultiKey { public_keys, .. } =
        profile.authentication.clone().unwrap()
    else {
        panic!("expected multi_key authentication");
    };

    assert_eq!(
        profile.sender_public_key().unwrap(),
        SenderPublicKey::MultiKey {
            public_keys,
            threshold: 2,
            signer_indices: vec![0, 1],
        }
    );
    let private_key = profile.into_sender_private_key().unwrap();
    assert_eq!(private_key_indices(private_key), vec![0, 1]);
}

#[test]
fn signers_with_the_lowest_indices_sign() {
    let authentication = ProfileAuthentication::MultiKey {
        public_keys: ed25519_keys(3)
            .iter()
            .map(AccountPrivateKey::public_key)
            .collect(),
        threshold: 2,
    };
    let profile = explicit_profile(authentication, ed25519_keys(3), &[2, 0, 1]);

    let SenderPublicKey::MultiKey { signer_indices, .. } = profile.sender_public_key().unwrap()
    else {
        panic!("expected a MultiKey");
    };
    assert_eq!(signer_indices, vec![0, 1]);
    let private_key = profile.into_sender_private_key().unwrap();
    assert_eq!(private_key_indices(private_key), vec![0, 1]);
}

#[test]
fn profile_without_enough_local_signers_is_refused() {
    let mut profile = hybrid_profile();
    profile.signers[0].source = ProfileSignerSource::Ledger {
        derivation_path: "m/44'/637'/0'/0'/0'".to_string(),
    };
    profile.validate().unwrap();

    for error in [
        profile.sender_public_key().unwrap_err(),
        profile.into_sender_private_key().unwrap_err(),
    ] {
        let error = error.to_string();
        assert!(
            error.contains("needs 2 signatures, but the profile has 1 `local_key` signers"),
            "{error}"
        );
    }
}

#[test]
fn explicit_ed25519_profile_signs_with_its_key() {
    let public_key = ed25519_keys(1)[0].public_key();
    let authentication = ProfileAuthentication::Ed25519 {
        public_key: public_key.clone(),
    };
    let profile = explicit_profile(authentication, ed25519_keys(1), &[0]);

    assert_eq!(
        profile.sender_public_key().unwrap(),
        SenderPublicKey::Single(public_key.clone())
    );
    let SenderPrivateKey::Single(private_key) = profile.into_sender_private_key().unwrap() else {
        panic!("expected a single key");
    };
    assert_eq!(private_key.public_key(), public_key);
}

#[test]
fn schemes_that_the_cli_cannot_submit_with_are_refused() {
    let public_keys: Vec<_> = ed25519_keys(2)
        .iter()
        .map(AccountPrivateKey::public_key)
        .collect();
    for authentication in [
        ProfileAuthentication::SingleKey {
            public_key: public_keys[0].clone(),
        },
        ProfileAuthentication::MultiEd25519 {
            public_keys: public_keys.clone(),
            threshold: 1,
        },
    ] {
        let profile = explicit_profile(authentication, ed25519_keys(2), &[0]);

        let error = profile.sender_public_key().unwrap_err().to_string();
        assert!(
            error.contains("cannot submit or simulate transactions"),
            "{error}"
        );
    }
}

#[test]
fn multi_key_simulation_transaction_has_zero_signatures_of_its_signers() {
    let public_key = hybrid_of(&VECTOR_1).public_key();
    let sender_key = hybrid_profile().sender_public_key().unwrap();
    let address = AccountAddress::from_hex_literal("0x5").unwrap();

    let txn = sender_key
        .simulation_transaction(raw_transaction(address))
        .unwrap();

    let sender = txn.authenticator_ref().sender();
    let AccountAuthenticator::MultiKey { authenticator } = &sender else {
        panic!("expected a MultiKey authenticator, got {:?}", sender);
    };
    let indices: Vec<_> = authenticator
        .signatures()
        .iter()
        .map(|(index, _)| *index)
        .collect();
    assert_eq!(indices, vec![0, 1]);
    assert_eq!(
        sender.authentication_key(),
        Some(public_key.authentication_key())
    );
    assert!(txn.verify_signature().is_err());
}

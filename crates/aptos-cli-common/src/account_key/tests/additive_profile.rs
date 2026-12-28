// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Profiles that keep the legacy `private_key` and `public_key` next to explicit
//! `authentication` and `signers`.

use super::{hybrid_profile, VECTOR_1_MIGRATED_PROFILE};
use crate::{
    AccountPrivateKey, ProfileConfig, ProfileSigner, ProfileSignerSource, SenderPublicKey,
};
use aptos_types::{
    chain_id::ChainId,
    transaction::{RawTransaction, Script},
};

fn migrated_profile() -> ProfileConfig {
    serde_yaml::from_str(VECTOR_1_MIGRATED_PROFILE).expect("The golden profile parses")
}

fn validation_error(profile: &ProfileConfig) -> String {
    profile.validate().unwrap_err().to_string()
}

fn another_ed25519_key() -> AccountPrivateKey {
    let mut generator = aptos_keygen::KeyGen::from_seed([11; 32]);
    AccountPrivateKey::Ed25519(generator.generate_ed25519_private_key())
}

#[test]
fn legacy_key_among_the_public_keys_is_valid() {
    let profile = migrated_profile();
    profile.validate().unwrap();

    // Without its private key, the legacy key is a watch-only key of the account.
    let watch_only = ProfileConfig {
        private_key: None,
        ..migrated_profile()
    };
    watch_only.validate().unwrap();
}

#[test]
fn legacy_key_not_among_the_public_keys_is_refused() {
    let other = another_ed25519_key();
    let profiles = [
        ProfileConfig {
            public_key: Some(other.public_key()),
            private_key: None,
            ..migrated_profile()
        },
        ProfileConfig {
            public_key: None,
            private_key: Some(other),
            ..migrated_profile()
        },
    ];

    for profile in profiles {
        let error = validation_error(&profile);
        assert!(
            error.contains("not one of the explicit authentication's public keys"),
            "{error}"
        );
    }
}

#[test]
fn legacy_private_key_must_match_the_legacy_public_key() {
    let profile = ProfileConfig {
        private_key: Some(another_ed25519_key()),
        ..migrated_profile()
    };

    let error = validation_error(&profile);
    assert!(
        error.contains("does not match legacy `public_key`"),
        "{error}"
    );
}

#[test]
fn legacy_key_also_bound_in_signers_is_refused() {
    let mut profile = migrated_profile();
    let ed25519_key = migrated_profile().private_key.unwrap();
    profile.signers.push(ProfileSigner {
        public_key_index: 0,
        source: ProfileSignerSource::LocalKey {
            private_key: ed25519_key,
        },
    });

    let error = validation_error(&profile);
    assert!(error.contains("also bound in `signers`"), "{error}");
}

#[test]
fn ledger_derivation_path_with_authentication_is_refused() {
    let profile = ProfileConfig {
        derivation_path: Some("m/44'/637'/0'/0'/0'".to_string()),
        ..migrated_profile()
    };

    let error = validation_error(&profile);
    assert!(error.contains("`derivation_path`"), "{error}");
}

#[test]
fn legacy_key_and_a_signer_meet_the_threshold() {
    let profile = hybrid_profile();
    assert!(profile.private_key.is_some());
    assert_eq!(profile.signers.len(), 1);

    let local_indices: Vec<_> = profile
        .local_signers()
        .unwrap()
        .into_iter()
        .map(|(index, _)| index)
        .collect();
    assert_eq!(local_indices, vec![0, 1]);
    let SenderPublicKey::MultiKey { signer_indices, .. } = profile.sender_public_key().unwrap()
    else {
        panic!("expected a MultiKey");
    };
    assert_eq!(signer_indices, vec![0, 1]);
    let script = Script::new(vec![], vec![], vec![]);
    let raw = RawTransaction::new_script(
        profile.account.unwrap(),
        0,
        script,
        0,
        0,
        0,
        ChainId::test(),
    );
    profile
        .sign_raw_transaction(raw)
        .unwrap()
        .verify_signature()
        .unwrap();
}

#[test]
fn single_key_commands_refuse_a_multi_key_profile_with_a_legacy_key() {
    let profile = migrated_profile();

    let error = profile.account_public_key().unwrap_err().to_string();
    assert!(error.contains("signs with a MultiKey"), "{error}");
    let error = profile.into_account_private_key().unwrap_err().to_string();
    assert!(error.contains("signs with a MultiKey"), "{error}");
}

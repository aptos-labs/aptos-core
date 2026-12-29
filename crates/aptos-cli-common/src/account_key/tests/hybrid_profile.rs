// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

use super::{hybrid_of, parse_profile, VECTOR_1, VECTOR_1_HYBRID_PROFILE};
use crate::{ProfileAuthentication, ProfileConfig, SenderPrivateKey, SenderPublicKey};

#[test]
fn hybrid_profile_matches_golden_yaml() {
    let legacy: String = VECTOR_1_HYBRID_PROFILE
        .lines()
        .take(3)
        .map(|line| format!("{line}\n"))
        .collect();
    let profile = ProfileConfig {
        authentication: Some(ProfileAuthentication::HYBRID),
        ..parse_profile(&legacy)
    };

    let yaml = serde_yaml::to_string(&profile).unwrap();

    assert_eq!(yaml.trim_start_matches("---\n"), VECTOR_1_HYBRID_PROFILE);
}

#[test]
fn hybrid_profile_signs_with_both_keys() {
    let profile = parse_profile(VECTOR_1_HYBRID_PROFILE);
    let expected = hybrid_of(&VECTOR_1).public_key();

    let public_key = profile.sender_public_key().unwrap();
    let Some(SenderPrivateKey::Hybrid(private_key)) = profile.into_sender_private_key().unwrap()
    else {
        panic!("expected the keys of a hybrid account");
    };

    assert_eq!(public_key, Some(SenderPublicKey::Hybrid(expected.clone())));
    assert_eq!(private_key.public_key(), expected);
}

#[test]
fn hybrid_profile_without_a_local_ed25519_key_is_refused() {
    let without_private_key = ProfileConfig {
        private_key: None,
        ..parse_profile(VECTOR_1_HYBRID_PROFILE)
    };
    let on_ledger = ProfileConfig {
        private_key: None,
        derivation_path: Some("m/44'/637'/0'/0'/0'".to_string()),
        ..parse_profile(VECTOR_1_HYBRID_PROFILE)
    };

    for (profile, problem) in [
        (without_private_key, "it has no `private_key`"),
        (on_ledger, "its key is on a Ledger device"),
    ] {
        let error = profile.validate().unwrap_err().to_string();
        assert!(error.contains(problem), "{error}");
        assert!(profile.into_sender_private_key().is_err());
    }
}

#[test]
fn unknown_authentication_type_or_derivation_scheme_fails_to_parse() {
    for (from, to) in [
        ("type: hybrid", "type: multi_key"),
        ("ed25519-hkdf-sha512-v1", "ed25519-hkdf-sha512-v2"),
    ] {
        let yaml = VECTOR_1_HYBRID_PROFILE.replace(from, to);

        let error = serde_yaml::from_str::<ProfileConfig>(&yaml)
            .unwrap_err()
            .to_string();

        let unknown = to.trim_start_matches("type: ");
        assert!(
            error.contains(&format!("unknown variant `{unknown}`")),
            "{error}"
        );
    }
}

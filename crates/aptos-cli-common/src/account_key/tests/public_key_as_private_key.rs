// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

use crate::AccountPrivateKey;
use aptos_keygen::KeyGen;

/// An Ed25519, an SLH-DSA-SHA2-128s and an ML-DSA-44 private key.
fn private_keys() -> [AccountPrivateKey; 3] {
    let mut keygen = KeyGen::from_seed([0; 32]);
    [
        AccountPrivateKey::Ed25519(keygen.generate_ed25519_private_key()),
        AccountPrivateKey::SlhDsaSha2_128s(keygen.generate_slh_dsa_sha2_128s_private_key()),
        AccountPrivateKey::MlDsa44(keygen.generate_ml_dsa_44_private_key()),
    ]
}

#[test]
fn public_key_is_refused_as_private_key() {
    for private_key in private_keys() {
        let public_key = private_key.public_key().to_aip_80_string().unwrap();
        for input in [public_key.clone(), format!(" \n{public_key}")] {
            let error = AccountPrivateKey::from_aip_80_str(&input).unwrap_err();
            let expected = "expected a private key, but got a public key";
            assert!(error.to_string().contains(expected), "{input}: {error}");
        }
    }
}

#[test]
fn private_key_still_decodes() {
    for private_key in private_keys() {
        let encoded = private_key.to_aip_80_string().unwrap();
        let decoded = AccountPrivateKey::from_aip_80_str(&encoded).unwrap();
        assert_eq!(decoded.public_key(), private_key.public_key(), "{encoded}");
    }
}

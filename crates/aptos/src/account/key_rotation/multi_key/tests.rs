// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

use super::{check_signs_for_account, keys::NewMultiKey};
use crate::Tool;
use aptos_cli_common::{AccountPrivateKey, AccountPublicKey};
use aptos_crypto::{ed25519::Ed25519PrivateKey, ml_dsa_44, slh_dsa_sha2_128s, Uniform};
use aptos_types::account_address::AccountAddress;
use clap::Parser;
use rand::rngs::OsRng;
use std::path::PathBuf;

fn ed25519_bytes() -> [u8; 32] {
    Ed25519PrivateKey::generate(&mut OsRng).to_bytes()
}

fn ed25519(bytes: &[u8; 32]) -> AccountPrivateKey {
    AccountPrivateKey::Ed25519(Ed25519PrivateKey::try_from(bytes.as_slice()).unwrap())
}

fn held(name: &str, key: AccountPrivateKey) -> (PathBuf, AccountPrivateKey) {
    (PathBuf::from(name), key)
}

fn assert_refused(
    public_keys: Vec<AccountPublicKey>,
    threshold: u8,
    held: Vec<(PathBuf, AccountPrivateKey)>,
    expected: &str,
) {
    match NewMultiKey::new(public_keys, threshold, held) {
        Ok(_) => panic!("The MultiKey is accepted, not refused with {expected}"),
        Err(err) => assert!(err.to_string().contains(expected), "{err}"),
    }
}

#[test]
fn invalid_multi_keys_are_refused() {
    let [a, b] = [ed25519_bytes(), ed25519_bytes()];
    let keys = [ed25519(&a).public_key(), ed25519(&b).public_key()];
    let too_many = (0..33).map(|_| ed25519(&ed25519_bytes()).public_key());
    assert_refused(keys.to_vec(), 0, vec![], "signatures is 0");
    assert_refused(keys.to_vec(), 3, vec![], "2 < 3");
    assert_refused(too_many.collect(), 1, vec![], "greater than 32");
    assert_refused(vec![keys[0].clone(); 2], 1, vec![], "indices 0 and 1");
    let b_held = vec![held("b", ed25519(&b))];
    assert_refused(keys[..1].to_vec(), 1, b_held, "b is not one of");
    let twice = vec![held("a", ed25519(&a)), held("a-copy", ed25519(&a))];
    assert_refused(keys.to_vec(), 1, twice, "a-copy is given twice");
}

#[test]
fn profile_of_a_2_of_3_signs_for_the_new_authentication_key() {
    let slh_dsa = slh_dsa_sha2_128s::PrivateKey::generate(&mut OsRng);
    let ml_dsa = AccountPrivateKey::MlDsa44(ml_dsa_44::PrivateKey::generate(&mut OsRng));
    let ed25519_key = ed25519(&ed25519_bytes());
    let public_keys = vec![
        ed25519_key.public_key(),
        AccountPrivateKey::SlhDsaSha2_128s(slh_dsa).public_key(),
        ml_dsa.public_key(),
    ];
    let held_keys = vec![held("ml-dsa", ml_dsa), held("ed25519", ed25519_key)];
    let new_key = NewMultiKey::new(public_keys, 2, held_keys).unwrap();
    let multi_key = new_key.multi_key();
    let address = AccountAddress::random();

    let profile = new_key.into_profile(address).unwrap();

    check_signs_for_account(&profile, address, &multi_key).unwrap();
    let indices: Vec<_> = profile.signers.iter().map(|s| s.public_key_index).collect();
    assert_eq!(indices, [0, 2]);
    assert!(profile.private_key.is_none() && profile.public_key.is_none());
    let yaml = serde_yaml::to_value(&profile).unwrap();
    assert_eq!(yaml["authentication"]["type"], "multi_key");
}

#[test]
fn only_multi_key_flags_go_with_new_public_keys() {
    let key = ed25519(&ed25519_bytes())
        .public_key()
        .to_aip_80_string()
        .unwrap();
    let multi_key = format!("--new-public-key {key} --new-threshold 1");
    let parses = |flags: &str| {
        let args = format!("aptos account rotate-key --skip-saving-profile {flags}");
        Tool::try_parse_from(args.split_whitespace()).is_ok()
    };
    assert!(parses(&format!(
        "{multi_key} --new-private-key-file a --new-private-key-file b"
    )));
    assert!(parses(&multi_key));
    assert!(!parses(&format!("{multi_key} --new-private-key {key}")));
    assert!(!parses(&format!("{multi_key} --new-derivation-index 0")));
    assert!(!parses(&format!("--new-public-key {key}")));
}

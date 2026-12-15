// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Tests for `FeatureFlag::DISABLE_ELLIPTIC_CURVE_ACCOUNT_SIGNATURES`, which rejects Ed25519,
//! MultiEd25519 and Secp256k1 ECDSA account signatures, but keeps passkeys (WebAuthn), keyless
//! and non-EC signatures (e.g., SLH-DSA) working. Passkeys and keyless are left out on purpose:
//! they already have their own feature flags.
//!
//! Keyless coverage lives in `keyless_feature_gating.rs`, next to the keyless setup helpers.

use crate::{assert_success, MoveHarness};
use aptos_cached_packages::aptos_stdlib;
use aptos_crypto::{
    ed25519::Ed25519PrivateKey,
    multi_ed25519::{MultiEd25519PrivateKey, MultiEd25519PublicKey},
    secp256k1_ecdsa, secp256r1_ecdsa, signing_message, slh_dsa_sha2_128s, HashValue, PrivateKey,
    SigningKey, Uniform,
};
use aptos_language_e2e_tests::account::{Account, AccountPublicKey};
use aptos_types::{
    on_chain_config::FeatureFlag,
    transaction::{
        authenticator::{
            AccountAuthenticator, AnyPublicKey, AnySignature, AuthenticationKey,
            SingleKeyAuthenticator, TransactionAuthenticator,
        },
        webauthn::{AssertionSignature, PartialAuthenticatorAssertionResponse},
        RawTransaction, RawTransactionWithData, SignedTransaction, TransactionStatus,
    },
};
use move_core_types::{account_address::AccountAddress, vm_status::StatusCode};
use passkey_types::{
    crypto::sha256,
    webauthn::{ClientDataType, CollectedClientData},
    Bytes,
};

const BALANCE: u64 = 1_000_000_000_000;

/// Sample WebAuthn `AuthenticatorData` (same as in the API's WebAuthn tests).
static AUTHENTICATOR_DATA: &[u8] = &[
    73, 150, 13, 229, 136, 14, 140, 104, 116, 52, 23, 15, 100, 118, 96, 91, 143, 228, 174, 185,
    162, 134, 50, 199, 153, 92, 243, 186, 131, 29, 151, 99, 29, 0, 0, 0, 0,
];

fn new_harness(disable_ec_sigs: bool) -> MoveHarness {
    let flags = vec![
        FeatureFlag::SINGLE_SENDER_AUTHENTICATOR,
        FeatureFlag::WEBAUTHN_SIGNATURE,
        FeatureFlag::SLH_DSA_SHA2_128S_SIGNATURE,
    ];
    let mut h = MoveHarness::new_with_features(flags, vec![]);
    let ec_flag = vec![FeatureFlag::DISABLE_ELLIPTIC_CURVE_ACCOUNT_SIGNATURES];
    if disable_ec_sigs {
        h.enable_features(ec_flag, vec![]);
    } else {
        h.enable_features(vec![], ec_flag);
    }
    h
}

fn new_any_key_account(h: &mut MoveHarness, pk: AnyPublicKey) -> Account {
    let addr = AuthenticationKey::any_key(pk.clone()).account_address();
    let acc = Account::new_from_addr(addr, AccountPublicKey::AnyPublicKey(pk));
    h.store_and_fund_account(&acc, BALANCE, 0)
}

fn transfer_raw_txn(h: &mut MoveHarness, sender: &Account) -> RawTransaction {
    h.create_transaction_without_sign(
        sender,
        aptos_stdlib::aptos_account_transfer(AccountAddress::from_hex_literal("0xb0b").unwrap(), 1),
    )
    .raw()
}

fn assert_gated(output_status: &TransactionStatus) {
    match output_status {
        TransactionStatus::Discard(status) => assert_eq!(
            *status,
            StatusCode::FEATURE_UNDER_GATING,
            "expected FEATURE_UNDER_GATING, got {:?}",
            status
        ),
        other => panic!("expected Discard(FEATURE_UNDER_GATING), got {:?}", other),
    }
}

fn assert_outcome(h: &mut MoveHarness, txn: SignedTransaction, should_succeed: bool) {
    let status = h.run(txn);
    if should_succeed {
        assert_success!(status);
    } else {
        assert_gated(&status);
    }
}

fn ed25519_txn(h: &mut MoveHarness) -> SignedTransaction {
    let sender = h.new_account_with_key_pair();
    let raw = transfer_raw_txn(h, &sender);
    let sig = sender.privkey.sign(&raw).unwrap();
    SignedTransaction::new(raw, sender.pubkey.as_ed25519().unwrap(), sig)
}

fn single_key_ed25519_txn(h: &mut MoveHarness) -> SignedTransaction {
    let sk = Ed25519PrivateKey::generate_for_testing();
    let pk = sk.public_key();
    let sender = new_any_key_account(h, AnyPublicKey::ed25519(pk.clone()));
    let raw = transfer_raw_txn(h, &sender);
    let sig = sk.sign(&raw).unwrap();
    SignedTransaction::new_single_sender(
        raw,
        AccountAuthenticator::single_key(SingleKeyAuthenticator::new(
            AnyPublicKey::ed25519(pk),
            AnySignature::ed25519(sig),
        )),
    )
}

/// The MultiEd25519 sender account is not created on chain: the harness cannot store an account
/// with a MultiEd25519 auth key. That is fine, since the feature gating check runs before the
/// prologue looks up the sender, so the transaction is still discarded with FEATURE_UNDER_GATING.
fn multi_ed25519_txn(h: &mut MoveHarness) -> SignedTransaction {
    let sk = MultiEd25519PrivateKey::generate_for_testing();
    let pk = MultiEd25519PublicKey::from(&sk);
    let addr = AuthenticationKey::multi_ed25519(&pk).account_address();
    let sender = Account::new_from_addr(
        addr,
        AccountPublicKey::Ed25519(Ed25519PrivateKey::generate_for_testing().public_key()),
    );
    let raw = transfer_raw_txn(h, &sender);
    let sig = sk.sign(&raw).unwrap();
    SignedTransaction::new_signed_transaction(raw, TransactionAuthenticator::multi_ed25519(pk, sig))
}

fn secp256k1_txn(h: &mut MoveHarness) -> SignedTransaction {
    let sk = secp256k1_ecdsa::PrivateKey::generate_for_testing();
    let pk = sk.public_key();
    let sender = new_any_key_account(h, AnyPublicKey::secp256k1_ecdsa(pk.clone()));
    transfer_raw_txn(h, &sender)
        .sign_secp256k1_ecdsa(&sk, pk)
        .unwrap()
        .into_inner()
}

fn slh_dsa_txn(h: &mut MoveHarness) -> SignedTransaction {
    let sk = slh_dsa_sha2_128s::PrivateKey::generate_for_testing();
    let pk = sk.public_key();
    let sender = new_any_key_account(h, AnyPublicKey::slh_dsa_sha2_128s(pk.clone()));
    transfer_raw_txn(h, &sender)
        .sign_slh_dsa_sha2_128s(&sk, pk)
        .unwrap()
        .into_inner()
}

fn webauthn_txn(h: &mut MoveHarness) -> SignedTransaction {
    let sk = secp256r1_ecdsa::PrivateKey::generate_for_testing();
    let pk = secp256r1_ecdsa::PublicKey::from(&sk);
    let any_pk = AnyPublicKey::Secp256r1Ecdsa { public_key: pk };
    let sender = new_any_key_account(h, any_pk.clone());
    let raw = transfer_raw_txn(h, &sender);

    let challenge = HashValue::sha3_256_of(signing_message(&raw).unwrap().as_slice());
    let client_data = CollectedClientData {
        ty: ClientDataType::Get,
        challenge: String::from(Bytes::from(challenge.to_vec())),
        origin: "http://localhost:5173".to_string(),
        cross_origin: None,
        unknown_keys: Default::default(),
    };
    let client_data_json = serde_json::to_vec(&client_data).unwrap();
    let signature_material = [AUTHENTICATOR_DATA, &sha256(&client_data_json)].concat();
    let signature = sk.sign_arbitrary_message(&signature_material);

    let sig = AnySignature::WebAuthn {
        signature: PartialAuthenticatorAssertionResponse::new(
            AssertionSignature::Secp256r1Ecdsa { signature },
            AUTHENTICATOR_DATA.to_vec(),
            client_data_json,
        ),
    };
    SignedTransaction::new_single_sender(
        raw,
        AccountAuthenticator::single_key(SingleKeyAuthenticator::new(any_pk, sig)),
    )
}

/// An SLH-DSA sender whose gas is paid by an Ed25519 fee payer.
fn slh_dsa_sender_with_ed25519_fee_payer_txn(h: &mut MoveHarness) -> SignedTransaction {
    let sk = slh_dsa_sha2_128s::PrivateKey::generate_for_testing();
    let pk = sk.public_key();
    let sender = new_any_key_account(h, AnyPublicKey::slh_dsa_sha2_128s(pk.clone()));
    let fee_payer = h.new_account_with_key_pair();

    let raw = transfer_raw_txn(h, &sender);
    let msg = RawTransactionWithData::new_fee_payer(raw.clone(), vec![], *fee_payer.address());
    let sender_sig = sk.sign(&msg).unwrap();
    let fee_payer_sig = fee_payer.privkey.sign(&msg).unwrap();
    let fee_payer_pk = fee_payer.pubkey.as_ed25519().unwrap();

    SignedTransaction::new_fee_payer(
        raw,
        AccountAuthenticator::single_key(SingleKeyAuthenticator::new(
            AnyPublicKey::slh_dsa_sha2_128s(pk),
            AnySignature::slh_dsa_sha2_128s(sender_sig),
        )),
        vec![],
        vec![],
        *fee_payer.address(),
        AccountAuthenticator::ed25519(fee_payer_pk, fee_payer_sig),
    )
}

#[test]
fn ec_signatures_allowed_when_flag_disabled() {
    let mut h = new_harness(false);
    for make_txn in [
        ed25519_txn,
        single_key_ed25519_txn,
        secp256k1_txn,
        slh_dsa_txn,
        webauthn_txn,
        slh_dsa_sender_with_ed25519_fee_payer_txn,
    ] {
        let txn = make_txn(&mut h);
        assert_outcome(&mut h, txn, true);
    }
}

#[test]
fn ec_signatures_rejected_when_flag_enabled() {
    let mut h = new_harness(true);
    for make_txn in [
        ed25519_txn,
        single_key_ed25519_txn,
        multi_ed25519_txn,
        secp256k1_txn,
        slh_dsa_sender_with_ed25519_fee_payer_txn,
    ] {
        let txn = make_txn(&mut h);
        assert_outcome(&mut h, txn, false);
    }
}

#[test]
fn non_ec_and_passkey_signatures_allowed_when_flag_enabled() {
    let mut h = new_harness(true);
    for make_txn in [slh_dsa_txn, webauthn_txn] {
        let txn = make_txn(&mut h);
        assert_outcome(&mut h, txn, true);
    }
}

/// Applies the feature flag changes of the "go in the bunker" governance proposal. Keep in sync
/// with `aptos-move/aptos-release-builder/data/go-in-the-bunker.yaml`, whose contents are checked
/// by the `go_in_the_bunker_proposal` test in `aptos-release-builder`.
pub(super) fn go_in_the_bunker(h: &mut MoveHarness) {
    h.enable_features(
        vec![FeatureFlag::DISABLE_ELLIPTIC_CURVE_ACCOUNT_SIGNATURES],
        vec![
            FeatureFlag::KEYLESS_ACCOUNTS,
            FeatureFlag::WEBAUTHN_SIGNATURE,
        ],
    );
}

/// In the bunker, elliptic-curve and passkey signatures are rejected, while a non-EC scheme like
/// SLH-DSA keeps working. See `keyless_feature_gating.rs` for what happens to keyless.
#[test]
fn go_in_the_bunker_rejects_ec_and_passkey_signatures() {
    let mut h = new_harness(false);
    go_in_the_bunker(&mut h);
    for make_txn in [
        ed25519_txn,
        single_key_ed25519_txn,
        multi_ed25519_txn,
        secp256k1_txn,
        webauthn_txn,
        slh_dsa_sender_with_ed25519_fee_payer_txn,
    ] {
        let txn = make_txn(&mut h);
        assert_outcome(&mut h, txn, false);
    }

    let txn = slh_dsa_txn(&mut h);
    assert_outcome(&mut h, txn, true);
}

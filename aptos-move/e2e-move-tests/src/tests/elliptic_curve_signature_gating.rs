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
use aptos_language_e2e_tests::{
    account::{Account, AccountPublicKey},
    compile::compile_script,
};
use aptos_sdk::types::LocalAccount;
use aptos_types::{
    on_chain_config::{FeatureFlag, Features, OnChainConfig},
    transaction::{
        authenticator::{
            AccountAuthenticator, AnyPublicKey, AnySignature, AuthenticationKey, MultiKey,
            MultiKeyAuthenticator, SingleKeyAuthenticator, TransactionAuthenticator,
        },
        webauthn::{AssertionSignature, PartialAuthenticatorAssertionResponse},
        RawTransaction, RawTransactionWithData, SignedTransaction, TransactionOutput,
        TransactionPayload, TransactionStatus,
    },
};
use move_core_types::{account_address::AccountAddress, vm_status::StatusCode};
use passkey_types::{
    crypto::sha256,
    webauthn::{ClientDataType, CollectedClientData},
    Bytes,
};
use std::sync::Arc;
use test_case::test_case;

const BALANCE: u64 = 1_000_000_000_000;

/// Sample WebAuthn `AuthenticatorData` (same as in the API's WebAuthn tests).
static AUTHENTICATOR_DATA: &[u8] = &[
    73, 150, 13, 229, 136, 14, 140, 104, 116, 52, 23, 15, 100, 118, 96, 91, 143, 228, 174, 185,
    162, 134, 50, 199, 153, 92, 243, 186, 131, 29, 151, 99, 29, 0, 0, 0, 0,
];

fn on_chain_features(h: &MoveHarness) -> Features {
    Features::fetch_config(h.executor.get_state_view())
        .expect("failed to read feature flags")
        .expect("genesis must publish the Features resource")
}

fn new_harness(disable_ec_sigs: bool) -> MoveHarness {
    let flags = vec![
        FeatureFlag::SINGLE_SENDER_AUTHENTICATOR,
        FeatureFlag::GAS_PAYER_ENABLED,
        FeatureFlag::ACCOUNT_ABSTRACTION,
        FeatureFlag::DERIVABLE_ACCOUNT_ABSTRACTION,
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

/// Check the mempool validator and execution against the same signed transaction and state.
#[track_caller]
fn assert_outcome(
    h: &mut MoveHarness,
    txn: SignedTransaction,
    expected_discard: Option<StatusCode>,
) -> TransactionOutput {
    let validation = h.executor.validate_transaction(txn.clone());
    assert_eq!(validation.status(), expected_discard);
    let output = h.run_raw(txn);
    if let Some(code) = expected_discard {
        assert_eq!(output.status(), &TransactionStatus::Discard(code));
        assert_eq!(output.gas_used(), 0);
        assert!(output.write_set().is_empty());
    } else {
        assert_success!(*output.status());
    }
    output
}

/// A discard must leave the transaction valid at the same sequence number after lifting the gate.
#[track_caller]
fn assert_rejected_when_enabled(h: &mut MoveHarness, txn: SignedTransaction, code: StatusCode) {
    let flag = FeatureFlag::DISABLE_ELLIPTIC_CURVE_ACCOUNT_SIGNATURES;
    h.enable_features(vec![flag], vec![]);
    assert_outcome(h, txn.clone(), Some(code));
    h.enable_features(vec![], vec![flag]);
    assert_outcome(h, txn, None);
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

fn webauthn_signature(sk: &secp256r1_ecdsa::PrivateKey, message: &[u8]) -> AnySignature {
    let challenge = HashValue::sha3_256_of(message);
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

    AnySignature::WebAuthn {
        signature: PartialAuthenticatorAssertionResponse::new(
            AssertionSignature::Secp256r1Ecdsa { signature },
            AUTHENTICATOR_DATA.to_vec(),
            client_data_json,
        ),
    }
}

fn webauthn_txn(h: &mut MoveHarness) -> SignedTransaction {
    let sk = secp256r1_ecdsa::PrivateKey::generate_for_testing();
    let any_pk = AnyPublicKey::secp256r1_ecdsa(sk.public_key());
    let sender = new_any_key_account(h, any_pk.clone());
    let raw = transfer_raw_txn(h, &sender);
    let sig = webauthn_signature(&sk, &raw.signing_message().unwrap());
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
fn ec_signatures_enabled_at_genesis() {
    // Check fresh genesis before the other tests override the flag in new_harness.
    let h = MoveHarness::new();
    assert!(
        !on_chain_features(&h).is_enabled(FeatureFlag::DISABLE_ELLIPTIC_CURVE_ACCOUNT_SIGNATURES)
    );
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
        assert_outcome(&mut h, txn, None);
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
        assert_outcome(&mut h, txn, Some(StatusCode::FEATURE_UNDER_GATING));
    }
}

#[test]
fn non_ec_and_passkey_signatures_allowed_when_flag_enabled() {
    let mut h = new_harness(true);
    for make_txn in [slh_dsa_txn, webauthn_txn] {
        let txn = make_txn(&mut h);
        assert_outcome(&mut h, txn, None);
    }
}

/// Use distinct passkeys so only the Ed25519 signer can trigger the gate.
enum Agent {
    Ed25519(Account),
    Passkey(Account, secp256r1_ecdsa::PrivateKey),
}

impl Agent {
    fn passkey(h: &mut MoveHarness, seed: u8) -> Self {
        let sk = secp256r1_ecdsa::PrivateKey::try_from(&[seed; 32][..]).unwrap();
        let account = new_any_key_account(h, AnyPublicKey::secp256r1_ecdsa(sk.public_key()));
        Self::Passkey(account, sk)
    }

    fn account(&self) -> &Account {
        match self {
            Self::Ed25519(account) | Self::Passkey(account, _) => account,
        }
    }

    fn sign(&self, message: &RawTransactionWithData) -> AccountAuthenticator {
        match self {
            Self::Ed25519(account) => AccountAuthenticator::ed25519(
                account.privkey.public_key(),
                account.privkey.sign(message).unwrap(),
            ),
            Self::Passkey(_, sk) => AccountAuthenticator::single_key(SingleKeyAuthenticator::new(
                AnyPublicKey::secp256r1_ecdsa(sk.public_key()),
                webauthn_signature(sk, &signing_message(message).unwrap()),
            )),
        }
    }
}

fn multi_agent_txn(
    h: &mut MoveHarness,
    sender: &Agent,
    secondaries: &[&Agent],
    fee_payer: Option<&Agent>,
) -> SignedTransaction {
    // The script takes the sender and each secondary signer. Only gas changes balances.
    let params = (0..=secondaries.len())
        .map(|i| format!("s{i}: signer"))
        .collect::<Vec<_>>()
        .join(", ");
    let script = compile_script(
        &format!("script\nentry public fun main({params})\n  ret\n"),
        vec![],
    );
    let raw = h
        .create_transaction_without_sign(sender.account(), TransactionPayload::Script(script))
        .raw();
    let addresses: Vec<_> = secondaries.iter().map(|s| *s.account().address()).collect();
    let message = if fee_payer.is_some() {
        // Allow the sponsor to be chosen after the other parties have signed.
        RawTransactionWithData::new_fee_payer(raw.clone(), addresses.clone(), AccountAddress::ZERO)
    } else {
        RawTransactionWithData::new_multi_agent(raw.clone(), addresses.clone())
    };
    let sender_auth = sender.sign(&message);
    let secondary_auths = secondaries.iter().map(|s| s.sign(&message)).collect();
    if let Some(payer) = fee_payer {
        let address = *payer.account().address();
        let payer_message =
            RawTransactionWithData::new_fee_payer(raw.clone(), addresses.clone(), address);
        SignedTransaction::new_fee_payer(
            raw,
            sender_auth,
            addresses,
            secondary_auths,
            address,
            payer.sign(&payer_message),
        )
    } else {
        SignedTransaction::new_multi_agent(raw, sender_auth, addresses, secondary_auths)
    }
}

#[test_case(1, 0; "only_secondary")]
#[test_case(2, 0; "first_of_two")]
#[test_case(2, 1; "second_of_two")]
fn multi_agent_rejects_blocked_secondary(count: usize, blocked_index: usize) {
    let mut h = new_harness(false);
    let sender = Agent::passkey(&mut h, 1);
    let secondary = Agent::passkey(&mut h, 2);
    let payer = Agent::passkey(&mut h, 3);
    let blocked = Agent::Ed25519(h.new_account_with_key_pair());
    let mut signers = vec![&secondary; count];
    signers[blocked_index] = &blocked;

    for sponsor in [None, Some(&payer)] {
        let txn = multi_agent_txn(&mut h, &sender, &signers, sponsor);
        assert_rejected_when_enabled(&mut h, txn, StatusCode::FEATURE_UNDER_GATING);
    }
}

#[test]
fn multi_agent_checks_sender_and_fee_payer_independently() {
    let mut h = new_harness(false);
    let sender = Agent::passkey(&mut h, 1);
    let secondary = Agent::passkey(&mut h, 2);
    let blocked = Agent::Ed25519(h.new_account_with_key_pair());

    let txn = multi_agent_txn(&mut h, &blocked, &[&secondary], Some(&sender));
    assert_rejected_when_enabled(&mut h, txn, StatusCode::FEATURE_UNDER_GATING);
    let txn = multi_agent_txn(&mut h, &sender, &[&secondary], Some(&blocked));
    assert_rejected_when_enabled(&mut h, txn, StatusCode::FEATURE_UNDER_GATING);
}

#[test]
fn allowed_multi_agent_transactions_charge_only_the_gas_payer() {
    let mut h = new_harness(true);
    let sender = Agent::passkey(&mut h, 1);
    let secondary = Agent::passkey(&mut h, 2);
    let payer = Agent::passkey(&mut h, 3);
    let mut sender_balance = BALANCE;
    let mut payer_balance = BALANCE;

    for (signers, sponsor) in [
        (vec![], Some(&payer)),
        (vec![&secondary], Some(&payer)),
        (vec![&secondary], None),
    ] {
        let txn = multi_agent_txn(&mut h, &sender, &signers, sponsor);
        let gas_price = txn.gas_unit_price();
        let output = assert_outcome(&mut h, txn, None);
        let fee = output.gas_used() * gas_price;
        assert!(fee > 0);
        if sponsor.is_some() {
            payer_balance -= fee;
        } else {
            sender_balance -= fee;
        }
        assert_eq!(
            h.read_aptos_balance(sender.account().address()),
            sender_balance
        );
        assert_eq!(h.read_aptos_balance(secondary.account().address()), BALANCE);
        assert_eq!(
            h.read_aptos_balance(payer.account().address()),
            payer_balance
        );
    }
}

#[test_case(true, false; "unused_ed25519_key")]
#[test_case(false, true; "ed25519_only")]
#[test_case(true, true; "extra_ed25519_signature_beyond_threshold")]
fn mixed_multi_key_gates_only_supplied_signatures(use_passkey: bool, use_ed25519: bool) {
    let mut h = new_harness(false);
    let passkey = secp256r1_ecdsa::PrivateKey::generate_for_testing();
    let ed = Ed25519PrivateKey::generate_for_testing();
    let keys = MultiKey::new(
        vec![
            AnyPublicKey::secp256r1_ecdsa(passkey.public_key()),
            AnyPublicKey::ed25519(ed.public_key()),
        ],
        1,
    )
    .unwrap();

    // Fund the derived address directly so its authentication key is the MultiKey.
    let address = AuthenticationKey::multi_key(keys.clone()).account_address();
    let sender = Account::new_from_addr(address, AccountPublicKey::Ed25519(ed.public_key()));
    let funder = h.new_account_with_key_pair();
    assert_success!(h.run_transaction_payload(
        &funder,
        aptos_stdlib::aptos_account_transfer(address, BALANCE)
    ));

    let raw = transfer_raw_txn(&mut h, &sender);
    let mut signatures = vec![];
    if use_passkey {
        signatures.push((
            0,
            webauthn_signature(&passkey, &raw.signing_message().unwrap()),
        ));
    }
    if use_ed25519 {
        signatures.push((1, AnySignature::ed25519(ed.sign(&raw).unwrap())));
    }
    let auth = MultiKeyAuthenticator::new(keys, signatures).unwrap();
    let txn = SignedTransaction::new_single_sender(raw, AccountAuthenticator::multi_key(auth));
    if use_ed25519 {
        assert_rejected_when_enabled(&mut h, txn, StatusCode::FEATURE_UNDER_GATING);
    } else {
        h.enable_features(
            vec![FeatureFlag::DISABLE_ELLIPTIC_CURVE_ACCOUNT_SIGNATURES],
            vec![],
        );
        assert_outcome(&mut h, txn, None);
    }
}

#[test]
fn solana_derivable_account_rejected_when_flag_enabled() {
    let mut h = new_harness(false);
    // Sign In With Solana uses the base58 encoding of this test key's public key.
    let sk = Ed25519PrivateKey::try_from(&[1u8; 32][..]).unwrap();
    let public_key = "AKnL4NNf3DGWZJS6cPknBuEGnVsV4A4m5tgebLHaRSZ9";
    let domain = "aptos.com";
    let solana = LocalAccount::new_domain_aa(
        "0x1::solana_derivable_account::authenticate"
            .parse()
            .unwrap(),
        bcs::to_bytes(&(public_key, domain)).unwrap(),
        Arc::new(move |digest| {
            let message = format!(
                "{domain} wants you to sign in with your Solana account:\n{public_key}\n\n\
                 Please confirm you explicitly initiated this request from {domain}. \
                 You are approving to execute transaction 0x1::aptos_account::transfer \
                 on Aptos blockchain (local).\n\nNonce: 0x{}",
                hex::encode(digest)
            );
            let signature = sk.sign_arbitrary_message(message.as_bytes());
            // SIWSAbstractSignature::MessageV1 { signature }
            bcs::to_bytes(&(0u8, signature.to_bytes().to_vec())).unwrap()
        }),
        0,
    );
    let sender = h.new_account_at(solana.address());
    let txn = transfer_raw_txn(&mut h, &sender)
        .sign_aa_transaction(solana.auth(), vec![], vec![], None)
        .unwrap()
        .into_inner();

    // The framework checks this flag during Move authentication.
    assert_rejected_when_enabled(&mut h, txn, StatusCode::ABORTED);
}

/// Applies the feature flag changes of the "go in the bunker" governance proposal. Keep in sync
/// with `aptos-move/aptos-release-builder/data/go-in-the-bunker.yaml`, whose contents are checked
/// by the `go_in_the_bunker_proposal` test in `aptos-release-builder`.
pub(super) fn go_in_the_bunker(h: &mut MoveHarness) {
    h.enable_features(vec![FeatureFlag::SLH_DSA_SHA2_128S_SIGNATURE], vec![]);
    assert!(on_chain_features(h).is_enabled(FeatureFlag::SLH_DSA_SHA2_128S_SIGNATURE));
    h.enable_features(
        vec![
            FeatureFlag::SLH_DSA_SHA2_128S_SIGNATURE,
            FeatureFlag::DISABLE_ELLIPTIC_CURVE_ACCOUNT_SIGNATURES,
        ],
        vec![
            FeatureFlag::KEYLESS_ACCOUNTS,
            FeatureFlag::WEBAUTHN_SIGNATURE,
        ],
    );
}

/// Start with SLH-DSA disabled so the proposal must enable it. See
/// `keyless_feature_gating.rs` for what happens to keyless.
#[test]
fn go_in_the_bunker_rejects_ec_and_passkey_signatures() {
    let mut h = new_harness(false);
    h.enable_features(vec![], vec![FeatureFlag::SLH_DSA_SHA2_128S_SIGNATURE]);
    let slh_dsa = slh_dsa_txn(&mut h);
    assert_outcome(
        &mut h,
        slh_dsa.clone(),
        Some(StatusCode::FEATURE_UNDER_GATING),
    );

    go_in_the_bunker(&mut h);
    assert_outcome(&mut h, slh_dsa, None);
    for make_txn in [
        ed25519_txn,
        single_key_ed25519_txn,
        multi_ed25519_txn,
        secp256k1_txn,
        webauthn_txn,
        slh_dsa_sender_with_ed25519_fee_payer_txn,
    ] {
        let txn = make_txn(&mut h);
        assert_outcome(&mut h, txn, Some(StatusCode::FEATURE_UNDER_GATING));
    }
}

// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! A SingleKey ML-DSA-44 account transfers funds through the REST API.

use super::{
    accounts::{create_accounts, enable_ml_dsa_44_and_create_recipient, ml_dsa_44_key_pair},
    rendering::{api_signature, assert_ml_dsa_44_json, check_golden_signature},
    submission::submit_transfer,
};
use aptos_api_test_context::TestContext;
use aptos_sdk::types::transaction::{
    authenticator::{AccountAuthenticator, AnyPublicKey, AnySignature, AuthenticationKey},
    SignedTransaction,
};

pub(super) async fn transfer_from_single_key_account(mut context: TestContext) {
    let other = enable_ml_dsa_44_and_create_recipient(&mut context).await;
    let (private_key, public_key) = ml_dsa_44_key_pair();
    let address =
        AuthenticationKey::any_key(AnyPublicKey::ml_dsa_44(public_key.clone())).account_address();
    let mut account = create_accounts(&mut context, address, &other).await;

    let current_ledger_version = u64::from(context.get_latest_ledger_info().ledger_version);
    let ed25519_txn = context.account_transfer(&mut account, &other, 5);
    let ml_dsa_txn = ed25519_txn
        .into_raw_transaction()
        .sign_ml_dsa_44(&private_key, public_key.clone())
        .unwrap()
        .into_inner();
    submit_transfer(&mut context, &ml_dsa_txn, &other).await;
    check_golden_signature(&mut context, current_ledger_version).await;

    let signature = api_signature(&context, &ml_dsa_txn).await;
    assert_ml_dsa_44_json(&signature["public_key"], &public_key.to_bytes());
    assert_ml_dsa_44_json(&signature["signature"], &sender_signature(&ml_dsa_txn));
}

/// The ML-DSA-44 signature bytes of a SingleKey sender.
fn sender_signature(txn: &SignedTransaction) -> Vec<u8> {
    let AccountAuthenticator::SingleKey { authenticator } = txn.authenticator().sender() else {
        panic!("expected a SingleKey authenticator");
    };
    let AnySignature::MlDsa44 { signature } = authenticator.signature() else {
        panic!("expected an ML-DSA-44 signature");
    };
    signature.to_bytes()
}

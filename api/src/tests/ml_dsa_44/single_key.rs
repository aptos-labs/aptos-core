// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! A SingleKey ML-DSA-44 account transfers funds through the REST API.

use super::{
    api_signature, assert_ml_dsa_44_json, create_accounts, enable_ml_dsa_44_and_create_recipient,
    ml_dsa_44_key_pair, submit_transfer,
};
use crate::tests::new_test_context_with_orderless_flags;
use aptos_api_test_context::{current_function_name, TestContext};
use aptos_sdk::types::transaction::{
    authenticator::{AccountAuthenticator, AnyPublicKey, AnySignature, AuthenticationKey},
    SignedTransaction,
};
use rstest::rstest;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[rstest(
    case_name,
    use_txn_payload_v2_format,
    use_orderless_transactions,
    case("", false, false),
    case("_payload_v2", true, false),
    case("_orderless", true, true)
)]
async fn test_ml_dsa_44(
    case_name: &str,
    use_txn_payload_v2_format: bool,
    use_orderless_transactions: bool,
) {
    let context = new_test_context_with_orderless_flags(
        current_function_name!() + case_name,
        use_txn_payload_v2_format,
        use_orderless_transactions,
    );
    transfer_from_single_key_account(context).await;
}

async fn transfer_from_single_key_account(mut context: TestContext) {
    let other = enable_ml_dsa_44_and_create_recipient(&mut context).await;
    let (private_key, public_key) = ml_dsa_44_key_pair();
    let address =
        AuthenticationKey::any_key(AnyPublicKey::ml_dsa_44(public_key.clone())).account_address();
    let mut account = create_accounts(&mut context, address, &other).await;

    let ed25519_txn = context.account_transfer(&mut account, &other, 5);
    let ml_dsa_txn = ed25519_txn
        .into_raw_transaction()
        .sign_ml_dsa_44(&private_key, public_key.clone())
        .unwrap()
        .into_inner();
    submit_transfer(&mut context, &ml_dsa_txn, &other).await;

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

// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! A 1-of-1 MultiKey ML-DSA-44 account transfers funds through the REST API.

use super::{
    api_signature, assert_ml_dsa_44_json, create_accounts, enable_ml_dsa_44_and_create_recipient,
    ml_dsa_44_key_pair, submit_transfer,
};
use crate::tests::new_test_context_with_orderless_flags;
use aptos_api_test_context::{current_function_name, TestContext};
use aptos_crypto::{ml_dsa_44, SigningKey};
use aptos_sdk::types::transaction::{
    authenticator::{
        AccountAuthenticator, AnyPublicKey, AnySignature, AuthenticationKey, MultiKey,
        MultiKeyAuthenticator,
    },
    RawTransaction, SignedTransaction,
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
async fn test_multi_ml_dsa_44(
    case_name: &str,
    use_txn_payload_v2_format: bool,
    use_orderless_transactions: bool,
) {
    let context = new_test_context_with_orderless_flags(
        current_function_name!() + case_name,
        use_txn_payload_v2_format,
        use_orderless_transactions,
    );
    transfer_from_multi_key_account(context).await;
}

async fn transfer_from_multi_key_account(mut context: TestContext) {
    let other = enable_ml_dsa_44_and_create_recipient(&mut context).await;
    let (private_key, public_key) = ml_dsa_44_key_pair();
    let address = AuthenticationKey::multi_key(multi_key(&public_key)).account_address();
    let mut account = create_accounts(&mut context, address, &other).await;

    let ed25519_txn = context.account_transfer(&mut account, &other, 5);
    let raw_txn = ed25519_txn.into_raw_transaction();
    let signature = private_key.sign(&raw_txn).unwrap();
    let signature_bytes = signature.to_bytes();
    let ml_dsa_txn = sign_multi_key(raw_txn, &public_key, signature);
    submit_transfer(&mut context, &ml_dsa_txn, &other).await;

    let signature = api_signature(&context, &ml_dsa_txn).await;
    assert_ml_dsa_44_json(&signature["public_keys"][0], &public_key.to_bytes());
    assert_eq!(signature["signatures"][0]["index"], 0);
    assert_ml_dsa_44_json(&signature["signatures"][0]["signature"], &signature_bytes);
}

/// The 1-of-1 MultiKey of `public_key`.
fn multi_key(public_key: &ml_dsa_44::PublicKey) -> MultiKey {
    MultiKey::new(vec![AnyPublicKey::ml_dsa_44(public_key.clone())], 1).unwrap()
}

/// `raw_txn` with a MultiKey authenticator holding `signature` at index 0.
fn sign_multi_key(
    raw_txn: RawTransaction,
    public_key: &ml_dsa_44::PublicKey,
    signature: ml_dsa_44::Signature,
) -> SignedTransaction {
    let authenticator = AccountAuthenticator::multi_key(
        MultiKeyAuthenticator::new(multi_key(public_key), vec![(
            0,
            AnySignature::ml_dsa_44(signature),
        )])
        .unwrap(),
    );
    SignedTransaction::new_single_sender(raw_txn, authenticator)
}

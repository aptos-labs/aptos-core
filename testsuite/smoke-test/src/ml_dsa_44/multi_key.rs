// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! The 2-of-2 MultiKey [Ed25519, ML-DSA-44] sender: its funded account and its signed transfer.

use super::transfer::transfer_txn;
use aptos_cached_packages::aptos_stdlib;
use aptos_crypto::{
    ed25519::{Ed25519PrivateKey, Ed25519PublicKey},
    ml_dsa_44,
    traits::SigningKey,
};
use aptos_forge::AptosPublicInfo;
use aptos_logger::info;
use aptos_types::{
    account_address::AccountAddress,
    transaction::{
        authenticator::{
            AccountAuthenticator, AnyPublicKey, AnySignature, AuthenticationKey, MultiKey,
            MultiKeyAuthenticator,
        },
        SignedTransaction,
    },
};

/// Creates and funds the account of the MultiKey [`ed25519_sk`, `ml_dsa_sk`], and signs its
/// transfer to `recipient` with both keys.
pub(super) async fn multi_key_transfer(
    info: &mut AptosPublicInfo,
    ed25519_sk: &Ed25519PrivateKey,
    ml_dsa_sk: &ml_dsa_44::PrivateKey,
    recipient: AccountAddress,
) -> SignedTransaction {
    let multi_key = MultiKey::new(
        vec![
            AnyPublicKey::ed25519(Ed25519PublicKey::from(ed25519_sk)),
            AnyPublicKey::ml_dsa_44(ml_dsa_44::PublicKey::from(ml_dsa_sk)),
        ],
        2,
    )
    .unwrap();
    let multi_key_address = AuthenticationKey::multi_key(multi_key.clone()).account_address();
    info!(
        "ML-DSA-44 MultiKey account address: {}",
        multi_key_address.to_hex_literal()
    );
    create_account(info, multi_key_address).await;
    info.mint(multi_key_address, 10_000_000_000).await.unwrap();

    let raw_txn = transfer_txn(info, multi_key_address, recipient);
    let authenticator = AccountAuthenticator::multi_key(
        MultiKeyAuthenticator::new(multi_key, vec![
            (0, AnySignature::ed25519(ed25519_sk.sign(&raw_txn).unwrap())),
            (
                1,
                AnySignature::ml_dsa_44(ml_dsa_sk.sign(&raw_txn).unwrap()),
            ),
        ])
        .unwrap(),
    );
    let signed_txn = SignedTransaction::new_single_sender(raw_txn, authenticator);
    signed_txn
        .verify_signature()
        .expect("MultiKey signature must verify locally");
    signed_txn
}

/// Creates the account at `address`, signed by the root account.
async fn create_account(info: &mut AptosPublicInfo, address: AccountAddress) {
    info.sync_root_account_sequence_number().await;
    let create_account_txn = info.root_account().sign_with_transaction_builder(
        info.transaction_factory()
            .payload(aptos_stdlib::aptos_account_create_account(address)),
    );
    info.client()
        .submit_and_wait(&create_account_txn)
        .await
        .unwrap();
}

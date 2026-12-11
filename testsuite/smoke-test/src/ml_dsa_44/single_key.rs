// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! The SingleKey ML-DSA-44 sender: its funded account and its signed transfer.

use super::transfer::transfer_txn;
use aptos_crypto::ml_dsa_44;
use aptos_forge::AptosPublicInfo;
use aptos_logger::info;
use aptos_types::{
    account_address::AccountAddress,
    transaction::{authenticator::AnyPublicKey, SignedTransaction},
};

/// Creates and funds the SingleKey account of `ml_dsa_sk`, and signs its transfer to `recipient`.
pub(super) async fn single_key_transfer(
    info: &mut AptosPublicInfo,
    ml_dsa_sk: &ml_dsa_44::PrivateKey,
    recipient: AccountAddress,
) -> SignedTransaction {
    let ml_dsa_pk = ml_dsa_44::PublicKey::from(ml_dsa_sk);
    info.sync_root_account_sequence_number().await;
    let single_key_address = info
        .create_user_account_with_any_key(&AnyPublicKey::ml_dsa_44(ml_dsa_pk.clone()))
        .await
        .unwrap();
    info!(
        "ML-DSA-44 SingleKey account address: {}",
        single_key_address.to_hex_literal()
    );
    info.mint(single_key_address, 10_000_000_000).await.unwrap();

    let raw_txn = transfer_txn(info, single_key_address, recipient);
    raw_txn
        .sign_ml_dsa_44(ml_dsa_sk, ml_dsa_pk)
        .unwrap()
        .into_inner()
}

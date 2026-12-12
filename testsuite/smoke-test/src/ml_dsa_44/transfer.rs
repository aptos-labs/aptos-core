// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! The transfer each sender makes, and the recipient balance that results.

use aptos_cached_packages::aptos_stdlib;
use aptos_forge::AptosPublicInfo;
use aptos_types::{account_address::AccountAddress, transaction::RawTransaction};

const TRANSFER_AMOUNT: u64 = 1_000_000;

pub(super) fn transfer_txn(
    info: &AptosPublicInfo,
    sender: AccountAddress,
    recipient: AccountAddress,
) -> RawTransaction {
    info.transaction_factory()
        .payload(aptos_stdlib::aptos_coin_transfer(
            recipient,
            TRANSFER_AMOUNT,
        ))
        .sender(sender)
        .sequence_number(0)
        .build()
}

/// Only the two ML-DSA-44 transfers can have moved funds to the recipient.
pub(super) async fn assert_recipient_balance(
    info: &AptosPublicInfo,
    recipient: AccountAddress,
    enable_feature: bool,
) {
    let expected_balance = if enable_feature {
        20_000_000_000 + 2 * TRANSFER_AMOUNT
    } else {
        20_000_000_000
    };
    let balance = info
        .client()
        .view_apt_account_balance(recipient)
        .await
        .unwrap()
        .into_inner();
    assert_eq!(balance, expected_balance);
}

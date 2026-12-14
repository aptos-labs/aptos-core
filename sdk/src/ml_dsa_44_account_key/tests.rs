// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Transactions signed by a `LocalAccount` with an ML-DSA-44 key.

use super::MlDsa44AccountKey;
use crate::{
    transaction_builder::TransactionFactory,
    types::{chain_id::ChainId, transaction::SignedTransaction, LocalAccount},
};
use rand::{rngs::StdRng, SeedableRng};

fn ml_dsa_44_account() -> LocalAccount {
    let key = MlDsa44AccountKey::generate(&mut StdRng::seed_from_u64(44));
    LocalAccount::new_ml_dsa_44(key.authentication_key().account_address(), key, 0)
}

fn transfer_to_self(account: &LocalAccount) -> SignedTransaction {
    account.sign_with_transaction_builder(
        TransactionFactory::new(ChainId::test()).transfer(account.address(), 1),
    )
}

#[test]
fn signed_transaction_passes_signature_verification() {
    let account = ml_dsa_44_account();
    let txn = transfer_to_self(&account);
    txn.verify_signature()
        .expect("an ML-DSA-44-signed transaction must verify");
    assert_eq!(txn.sender(), account.address());
}

#[test]
fn authenticator_derives_the_account_authentication_key() {
    let account = ml_dsa_44_account();
    let txn = transfer_to_self(&account);
    assert_eq!(
        txn.authenticator_ref().sender().authentication_key(),
        Some(account.authentication_key())
    );
}

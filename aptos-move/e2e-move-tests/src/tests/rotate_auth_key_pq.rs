// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Rotating an Ed25519 account to post-quantum keys with
//! `account::rotate_authentication_key_from_public_key`.
//!
//! After each rotation, a transaction signed with the new key(s) must run. The VM checks its
//! authenticator against the authentication key that Move stored, so this checks that Move and
//! Rust derive the same authentication key.

mod feature_gate;
mod multi_key;
mod rotation;
mod single_key;

use crate::MoveHarness;
use aptos_cached_packages::aptos_stdlib;
use aptos_language_e2e_tests::account::Account;
use aptos_types::{on_chain_config::FeatureFlag, transaction::RawTransaction};

fn new_harness_with_pq_signatures() -> MoveHarness {
    MoveHarness::new_with_features(
        vec![
            FeatureFlag::SLH_DSA_SHA2_128S_SIGNATURE,
            FeatureFlag::ML_DSA_44_SIGNATURE,
        ],
        vec![],
    )
}

fn transfer_txn(
    harness: &mut MoveHarness,
    sender: &Account,
    recipient: &Account,
) -> RawTransaction {
    harness
        .create_transaction_without_sign(
            sender,
            aptos_stdlib::aptos_account_transfer(*recipient.address(), 1),
        )
        .raw()
}

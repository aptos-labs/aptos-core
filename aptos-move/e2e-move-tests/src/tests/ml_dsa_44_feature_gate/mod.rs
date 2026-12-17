// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! The `ML_DSA_44_SIGNATURE` gate on both paths a transaction takes through the VM: validation, as
//! in mempool, and execution. Execution is checked separately because it repeats the check: a block
//! can contain a transaction that validation never saw. Each sender is a fresh account that sends 1
//! octa back to the account that funded it: a SingleKey ML-DSA-44 account, a 2-of-2 MultiKey
//! [Ed25519, ML-DSA-44] account that signs with both keys, or a 1-of-2 one that signs only with
//! Ed25519.

mod multi_key;
mod single_key;
mod unsigned_key;

use crate::{assert_success, MoveHarness};
use aptos_cached_packages::aptos_stdlib;
use aptos_types::{
    account_address::AccountAddress,
    on_chain_config::FeatureFlag,
    transaction::{ExecutionStatus, RawTransaction, SignedTransaction, TransactionStatus},
};
use move_core_types::vm_status::{StatusCode, StatusCode::FEATURE_UNDER_GATING};

/// The amount each sender sends back to its funder.
const TRANSFER_OCTAS: u64 = 1;

fn new_harness(ml_dsa_44_enabled: bool) -> MoveHarness {
    let flag = vec![FeatureFlag::ML_DSA_44_SIGNATURE];
    if ml_dsa_44_enabled {
        MoveHarness::new_with_features(flag, vec![])
    } else {
        MoveHarness::new_with_features(vec![], flag)
    }
}

/// Funds `sender`, which has no account yet, from an Ed25519 account. Returns the sender's first
/// transaction, unsigned: a transfer back to that account.
fn fund_and_transfer_back(h: &mut MoveHarness, sender: AccountAddress) -> RawTransaction {
    let funder_address = AccountAddress::from_hex_literal("0xf00d").expect("valid address literal");
    let funder = h.new_account_at(funder_address);
    // Enough for the maximum gas fee, which validation requires, plus the transfer.
    let funding = h.max_gas_per_txn * h.default_gas_unit_price + TRANSFER_OCTAS;
    assert_success!(h.run_transaction_payload(
        &funder,
        aptos_stdlib::aptos_account_transfer(sender, funding),
    ));
    RawTransaction::new(
        sender,
        0,
        aptos_stdlib::aptos_account_transfer(funder_address, TRANSFER_OCTAS),
        h.max_gas_per_txn,
        h.default_gas_unit_price,
        h.executor.get_block_time_seconds() + 3_600,
        h.executor.get_chain_id(),
    )
}

/// With `ML_DSA_44_SIGNATURE` off, validation rejects `txn` with FEATURE_UNDER_GATING, and
/// execution discards it with the same status.
fn assert_gated(h: &mut MoveHarness, txn: SignedTransaction) {
    assert_paths(
        h,
        txn,
        Some(FEATURE_UNDER_GATING),
        TransactionStatus::Discard(FEATURE_UNDER_GATING),
    );
}

/// With `ML_DSA_44_SIGNATURE` on, validation accepts `txn`, and execution keeps it with success.
fn assert_accepted(h: &mut MoveHarness, txn: SignedTransaction) {
    assert_paths(
        h,
        txn,
        None,
        TransactionStatus::Keep(ExecutionStatus::Success),
    );
}

/// Runs `txn` through validation, then execution, and compares both outcomes at once, so that a
/// failure shows both.
fn assert_paths(
    h: &mut MoveHarness,
    txn: SignedTransaction,
    validation: Option<StatusCode>,
    execution: TransactionStatus,
) {
    let actual_validation = h.executor.validate_transaction(txn.clone()).status();
    let actual_execution = h.run(txn);
    assert_eq!(
        (actual_validation, actual_execution),
        (validation, execution)
    );
}

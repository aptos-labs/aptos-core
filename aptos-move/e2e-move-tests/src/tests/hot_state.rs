// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! End-to-end coverage for the transaction read sets recorded for hot-state promotion.
//!
//! Each test drives a small block through real Move execution and inspects the block epilogue's
//! `to_make_hot` set. The invariants under test are: a slot only *read* in the block is promoted, a
//! slot the block *writes* (by any transaction) is not, and the promotion set is identical under
//! sequential and parallel (BlockSTM v1 and v2) execution. Targeted tests cover each kind of read
//! the VM records (plain resources, resource-group members, table items, on-chain configs) plus the
//! `exists` behavior, transactions that are discarded or run out of gas, reads that depend on
//! earlier writes in the block, and a block cut short by the block gas limit, and — for each write
//! kind enumerated by `storage_keys_written` (plain resources, resource groups, aggregator v1
//! materializations/deltas, and in-place delayed fields) — that a written slot is excluded from
//! promotion. Module reads are not recorded, so a module is never promoted. On top of
//! `to_make_hot`, the epilogue's write set also promotes the slots the epilogue itself reads, and
//! re-executing the epilogue on its own reproduces them.

use crate::{aggregator, assert_success, tests::common, MoveHarness};
use aptos_block_executor::txn_provider::default::DefaultTxnProvider;
use aptos_cached_packages::aptos_stdlib;
use aptos_crypto::HashValue;
use aptos_framework::{BuildOptions, BuiltPackage};
use aptos_language_e2e_tests::account::Account;
use aptos_types::{
    account_config::{AccountResource, AggregatorV1Resource, CoinInfoResource},
    block_executor::{
        config::{BlockExecutorConfigFromOnchain, BlockExecutorLocalConfig},
        transaction_slice_metadata::TransactionSliceMetadata,
    },
    block_metadata::BlockMetadata,
    chain_id::ChainId,
    move_utils::MemberId,
    on_chain_config::{
        BlockGasLimitType, CurrentTimeMicroseconds, Features, OnChainConfig, ValidatorSet,
    },
    state_store::{
        state_key::{inner::StateKeyInner, StateKey},
        table::TableHandle,
    },
    transaction::{
        signature_verified_transaction::into_signature_verified_block, EntryFunction,
        ExecutionStatus, Transaction, TransactionArgument, TransactionOutput, TransactionPayload,
        TransactionStatus,
    },
    utility_coin::AptosCoinType,
};
use aptos_vm::{aptos_vm::AptosVMBlockExecutor, VMBlockExecutor};
use move_core_types::{
    account_address::AccountAddress, language_storage::StructTag, parser::parse_struct_tag,
};
use std::collections::BTreeSet;

const HELPER_ADDR: &str = "0xcafe";

fn sequential_config() -> BlockExecutorLocalConfig {
    BlockExecutorLocalConfig::default_with_concurrency_level(1)
}

/// Falling back to sequential execution would make a comparison against it pass trivially.
fn parallel_config(blockstm_v2: bool, concurrency_level: usize) -> BlockExecutorLocalConfig {
    BlockExecutorLocalConfig {
        blockstm_v2,
        allow_fallback: false,
        ..BlockExecutorLocalConfig::default_with_concurrency_level(concurrency_level)
    }
}

/// The hot state accumulator requires `add_block_limit_outcome_onchain`; `with_features` turns on
/// `hotness_in_epilogue` (in default features), which selects the V2 epilogue payload carrying
/// `to_make_hot`.
fn onchain_config() -> BlockExecutorConfigFromOnchain {
    BlockExecutorConfigFromOnchain::on_but_large_for_test().with_features(&Features::default())
}

/// Executes the transactions against the harness state (without applying them) and returns the
/// outputs, and the epilogue if one is appended.
fn execute_slice(
    h: &MoveHarness,
    txns: Vec<Transaction>,
    local_config: BlockExecutorLocalConfig,
    onchain_config: BlockExecutorConfigFromOnchain,
    slice_metadata: TransactionSliceMetadata,
) -> (Vec<TransactionOutput>, Option<Transaction>) {
    let txn_provider = DefaultTxnProvider::new_without_info(into_signature_verified_block(txns));
    let (outputs, epilogue_txn) = AptosVMBlockExecutor::new_with_local_config(local_config)
        .execute_block(
            &txn_provider,
            h.executor.get_state_view(),
            onchain_config,
            slice_metadata,
        )
        .expect("Block execution should succeed")
        .into_inner();
    (outputs, epilogue_txn.map(|txn| txn.into_inner()))
}

fn block_slice() -> TransactionSliceMetadata {
    TransactionSliceMetadata::block(HashValue::zero(), HashValue::new([1; 32]))
}

/// Executes the block against the harness state (without applying it) and returns the per-txn
/// statuses, the epilogue's `to_make_hot` set, the hotness of the epilogue's write set, and all keys
/// the block's outputs value-write.
fn execute_with_config(
    h: &MoveHarness,
    txns: Vec<Transaction>,
    local_config: BlockExecutorLocalConfig,
    onchain_config: BlockExecutorConfigFromOnchain,
) -> (
    Vec<TransactionStatus>,
    BTreeSet<StateKey>,
    BTreeSet<StateKey>,
    BTreeSet<StateKey>,
) {
    let (outputs, epilogue_txn) =
        execute_slice(h, txns, local_config, onchain_config, block_slice());

    let statuses = outputs
        .iter()
        .map(|output| output.status().clone())
        .collect();

    let written_keys = outputs
        .iter()
        .flat_map(|output| {
            output
                .write_set()
                .write_op_iter()
                .map(|(key, _)| key.clone())
        })
        .collect();

    let to_make_hot = match epilogue_txn.expect("Block epilogue must be created") {
        Transaction::BlockEpilogue(payload) => payload
            .try_get_keys_to_make_hot()
            .expect("Hotness must be enabled")
            .clone(),
        txn => panic!("Expected block epilogue, got: {:?}", txn),
    };
    let epilogue_write_set = outputs
        .last()
        .expect("Block epilogue output must exist")
        .write_set();
    let epilogue_hotness: BTreeSet<_> = epilogue_write_set.hotness_keys().cloned().collect();
    assert!(epilogue_hotness.is_superset(&to_make_hot));
    // What the epilogue adds comes from its own reads, excluding its writes.
    for key in epilogue_hotness.difference(&to_make_hot) {
        assert!(
            epilogue_write_set.get_write_op(key).is_none(),
            "the epilogue promotes {:?}, which it writes",
            key,
        );
    }
    (statuses, to_make_hot, epilogue_hotness, written_keys)
}

/// Executes `txns` as a block sequentially and in parallel (BlockSTM v1 and v2, concurrency 4),
/// asserts all promote exactly the same keys, and returns the sequential run's statuses, the
/// shared promotion set, and the keys the block wrote. Routing every test through here gives
/// sequential/parallel parity coverage for free.
fn promotions(
    h: &MoveHarness,
    txns: Vec<Transaction>,
) -> (
    Vec<TransactionStatus>,
    BTreeSet<StateKey>,
    BTreeSet<StateKey>,
) {
    let (statuses, to_make_hot, _, written) = promotions_with_epilogue_hotness(h, txns);
    (statuses, to_make_hot, written)
}

/// Like [`promotions`], but also returns the hotness of the epilogue's write set.
fn promotions_with_epilogue_hotness(
    h: &MoveHarness,
    txns: Vec<Transaction>,
) -> (
    Vec<TransactionStatus>,
    BTreeSet<StateKey>,
    BTreeSet<StateKey>,
    BTreeSet<StateKey>,
) {
    promotions_with_config(h, txns, onchain_config())
}

/// As [`promotions_with_epilogue_hotness`], with the given on-chain config.
fn promotions_with_config(
    h: &MoveHarness,
    txns: Vec<Transaction>,
    onchain_config: BlockExecutorConfigFromOnchain,
) -> (
    Vec<TransactionStatus>,
    BTreeSet<StateKey>,
    BTreeSet<StateKey>,
    BTreeSet<StateKey>,
) {
    let (statuses, sequential, sequential_hotness, written) =
        execute_with_config(h, txns.clone(), sequential_config(), onchain_config);
    for blockstm_v2 in [false, true] {
        let (parallel_statuses, parallel, parallel_hotness, _) = execute_with_config(
            h,
            txns.clone(),
            parallel_config(blockstm_v2, 4),
            onchain_config,
        );
        assert_eq!(
            statuses, parallel_statuses,
            "sequential and parallel (v2: {blockstm_v2}) execution must agree on the statuses",
        );
        assert_eq!(
            sequential, parallel,
            "sequential and parallel (v2: {blockstm_v2}) execution must promote the same keys",
        );
        assert_eq!(
            sequential_hotness, parallel_hotness,
            "sequential and parallel (v2: {blockstm_v2}) execution must produce the same epilogue \
             hotness",
        );
    }
    (statuses, sequential, sequential_hotness, written)
}

fn assert_all_success(statuses: &[TransactionStatus]) {
    for status in statuses {
        assert!(
            matches!(status, TransactionStatus::Keep(ExecutionStatus::Success)),
            "expected all transactions to succeed, got {:?}",
            statuses,
        );
    }
}

fn helper_address() -> AccountAddress {
    AccountAddress::from_hex_literal(HELPER_ADDR).unwrap()
}

/// A `MemberId` for the entry function `0xcafe::read_helper::<name>`.
fn helper_fn(name: &str) -> MemberId {
    str::parse(&format!("{HELPER_ADDR}::read_helper::{name}")).unwrap()
}

/// The `StructTag` for `0xcafe::read_helper::<name>`.
fn helper_struct(name: &str) -> StructTag {
    parse_struct_tag(&format!("{HELPER_ADDR}::read_helper::{name}")).unwrap()
}

/// A user transaction calling `0xcafe::read_helper::<name>(target)`.
fn read_txn(
    h: &mut MoveHarness,
    signer: &Account,
    name: &str,
    target: &AccountAddress,
) -> Transaction {
    Transaction::UserTransaction(
        h.create_entry_function(signer, helper_fn(name), vec![], vec![
            bcs::to_bytes(target).unwrap()
        ]),
    )
}

/// Creates a harness with the `read_helper` package published at `0xcafe`.
fn new_harness_with_package() -> MoveHarness {
    let mut h = MoveHarness::new();
    let publisher = h.new_account_at(helper_address());
    assert_success!(h.publish_package(&publisher, &common::test_dir_path("hot_state.data/pack")));
    h
}

/// As [`new_harness_with_package`], plus an `owner` account that already holds the read targets
/// (`Plain`, `InGroup`, `TableHolder`), created in a prior applied transaction so a later block
/// only reads them.
fn setup() -> (MoveHarness, Account) {
    let mut h = new_harness_with_package();
    let owner = h.new_account_with_key_pair();
    assert_success!(h.run_entry_function(&owner, helper_fn("init"), vec![], vec![]));
    (h, owner)
}

/// A plain (non-group) resource that is only read is promoted at its own state key.
#[test]
fn test_plain_resource_read_is_promoted() {
    let (mut h, owner) = setup();
    let reader = h.new_account_with_key_pair();
    let txns = vec![read_txn(&mut h, &reader, "read_plain", owner.address())];

    let (statuses, promoted, written) = promotions(&h, txns);
    assert_all_success(&statuses);

    let plain = StateKey::resource(owner.address(), &helper_struct("Plain")).unwrap();
    assert!(
        promoted.contains(&plain),
        "a read-only resource must be promoted"
    );
    assert!(!written.contains(&plain));
}

/// Reading a resource-group member records the enclosing *group* key, not the member's own key.
#[test]
fn test_resource_group_member_read_promotes_group_key() {
    let (mut h, owner) = setup();
    let reader = h.new_account_with_key_pair();
    let txns = vec![read_txn(
        &mut h,
        &reader,
        "read_group_member",
        owner.address(),
    )];

    let (statuses, promoted, written) = promotions(&h, txns);
    assert_all_success(&statuses);

    let group = StateKey::resource_group(owner.address(), &helper_struct("Group"));
    let member = StateKey::resource(owner.address(), &helper_struct("InGroup")).unwrap();
    assert!(promoted.contains(&group), "the group key must be promoted");
    assert!(
        !promoted.contains(&member),
        "the per-member key is never used for group resources",
    );
    assert!(!written.contains(&group));
}

/// Writing a resource-group member writes the enclosing *group* slot (the same key a group read
/// records), so that slot must be excluded from promotion.
#[test]
fn test_written_group_member_excludes_group_key() {
    let (mut h, owner) = setup();
    // `write_group_member` reads (loads the group) and then mutates the owner's own `InGroup`.
    let txns = vec![Transaction::UserTransaction(h.create_entry_function(
        &owner,
        helper_fn("write_group_member"),
        vec![],
        vec![],
    ))];

    let (statuses, promoted, written) = promotions(&h, txns);
    assert_all_success(&statuses);

    let group = StateKey::resource_group(owner.address(), &helper_struct("Group"));
    assert!(
        written.contains(&group),
        "writing a group member must write the enclosing group slot",
    );
    assert!(
        !promoted.contains(&group),
        "a group slot written in the block must not be promoted, even though it was also read",
    );
}

/// `exists<T>` loads the slot to answer, so a read of an absent resource is still recorded and the
/// slot is promoted. This is the intended behavior change from the old summary-based derivation.
#[test]
fn test_exists_on_absent_resource_is_recorded() {
    let (mut h, _owner) = setup();
    let reader = h.new_account_with_key_pair();
    // A fresh account that never received a `Plain`.
    let absent_owner = h.new_account_with_key_pair();
    let txns = vec![read_txn(
        &mut h,
        &reader,
        "check_exists",
        absent_owner.address(),
    )];

    let (statuses, promoted, written) = promotions(&h, txns);
    assert_all_success(&statuses);

    let absent = StateKey::resource(absent_owner.address(), &helper_struct("Plain")).unwrap();
    assert!(
        promoted.contains(&absent),
        "exists<T> consults the slot, so even an absent resource counts as a read",
    );
    assert!(!written.contains(&absent));
}

/// A table item that is only read is promoted at its exact `TableItem` key.
#[test]
fn test_table_item_read_is_promoted() {
    let (mut h, owner) = setup();
    let reader = h.new_account_with_key_pair();

    // `TableHolder { entries: Table<u64, u64> }` serializes to just the table handle; recover it to
    // construct the exact item key for the entry `init` wrote (key 7).
    #[derive(serde::Deserialize)]
    struct TableHolderRepr {
        entries: TableHandle,
    }
    let handle = h
        .read_resource::<TableHolderRepr>(owner.address(), helper_struct("TableHolder"))
        .expect("TableHolder must exist after init")
        .entries;
    let item = StateKey::table_item(&handle, &bcs::to_bytes(&7u64).unwrap());

    let txns = vec![read_txn(
        &mut h,
        &reader,
        "read_table_item",
        owner.address(),
    )];
    let (statuses, promoted, written) = promotions(&h, txns);
    assert_all_success(&statuses);

    assert!(
        promoted.contains(&item),
        "a read-only table item must be promoted"
    );
    assert!(!written.contains(&item));
}

fn setup_aggregator_v1() -> (MoveHarness, Account, StateKey) {
    let (mut h, framework) = aggregator::initialize(common::test_dir_path("aggregator.data/pack"));
    let txn = aggregator::new(&mut h, &framework, 0);
    assert_success!(h.run(txn));

    #[derive(serde::Deserialize)]
    struct AggregatorStoreRepr {
        aggregators: TableHandle,
    }

    let handle = h
        .read_resource::<AggregatorStoreRepr>(
            framework.address(),
            parse_struct_tag("0x1::aggregator_test::AggregatorStore").unwrap(),
        )
        .expect("AggregatorStore must exist after initialize")
        .aggregators;
    let aggregator_item = StateKey::table_item(&handle, &bcs::to_bytes(&0u64).unwrap());
    let aggregator_key = bcs::from_bytes::<AggregatorV1Resource>(
        &h.read_state_value_bytes(&aggregator_item)
            .expect("aggregator table item must exist"),
    )
    .expect("aggregator table item must deserialize")
    .state_key();

    (h, framework, aggregator_key)
}

/// Aggregator v1 reads materialize the value and therefore write the underlying aggregator key;
/// the key must not be promoted separately by the block epilogue.
#[test]
fn test_aggregator_v1_materialized_read_excludes_promotion() {
    let (mut h, framework, aggregator_key) = setup_aggregator_v1();
    let txns = vec![Transaction::UserTransaction(aggregator::materialize(
        &mut h, &framework, 0,
    ))];

    let (statuses, promoted, written) = promotions(&h, txns);
    assert_all_success(&statuses);

    assert!(
        written.contains(&aggregator_key),
        "materializing an aggregator v1 read must write the aggregator key",
    );
    assert!(
        !promoted.contains(&aggregator_key),
        "a materialized aggregator v1 read must not also promote the written key",
    );
}

/// Aggregator v1 deltas count as writes, so delta-written aggregator keys are excluded from
/// promotion.
#[test]
fn test_aggregator_v1_delta_write_excludes_promotion() {
    let (mut h, framework, aggregator_key) = setup_aggregator_v1();
    let txns = vec![Transaction::UserTransaction(aggregator::add(
        &mut h, &framework, 0, 1,
    ))];

    let (statuses, promoted, written) = promotions(&h, txns);
    assert_all_success(&statuses);

    assert!(
        written.contains(&aggregator_key),
        "aggregator v1 add must write the aggregator key",
    );
    assert!(
        !promoted.contains(&aggregator_key),
        "an aggregator v1 key written by a delta in the block must not be promoted",
    );
}

/// Mutating an aggregator-v2 field records an in-place delayed-field write to the enclosing
/// resource slot. `storage_keys_written` enumerates those writes (unlike the old summary-based
/// derivation), so the slot — though read to load the resource — must not be promoted.
#[test]
fn test_delayed_field_write_excludes_promotion() {
    let (mut h, owner) = setup();
    // Give the owner a `Counter` (aggregator-v2 field) in its own applied transaction.
    assert_success!(h.run_entry_function(&owner, helper_fn("init_counter"), vec![], vec![]));
    let bumper = h.new_account_with_key_pair();
    let txns = vec![read_txn(&mut h, &bumper, "bump_counter", owner.address())];

    let (statuses, promoted, written) = promotions(&h, txns);
    assert_all_success(&statuses);

    let counter = StateKey::resource(owner.address(), &helper_struct("Counter")).unwrap();
    assert!(
        written.contains(&counter),
        "mutating the aggregator must write the Counter slot",
    );
    assert!(
        !promoted.contains(&counter),
        "a slot written via an in-place delayed-field change must not be promoted",
    );
}

/// Module reads are not recorded, so no module is promoted, whether an entry function, a script or
/// the epilogue runs it. The data they read is promoted as usual.
#[test]
fn test_module_reads_are_not_promoted() {
    let (mut h, owner) = setup();
    let reader = h.new_account_with_key_pair();
    let script_sender = h.new_account_with_key_pair();

    let package = BuiltPackage::build(
        common::test_dir_path("hot_state.data/pack"),
        BuildOptions::move_2().set_latest_language(),
    )
    .expect("package must build");
    let script = package
        .extract_script_code()
        .pop()
        .expect("read_script must exist");
    let txns = vec![
        read_txn(&mut h, &reader, "read_only", owner.address()),
        Transaction::UserTransaction(h.create_script(&script_sender, script, vec![], vec![
            TransactionArgument::Address(*owner.address()),
        ])),
    ];

    let (statuses, to_make_hot, epilogue_hotness, _written) =
        promotions_with_epilogue_hotness(&h, txns);
    assert_all_success(&statuses);

    // Only the script reads it.
    let plain = StateKey::resource(owner.address(), &helper_struct("Plain")).unwrap();
    assert!(
        to_make_hot.contains(&plain),
        "the resource read by the script must be promoted",
    );
    // The epilogue hotness includes `to_make_hot`.
    for key in &epilogue_hotness {
        assert!(
            !matches!(key.inner(), StateKeyInner::AccessPath(path) if path.is_code()),
            "module {:?} is promoted",
            key,
        );
    }
}

/// On-chain configs read during the prologue/execution are promoted when the block does not write
/// them.
#[test]
fn test_config_reads_are_promoted() {
    let (mut h, owner) = setup();
    let reader = h.new_account_with_key_pair();
    let txns = vec![read_txn(&mut h, &reader, "read_only", owner.address())];

    let (statuses, promoted, written) = promotions(&h, txns);
    assert_all_success(&statuses);

    for key in [
        StateKey::on_chain_config::<ChainId>().unwrap(),
        StateKey::on_chain_config::<CurrentTimeMicroseconds>().unwrap(),
    ] {
        assert!(promoted.contains(&key), "config {:?} must be promoted", key);
        assert!(!written.contains(&key));
    }
}

/// A key both read and written by the same transaction is excluded from promotion.
#[test]
fn test_written_key_in_same_txn_not_promoted() {
    let (mut h, owner) = setup();
    // `write_plain` reads (via `exists`) and then mutates the caller's own `Plain`.
    let txns = vec![Transaction::UserTransaction(h.create_entry_function(
        &owner,
        helper_fn("write_plain"),
        vec![],
        vec![],
    ))];

    let (statuses, promoted, written) = promotions(&h, txns);
    assert_all_success(&statuses);

    let plain = StateKey::resource(owner.address(), &helper_struct("Plain")).unwrap();
    assert!(
        written.contains(&plain),
        "the test must actually write the key"
    );
    assert!(
        !promoted.contains(&plain),
        "a key written in the block must not be promoted",
    );
}

/// Block-level exclusion: a key read by one transaction but written by another in the same block is
/// excluded from promotion.
#[test]
fn test_key_written_by_another_txn_not_promoted() {
    let (mut h, owner) = setup();
    let reader = h.new_account_with_key_pair();
    let txns = vec![
        read_txn(&mut h, &reader, "read_plain", owner.address()),
        Transaction::UserTransaction(h.create_entry_function(
            &owner,
            helper_fn("write_plain"),
            vec![],
            vec![],
        )),
    ];

    let (statuses, promoted, written) = promotions(&h, txns);
    assert_all_success(&statuses);

    let plain = StateKey::resource(owner.address(), &helper_struct("Plain")).unwrap();
    assert!(written.contains(&plain));
    assert!(
        !promoted.contains(&plain),
        "a key written by any txn in the block must not be promoted, even if another txn read it",
    );
}

/// A discarded transaction commits no state changes, so the keys it read during its aborted
/// prologue must not be promoted to hot state. Exercises both the parallel commit path (read set
/// dropped in the VM wrapper) and the sequential one (the accumulator is fed only past the
/// bcs-fallback discard point).
#[test]
fn test_discarded_txn_reads_not_promoted() {
    let mut h = MoveHarness::new();
    let alice = h.new_account_with_key_pair();
    let bob = h.new_account_with_key_pair();
    // Dave appears only in the transaction we force to discard, so his account resource is read by
    // the aborted prologue but written by nothing in the block.
    let dave = h.new_account_with_key_pair();

    // A committed transfer, so the block has a real promotion set.
    let good = Transaction::UserTransaction(h.create_transaction_payload(
        &alice,
        aptos_stdlib::aptos_account_transfer(*bob.address(), 100),
    ));
    // Sequence number one ahead of the account's: the prologue reads Dave's account resource, then
    // aborts with SEQUENCE_NUMBER_TOO_NEW, discarding the transaction.
    let discarded = Transaction::UserTransaction(
        h.create_transaction_without_sign(
            &dave,
            aptos_stdlib::aptos_account_transfer(*bob.address(), 1),
        )
        .sequence_number(1)
        .sign(),
    );
    let dave_account = StateKey::resource_typed::<AccountResource>(dave.address()).unwrap();

    let (statuses, promoted, written) = promotions(&h, vec![good, discarded]);
    // Guard against a vacuous test: the block must actually contain a discard.
    assert!(
        statuses
            .iter()
            .any(|status| matches!(status, TransactionStatus::Discard(_))),
        "expected a discarded transaction, got {:?}",
        statuses,
    );
    assert!(
        !promoted.contains(&dave_account),
        "a discarded transaction's reads must not be promoted",
    );
    // A discard writes nothing, so the key is absent on its own merits, not because it was written.
    assert!(!written.contains(&dave_account));
}

/// Whole-block smoke test: mixed conflicting transfers plus a read-only call, asserting the broad
/// invariant that every promoted key was read but not written, that reads of each kind surface, and
/// that sequential and parallel execution agree.
#[test]
fn test_block_promotions_cover_reads_and_exclude_writes() {
    let mut h = new_harness_with_package();
    let alice = h.new_account_with_key_pair();
    let bob = h.new_account_with_key_pair();
    // Charlie signs nothing in the block below, so nothing writes his account resource and the
    // helper's read of it must surface as a promotion.
    let charlie = h.new_account_with_key_pair();

    let txns = vec![
        Transaction::UserTransaction(h.create_transaction_payload(
            &alice,
            aptos_stdlib::aptos_account_transfer(*bob.address(), 100),
        )),
        Transaction::UserTransaction(h.create_transaction_payload(
            &bob,
            aptos_stdlib::aptos_account_transfer(*alice.address(), 50),
        )),
        read_txn(&mut h, &alice, "read_only", charlie.address()),
    ];

    let (statuses, promoted, written) = promotions(&h, txns);
    assert_all_success(&statuses);

    // The following are read but never written in this block, so they must be promoted.
    for key in [
        StateKey::on_chain_config::<ChainId>().unwrap(),
        StateKey::on_chain_config::<CurrentTimeMicroseconds>().unwrap(),
        StateKey::resource_typed::<AccountResource>(charlie.address()).unwrap(),
        StateKey::resource_typed::<CoinInfoResource<AptosCoinType>>(&AccountAddress::ONE).unwrap(),
    ] {
        assert!(promoted.contains(&key), "Expected promotion for {:?}", key);
    }

    // The coin-to-fungible-asset conversion map is a table keyed by coin type, read for paired
    // metadata lookups but never written in this block, so a table item must be promoted.
    assert!(
        promoted
            .iter()
            .any(|key| matches!(key.inner(), StateKeyInner::TableItem { .. })),
        "Expected the coin conversion map table item to be promoted",
    );

    // Keys written in the block become hot at the version they are written, so promoting them again
    // is redundant and they must not show up.
    let promoted_and_written: Vec<_> = promoted.intersection(&written).collect();
    assert!(
        promoted_and_written.is_empty(),
        "Promoted keys also written in the block: {:?}",
        promoted_and_written,
    );
}

/// The payload is computed before the epilogue runs, so keys only the epilogue reads are not in
/// `to_make_hot`. The epilogue's write set must still promote them.
#[test]
fn test_epilogue_reads_are_promoted() {
    let mut h = MoveHarness::new();
    let alice = h.new_account_with_key_pair();
    let bob = h.new_account_with_key_pair();
    let txns = vec![Transaction::UserTransaction(h.create_transaction_payload(
        &alice,
        aptos_stdlib::aptos_account_transfer(*bob.address(), 100),
    ))];

    let (statuses, to_make_hot, epilogue_hotness, written) =
        promotions_with_epilogue_hotness(&h, txns);
    assert_all_success(&statuses);

    // Fee distribution reads `PendingTransactionFee`. With no fees to record, it doesn't write it.
    let key = StateKey::resource(
        &AccountAddress::ONE,
        &parse_struct_tag("0x1::stake::PendingTransactionFee").unwrap(),
    )
    .unwrap();
    assert!(!to_make_hot.contains(&key), "{:?} is in the payload", key);
    assert!(epilogue_hotness.contains(&key), "{:?} is not promoted", key);
    assert!(!written.contains(&key));
}

fn onchain_config_with_block_gas_limit(block_gas_limit: u64) -> BlockExecutorConfigFromOnchain {
    let mut config = onchain_config();
    match &mut config.block_gas_limit_type {
        BlockGasLimitType::ComplexLimitV1 {
            effective_block_gas_limit,
            ..
        } => *effective_block_gas_limit = block_gas_limit,
        BlockGasLimitType::NoLimit | BlockGasLimitType::Limit(_) => {
            unreachable!("the test config has a complex limit")
        },
    }
    config
}

/// A block cut short by the block gas limit only promotes what the transactions before the cut
/// read. Parallel execution also runs later transactions speculatively, and their reads must not
/// leak into the promotions.
#[test]
fn test_block_cut_by_gas_limit_promotes_committed_reads_only() {
    const NUM_TXNS: usize = 12;

    let (mut h, _owner) = setup();
    // Each transaction looks for a resource under an address no other transaction touches.
    let targets: Vec<_> = (0..NUM_TXNS)
        .map(|_| *h.new_account_with_key_pair().address())
        .collect();
    let txns: Vec<_> = targets
        .iter()
        .map(|target| {
            let sender = h.new_account_with_key_pair();
            read_txn(&mut h, &sender, "check_exists", target)
        })
        .collect();
    let num_committed = |statuses: &[TransactionStatus]| {
        statuses[..NUM_TXNS]
            .iter()
            .filter(|status| !status.is_retry())
            .count()
    };

    // Find a limit that cuts the block partway.
    let mut block_gas_limit = 1;
    let (statuses, sequential, sequential_hotness) = loop {
        let (statuses, to_make_hot, hotness, _) = execute_with_config(
            &h,
            txns.clone(),
            sequential_config(),
            onchain_config_with_block_gas_limit(block_gas_limit),
        );
        if num_committed(&statuses) >= 3 {
            break (statuses, to_make_hot, hotness);
        }
        block_gas_limit *= 2;
    };
    assert!(num_committed(&statuses) < NUM_TXNS, "the block is not cut");
    for (i, target) in targets.iter().enumerate() {
        let key = StateKey::resource(target, &helper_struct("Plain")).unwrap();
        assert_eq!(sequential.contains(&key), i < num_committed(&statuses));
    }

    // How far speculation gets past the cut varies from run to run.
    for i in 0..20 {
        let (parallel_statuses, parallel, parallel_hotness, _) = execute_with_config(
            &h,
            txns.clone(),
            parallel_config(i % 2 == 0, 8),
            onchain_config_with_block_gas_limit(block_gas_limit),
        );
        assert_eq!(statuses, parallel_statuses);
        assert_eq!(sequential, parallel);
        assert_eq!(sequential_hotness, parallel_hotness);
    }
}

/// An address nothing is stored under.
fn absent_address(index: usize) -> AccountAddress {
    AccountAddress::from_hex_literal(&format!("0xab5e{:08x}", index)).unwrap()
}

fn plain_key(address: &AccountAddress) -> StateKey {
    StateKey::resource(address, &helper_struct("Plain")).unwrap()
}

/// A user transaction calling `0xcafe::read_helper::<name>` with the given arguments.
fn helper_txn(
    h: &mut MoveHarness,
    signer: &Account,
    name: &str,
    args: Vec<Vec<u8>>,
) -> Transaction {
    Transaction::UserTransaction(h.create_entry_function(signer, helper_fn(name), vec![], args))
}

/// The block prologue consensus puts at the start of each block.
fn block_prologue_txn(h: &mut MoveHarness) -> Transaction {
    let validator_set = ValidatorSet::fetch_config(h.executor.get_state_view())
        .unwrap()
        .expect("the validator set must exist");
    let proposer = *validator_set.payload().next().unwrap().account_address();
    Transaction::BlockMetadata(BlockMetadata::new(
        HashValue::zero(),
        0,
        0,
        proposer,
        vec![0; validator_set.num_validators().div_ceil(8)],
        vec![],
        h.executor.get_block_time() + 1,
    ))
}

/// A transaction running out of gas is kept, with the reads it made until then. How far it gets
/// must not depend on how the block is executed.
#[test]
fn test_out_of_gas_txn_promotes_reads_before_running_out() {
    const NUM_TARGETS: usize = 300;

    let (mut h, _owner) = setup();
    let sender = h.new_account_with_key_pair();
    let targets: Vec<_> = (0..NUM_TARGETS).map(absent_address).collect();
    let MemberId {
        module_id,
        member_id,
    } = helper_fn("check_exists_many");
    let payload =
        TransactionPayload::EntryFunction(EntryFunction::new(module_id, member_id, vec![], vec![
            bcs::to_bytes(&targets).unwrap(),
        ]));

    // Double the budget until it pays for a few of the reads, which leaves it well short of paying
    // for all of them.
    let mut max_gas_amount = 1;
    let (statuses, promoted, num_read) = loop {
        let txn = h
            .create_transaction_without_sign(&sender, payload.clone())
            .sequence_number(0)
            .max_gas_amount(max_gas_amount)
            .sign();
        let (statuses, promoted, _) = promotions(&h, vec![Transaction::UserTransaction(txn)]);
        // The targets are read in order.
        let num_read = targets
            .iter()
            .take_while(|target| promoted.contains(&plain_key(target)))
            .count();
        if num_read >= 10 {
            break (statuses, promoted, num_read);
        }
        max_gas_amount *= 2;
    };
    assert!(
        matches!(
            statuses[0],
            TransactionStatus::Keep(ExecutionStatus::OutOfGas)
        ),
        "expected to run out of gas, got {:?}",
        statuses,
    );
    assert!(num_read < NUM_TARGETS);
    for target in &targets[num_read..] {
        assert!(!promoted.contains(&plain_key(target)));
    }
}

/// What a transaction reads can depend on what earlier transactions in the block write. Parallel
/// execution may first run it against stale values, and only the reads of the execution that
/// commits count.
#[test]
fn test_reads_depending_on_earlier_writes() {
    const NUM_ROUNDS: usize = 8;

    let (mut h, owner) = setup();
    let mut txns = vec![];
    for round in 0..NUM_ROUNDS {
        // Flips the parity of the owner's `Plain`, which `init` set to 1.
        txns.push(helper_txn(&mut h, &owner, "write_plain", vec![]));
        let reader = h.new_account_with_key_pair();
        txns.push(helper_txn(&mut h, &reader, "check_exists_by_parity", vec![
            bcs::to_bytes(owner.address()).unwrap(),
            bcs::to_bytes(&absent_address(2 * round)).unwrap(),
            bcs::to_bytes(&absent_address(2 * round + 1)).unwrap(),
        ]));
    }

    // How speculation interleaves varies from run to run.
    for _ in 0..10 {
        let (statuses, promoted, _) = promotions(&h, txns.clone());
        assert_all_success(&statuses);
        for round in 0..NUM_ROUNDS {
            // The value is `round + 2` by the time the reader runs.
            let (read, not_read) = if round % 2 == 0 {
                (2 * round, 2 * round + 1)
            } else {
                (2 * round + 1, 2 * round)
            };
            assert!(promoted.contains(&plain_key(&absent_address(read))));
            assert!(!promoted.contains(&plain_key(&absent_address(not_read))));
        }
    }
}

/// State sync re-executes transactions in chunks, which need not line up with blocks. An epilogue
/// re-executed without the rest of its block must come out as it did when the block was executed,
/// including the keys it promotes for its own reads.
#[test]
fn test_epilogue_reexecuted_on_its_own_reproduces_hotness() {
    let (mut h, owner) = setup();
    let reader = h.new_account_with_key_pair();
    let txns = vec![
        block_prologue_txn(&mut h),
        read_txn(&mut h, &reader, "read_plain", owner.address()),
        Transaction::UserTransaction(h.create_transaction_payload(
            &reader,
            aptos_stdlib::aptos_account_transfer(*owner.address(), 100),
        )),
    ];

    let (mut outputs, epilogue_txn) = execute_slice(
        &h,
        txns,
        sequential_config(),
        onchain_config(),
        block_slice(),
    );
    let epilogue_txn = epilogue_txn.expect("Block epilogue must be created");
    let epilogue_output = outputs.pop().expect("Block epilogue output must exist");
    let hotness: BTreeSet<_> = epilogue_output.write_set().hotness_keys().collect();
    let Transaction::BlockEpilogue(payload) = &epilogue_txn else {
        panic!("Expected block epilogue, got: {:?}", epilogue_txn);
    };
    let to_make_hot: BTreeSet<_> = payload.try_get_keys_to_make_hot().unwrap().iter().collect();
    // Otherwise the test shows nothing about the reads of the epilogue.
    assert!(hotness.len() > to_make_hot.len());

    for output in &outputs {
        assert_success!(output.status().clone());
        h.executor.apply_write_set(output.write_set());
    }
    for local_config in [
        sequential_config(),
        parallel_config(false, 4),
        parallel_config(true, 4),
    ] {
        let (reexecuted, appended) = execute_slice(
            &h,
            vec![epilogue_txn.clone()],
            local_config,
            onchain_config(),
            TransactionSliceMetadata::unknown(),
        );
        assert!(appended.is_none());
        assert_eq!(reexecuted, vec![epilogue_output.clone()]);
    }
}

/// Generates the same blocks on every run.
struct SplitMix64(u64);

impl SplitMix64 {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn below(&mut self, bound: usize) -> usize {
        (self.next() % bound as u64) as usize
    }
}

/// Runs random blocks of transactions that read and write each other's state in every way the
/// helper package offers, so that parallel execution has plenty of conflicts to resolve, and
/// expects sequential and parallel execution to agree on the promotions. Some blocks are cut short
/// by the block gas limit.
#[test]
fn test_random_blocks_promote_the_same_keys() {
    const NUM_BLOCKS: u64 = 6;
    const NUM_ACTORS: usize = 5;
    const NUM_TXNS: usize = 40;

    let mut h = new_harness_with_package();
    for seed in 0..NUM_BLOCKS {
        let mut rng = SplitMix64(seed);
        // The blocks are not applied, so each needs accounts of its own for the sequence numbers
        // to line up.
        let actors: Vec<_> = (0..NUM_ACTORS)
            .map(|_| {
                let actor = h.new_account_with_key_pair();
                assert_success!(h.run_entry_function(&actor, helper_fn("init"), vec![], vec![]));
                assert_success!(h.run_entry_function(
                    &actor,
                    helper_fn("init_counter"),
                    vec![],
                    vec![]
                ));
                actor
            })
            .collect();

        let mut txns = vec![block_prologue_txn(&mut h)];
        for i in 0..NUM_TXNS {
            let sender = &actors[rng.below(NUM_ACTORS)];
            let target = bcs::to_bytes(actors[rng.below(NUM_ACTORS)].address()).unwrap();
            let absent = |index| bcs::to_bytes(&absent_address(index)).unwrap();
            let txn = match rng.below(11) {
                0 => helper_txn(&mut h, sender, "read_plain", vec![target]),
                1 => helper_txn(&mut h, sender, "write_plain", vec![]),
                2 => helper_txn(&mut h, sender, "read_group_member", vec![target]),
                3 => helper_txn(&mut h, sender, "write_group_member", vec![]),
                4 => helper_txn(&mut h, sender, "read_table_item", vec![target]),
                5 => helper_txn(&mut h, sender, "bump_counter", vec![target]),
                6 => helper_txn(&mut h, sender, "check_exists", vec![absent(3 * i)]),
                7 => helper_txn(&mut h, sender, "check_exists_by_parity", vec![
                    target,
                    absent(3 * i + 1),
                    absent(3 * i + 2),
                ]),
                8 => helper_txn(&mut h, sender, "read_plain_then_abort", vec![target]),
                9 => helper_txn(&mut h, sender, "read_only", vec![target]),
                _ => Transaction::UserTransaction(h.create_transaction_payload(
                    sender,
                    aptos_stdlib::aptos_account_transfer(
                        *actors[rng.below(NUM_ACTORS)].address(),
                        1,
                    ),
                )),
            };
            txns.push(txn);
        }

        // Every other block is cut short. The limit lets a few transactions in at least.
        let onchain_config = if seed % 2 == 0 {
            onchain_config()
        } else {
            onchain_config_with_block_gas_limit(100 * (1 + rng.below(20)) as u64)
        };
        // How speculation interleaves varies from run to run.
        for _ in 0..2 {
            let (statuses, to_make_hot, _, written) =
                promotions_with_config(&h, txns.clone(), onchain_config);
            assert!(
                !statuses
                    .iter()
                    .any(|status| matches!(status, TransactionStatus::Discard(_))),
                "unexpected discard: {:?}",
                statuses,
            );
            assert!(to_make_hot.is_disjoint(&written));
        }
    }
}

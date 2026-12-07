// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! End-to-end coverage for the transaction read sets recorded for hot-state promotion.
//!
//! Each test drives a small block through real Move execution and inspects the block epilogue's
//! `to_make_hot` set. The invariants under test are: a slot only *read* in the block is promoted, a
//! slot the block *writes* (by any transaction) is not, and the promotion set is identical under
//! sequential and parallel execution, and with cold and warm node-local caches. Targeted tests
//! cover each kind of read the VM records (plain resources, resource-group members, table items,
//! modules, on-chain configs) plus the `exists` behavior and discard handling, and — for each write
//! kind enumerated by `storage_keys_written` (plain resources, resource groups, aggregator v1
//! materializations/deltas, in-place delayed fields, and modules) — that a written slot is excluded
//! from promotion. On top of `to_make_hot`, the epilogue's write set also promotes the slots the
//! epilogue itself reads.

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
    chain_id::ChainId,
    move_utils::MemberId,
    on_chain_config::{BlockGasLimitType, CurrentTimeMicroseconds, FeatureFlag, Features},
    state_store::{
        state_key::{inner::StateKeyInner, StateKey},
        table::TableHandle,
    },
    transaction::{
        signature_verified_transaction::into_signature_verified_block, ExecutionStatus,
        Transaction, TransactionArgument, TransactionStatus,
    },
    utility_coin::AptosCoinType,
};
use aptos_vm::{aptos_vm::AptosVMBlockExecutor, VMBlockExecutor};
use aptos_vm_environment::{environment::AptosEnvironment, prod_configs::set_layout_caches};
use aptos_vm_types::module_and_script_storage::{
    read_recording::ReadRecordingCodeStorage, AptosCodeStorageAdapter, AsAptosCodeStorage,
};
use move_binary_format::errors::{PartialVMError, PartialVMResult};
use move_core_types::{
    account_address::AccountAddress,
    gas_algebra::NumBytes,
    ident_str,
    identifier::{IdentStr, Identifier},
    language_storage::{StructTag, TypeTag},
    parser::parse_struct_tag,
    vm_status::StatusCode,
};
use move_vm_runtime::{
    dispatch_loader,
    module_traversal::{TraversalContext, TraversalStorage},
    LegacyLoaderConfig, ScriptLoader, WithRuntimeEnvironment,
};
use move_vm_types::gas::{DependencyGasMeter, DependencyKind};
use std::collections::BTreeSet;
use test_case::test_case;

const HELPER_ADDR: &str = "0xcafe";

/// Executes the block against the harness state (without applying it) and returns the per-txn
/// statuses, the epilogue's `to_make_hot` set, the hotness of the epilogue's write set, and all keys
/// the block's outputs value-write.
fn execute_and_get_hot_state_promotions(
    h: &MoveHarness,
    txns: Vec<Transaction>,
    concurrency_level: usize,
) -> (
    Vec<TransactionStatus>,
    BTreeSet<StateKey>,
    BTreeSet<StateKey>,
    BTreeSet<StateKey>,
) {
    execute_on(&new_block_executor(concurrency_level), h, txns, 0)
}

fn new_block_executor(concurrency_level: usize) -> AptosVMBlockExecutor {
    AptosVMBlockExecutor::new_with_local_config(
        BlockExecutorLocalConfig::default_with_concurrency_level(concurrency_level),
    )
}

/// The hot state accumulator requires `add_block_limit_outcome_onchain`; `with_features` turns on
/// `hotness_in_epilogue` (in default features), which selects the V2 epilogue payload carrying
/// `to_make_hot`.
fn onchain_config() -> BlockExecutorConfigFromOnchain {
    BlockExecutorConfigFromOnchain::on_but_large_for_test().with_features(&Features::default())
}

/// As [`execute_and_get_hot_state_promotions`], on the given executor. Blocks with consecutive
/// `block_number`s chain, so the executor keeps its cross-block caches between them.
fn execute_on(
    executor: &AptosVMBlockExecutor,
    h: &MoveHarness,
    txns: Vec<Transaction>,
    block_number: u8,
) -> (
    Vec<TransactionStatus>,
    BTreeSet<StateKey>,
    BTreeSet<StateKey>,
    BTreeSet<StateKey>,
) {
    execute_with_config(executor, h, txns, block_number, onchain_config())
}

fn execute_with_config(
    executor: &AptosVMBlockExecutor,
    h: &MoveHarness,
    txns: Vec<Transaction>,
    block_number: u8,
    onchain_config: BlockExecutorConfigFromOnchain,
) -> (
    Vec<TransactionStatus>,
    BTreeSet<StateKey>,
    BTreeSet<StateKey>,
    BTreeSet<StateKey>,
) {
    let txn_provider = DefaultTxnProvider::new_without_info(into_signature_verified_block(txns));
    let block_output = executor
        .execute_block(
            &txn_provider,
            h.executor.get_state_view(),
            onchain_config,
            TransactionSliceMetadata::block(
                HashValue::new([block_number; 32]),
                HashValue::new([block_number + 1; 32]),
            ),
        )
        .expect("Block execution should succeed");
    let (outputs, epilogue_txn) = block_output.into_inner();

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

    let to_make_hot = match epilogue_txn
        .expect("Block epilogue must be created")
        .into_inner()
    {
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

/// Executes `txns` as a block at sequential (concurrency 1) and parallel (concurrency 4) settings,
/// and on an executor with warm caches. Asserts all promote exactly the same keys, and returns the
/// sequential run's statuses, the shared promotion set, and the keys the block wrote. Routing
/// every test through here gives sequential/parallel and cold/warm parity coverage for free.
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
    // As on a node, where it is on by default.
    set_layout_caches(true);

    let (statuses, sequential, sequential_hotness, written) =
        execute_and_get_hot_state_promotions(h, txns.clone(), 1);
    let (_, parallel, parallel_hotness, _) =
        execute_and_get_hot_state_promotions(h, txns.clone(), 4);
    assert_eq!(
        sequential, parallel,
        "sequential and parallel execution must promote the same keys",
    );
    assert_eq!(
        sequential_hotness, parallel_hotness,
        "sequential and parallel execution must produce the same epilogue hotness",
    );

    // Running the block once fills the executor's caches (modules, layouts) for the second run.
    let executor = new_block_executor(4);
    execute_on(&executor, h, txns.clone(), 0);
    let (_, warm, warm_hotness, _) = execute_on(&executor, h, txns, 1);
    assert_eq!(
        sequential, warm,
        "execution with cold and warm caches must promote the same keys",
    );
    assert_eq!(
        sequential_hotness, warm_hotness,
        "execution with cold and warm caches must produce the same epilogue hotness",
    );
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

/// Creates a harness with the `read_helper` package published at `0xcafe`, returning the harness
/// and the publisher account (needed to republish the package within a block).
fn new_harness_with_package() -> (MoveHarness, Account) {
    let mut h = MoveHarness::new();
    let publisher = h.new_account_at(helper_address());
    assert_success!(h.publish_package(&publisher, &common::test_dir_path("hot_state.data/pack")));
    (h, publisher)
}

/// As [`new_harness_with_package`], plus an `owner` account that already holds the read targets
/// (`Plain`, `InGroup`, `TableHolder`), created in a prior applied transaction so a later block
/// only reads them.
fn setup() -> (MoveHarness, Account) {
    let (mut h, _publisher) = new_harness_with_package();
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

/// Modules executed by a transaction are reads; ones not (re)published in the block are promoted.
/// Covers both the user module served from the state view and a framework module served from the
/// global module cache (recorded via `ReadRecordingCodeStorage`).
#[test]
fn test_module_reads_are_promoted() {
    let (mut h, owner) = setup();
    let reader = h.new_account_with_key_pair();
    let txns = vec![read_txn(&mut h, &reader, "read_only", owner.address())];

    let (statuses, promoted, _written) = promotions(&h, txns);
    assert_all_success(&statuses);

    // User module, served from the state view.
    assert!(promoted.contains(&StateKey::module(
        &helper_address(),
        ident_str!("read_helper")
    )));
    // Framework module, served from the global module cache.
    assert!(promoted.contains(&StateKey::module(&AccountAddress::ONE, ident_str!("coin"))));
}

/// A script transaction's declared module dependencies are recorded as reads and promoted. (A
/// block test can't force the committing incarnation to hit a warm script cache, see
/// `test_script_reads_are_independent_of_script_cache` for that.)
#[test]
fn test_script_module_dependencies_are_promoted() {
    let (mut h, owner) = setup();
    let reader = h.new_account_with_key_pair();

    let package = BuiltPackage::build(
        common::test_dir_path("hot_state.data/pack"),
        BuildOptions::move_2().set_latest_language(),
    )
    .expect("package must build");
    let script = package
        .extract_script_code()
        .pop()
        .expect("read_script must exist");
    let script_txn = Transaction::UserTransaction(h.create_script(&reader, script, vec![], vec![
        TransactionArgument::Address(*owner.address()),
    ]));

    let (statuses, promoted, written) = promotions(&h, vec![script_txn]);
    assert_all_success(&statuses);

    // The user module and framework module the script directly depends on are read (not written),
    // so both must be promoted.
    let read_helper = StateKey::module(&helper_address(), ident_str!("read_helper"));
    let coin = StateKey::module(&AccountAddress::ONE, ident_str!("coin"));
    assert!(
        promoted.contains(&read_helper),
        "the script's user module dependency must be promoted",
    );
    assert!(
        promoted.contains(&coin),
        "the script's framework module dependency must be promoted",
    );
    // The plain resource the script reads via the helper must also be promoted.
    let plain = StateKey::resource(owner.address(), &helper_struct("Plain")).unwrap();
    assert!(
        promoted.contains(&plain),
        "the read resource must be promoted"
    );

    for key in [read_helper, coin, plain] {
        assert!(!written.contains(&key));
    }
}

/// A module (re)published in the block is written, so it must be excluded from promotion even when
/// another transaction in the same block executes (reads) it. Mirrors `test_module_reads_are_promoted`,
/// where the same module — only read — is promoted.
#[test]
fn test_republished_module_not_promoted() {
    let (mut h, publisher) = new_harness_with_package();
    let owner = h.new_account_with_key_pair();
    assert_success!(h.run_entry_function(&owner, helper_fn("init"), vec![], vec![]));
    let reader = h.new_account_with_key_pair();

    // One txn executes `read_helper` (recording its module as a read); a later txn republishes the
    // package (a compatible upgrade, writing every module slot). The module is read and written in
    // the same block.
    let republish = h.create_publish_package(
        &publisher,
        &common::test_dir_path("hot_state.data/pack"),
        None,
        |_| {},
    );
    let txns = vec![
        read_txn(&mut h, &reader, "read_plain", owner.address()),
        Transaction::UserTransaction(republish),
    ];

    let (statuses, promoted, written) = promotions(&h, txns);
    assert_all_success(&statuses);

    let module = StateKey::module(&helper_address(), ident_str!("read_helper"));
    assert!(
        written.contains(&module),
        "republishing must write the module slot",
    );
    assert!(
        !promoted.contains(&module),
        "a module written in the block must not be promoted, even though another txn read it",
    );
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
    let (mut h, _publisher) = new_harness_with_package();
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

    // Modules executed by the transactions are read but not written in this block, so they must be
    // promoted (a framework module and the user-published one).
    assert!(promoted.contains(&StateKey::module(
        &AccountAddress::ONE,
        ident_str!("aptos_account")
    )));
    assert!(promoted.contains(&StateKey::module(
        &helper_address(),
        ident_str!("read_helper")
    )));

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

    // Fee distribution reads `PendingTransactionFee`, which holds a `BigOrderedMap`. With no fees to
    // record, it doesn't write it.
    for key in [
        StateKey::module(&AccountAddress::ONE, ident_str!("big_ordered_map")),
        StateKey::resource(
            &AccountAddress::ONE,
            &parse_struct_tag("0x1::stake::PendingTransactionFee").unwrap(),
        )
        .unwrap(),
    ] {
        assert!(!to_make_hot.contains(&key), "{:?} is in the payload", key);
        assert!(epilogue_hotness.contains(&key), "{:?} is not promoted", key);
        assert!(!written.contains(&key));
    }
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
            &new_block_executor(1),
            &h,
            txns.clone(),
            0,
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
    for _ in 0..10 {
        let (parallel_statuses, parallel, parallel_hotness, _) = execute_with_config(
            &new_block_executor(8),
            &h,
            txns.clone(),
            0,
            onchain_config_with_block_gas_limit(block_gas_limit),
        );
        assert_eq!(statuses, parallel_statuses);
        assert_eq!(sequential, parallel);
        assert_eq!(sequential_hotness, parallel_hotness);
    }
}

const NUM_LEAVES: usize = 30;

fn leaf_module(i: usize) -> StateKey {
    StateKey::module(
        &helper_address(),
        &Identifier::new(format!("leaf_{i}")).unwrap(),
    )
}

/// The layout cache is node-local (config, warmth), so a transaction must record the same reads
/// whether a layout is served from it or built from scratch. This includes a transaction that runs
/// out of gas while it is charged for the modules of the layout: it is kept, and its reads count.
///
/// `read` has the VM build the layout to load a resource, `read_table` has the table natives build
/// it for the table's value type.
#[test_case("read"; "resource")]
#[test_case("read_table"; "table value")]
fn test_out_of_gas_in_layout_is_independent_of_layout_cache(function: &str) {
    set_layout_caches(true);

    let mut h = MoveHarness::new();
    let publisher = h.new_account_at(helper_address());
    assert_success!(h.publish_package(
        &publisher,
        &common::test_dir_path("hot_state.data/layout_pack")
    ));
    let owner = h.new_account_with_key_pair();
    let wide_fn = |name: &str| -> MemberId {
        str::parse(&format!("{HELPER_ADDR}::wide_layout::{name}")).unwrap()
    };
    assert_success!(h.run_entry_function(&owner, wide_fn("init"), vec![], vec![]));

    let warmer = h.new_account_with_key_pair();
    let reader = h.new_account_with_key_pair();
    let read_payload = |h: &mut MoveHarness, account: &Account| {
        h.create_entry_function(account, wide_fn(function), vec![], vec![bcs::to_bytes(
            owner.address(),
        )
        .unwrap()])
            .payload()
            .clone()
    };
    let payload = read_payload(&mut h, &warmer);
    let warm_up = Transaction::UserTransaction(
        h.create_transaction_without_sign(&warmer, payload)
            .sequence_number(0)
            .sign(),
    );

    let mut num_out_of_gas_in_layout = 0;
    for max_gas_amount in 1..=40 {
        let payload = read_payload(&mut h, &reader);
        let txn = Transaction::UserTransaction(
            h.create_transaction_without_sign(&reader, payload)
                .sequence_number(0)
                .max_gas_amount(max_gas_amount)
                .sign(),
        );

        // A node that builds the layout from scratch.
        let (cold_statuses, cold, _, _) =
            execute_on(&new_block_executor(1), &h, vec![txn.clone()], 0);

        // A node that has the layout cached by an earlier block.
        let executor = new_block_executor(1);
        let (warm_up_statuses, warm_up_promoted, _, _) =
            execute_on(&executor, &h, vec![warm_up.clone()], 0);
        assert_all_success(&warm_up_statuses[..1]);
        assert!((0..NUM_LEAVES).all(|i| warm_up_promoted.contains(&leaf_module(i))));
        let (warm_statuses, warm, _, _) = execute_on(&executor, &h, vec![txn], 1);

        assert_eq!(cold_statuses, warm_statuses);
        assert_eq!(
            cold, warm,
            "promotions depend on the layout cache with max_gas_amount {max_gas_amount}",
        );

        let num_leaves_read = (0..NUM_LEAVES)
            .filter(|i| cold.contains(&leaf_module(*i)))
            .count();
        if 0 < num_leaves_read && num_leaves_read < NUM_LEAVES {
            num_out_of_gas_in_layout += 1;
        }
    }
    assert!(
        num_out_of_gas_in_layout > 0,
        "no transaction ran out of gas while building the layout",
    );
}

/// Fails the charge for a module once the given number of charges went through, like a transaction
/// running out of gas there.
struct FailingGasMeter {
    num_charges_left: usize,
}

impl DependencyGasMeter for FailingGasMeter {
    fn charge_dependency(
        &mut self,
        _kind: DependencyKind,
        _addr: &AccountAddress,
        _name: &IdentStr,
        _size: NumBytes,
    ) -> PartialVMResult<()> {
        match self.num_charges_left.checked_sub(1) {
            Some(num_charges_left) => {
                self.num_charges_left = num_charges_left;
                Ok(())
            },
            None => Err(PartialVMError::new(StatusCode::OUT_OF_GAS)),
        }
    }
}

/// The verified script cache is filled by whichever execution loads a script first in a block,
/// including a speculative one that never commits. A transaction must therefore record the same
/// module reads whether the script is served from the cache or not, including when loading the
/// script fails: the transaction is kept, and its reads count.
#[test_case(true; "lazy loading")]
#[test_case(false; "eager loading")]
fn test_script_reads_are_independent_of_script_cache(lazy_loading: bool) {
    let (mut h, _owner) = setup();
    if !lazy_loading {
        h.enable_features(vec![], vec![FeatureFlag::ENABLE_LAZY_LOADING]);
    }
    let script = BuiltPackage::build(
        common::test_dir_path("hot_state.data/pack"),
        BuildOptions::move_2().set_latest_language(),
    )
    .expect("package must build")
    .extract_script_code()
    .pop()
    .expect("read_script must exist");

    let state_view = h.executor.get_state_view();
    let environment = AptosEnvironment::new(state_view);
    assert_eq!(
        environment
            .runtime_environment()
            .vm_config()
            .enable_lazy_loading,
        lazy_loading
    );

    // Loads the script through `code_storage`, with gas for `num_charges` modules. Returns whether
    // it loaded and the modules read.
    let load =
        |code_storage: &AptosCodeStorageAdapter<_, _>, num_charges: usize, ty_args: &[TypeTag]| {
            let code_storage = ReadRecordingCodeStorage::new(code_storage);
            let traversal_storage = TraversalStorage::new();
            let mut traversal_context = TraversalContext::new(&traversal_storage);
            let mut gas_meter = FailingGasMeter {
                num_charges_left: num_charges,
            };
            let config = LegacyLoaderConfig {
                charge_for_dependencies: true,
                charge_for_ty_tag_dependencies: true,
            };
            let loaded = dispatch_loader!(&code_storage, loader, {
                loader
                    .load_script(
                        &config,
                        &mut gas_meter,
                        &mut traversal_context,
                        &script,
                        ty_args,
                    )
                    .is_ok()
            });
            let reads: BTreeSet<_> = code_storage.into_recorded_reads().into_iter().collect();
            (loaded, reads)
        };

    // `main` takes no type arguments, so instantiating it with one fails after the script itself
    // was loaded.
    let no_ty_args = vec![];
    let bad_ty_args = vec![TypeTag::U8];
    let enough_charges = 1000;

    let mut num_failures_with_reads = 0;
    let mut mismatches = vec![];
    for ty_args in [&no_ty_args, &bad_ty_args] {
        for num_charges in (0..10).chain([enough_charges]) {
            let cold_storage = state_view.as_aptos_code_storage(&environment);
            let (cold_loaded, cold_reads) = load(&cold_storage, num_charges, ty_args);

            let warm_storage = state_view.as_aptos_code_storage(&environment);
            let (warmed_up, all_reads) = load(&warm_storage, enough_charges, &no_ty_args);
            assert!(warmed_up);
            for module in [
                StateKey::module(&helper_address(), ident_str!("read_helper")),
                StateKey::module(&AccountAddress::ONE, ident_str!("coin")),
                StateKey::module(&AccountAddress::ONE, ident_str!("aptos_coin")),
            ] {
                assert!(all_reads.contains(&module), "{module:?} is not read");
            }
            let (warm_loaded, warm_reads) = load(&warm_storage, num_charges, ty_args);

            assert_eq!(cold_loaded, warm_loaded);
            if cold_reads != warm_reads {
                mismatches.push(format!(
                    "gas for {num_charges} modules, type arguments {ty_args:?}, loaded: \
                     {cold_loaded}, differing reads: {:?}",
                    cold_reads.symmetric_difference(&warm_reads),
                ));
            }
            if !cold_loaded && !cold_reads.is_empty() {
                num_failures_with_reads += 1;
            }
            if num_charges == enough_charges {
                assert_eq!(cold_loaded, ty_args.is_empty());
                assert_eq!(cold_reads, all_reads);
            }
        }
    }
    assert!(num_failures_with_reads > 0);
    assert!(
        mismatches.is_empty(),
        "reads depend on the script cache: {mismatches:#?}",
    );
}

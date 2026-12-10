// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! A caller borrows two fields of `Pair` through provider functions. With a different provider
//! version, both functions can borrow the same field.
//! Checks that parallel and sequential execution agree across a package upgrade and that
//! publishing the borrowing caller with an incompatible provider fails.

use crate::{assert_success, assert_vm_status, tests::common, MoveHarness};
use aptos_block_executor::{
    code_cache_global_manager::AptosModuleCacheManager,
    task::{ExecutionStatus, ExecutorTask},
    txn_commit_hook::NoOpTransactionCommitHook,
    txn_provider::default::DefaultTxnProvider,
};
use aptos_cached_packages::aptos_stdlib;
use aptos_framework::{BuildOptions, BuiltPackage};
use aptos_language_e2e_tests::executor::assert_outputs_equal;
use aptos_mvhashmap::types::TxnIndex;
use aptos_package_builder::PackageBuilder;
use aptos_types::{
    account_address::AccountAddress,
    block_executor::{
        config::{BlockExecutorConfig, BlockExecutorConfigFromOnchain, BlockExecutorLocalConfig},
        transaction_slice_metadata::TransactionSliceMetadata,
        value::ValueWithLayout,
    },
    error::{code_invariant_error, PanicError},
    move_utils::MemberId,
    on_chain_config::FeatureFlag,
    state_store::{state_key::StateKey, StateView},
    transaction::{
        signature_verified_transaction::{
            into_signature_verified_block, SignatureVerifiedTransaction,
        },
        AuxiliaryInfo, BlockOutput, SignedTransaction, Transaction, TransactionOutput,
        TransactionPayload,
    },
    vm_status::VMStatus,
    write_set::WriteOp,
};
use aptos_vm::block_executor::{
    AptosBlockExecutorWrapper, AptosExecutorTask, AptosTransactionOutput,
};
use aptos_vm_environment::environment::AptosEnvironment;
use aptos_vm_types::{
    module_and_script_storage::code_storage::AptosCodeStorage,
    resolver::{BlockSynchronizationKillSwitch, ExecutorView, ResourceGroupView},
};
use move_binary_format::{
    access::ModuleAccess,
    file_format::{
        Bytecode, FieldDefinition, FunctionAttribute, IdentifierIndex, SignatureToken,
        StructDefinition, StructFieldInformation, StructHandle, StructHandleIndex, TypeSignature,
    },
    file_format_common::VERSION_9,
    CompiledModule,
};
use move_core_types::{ability::AbilitySet, identifier::Identifier, vm_status::StatusCode};
use once_cell::sync::Lazy;
use std::panic::{catch_unwind, AssertUnwindSafe};

const PUBLISHER: &str = "0xface";

const BORROWED_STRUCT: &str = "Pair";

const PROVIDER: &str = r#"
module 0xface::provider {
    friend 0xface::caller;

    friend struct Pair has drop {
        first: vector<u64>,
        second: vector<u64>,
    }

    public fun new_pair(): Pair {
        Pair { first: vector[1, 2], second: vector[7, 9] }
    }

    public fun ping(value: u64): u64 { value }
}
"#;

/// The caller holds mutable borrows of both `Pair` fields at once. It reads an element borrowed
/// from the first vector after popping an element from the second. The delay lets the caller
/// start before the upgrade and first use the provider afterward.
const CALLER_WITH_BORROWS: &str = r#"
module 0xface::caller {
    use 0xface::provider;

    fun spin(rounds: u64) {
        let round = 0;
        while (round < rounds) { round = round + 1 };
    }

    public entry fun read_after_pop(rounds: u64) {
        spin(rounds);
        let pair = provider::new_pair();
        let first = &mut pair.first;
        let second = &mut pair.second;
        let element = &mut first[1];
        second.pop_back();
        assert!(*element == 2, 7);
    }
}
"#;

const CALLER_WITHOUT_BORROWS: &str = r#"
module 0xface::caller {
    use 0xface::provider;

    fun spin(rounds: u64) {
        let round = 0;
        while (round < rounds) { round = round + 1 };
    }

    public entry fun read_after_pop(rounds: u64) {
        spin(rounds);
        let _pair = provider::new_pair();
    }
}
"#;

/// Calling `ping` selects the provider version before the delay and the call to `caller`.
const DRIVER: &str = r#"
module 0xface::driver {
    use 0xface::caller;
    use 0xface::provider;

    fun spin(rounds: u64) {
        let round = 0;
        while (round < rounds) { round = round + 1 };
    }

    public entry fun touch_provider_then_borrow(rounds: u64) {
        assert!(provider::ping(1) == 1, 1);
        spin(rounds);
        caller::read_after_pop(0);
    }
}
"#;

/// Varying the delays lets calls overlap the upgrade. The test checks outputs for whichever
/// schedule occurs.
const SPIN_ROUNDS: [u64; 12] = [
    0, 1_000, 2_000, 4_000, 8_000, 16_000, 32_000, 64_000, 96_000, 128_000, 128_000, 128_000,
];

const PARALLEL_RUNS: usize = 5;

struct Package {
    metadata: Vec<u8>,
    provider: CompiledModule,
    caller: Vec<u8>,
    driver: Vec<u8>,
}

impl Package {
    fn publish_with(&self, provider: Vec<u8>) -> TransactionPayload {
        aptos_stdlib::code_publish_package_txn(self.metadata.clone(), vec![
            provider,
            self.caller.clone(),
            self.driver.clone(),
        ])
    }
}

static PACKAGES: Lazy<(Package, Package)> = Lazy::new(|| {
    (
        build_package(CALLER_WITH_BORROWS),
        build_package(CALLER_WITHOUT_BORROWS),
    )
});

fn build_package(caller: &str) -> Package {
    let mut builder = PackageBuilder::new("StaleAccessor");
    builder.add_source("provider.move", PROVIDER);
    builder.add_source("caller.move", caller);
    builder.add_source("driver.move", DRIVER);
    builder.add_local_dep(
        "MoveStdlib",
        &common::framework_dir_path("move-stdlib").to_string_lossy(),
    );
    // Keep the directory alive through metadata extraction, which rereads the package manifest.
    let directory = builder
        .write_to_temp()
        .expect("package written to temp dir");
    let built = BuiltPackage::build(directory.path().to_owned(), BuildOptions::move_2())
        .expect("package builds");
    let metadata = bcs::to_bytes(&built.extract_metadata().expect("package metadata"))
        .expect("metadata serializes");

    let (mut provider, mut caller, mut driver) = (None, None, None);
    for bytes in built.extract_code() {
        let module = CompiledModule::deserialize(&bytes).expect("built module deserializes");
        match module.self_id().name().as_str() {
            "provider" => provider = Some(module),
            "caller" => caller = Some(bytes),
            "driver" => driver = Some(bytes),
            name => panic!("unexpected module {}", name),
        }
    }
    Package {
        metadata,
        provider: provider.expect("package contains the provider"),
        caller: caller.expect("package contains the caller"),
        driver: driver.expect("package contains the driver"),
    }
}

fn serialize(module: &CompiledModule) -> Vec<u8> {
    let mut bytes = vec![];
    module.serialize(&mut bytes).expect("module serializes");
    bytes
}

fn function_handle_index(module: &CompiledModule, name: &str) -> usize {
    module
        .function_handles()
        .iter()
        .position(|handle| module.identifier_at(handle.name).as_str() == name)
        .unwrap_or_else(|| panic!("module has a function handle named {}", name))
}

fn code_mut<'module>(
    module: &'module mut CompiledModule,
    name: &str,
) -> &'module mut Vec<Bytecode> {
    let handle = function_handle_index(module, name);
    let definition = module
        .function_defs
        .iter_mut()
        .find(|definition| definition.function.0 as usize == handle)
        .unwrap_or_else(|| panic!("module defines {}", name));
    &mut definition
        .code
        .as_mut()
        .unwrap_or_else(|| panic!("{} has a body", name))
        .code
}

/// Both fields' accessors borrow `Pair.first` after this rewrite.
fn redirect_second_field_accessors(module: &mut CompiledModule) {
    let first_field =
        match code_mut(module, &format!("borrow_mut${}$0", BORROWED_STRUCT)).as_slice() {
            [Bytecode::MoveLoc(0), Bytecode::MutBorrowField(field_handle), Bytecode::Ret] => {
                *field_handle
            },
            code => panic!("unexpected accessor body {:?}", code),
        };
    for (accessor, borrow) in [
        (
            format!("borrow_mut${}$1", BORROWED_STRUCT),
            Bytecode::MutBorrowField(first_field),
        ),
        (
            format!("borrow${}$1", BORROWED_STRUCT),
            Bytecode::ImmBorrowField(first_field),
        ),
    ] {
        let code = code_mut(module, &accessor);
        match code.as_slice() {
            [Bytecode::MoveLoc(0), Bytecode::MutBorrowField(_) | Bytecode::ImmBorrowField(_), Bytecode::Ret] => {
                code[1] = borrow
            },
            body => panic!("unexpected accessor body {:?}", body),
        }
    }
}

/// This bytecode version supports the accessor names but has no struct API attributes.
fn provider_without_attributes(provider: &CompiledModule) -> Vec<u8> {
    let mut module = provider.clone();
    module.version = VERSION_9;
    for handle in &mut module.function_handles {
        handle.attributes.retain(|attribute| match attribute {
            FunctionAttribute::Persistent | FunctionAttribute::ModuleLock => true,
            FunctionAttribute::Pack
            | FunctionAttribute::PackVariant(_)
            | FunctionAttribute::Unpack
            | FunctionAttribute::UnpackVariant(_)
            | FunctionAttribute::TestVariant(_)
            | FunctionAttribute::BorrowFieldImmutable(_)
            | FunctionAttribute::BorrowFieldMutable(_) => false,
        });
    }
    redirect_second_field_accessors(&mut module);
    let mut bytes = vec![];
    module
        .serialize_for_version(Some(VERSION_9), &mut bytes)
        .expect("provider serializes at the older version");
    bytes
}

/// With a struct named `Pair$1`, the names of the second field's accessors no longer identify
/// a field of `Pair`. The replacement functions can omit their accessor attributes.
fn provider_with_shadowing_struct(provider: &CompiledModule) -> Vec<u8> {
    let mut module = provider.clone();
    let borrowed = module
        .struct_defs
        .iter()
        .position(|definition| {
            module
                .identifier_at(module.struct_handle_at(definition.struct_handle).name)
                .as_str()
                == BORROWED_STRUCT
        })
        .expect("provider defines the borrowed struct");
    let field_name = module.struct_defs[borrowed].field_information.fields(None)[0].name;

    let name = IdentifierIndex(
        u16::try_from(module.identifiers.len()).expect("identifier pool index fits"),
    );
    module.identifiers.push(
        Identifier::new(format!("{}$1", BORROWED_STRUCT)).expect("shadowing struct name is valid"),
    );
    let struct_handle = StructHandleIndex(
        u16::try_from(module.struct_handles.len()).expect("struct handle pool index fits"),
    );
    module.struct_handles.push(StructHandle {
        module: module.self_module_handle_idx,
        name,
        abilities: AbilitySet::EMPTY,
        type_parameters: vec![],
    });
    module.struct_defs.push(StructDefinition {
        struct_handle,
        field_information: StructFieldInformation::Declared(vec![FieldDefinition {
            name: field_name,
            signature: TypeSignature(SignatureToken::U64),
        }]),
    });

    for accessor in [
        format!("borrow${}$1", BORROWED_STRUCT),
        format!("borrow_mut${}$1", BORROWED_STRUCT),
    ] {
        let index = function_handle_index(&module, &accessor);
        module.function_handles[index].attributes.clear();
    }
    redirect_second_field_accessors(&mut module);
    serialize(&module)
}

/// Turn a transaction panic into a block error so other workers can stop waiting.
struct FailBlockOnPanic(AptosExecutorTask);

impl ExecutorTask for FailBlockOnPanic {
    type AuxiliaryInfo = AuxiliaryInfo;
    type Output = AptosTransactionOutput;
    type Txn = SignatureVerifiedTransaction;

    fn init(
        environment: &AptosEnvironment,
        state_view: &impl StateView,
        async_runtime_checks_enabled: bool,
    ) -> Self {
        Self(AptosExecutorTask::init(
            environment,
            state_view,
            async_runtime_checks_enabled,
        ))
    }

    fn execute_transaction(
        &self,
        view: &(impl ExecutorView
              + ResourceGroupView
              + AptosCodeStorage
              + BlockSynchronizationKillSwitch),
        txn: &SignatureVerifiedTransaction,
        auxiliary_info: &Self::AuxiliaryInfo,
        txn_idx: TxnIndex,
    ) -> Result<ExecutionStatus<AptosTransactionOutput>, PanicError> {
        match catch_unwind(AssertUnwindSafe(|| {
            self.0
                .execute_transaction(view, txn, auxiliary_info, txn_idx)
        })) {
            Ok(result) => result,
            // An aborted status fails the block only at commit. Re-execution can replace a
            // stale transaction's status before then, hiding the panic.
            Err(_payload) => Err(code_invariant_error(format!(
                "transaction {} panicked while executing",
                txn_idx
            ))),
        }
    }

    fn pre_write_values(txn: &Self::Txn) -> Vec<(StateKey, ValueWithLayout<WriteOp>)> {
        AptosExecutorTask::pre_write_values(txn)
    }
}

fn sequential_config() -> BlockExecutorLocalConfig {
    BlockExecutorLocalConfig::default_with_concurrency_level(1)
}

/// A sequential fallback would hide a failed parallel run from the output comparison.
fn parallel_config() -> BlockExecutorLocalConfig {
    let workers = std::thread::available_parallelism()
        .map(|cores| cores.get())
        .unwrap_or(4)
        .max(2);
    BlockExecutorLocalConfig {
        allow_fallback: false,
        blockstm_v2: true,
        ..BlockExecutorLocalConfig::default_with_concurrency_level(workers)
    }
}

/// Each run starts from the same state because this helper leaves the outputs unapplied.
fn execute_block(
    harness: &MoveHarness,
    block: &[SignedTransaction],
    local: BlockExecutorLocalConfig,
) -> Vec<TransactionOutput> {
    let transactions = into_signature_verified_block(
        block
            .iter()
            .cloned()
            .map(Transaction::UserTransaction)
            .collect(),
    );
    let txn_provider = DefaultTxnProvider::new_without_info(transactions);
    let cache_manager = AptosModuleCacheManager::new(local.clone());
    let config = BlockExecutorConfig {
        local,
        onchain: BlockExecutorConfigFromOnchain::on_but_large_for_test(),
    };
    AptosBlockExecutorWrapper::<FailBlockOnPanic>::execute_block::<
        _,
        NoOpTransactionCommitHook<VMStatus>,
        _,
    >(
        &txn_provider,
        harness.executor.get_state_view(),
        &cache_manager,
        config,
        TransactionSliceMetadata::unknown(),
        None,
    )
    .map(BlockOutput::into_transaction_outputs_forced)
    .expect("block executes")
}

// TODO: Once Block-STM fails the block when a worker panics, replace `execute_block`,
// `sequential_config`, `parallel_config`, and `FailBlockOnPanic` with `FakeExecutor` in
// `ExecutorMode::BothComparison` mode with fallback disabled.
fn check_parallel_matches_sequential(
    installed: &Package,
    installed_provider: Vec<u8>,
    republished: &Package,
    republished_provider: Vec<u8>,
    entry: &str,
) {
    let mut harness = MoveHarness::new();
    // Both execution modes use the Move VM so the comparison exercises its accessor checks.
    harness.enable_features(vec![], vec![FeatureFlag::ENABLE_MONO_MOVE]);
    let publisher =
        harness.new_account_at(AccountAddress::from_hex_literal(PUBLISHER).expect("valid address"));
    assert_success!(
        harness.run_transaction_payload(&publisher, installed.publish_with(installed_provider))
    );

    let republish = republished.publish_with(republished_provider);
    let mut block = vec![harness.create_transaction_payload(&publisher, republish)];
    let function: MemberId = format!("{}::{}", PUBLISHER, entry)
        .parse()
        .expect("valid entry function");
    for rounds in SPIN_ROUNDS {
        let sender = harness.new_account_with_key_pair();
        block.push(
            harness.create_entry_function(&sender, function.clone(), vec![], vec![bcs::to_bytes(
                &rounds,
            )
            .expect("rounds serialize")]),
        );
    }

    // A rejected upgrade would leave all calls using the installed package.
    let sequential = execute_block(&harness, &block, sequential_config());
    for output in &sequential {
        assert_success!(output.status().clone());
    }
    for run in 0..PARALLEL_RUNS {
        let parallel = execute_block(&harness, &block, parallel_config());
        assert_outputs_equal(
            &sequential,
            "sequential",
            &parallel,
            &format!("parallel run {}", run),
        );
    }
}

/// The upgrade removes the provider's accessor attributes and the caller's field borrows.
/// Checks that every transaction succeeds with identical sequential and parallel outputs.
#[test]
fn republish_without_attributes_matches_sequential() {
    let (with_borrows, without_borrows) = &*PACKAGES;
    check_parallel_matches_sequential(
        with_borrows,
        serialize(&with_borrows.provider),
        without_borrows,
        provider_without_attributes(&with_borrows.provider),
        "caller::read_after_pop",
    );
}

/// The upgrade adds `Pair$1`, redirects the second field's accessors to the first field,
/// and removes the caller's borrows.
/// Checks that every transaction succeeds with identical sequential and parallel outputs.
#[test]
fn republish_with_shadowing_struct_matches_sequential() {
    let (with_borrows, without_borrows) = &*PACKAGES;
    check_parallel_matches_sequential(
        with_borrows,
        serialize(&with_borrows.provider),
        without_borrows,
        provider_with_shadowing_struct(&with_borrows.provider),
        "caller::read_after_pop",
    );
}

/// The upgrade introduces the borrowing caller and its matching provider. The driver calls the
/// provider first, so it may have loaded the older version when it invokes the caller.
/// Checks that every transaction succeeds with identical sequential and parallel outputs.
#[test]
fn publish_against_older_provider_matches_sequential() {
    let (with_borrows, without_borrows) = &*PACKAGES;
    check_parallel_matches_sequential(
        without_borrows,
        provider_without_attributes(&with_borrows.provider),
        with_borrows,
        serialize(&with_borrows.provider),
        "driver::touch_provider_then_borrow",
    );
}

/// Each package pairs the borrowing caller with a provider missing an expected accessor attribute.
/// Checks that publishing either package fails with a linker error.
#[test]
fn forged_providers_do_not_link_with_the_borrows() {
    let (with_borrows, _) = &*PACKAGES;
    for forged in [
        provider_without_attributes(&with_borrows.provider),
        provider_with_shadowing_struct(&with_borrows.provider),
    ] {
        let mut harness = MoveHarness::new();
        let publisher = harness
            .new_account_at(AccountAddress::from_hex_literal(PUBLISHER).expect("valid address"));
        let status = harness.without_mono_move(|harness| {
            harness.run_transaction_payload(&publisher, with_borrows.publish_with(forged))
        });
        assert_vm_status!(status, StatusCode::LINKER_ERROR);
    }
}

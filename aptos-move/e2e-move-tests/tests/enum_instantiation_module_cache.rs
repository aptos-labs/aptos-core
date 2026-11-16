// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Regression tests for the memory retained by instantiation tables of published modules:
//!   1. Struct variant and variant field instantiations are charged by the module complexity
//!      check (`TimedFeatureFlag::MeterVariantInstantiationTables`).
//!   2. Loaded instantiation tables share signature types instead of copying them per entry, and
//!      the global module cache accounts for the memory of loaded modules, not only their bytes.
//!
//! The heap measurements read a process-global counter, so the tests serialize themselves
//! through `MEASUREMENT_LOCK` and assert a lower bound a lost measurement cannot meet.
//!
//! Run with:
//!   RUST_MIN_STACK=1073741824 cargo test -p e2e-move-tests \
//!       --test enum_instantiation_module_cache -- --nocapture

use aptos_block_executor::{
    code_cache_global_manager::AptosModuleCacheManager, txn_commit_hook::NoOpTransactionCommitHook,
    txn_provider::default::DefaultTxnProvider,
};
use aptos_cached_packages::aptos_stdlib;
use aptos_crypto::HashValue;
use aptos_framework::natives::code::{ModuleMetadata, PackageMetadata, UpgradePolicy};
use aptos_transaction_simulation::Account;
use aptos_types::{
    account_address::AccountAddress,
    block_executor::{
        config::{BlockExecutorConfig, BlockExecutorConfigFromOnchain, BlockExecutorLocalConfig},
        transaction_slice_metadata::TransactionSliceMetadata,
    },
    on_chain_config::TimedFeatureFlag,
    transaction::{
        signature_verified_transaction::into_signature_verified_block, AuxiliaryInfo,
        ExecutionStatus, PersistedAuxiliaryInfo, SignedTransaction, Transaction, TransactionOutput,
        TransactionStatus,
    },
    vm_status::{StatusCode, VMStatus},
};
use aptos_vm::block_executor::AptosVMBlockExecutorWrapper;
use claims::assert_ok;
use e2e_move_tests::MoveHarness;
use move_binary_format::{
    check_complexity::check_module_complexity,
    file_format::{
        AddressIdentifierIndex, Bytecode, CodeUnit, CompiledModule, Constant, FieldDefinition,
        FunctionDefinition, FunctionHandle, FunctionHandleIndex, IdentifierIndex, ModuleHandle,
        ModuleHandleIndex, Signature, SignatureIndex, SignatureToken, StructDefinition,
        StructDefinitionIndex, StructFieldInformation, StructHandle, StructHandleIndex,
        StructTypeParameter, StructVariantHandle, StructVariantHandleIndex,
        StructVariantInstantiation, TypeSignature, VariantDefinition, VariantFieldHandle,
        VariantFieldHandleIndex, VariantFieldInstantiation, Visibility,
    },
    file_format_common::VERSION_MAX,
};
use move_core_types::{ability::AbilitySet, identifier::Identifier};
use std::{
    alloc::{GlobalAlloc, Layout, System},
    sync::{
        atomic::{AtomicUsize, Ordering},
        Mutex, MutexGuard, PoisonError,
    },
};

// ---------------------------------------------------------------------------
// Live heap accounting
// ---------------------------------------------------------------------------

struct CountingAllocator;

static LIVE_HEAP_BYTES: AtomicUsize = AtomicUsize::new(0);

unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let ptr = unsafe { System.alloc(layout) };
        if !ptr.is_null() {
            LIVE_HEAP_BYTES.fetch_add(layout.size(), Ordering::Relaxed);
        }
        ptr
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        LIVE_HEAP_BYTES.fetch_sub(layout.size(), Ordering::Relaxed);
        unsafe { System.dealloc(ptr, layout) };
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        let new_ptr = unsafe { System.realloc(ptr, layout, new_size) };
        if !new_ptr.is_null() {
            LIVE_HEAP_BYTES.fetch_add(new_size, Ordering::Relaxed);
            LIVE_HEAP_BYTES.fetch_sub(layout.size(), Ordering::Relaxed);
        }
        new_ptr
    }
}

#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;

fn live_heap_bytes() -> usize {
    LIVE_HEAP_BYTES.load(Ordering::Relaxed)
}

/// `LIVE_HEAP_BYTES` counts the whole process, so no two tests in this binary may run at the
/// same time: another test freeing memory drives the counter below the baseline and the
/// measurement is lost. Every test holds this for its duration.
static MEASUREMENT_LOCK: Mutex<()> = Mutex::new(());

fn measurement_guard() -> MutexGuard<'static, ()> {
    // A failing test poisons the lock; the remaining tests should still report their own result.
    MEASUREMENT_LOCK
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
}

// ---------------------------------------------------------------------------
// Module generation
// ---------------------------------------------------------------------------

const ADDR: &str = "0xbeef";
const NUM_TY_PARAMS: usize = 32;
const NUM_VARIANTS: u16 = 64;
const MAX_MODULE_SIZE: usize = 64_000;

/// Budget of the module complexity check used when publishing.
fn complexity_budget(module_bytes: &[u8]) -> u64 {
    2048 + module_bytes.len() as u64 * 20
}

/// Shape of a module with an enum `E<phantom T0, .., phantom T31>` whose variants all declare a
/// `u8` field, so that every variant field handle is uniform.
struct Shape {
    /// Type argument signatures, each with `NUM_TY_PARAMS` copies of a token.
    ty_arg_tokens: Vec<SignatureToken>,
    /// Number of variant field handles, each listing two distinct variants.
    num_variant_field_handles: usize,
    /// Size of a `vector<u8>` constant, which increases the complexity budget.
    padding_in_bytes: usize,
}

/// A function type with 127 `u8` arguments: 128 type nodes.
fn function_token(first_arg: SignatureToken) -> SignatureToken {
    let mut args = vec![SignatureToken::U8; 127];
    args[0] = first_arg;
    SignatureToken::Function(args, vec![], AbilitySet::EMPTY)
}

fn build_module(name: &str, shape: &Shape) -> (CompiledModule, Vec<u8>) {
    let mut identifiers = vec![
        Identifier::new(name).unwrap(),
        Identifier::new("E").unwrap(),
        Identifier::new("noop").unwrap(),
        Identifier::new("f").unwrap(),
    ];
    let variant_names_start = identifiers.len() as u16;
    for variant in 0..NUM_VARIANTS {
        identifiers.push(Identifier::new(format!("V{variant}")).unwrap());
    }

    let mut signatures = vec![Signature(vec![])];
    for token in &shape.ty_arg_tokens {
        signatures.push(Signature(vec![token.clone(); NUM_TY_PARAMS]));
    }
    let ty_arg_signatures = (1..signatures.len()).map(|idx| SignatureIndex(idx as u16));

    let variants = (0..NUM_VARIANTS)
        .map(|variant| VariantDefinition {
            name: IdentifierIndex(variant_names_start + variant),
            fields: vec![FieldDefinition {
                name: IdentifierIndex(3),
                signature: TypeSignature(SignatureToken::U8),
            }],
        })
        .collect();

    let variant_pairs = (0..NUM_VARIANTS)
        .flat_map(|first| (0..NUM_VARIANTS).map(move |second| (first, second)))
        .filter(|(first, second)| first != second);
    let variant_field_handles: Vec<_> = variant_pairs
        .take(shape.num_variant_field_handles)
        .map(|(first, second)| VariantFieldHandle {
            struct_index: StructDefinitionIndex(0),
            variants: vec![first, second],
            field: 0,
        })
        .collect();
    assert_eq!(variant_field_handles.len(), shape.num_variant_field_handles);

    let mut variant_field_instantiations = vec![];
    let mut struct_variant_instantiations = vec![];
    for ty_args in ty_arg_signatures {
        for handle in 0..shape.num_variant_field_handles {
            variant_field_instantiations.push(VariantFieldInstantiation {
                handle: VariantFieldHandleIndex(handle as u16),
                type_parameters: ty_args,
            });
        }
        for variant in 0..NUM_VARIANTS {
            struct_variant_instantiations.push(StructVariantInstantiation {
                handle: StructVariantHandleIndex(variant),
                type_parameters: ty_args,
            });
        }
    }

    let constant_pool = if shape.padding_in_bytes > 0 {
        vec![Constant {
            type_: SignatureToken::Vector(Box::new(SignatureToken::U8)),
            data: bcs::to_bytes(&vec![0u8; shape.padding_in_bytes]).unwrap(),
        }]
    } else {
        vec![]
    };

    let module = CompiledModule {
        version: VERSION_MAX,
        self_module_handle_idx: ModuleHandleIndex(0),
        module_handles: vec![ModuleHandle {
            address: AddressIdentifierIndex(0),
            name: IdentifierIndex(0),
        }],
        struct_handles: vec![StructHandle {
            module: ModuleHandleIndex(0),
            name: IdentifierIndex(1),
            abilities: AbilitySet::EMPTY,
            type_parameters: vec![
                StructTypeParameter {
                    constraints: AbilitySet::EMPTY,
                    is_phantom: true,
                };
                NUM_TY_PARAMS
            ],
        }],
        function_handles: vec![FunctionHandle {
            module: ModuleHandleIndex(0),
            name: IdentifierIndex(2),
            parameters: SignatureIndex(0),
            return_: SignatureIndex(0),
            type_parameters: vec![],
            access_specifiers: None,
            attributes: vec![],
        }],
        field_handles: vec![],
        friend_decls: vec![],
        struct_def_instantiations: vec![],
        function_instantiations: vec![],
        field_instantiations: vec![],
        signatures,
        identifiers,
        address_identifiers: vec![AccountAddress::from_hex_literal(ADDR).unwrap()],
        constant_pool,
        metadata: vec![],
        struct_defs: vec![StructDefinition {
            struct_handle: StructHandleIndex(0),
            field_information: StructFieldInformation::DeclaredVariants(variants),
        }],
        function_defs: vec![FunctionDefinition {
            function: FunctionHandleIndex(0),
            visibility: Visibility::Public,
            is_entry: true,
            acquires_global_resources: vec![],
            code: Some(CodeUnit {
                locals: SignatureIndex(0),
                code: vec![Bytecode::Ret],
            }),
        }],
        struct_variant_handles: (0..NUM_VARIANTS)
            .map(|variant| StructVariantHandle {
                struct_index: StructDefinitionIndex(0),
                variant,
            })
            .collect(),
        struct_variant_instantiations,
        variant_field_handles,
        variant_field_instantiations,
    };

    let mut bytes = vec![];
    module
        .serialize_for_version(Some(VERSION_MAX), &mut bytes)
        .unwrap();
    assert!(
        bytes.len() < MAX_MODULE_SIZE,
        "module {name} is {} bytes",
        bytes.len()
    );
    (module, bytes)
}

// ---------------------------------------------------------------------------
// Execution through a long-living module cache
// ---------------------------------------------------------------------------

struct Env {
    harness: MoveHarness,
    sender: Account,
    manager: AptosModuleCacheManager,
    next_block: u64,
}

impl Env {
    fn new(mut harness: MoveHarness) -> Self {
        let sender = harness.new_account_at(AccountAddress::from_hex_literal(ADDR).unwrap());
        let manager = AptosModuleCacheManager::new(
            BlockExecutorLocalConfig::default_with_concurrency_level(1),
        );
        Self {
            harness,
            sender,
            manager,
            next_block: 0,
        }
    }

    fn slice_metadata(block: u64) -> TransactionSliceMetadata {
        TransactionSliceMetadata::block(HashValue::from_u64(block), HashValue::from_u64(block + 1))
    }

    /// Executes a block with a single transaction and returns its output.
    fn execute(&mut self, txn: SignedTransaction) -> TransactionOutput {
        let txns = into_signature_verified_block(vec![Transaction::UserTransaction(txn)]);
        let auxiliary_info = vec![AuxiliaryInfo::new(
            PersistedAuxiliaryInfo::V1 {
                transaction_index: 0,
            },
            None,
        )];
        let txn_provider = DefaultTxnProvider::new(txns, auxiliary_info);
        let config = BlockExecutorConfig {
            local: self.manager.local_config().clone(),
            onchain: BlockExecutorConfigFromOnchain::new_no_block_limit(),
        };
        let output = AptosVMBlockExecutorWrapper::execute_block::<
            _,
            NoOpTransactionCommitHook<VMStatus>,
            _,
        >(
            &txn_provider,
            self.harness.executor.get_state_view(),
            &self.manager,
            config,
            Self::slice_metadata(self.next_block),
            None,
        )
        .unwrap();
        self.next_block += 1;

        // Outputs may also include the block epilogue.
        let outputs = output.into_transaction_outputs_forced();
        for output in &outputs {
            self.harness.executor.apply_write_set(output.write_set());
        }
        outputs.into_iter().next().unwrap()
    }

    fn publish(&mut self, name: &str, bytes: Vec<u8>) -> TransactionStatus {
        let metadata = PackageMetadata {
            name: name.to_string(),
            upgrade_policy: UpgradePolicy::compat(),
            upgrade_number: 0,
            source_digest: String::new(),
            manifest: vec![],
            modules: vec![ModuleMetadata {
                name: name.to_string(),
                source: vec![],
                source_map: vec![],
                extension: None,
            }],
            deps: vec![],
            extension: None,
        };
        let txn = self.harness.create_transaction_payload(
            &self.sender,
            aptos_stdlib::code_publish_package_txn(bcs::to_bytes(&metadata).unwrap(), vec![bytes]),
        );
        self.execute(txn).status().clone()
    }

    fn call_noop_framework(&mut self) -> TransactionStatus {
        let addr = *self.sender.address();
        let txn = self.harness.create_entry_function(
            &self.sender,
            "0x1::aptos_account::transfer".parse().unwrap(),
            vec![],
            vec![bcs::to_bytes(&addr).unwrap(), bcs::to_bytes(&1u64).unwrap()],
        );
        self.execute(txn).status().clone()
    }

    fn call_noop(&mut self, name: &str) -> TransactionStatus {
        let txn = self.harness.create_entry_function(
            &self.sender,
            format!("{ADDR}::{name}::noop").parse().unwrap(),
            vec![],
            vec![],
        );
        self.execute(txn).status().clone()
    }

    /// Returns the size of the global module cache, as accounted by the cache.
    ///
    /// Consumes a block height: holding the manager records the slice it was presented, so a
    /// later execution reusing the same height would look non-consecutive and flush the cache.
    fn module_cache_size_in_bytes(&mut self) -> usize {
        let guard = self
            .manager
            .try_lock(
                self.harness.executor.get_state_view(),
                Self::slice_metadata(self.next_block),
            )
            .expect("module cache manager must not be held elsewhere");
        self.next_block += 1;
        guard.module_cache().size_in_bytes()
    }
}

fn success() -> TransactionStatus {
    TransactionStatus::Keep(ExecutionStatus::Success)
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

/// Publishes and loads a module, and returns the heap it retains and its accounted size in the
/// global module cache.
fn publish_and_load(env: &mut Env, name: &str, bytes: Vec<u8>) -> (usize, usize) {
    // Load the framework into the global module cache first.
    assert_eq!(env.call_noop_framework(), success());
    let heap_before = live_heap_bytes();
    let cache_before = env.module_cache_size_in_bytes();

    let num_bytes = bytes.len();
    assert_eq!(env.publish(name, bytes), success());
    assert_eq!(env.call_noop(name), success());

    let heap_retained = live_heap_bytes().saturating_sub(heap_before);
    let cache_increase = env
        .module_cache_size_in_bytes()
        .checked_sub(cache_before)
        .expect("the cache must not shrink while a module is added to it");
    println!(
        "{name}: {num_bytes} bytes, retained heap {heap_retained} bytes ({:.1}x), accounted in \
         cache {cache_increase} bytes ({:.1}x)",
        heap_retained as f64 / num_bytes as f64,
        cache_increase as f64 / num_bytes as f64,
    );
    (heap_retained, cache_increase)
}

/// Checks that the cache accounts at least about as much memory as the module retains, so that
/// bounding the accounted size bounds memory. The retained heap also includes the module bytes
/// and package metadata in the in-memory state of the harness, hence the slack.
///
/// The lower bound is deliberately stated against the module's serialized size rather than the
/// accounted size: it must stay independent of how conservative the estimate is, and its job is
/// to reject a measurement lost to a concurrent test, which `saturating_sub` reports as zero.
fn assert_accounted(num_bytes: usize, heap_retained: usize, cache_increase: usize) {
    assert!(
        heap_retained <= 2 * cache_increase,
        "retained {heap_retained} bytes, accounted {cache_increase} bytes"
    );
    assert!(
        heap_retained >= 10 * num_bytes,
        "a {num_bytes} byte module retaining {heap_retained} bytes is implausibly low; these \
         tests measure a process-global counter and must not run concurrently"
    );
}

/// Many variant field instantiations of large signatures, none of which are referenced from code.
/// Without metering the tables, the module uses about 10% of its complexity budget.
fn unmetered_shape() -> Shape {
    Shape {
        ty_arg_tokens: [
            SignatureToken::U8,
            SignatureToken::U16,
            SignatureToken::U32,
            SignatureToken::U64,
        ]
        .into_iter()
        .map(function_token)
        .collect(),
        num_variant_field_handles: 2_500,
        padding_in_bytes: 0,
    }
}

#[test]
fn unmetered_variant_instantiation_tables_are_rejected() {
    let _guard = measurement_guard();
    let (module, bytes) = build_module("m", &unmetered_shape());

    let budget = complexity_budget(&bytes);
    let used = check_module_complexity(&module, budget, false).unwrap();
    assert!(used < budget / 5, "used {used} of {budget}");
    assert_eq!(
        check_module_complexity(&module, budget, true)
            .unwrap_err()
            .major_status(),
        StatusCode::PROGRAM_TOO_COMPLEX
    );

    let mut harness = MoveHarness::new();
    harness.set_timed_feature(TimedFeatureFlag::MeterVariantInstantiationTables, true);
    let mut env = Env::new(harness);
    assert_eq!(
        env.publish("m", bytes),
        TransactionStatus::Keep(ExecutionStatus::MiscellaneousError(Some(
            StatusCode::PROGRAM_TOO_COMPLEX
        )))
    );
}

/// Modules published before the tables were metered stay loadable, and the cache accounts for the
/// memory they retain.
#[test]
fn unmetered_modules_published_before_metering_are_accounted() {
    let _guard = measurement_guard();
    let (_, bytes) = build_module("m", &unmetered_shape());

    let mut harness = MoveHarness::new_testnet();
    harness.set_timed_feature(TimedFeatureFlag::MeterVariantInstantiationTables, false);
    let mut env = Env::new(harness);
    let num_bytes = bytes.len();
    let (heap_retained, cache_increase) = publish_and_load(&mut env, "m", bytes);
    assert_accounted(num_bytes, heap_retained, cache_increase);
}

/// A signature referenced by many entries: copying it per entry would retain far more memory than
/// the module bytes. A constant pads the module so that it passes the complexity check.
#[test]
fn metered_modules_are_accounted() {
    let _guard = measurement_guard();
    let mut shape = Shape {
        ty_arg_tokens: vec![SignatureToken::U64],
        num_variant_field_handles: 3_000,
        padding_in_bytes: 0,
    };
    let (module, bytes) = build_module("m", &shape);
    let required = check_module_complexity(&module, u64::MAX, true).unwrap();
    shape.padding_in_bytes = ((required / 20) as usize + 1024)
        .checked_sub(bytes.len())
        .expect("the unpadded module must fit inside the budget its own entries require");
    let (module, bytes) = build_module("m", &shape);
    assert_ok!(check_module_complexity(
        &module,
        complexity_budget(&bytes),
        true
    ));

    let mut harness = MoveHarness::new();
    harness.set_timed_feature(TimedFeatureFlag::MeterVariantInstantiationTables, true);
    let mut env = Env::new(harness);
    let num_bytes = bytes.len();
    let (heap_retained, cache_increase) = publish_and_load(&mut env, "m", bytes);
    assert_accounted(num_bytes, heap_retained, cache_increase);
}

/// Metering the tables leaves ample budget for framework modules.
#[test]
fn framework_modules_pass_complexity_check() {
    let _guard = measurement_guard();
    let mut max_ratio: f64 = 0.0;
    for bytes in aptos_cached_packages::head_release_bundle().code() {
        let module = CompiledModule::deserialize(bytes).unwrap();
        let budget = complexity_budget(bytes);
        let used = check_module_complexity(&module, budget, true).unwrap();
        max_ratio = max_ratio.max(used as f64 / budget as f64);
    }
    println!(
        "framework: at most {:.1}% of complexity budget used",
        max_ratio * 100.0
    );
    assert!(max_ratio < 0.5);
}

// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

use crate::{
    bench_workflows::BenchWorkflowKind,
    move_workloads::{FibonacciFunctionType, LoopType, PreBuiltPackagesImpl},
    token_workflow::TokenWorkflowKind,
    EntryPoints, MonotonicCounterType, OrderBookState,
};
use aptos_transaction_generator_lib::{TransactionType, WorkflowProgress};
use clap::{Parser, ValueEnum};
use serde::{Deserialize, Serialize};

/// Accounts a `benches-e2e` workload onboards. Matches the block size the perf
/// harness runs these at, so a block touches each account about once.
const BENCH_NUM_ACCOUNTS: usize = 500;

/// Effectively unbounded, so the mix stage never terminates inside a run and
/// every block after onboarding measures the mix.
const BENCH_NUM_TXNS: usize = 1_000_000;

/// Markets the native position and order workloads spread over.
const NATIVE_NUM_MARKETS: u64 = 10;

/// Single-order slots per account per market in the native order workloads.
const NATIVE_ORDER_SLOTS: u64 = 4;

fn native_order_place() -> EntryPoints {
    EntryPoints::NativeOrderPlace {
        num_markets: NATIVE_NUM_MARKETS,
        num_slots: NATIVE_ORDER_SLOTS,
    }
}

fn native_order_cancel() -> EntryPoints {
    EntryPoints::NativeOrderCancel {
        num_markets: NATIVE_NUM_MARKETS,
        num_slots: NATIVE_ORDER_SLOTS,
    }
}

/// Utility class for specifying transaction type with predefined configurations through CLI
#[derive(Debug, Copy, Clone, ValueEnum, Default, Deserialize, Parser, Serialize)]
pub enum TransactionTypeArg {
    // custom
    #[default]
    CoinTransfer,
    AptFaTransfer,
    CoinTransferWithInvalid,
    NonConflictingCoinTransfer,
    OrderlessAptFaTransfer,
    AccountGeneration,
    AccountGenerationLargePool,
    Batch100Transfer,
    PublishPackage,
    RepublishAndCall,
    // Simple EntryPoints
    NoOp,
    NoOpOrderless,
    NoOpFeePayer,
    NoOp2Signers,
    NoOp5Signers,
    AccountResource32B,
    AccountResource1KB,
    AccountResource10KB,
    ModifyGlobalResource,
    Loop100k,
    Loop10kArithmetic,
    Loop1kBcs1k,
    ModifyGlobalResourceAggV2,
    ModifyGlobalFlagAggV2,
    ModifyGlobalBoundedAggV2,
    ModifyGlobalMilestoneAggV2,
    // Complex EntryPoints
    CreateObjects10,
    CreateObjects10WithPayload10k,
    CreateObjectsConflict10WithPayload10k,
    CreateObjects100,
    CreateObjects100WithPayload10k,
    CreateObjectsConflict100WithPayload10k,
    VectorTrimAppendLen3000Size1,
    VectorRemoveInsertLen3000Size1,
    ResourceGroupsGlobalWriteTag1KB,
    ResourceGroupsGlobalWriteAndReadTag1KB,
    ResourceGroupsSenderWriteTag1KB,
    ResourceGroupsSenderMultiChange1KB,
    TokenV1NFTMintAndStoreSequential,
    TokenV1NFTMintAndTransferSequential,
    TokenV1NFTMintAndStoreParallel,
    TokenV1NFTMintAndTransferParallel,
    TokenV1FTMintAndStore,
    TokenV1FTMintAndTransfer,
    // register if not registered already
    CoinInitAndMint,
    FungibleAssetMint,
    TokenV2AmbassadorMint,
    TokenV2AmbassadorMintAndBurn1M,
    LiquidityPoolSwap,
    LiquidityPoolSwapStable,
    VectorPictureCreate30k,
    VectorPicture30k,
    VectorPictureRead30k,
    VectorPictureCreate40,
    VectorPicture40,
    VectorPictureRead40,
    SmartTablePicture30KWith200Change,
    SmartTablePicture1MWith256Change,
    SmartTablePicture1BWith256Change,
    SmartTablePicture1MWith1KChangeExceedsLimit,
    DeserializeU256,
    SimpleScript,
    /// Basic market where sell and buy prices are in distinct ranges,
    /// and there are no matches.
    OrderBookNoMatches1Market,
    OrderBookNoMatches50Markets,
    /// Basic market where sell and buy prices are in distinct ranges,
    /// and there are no matches.
    /// Basic market, 25% of orders are in the "overlap" interval.
    /// Half of the orders are buys, half sells, and both have same size ranges.
    OrderBookBalancedMatches25Pct1Market,
    OrderBookBalancedMatches25Pct50Markets,
    /// Basic market, 80% of orders are in the "overlap" interval.
    /// Half of the orders are buys, half sells, and both have same size ranges.
    OrderBookBalancedMatches80Pct1Market,
    OrderBookBalancedMatches80Pct50Markets,
    /// Basic market, 80% of orders are in the "overlap" interval.
    /// Sells are 99 times smaller, but are 99 times more frequent than buys.
    /// That means we will match rarely, but single match will be creating ~100 positions
    OrderBookBalancedSizeSkewed80Pct1Market,
    OrderBookBalancedSizeSkewed80Pct50Markets,
    // Monotonic counter throughput tests
    MonotonicCounterSingle,
    MonotonicCounterMultiple10,
    MonotonicCounterMultiple100,
    MonotonicCounterMultiple1000,

    // Fibonacci tests
    FibonacciRecursive20,
    FibonacciTailRecursive20,
    FibonacciIterative20,

    // Encrypted variants
    EncryptedCoinTransfer,
    EncryptedAptFaTransfer,

    // Application workloads from `third_party/move/mono-move/testsuite/benches-e2e`.
    // Each runs a three-stage workflow: account creation, onboarding, then a
    // weighted mix of entry points that loops for the rest of the run.
    ClobAvl,
    LendingMarket,
    ClmmSwap,
    Stableswap,
    BridgeRelay,
    AirdropFanout,
    OracleBatch,
    CdpLiquidation,
    DexAggregator,
    NftMintMarket,
    // native position
    NativePositionSet,
    NativePositionDelete,
    NativePositionChurn,
    // native order
    NativeOrderPlace,
    NativeOrderChurn,
    NativeBulkOrderChurn,
    /// Position churn and single-order churn in one mix, for position
    /// throughput under order load.
    NativePositionAndOrderChurn,
}

impl TransactionTypeArg {
    pub fn materialize_default(&self) -> TransactionType {
        self.materialize(1, false, WorkflowProgress::when_done_default())
    }

    pub fn materialize(
        &self,
        module_working_set_size: usize,
        sender_use_account_pool: bool,
        workflow_progress_type: WorkflowProgress,
    ) -> TransactionType {
        let call_custom_module = |entry_point: EntryPoints| -> TransactionType {
            TransactionType::CallCustomModules {
                entry_point: Box::new(entry_point),
                num_modules: module_working_set_size,
                use_account_pool: sender_use_account_pool,
            }
        };

        match &self {
            TransactionTypeArg::NativePositionSet => {
                call_custom_module(EntryPoints::NativePositionSet {
                    num_markets: NATIVE_NUM_MARKETS,
                })
            },
            TransactionTypeArg::NativePositionDelete => {
                call_custom_module(EntryPoints::NativePositionDelete {
                    num_markets: NATIVE_NUM_MARKETS,
                })
            },
            TransactionTypeArg::NativePositionChurn => TransactionType::CallCustomModulesMix {
                entry_points: vec![
                    (
                        Box::new(EntryPoints::NativePositionSet {
                            num_markets: NATIVE_NUM_MARKETS,
                        }),
                        3,
                    ),
                    (
                        Box::new(EntryPoints::NativePositionDelete {
                            num_markets: NATIVE_NUM_MARKETS,
                        }),
                        1,
                    ),
                ],
                num_modules: module_working_set_size,
                use_account_pool: sender_use_account_pool,
            },
            TransactionTypeArg::NativeOrderPlace => call_custom_module(native_order_place()),
            TransactionTypeArg::NativeOrderChurn => TransactionType::CallCustomModulesMix {
                entry_points: vec![
                    (Box::new(native_order_place()), 3),
                    (Box::new(native_order_cancel()), 1),
                ],
                num_modules: module_working_set_size,
                use_account_pool: sender_use_account_pool,
            },
            TransactionTypeArg::NativeBulkOrderChurn => TransactionType::CallCustomModulesMix {
                entry_points: vec![
                    (
                        Box::new(EntryPoints::NativeBulkOrderPlace {
                            num_markets: NATIVE_NUM_MARKETS,
                            levels: 5,
                        }),
                        3,
                    ),
                    (
                        Box::new(EntryPoints::NativeBulkOrderCancel {
                            num_markets: NATIVE_NUM_MARKETS,
                        }),
                        1,
                    ),
                ],
                num_modules: module_working_set_size,
                use_account_pool: sender_use_account_pool,
            },
            TransactionTypeArg::NativePositionAndOrderChurn => {
                TransactionType::CallCustomModulesMix {
                    entry_points: vec![
                        (
                            Box::new(EntryPoints::NativePositionSet {
                                num_markets: NATIVE_NUM_MARKETS,
                            }),
                            3,
                        ),
                        (
                            Box::new(EntryPoints::NativePositionDelete {
                                num_markets: NATIVE_NUM_MARKETS,
                            }),
                            1,
                        ),
                        (Box::new(native_order_place()), 3),
                        (Box::new(native_order_cancel()), 1),
                    ],
                    num_modules: module_working_set_size,
                    use_account_pool: sender_use_account_pool,
                }
            },
            TransactionTypeArg::CoinTransfer => TransactionType::CoinTransfer {
                invalid_transaction_ratio: 0,
                sender_use_account_pool,
                non_conflicting: false,
                use_fa_transfer: false,
                use_txn_payload_v2_format: false,
                use_orderless_transactions: false,
            },
            TransactionTypeArg::AptFaTransfer => TransactionType::CoinTransfer {
                invalid_transaction_ratio: 0,
                sender_use_account_pool,
                non_conflicting: false,
                use_fa_transfer: true,
                use_txn_payload_v2_format: false,
                use_orderless_transactions: false,
            },
            TransactionTypeArg::NonConflictingCoinTransfer => TransactionType::CoinTransfer {
                invalid_transaction_ratio: 0,
                sender_use_account_pool,
                non_conflicting: true,
                use_fa_transfer: false,
                use_txn_payload_v2_format: false,
                use_orderless_transactions: false,
            },
            TransactionTypeArg::CoinTransferWithInvalid => TransactionType::CoinTransfer {
                invalid_transaction_ratio: 10,
                sender_use_account_pool,
                non_conflicting: false,
                use_fa_transfer: false,
                use_txn_payload_v2_format: false,
                use_orderless_transactions: false,
            },
            TransactionTypeArg::OrderlessAptFaTransfer => TransactionType::CoinTransfer {
                invalid_transaction_ratio: 0,
                sender_use_account_pool,
                non_conflicting: false,
                use_fa_transfer: true,
                use_txn_payload_v2_format: true,
                use_orderless_transactions: true,
            },
            TransactionTypeArg::AccountGeneration => TransactionType::AccountGeneration {
                add_created_accounts_to_pool: true,
                max_account_working_set: 1_000_000,
                creation_balance: 0,
            },
            TransactionTypeArg::AccountGenerationLargePool => TransactionType::AccountGeneration {
                add_created_accounts_to_pool: true,
                max_account_working_set: 50_000_000,
                creation_balance: 200_000_000,
            },
            TransactionTypeArg::PublishPackage => TransactionType::PublishPackage {
                use_account_pool: sender_use_account_pool,
                pre_built: &PreBuiltPackagesImpl,
                package_name: "simple".to_string(),
            },
            TransactionTypeArg::Batch100Transfer => {
                TransactionType::BatchTransfer { batch_size: 100 }
            },
            TransactionTypeArg::AccountResource32B => {
                call_custom_module(EntryPoints::BytesMakeOrChange {
                    data_length: Some(32),
                })
            },
            TransactionTypeArg::AccountResource1KB => {
                call_custom_module(EntryPoints::BytesMakeOrChange {
                    data_length: Some(1024),
                })
            },
            TransactionTypeArg::AccountResource10KB => {
                call_custom_module(EntryPoints::BytesMakeOrChange {
                    data_length: Some(10 * 1024),
                })
            },
            TransactionTypeArg::ModifyGlobalResource => call_custom_module(EntryPoints::IncGlobal),
            TransactionTypeArg::ModifyGlobalResourceAggV2 => {
                call_custom_module(EntryPoints::IncGlobalAggV2)
            },
            TransactionTypeArg::ModifyGlobalFlagAggV2 => call_custom_module(
                // 100 is max, so equivalent to flag
                EntryPoints::ModifyGlobalBoundedAggV2 { step: 100 },
            ),
            TransactionTypeArg::ModifyGlobalBoundedAggV2 => {
                call_custom_module(EntryPoints::ModifyGlobalBoundedAggV2 { step: 10 })
            },
            TransactionTypeArg::ModifyGlobalMilestoneAggV2 => {
                call_custom_module(EntryPoints::IncGlobalMilestoneAggV2 {
                    milestone_every: 1000,
                })
            },
            TransactionTypeArg::RepublishAndCall => TransactionType::CallCustomModulesMix {
                entry_points: vec![
                    (Box::new(EntryPoints::Nop), 1),
                    (Box::new(EntryPoints::Republish), 1),
                ],
                num_modules: module_working_set_size,
                use_account_pool: sender_use_account_pool,
            },
            TransactionTypeArg::NoOp => call_custom_module(EntryPoints::Nop),
            TransactionTypeArg::NoOpOrderless => call_custom_module(EntryPoints::NopOrderless),
            TransactionTypeArg::NoOpFeePayer => call_custom_module(EntryPoints::NopFeePayer),
            TransactionTypeArg::NoOp2Signers => call_custom_module(EntryPoints::Nop),
            TransactionTypeArg::NoOp5Signers => call_custom_module(EntryPoints::Nop),
            TransactionTypeArg::Loop100k => call_custom_module(EntryPoints::Loop {
                loop_count: Some(100000),
                loop_type: LoopType::NoOp,
            }),
            TransactionTypeArg::Loop10kArithmetic => call_custom_module(EntryPoints::Loop {
                loop_count: Some(10000),
                loop_type: LoopType::Arithmetic,
            }),
            TransactionTypeArg::Loop1kBcs1k => call_custom_module(EntryPoints::Loop {
                loop_count: Some(1000),
                loop_type: LoopType::BcsToBytes { len: 1024 },
            }),
            TransactionTypeArg::CreateObjects10 => call_custom_module(EntryPoints::CreateObjects {
                num_objects: 10,
                object_payload_size: 0,
            }),
            TransactionTypeArg::CreateObjects10WithPayload10k => {
                call_custom_module(EntryPoints::CreateObjects {
                    num_objects: 10,
                    object_payload_size: 10 * 1024,
                })
            },
            TransactionTypeArg::CreateObjectsConflict10WithPayload10k => {
                call_custom_module(EntryPoints::CreateObjectsConflict {
                    num_objects: 10,
                    object_payload_size: 10 * 1024,
                })
            },
            TransactionTypeArg::CreateObjects100 => {
                call_custom_module(EntryPoints::CreateObjects {
                    num_objects: 100,
                    object_payload_size: 0,
                })
            },
            TransactionTypeArg::CreateObjects100WithPayload10k => {
                call_custom_module(EntryPoints::CreateObjects {
                    num_objects: 100,
                    object_payload_size: 10 * 1024,
                })
            },
            TransactionTypeArg::CreateObjectsConflict100WithPayload10k => {
                call_custom_module(EntryPoints::CreateObjectsConflict {
                    num_objects: 100,
                    object_payload_size: 10 * 1024,
                })
            },
            TransactionTypeArg::VectorTrimAppendLen3000Size1 => {
                call_custom_module(EntryPoints::VectorTrimAppend {
                    vec_len: 3000,
                    element_len: 1,
                    index: 100,
                    repeats: 1000,
                })
            },
            TransactionTypeArg::VectorRemoveInsertLen3000Size1 => {
                call_custom_module(EntryPoints::VectorRemoveInsert {
                    vec_len: 3000,
                    element_len: 1,
                    index: 100,
                    repeats: 1000,
                })
            },
            TransactionTypeArg::ResourceGroupsGlobalWriteTag1KB => {
                call_custom_module(EntryPoints::ResourceGroupsGlobalWriteTag {
                    string_length: 1024,
                })
            },
            TransactionTypeArg::ResourceGroupsGlobalWriteAndReadTag1KB => {
                call_custom_module(EntryPoints::ResourceGroupsGlobalWriteAndReadTag {
                    string_length: 1024,
                })
            },
            TransactionTypeArg::ResourceGroupsSenderWriteTag1KB => {
                call_custom_module(EntryPoints::ResourceGroupsSenderWriteTag {
                    string_length: 1024,
                })
            },
            TransactionTypeArg::ResourceGroupsSenderMultiChange1KB => {
                call_custom_module(EntryPoints::ResourceGroupsSenderMultiChange {
                    string_length: 1024,
                })
            },
            TransactionTypeArg::TokenV1NFTMintAndStoreSequential => {
                call_custom_module(EntryPoints::TokenV1MintAndStoreNFTSequential)
            },
            TransactionTypeArg::TokenV1NFTMintAndTransferSequential => {
                call_custom_module(EntryPoints::TokenV1MintAndTransferNFTSequential)
            },
            TransactionTypeArg::TokenV1NFTMintAndStoreParallel => {
                call_custom_module(EntryPoints::TokenV1MintAndStoreNFTParallel)
            },
            TransactionTypeArg::TokenV1NFTMintAndTransferParallel => {
                call_custom_module(EntryPoints::TokenV1MintAndTransferNFTParallel)
            },
            TransactionTypeArg::TokenV1FTMintAndStore => {
                call_custom_module(EntryPoints::TokenV1MintAndStoreFT)
            },
            TransactionTypeArg::TokenV1FTMintAndTransfer => {
                call_custom_module(EntryPoints::TokenV1MintAndTransferFT)
            },
            TransactionTypeArg::CoinInitAndMint => call_custom_module(EntryPoints::CoinInitAndMint),
            TransactionTypeArg::FungibleAssetMint => {
                call_custom_module(EntryPoints::FungibleAssetMint)
            },
            TransactionTypeArg::TokenV2AmbassadorMint => {
                call_custom_module(EntryPoints::TokenV2AmbassadorMint { numbered: true })
            },
            TransactionTypeArg::TokenV2AmbassadorMintAndBurn1M => TransactionType::Workflow {
                workflow_kind: Box::new(TokenWorkflowKind::CreateMintBurn {
                    count: 10000,
                    creation_balance: 200000,
                }),
                num_modules: 1,
                progress_type: workflow_progress_type,
            },
            TransactionTypeArg::LiquidityPoolSwap => {
                call_custom_module(EntryPoints::LiquidityPoolSwap { is_stable: false })
            },
            TransactionTypeArg::LiquidityPoolSwapStable => {
                call_custom_module(EntryPoints::LiquidityPoolSwap { is_stable: true })
            },
            TransactionTypeArg::VectorPictureCreate30k => {
                call_custom_module(EntryPoints::InitializeVectorPicture { length: 30 * 1024 })
            },
            TransactionTypeArg::VectorPicture30k => {
                call_custom_module(EntryPoints::VectorPicture { length: 30 * 1024 })
            },
            TransactionTypeArg::VectorPictureRead30k => {
                call_custom_module(EntryPoints::VectorPictureRead { length: 30 * 1024 })
            },
            TransactionTypeArg::VectorPictureCreate40 => {
                call_custom_module(EntryPoints::InitializeVectorPicture { length: 40 })
            },
            TransactionTypeArg::VectorPicture40 => {
                call_custom_module(EntryPoints::VectorPicture { length: 40 })
            },
            TransactionTypeArg::VectorPictureRead40 => {
                call_custom_module(EntryPoints::VectorPictureRead { length: 40 })
            },
            TransactionTypeArg::SmartTablePicture30KWith200Change => {
                call_custom_module(EntryPoints::SmartTablePicture {
                    length: 30 * 1024,
                    num_points_per_txn: 200,
                })
            },
            TransactionTypeArg::SmartTablePicture1MWith256Change => {
                call_custom_module(EntryPoints::SmartTablePicture {
                    length: 1024 * 1024,
                    num_points_per_txn: 256,
                })
            },
            TransactionTypeArg::SmartTablePicture1BWith256Change => {
                call_custom_module(EntryPoints::SmartTablePicture {
                    length: 1024 * 1024 * 1024,
                    num_points_per_txn: 256,
                })
            },
            TransactionTypeArg::SmartTablePicture1MWith1KChangeExceedsLimit => {
                call_custom_module(EntryPoints::SmartTablePicture {
                    length: 1024 * 1024,
                    num_points_per_txn: 1024,
                })
            },
            TransactionTypeArg::DeserializeU256 => call_custom_module(EntryPoints::DeserializeU256),
            TransactionTypeArg::SimpleScript => call_custom_module(EntryPoints::SimpleScript),
            TransactionTypeArg::OrderBookNoMatches1Market
            | TransactionTypeArg::OrderBookNoMatches50Markets => {
                call_custom_module(EntryPoints::OrderBook {
                    state: OrderBookState::new(),
                    num_markets: if let TransactionTypeArg::OrderBookNoMatches50Markets = self {
                        50
                    } else {
                        1
                    },
                    overlap_ratio: 0.0,
                    buy_frequency: 0.5,
                    max_sell_size: 1,
                    max_buy_size: 1,
                })
            },
            TransactionTypeArg::OrderBookBalancedMatches25Pct1Market
            | TransactionTypeArg::OrderBookBalancedMatches25Pct50Markets => {
                call_custom_module(EntryPoints::OrderBook {
                    state: OrderBookState::new(),
                    num_markets: if let TransactionTypeArg::OrderBookBalancedMatches25Pct50Markets =
                        self
                    {
                        50
                    } else {
                        1
                    },
                    overlap_ratio: 0.25,
                    buy_frequency: 0.5,
                    max_sell_size: 1,
                    max_buy_size: 1,
                })
            },
            TransactionTypeArg::OrderBookBalancedMatches80Pct1Market
            | TransactionTypeArg::OrderBookBalancedMatches80Pct50Markets => {
                call_custom_module(EntryPoints::OrderBook {
                    state: OrderBookState::new(),
                    num_markets: if let TransactionTypeArg::OrderBookBalancedMatches80Pct50Markets =
                        self
                    {
                        50
                    } else {
                        1
                    },
                    overlap_ratio: 0.8,
                    buy_frequency: 0.5,
                    max_sell_size: 1,
                    max_buy_size: 1,
                })
            },
            TransactionTypeArg::OrderBookBalancedSizeSkewed80Pct1Market
            | TransactionTypeArg::OrderBookBalancedSizeSkewed80Pct50Markets => {
                call_custom_module(EntryPoints::OrderBook {
                    state: OrderBookState::new(),
                    num_markets:
                        if let TransactionTypeArg::OrderBookBalancedSizeSkewed80Pct50Markets = self
                        {
                            50
                        } else {
                            1
                        },
                    overlap_ratio: 0.8,
                    buy_frequency: 0.01,
                    max_sell_size: 50,
                    max_buy_size: 950,
                })
            },
            TransactionTypeArg::MonotonicCounterSingle => {
                call_custom_module(EntryPoints::MonotonicCounter {
                    counter_type: MonotonicCounterType::Single,
                })
            },
            TransactionTypeArg::MonotonicCounterMultiple10 => {
                call_custom_module(EntryPoints::MonotonicCounter {
                    counter_type: MonotonicCounterType::Multiple { count: 10 },
                })
            },
            TransactionTypeArg::MonotonicCounterMultiple100 => {
                call_custom_module(EntryPoints::MonotonicCounter {
                    counter_type: MonotonicCounterType::Multiple { count: 100 },
                })
            },
            TransactionTypeArg::MonotonicCounterMultiple1000 => {
                call_custom_module(EntryPoints::MonotonicCounter {
                    counter_type: MonotonicCounterType::Multiple { count: 1000 },
                })
            },
            TransactionTypeArg::FibonacciRecursive20 => {
                call_custom_module(EntryPoints::Fibonacci {
                    n: 20,
                    function_type: FibonacciFunctionType::Recursive,
                })
            },
            TransactionTypeArg::FibonacciTailRecursive20 => {
                call_custom_module(EntryPoints::Fibonacci {
                    n: 20,
                    function_type: FibonacciFunctionType::TailRecursive,
                })
            },
            TransactionTypeArg::FibonacciIterative20 => {
                call_custom_module(EntryPoints::Fibonacci {
                    n: 20,
                    function_type: FibonacciFunctionType::Iterative,
                })
            },
            TransactionTypeArg::EncryptedCoinTransfer => TransactionType::Encrypted {
                inner: Box::new(TransactionTypeArg::CoinTransfer.materialize(
                    module_working_set_size,
                    sender_use_account_pool,
                    workflow_progress_type,
                )),
            },
            TransactionTypeArg::EncryptedAptFaTransfer => TransactionType::Encrypted {
                inner: Box::new(TransactionTypeArg::AptFaTransfer.materialize(
                    module_working_set_size,
                    sender_use_account_pool,
                    workflow_progress_type,
                )),
            },

            TransactionTypeArg::ClobAvl => TransactionType::Workflow {
                workflow_kind: Box::new(BenchWorkflowKind::ClobAvl {
                    num_accounts: BENCH_NUM_ACCOUNTS,
                    seed_orders_per_side: 512,
                    index_limit: 64,
                    num_txns: BENCH_NUM_TXNS,
                }),
                num_modules: 1,
                progress_type: workflow_progress_type,
            },
            TransactionTypeArg::LendingMarket => TransactionType::Workflow {
                workflow_kind: Box::new(BenchWorkflowKind::LendingMarket {
                    num_accounts: BENCH_NUM_ACCOUNTS,
                    num_reserves: 8,
                    collaterals_per_account: 3,
                    num_txns: BENCH_NUM_TXNS,
                }),
                num_modules: 1,
                progress_type: workflow_progress_type,
            },
            TransactionTypeArg::ClmmSwap => TransactionType::Workflow {
                workflow_kind: Box::new(BenchWorkflowKind::ClmmSwap {
                    num_accounts: BENCH_NUM_ACCOUNTS,
                    seed_positions: 64,
                    swap_size: 60000000000000,
                    tick_density: 20,
                    num_txns: BENCH_NUM_TXNS,
                }),
                num_modules: 1,
                progress_type: workflow_progress_type,
            },
            TransactionTypeArg::Stableswap => TransactionType::Workflow {
                workflow_kind: Box::new(BenchWorkflowKind::Stableswap {
                    num_accounts: BENCH_NUM_ACCOUNTS,
                    amp_2coin: 200,
                    amp_3coin: 600,
                    fee_bps: 4,
                    imbalance_bp: 2000,
                    swap_size: 1000,
                    math_only_pools: 8,
                    ramp_duration_secs: 86400,
                    num_txns: BENCH_NUM_TXNS,
                }),
                num_modules: 1,
                progress_type: workflow_progress_type,
            },
            TransactionTypeArg::BridgeRelay => TransactionType::Workflow {
                workflow_kind: Box::new(BenchWorkflowKind::BridgeRelay {
                    num_accounts: BENCH_NUM_ACCOUNTS,
                    num_channels: 512,
                    msgs_per_txn: 8,
                    payload_len: 256,
                    verifiers_per_msg: 2,
                    read_depth: 8,
                    num_txns: BENCH_NUM_TXNS,
                }),
                num_modules: 1,
                progress_type: workflow_progress_type,
            },
            // A ring of 4096 per shard holds the claims table at 32768
            // evictable slots across the eight shards, which the fresh branch
            // fills inside the first percent of the run and then stays on.
            TransactionTypeArg::AirdropFanout => TransactionType::Workflow {
                workflow_kind: Box::new(BenchWorkflowKind::AirdropFanout {
                    num_accounts: BENCH_NUM_ACCOUNTS,
                    n_shards: 8,
                    recipients_per_txn: 100,
                    warm_recipients: 256,
                    payload_len: 32,
                    write_every: 4,
                    fresh_ratio: 75,
                    ring_cap: 4096,
                    num_txns: BENCH_NUM_TXNS,
                }),
                num_modules: 1,
                progress_type: workflow_progress_type,
            },
            // 8192 feeds over 16 per window gives 512 windows, one per
            // benchmark account, so no two accounts write the same feed.
            TransactionTypeArg::OracleBatch => TransactionType::Workflow {
                workflow_kind: Box::new(BenchWorkflowKind::OracleBatch {
                    num_accounts: BENCH_NUM_ACCOUNTS,
                    num_feeds: 8192,
                    feeds_per_txn: 16,
                    num_signers: 8,
                    quorum_k: 3,
                    decode_depth: 4,
                    num_txns: BENCH_NUM_TXNS,
                }),
                num_modules: 1,
                progress_type: workflow_progress_type,
            },
            TransactionTypeArg::CdpLiquidation => TransactionType::Workflow {
                workflow_kind: Box::new(BenchWorkflowKind::CdpLiquidation {
                    num_accounts: BENCH_NUM_ACCOUNTS,
                    list_length: 2000,
                    walk_limit: 64,
                    liquidations_per_txn: 4,
                    hint_stride: 8,
                    mcr_bps: 11000,
                    price_step: 37,
                    auction_lots: 8,
                    num_txns: BENCH_NUM_TXNS,
                }),
                num_modules: 1,
                progress_type: workflow_progress_type,
            },
            TransactionTypeArg::DexAggregator => TransactionType::Workflow {
                workflow_kind: Box::new(BenchWorkflowKind::DexAggregator {
                    num_accounts: BENCH_NUM_ACCOUNTS,
                    pools_per_backend: 64,
                    amount_in: 100000000,
                    split_bps: 5000,
                    tick_crossings: 8,
                    book_depth: 8,
                    num_txns: BENCH_NUM_TXNS,
                }),
                num_modules: 1,
                progress_type: workflow_progress_type,
            },
            TransactionTypeArg::NftMintMarket => TransactionType::Workflow {
                workflow_kind: Box::new(BenchWorkflowKind::NftMintMarket {
                    num_accounts: BENCH_NUM_ACCOUNTS,
                    num_collections: 4,
                    tokens_per_collection: 512,
                    tokens_per_account: 4,
                    tokens_read_per_txn: 4,
                    price: 1_000_000,
                    commission_bps: 250,
                    royalty_bps: 500,
                    mint_batch: 2,
                    num_txns: BENCH_NUM_TXNS,
                }),
                num_modules: 1,
                progress_type: workflow_progress_type,
            },
        }
    }

    pub fn args_to_transaction_mix_per_phase(
        transaction_types: &[TransactionTypeArg],
        transaction_weights: &[usize],
        transaction_phases: &[usize],
        module_working_set_size: usize,
        sender_use_account_pool: bool,
        workflow_progress_type: WorkflowProgress,
    ) -> Vec<Vec<(TransactionType, usize)>> {
        let arg_transaction_types = transaction_types
            .iter()
            .map(|t| {
                t.materialize(
                    module_working_set_size,
                    sender_use_account_pool,
                    workflow_progress_type,
                )
            })
            .collect::<Vec<_>>();

        let arg_transaction_weights = if transaction_weights.is_empty() {
            vec![1; arg_transaction_types.len()]
        } else {
            assert_eq!(
                transaction_weights.len(),
                arg_transaction_types.len(),
                "Transaction types and weights need to be the same length"
            );
            transaction_weights.to_vec()
        };
        let arg_transaction_phases = if transaction_phases.is_empty() {
            vec![0; arg_transaction_types.len()]
        } else {
            assert_eq!(
                transaction_phases.len(),
                arg_transaction_types.len(),
                "Transaction types and phases need to be the same length"
            );
            transaction_phases.to_vec()
        };

        let mut transaction_mix_per_phase: Vec<Vec<(TransactionType, usize)>> = Vec::new();
        for (transaction_type, (weight, phase)) in arg_transaction_types.into_iter().zip(
            arg_transaction_weights
                .into_iter()
                .zip(arg_transaction_phases),
        ) {
            assert!(
                phase <= transaction_mix_per_phase.len(),
                "cannot skip phases ({})",
                transaction_mix_per_phase.len()
            );
            if phase == transaction_mix_per_phase.len() {
                transaction_mix_per_phase.push(Vec::new());
            }
            transaction_mix_per_phase
                .get_mut(phase)
                .unwrap()
                .push((transaction_type, weight));
        }

        transaction_mix_per_phase
    }
}

#[derive(Clone, Debug, Default, Deserialize, Parser, Serialize)]
pub struct EmitWorkloadArgs {
    #[clap(
        long,
        value_enum,
        default_value = "coin-transfer",
        num_args = 1..,
        ignore_case = true
    )]
    pub transaction_type: Vec<TransactionTypeArg>,

    /// Number of copies of the modules that will be published,
    /// under separate accounts, creating independent contracts,
    /// removing contention.
    /// For example for NFT minting, setting to 1 will be equivalent
    /// to minting from single collection,
    /// setting to 20 means minting from 20 collections in parallel.
    #[clap(long)]
    pub module_working_set_size: Option<usize>,

    /// Whether to use burner accounts for the sender.
    /// For example when transaction can only be done once per account.
    /// (pool needs to be populated by account-creation transactions)
    #[clap(long)]
    pub sender_use_account_pool: Option<bool>,

    #[clap(long, num_args = 0..)]
    pub transaction_weights: Vec<usize>,

    #[clap(long, num_args = 0..)]
    pub transaction_phases: Vec<usize>,
}

impl EmitWorkloadArgs {
    pub fn args_to_transaction_mix_per_phase(&self) -> Vec<Vec<(TransactionType, usize)>> {
        TransactionTypeArg::args_to_transaction_mix_per_phase(
            &self.transaction_type,
            &self.transaction_weights,
            &self.transaction_phases,
            self.module_working_set_size.unwrap_or(1),
            self.sender_use_account_pool.unwrap_or(false),
            WorkflowProgress::when_done_default(),
        )
    }
}

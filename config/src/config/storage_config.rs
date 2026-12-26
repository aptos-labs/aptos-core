// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

use crate::{
    config::{
        config_optimizer::ConfigOptimizer, config_sanitizer::ConfigSanitizer,
        node_config_loader::NodeType, Error, NodeConfig,
    },
    utils,
};
use anyhow::{bail, ensure, Result};
use aptos_logger::warn;
use aptos_types::chain_id::ChainId;
use arr_macro::arr;
use serde::{Deserialize, Serialize};
use serde_yaml::Value;
use std::{
    collections::HashMap,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    path::{Path, PathBuf},
    str::FromStr,
};

// Lru cache will consume about 2G RAM based on this default value.
pub const DEFAULT_MAX_NUM_NODES_PER_LRU_CACHE_SHARD: usize = 1 << 13;

pub const BUFFERED_STATE_TARGET_ITEMS: usize = 100_000;
pub const BUFFERED_STATE_TARGET_ITEMS_FOR_TEST: usize = 10;

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(default, deny_unknown_fields)]
struct DbPathConfig {
    ledger_db_path: Option<PathBuf>,
    state_kv_db_path: Option<ShardedDbPathConfig>,
    state_merkle_db_path: Option<ShardedDbPathConfig>,
    hot_state_kv_db_path: Option<ShardedDbPathConfig>,
    hot_state_merkle_db_path: Option<ShardedDbPathConfig>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
struct ShardedDbPathConfig {
    metadata_path: Option<PathBuf>,
    shard_paths: Vec<ShardPathConfig>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
struct ShardPathConfig {
    shards: String,
    path: PathBuf,
}

impl ShardedDbPathConfig {
    pub fn get_shard_paths(&self) -> Result<HashMap<u8, PathBuf>> {
        let mut result = HashMap::new();
        for shard_path in &self.shard_paths {
            let shard_ids = Self::parse(shard_path.shards.as_str())?;
            let path = &shard_path.path;
            ensure!(
                path.is_absolute(),
                "Path ({path:?}) is not an absolute path."
            );
            for shard_id in shard_ids {
                ensure!(
                    shard_id < 16,
                    "Shard id ({shard_id}) is out of range [0, 16)."
                );
                let exist = result.insert(shard_id, path.clone()).is_some();
                ensure!(
                    !exist,
                    "Duplicated shard id ({shard_id}) is not allowed in the config."
                );
            }
        }

        Ok(result)
    }

    fn parse(path: &str) -> Result<Vec<u8>> {
        let mut shard_ids = vec![];
        for p in path.split(',') {
            let num_or_range: Vec<&str> = p.split('-').collect();
            match num_or_range.len() {
                1 => {
                    let num = u8::from_str(num_or_range[0])?;
                    ensure!(num < 16);
                    shard_ids.push(num);
                },
                2 => {
                    let range_start = u8::from_str(num_or_range[0])?;
                    let range_end = u8::from_str(num_or_range[1])?;
                    ensure!(range_start <= range_end && range_end < 16);
                    for num in range_start..=range_end {
                        shard_ids.push(num);
                    }
                },
                _ => bail!("Invalid path: {path}."),
            }
        }

        Ok(shard_ids)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum RocksDBStatsLevel {
    ExceptHistogramOrTimers,
    ExceptTimers,
    ExceptDetailedTimers,
    ExceptTimeForMutex,
    All,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum IndexType {
    BinarySearch,
    HashSearch,
    TwoLevelIndexSearch,
}

/// Port selected RocksDB options for tuning underlying rocksdb instance of AptosDB.
/// see <https://github.com/facebook/rocksdb/blob/master/include/rocksdb/options.h>
/// for detailed explanations.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct RocksdbConfig {
    /// Maximum number of files open by RocksDB at one time
    pub max_open_files: i32,
    /// Maximum size of the RocksDB write ahead log (WAL)
    pub max_total_wal_size: u64,
    /// Maximum number of background jobs for Rocks DB
    pub max_background_jobs: i32,
    /// Block cache size for Rocks DB
    /// DEPRECATED: use `shared_block_cache_size` in `RocksdbConfigs` instead.
    pub block_cache_size: u64,
    /// Block size for Rocks DB
    pub block_size: u64,
    /// Index type used for tables.
    pub index_type: IndexType,
    /// Use partitioned filters.
    pub partition_filters: bool,
    /// Whether to cache index and filter blocks into block cache.
    pub cache_index_and_filter_blocks: bool,
    /// Whether to pin L0 filters and indexes in memory. Only makes sense if
    /// `cache_index_and_filter_blocks` is `true`.
    pub pin_l0_filter_and_index_blocks_in_cache: bool,
    /// The level of details for statistics. Higher level might cause more overhead. `None` means
    /// disabling everything.
    pub stats_level: Option<RocksDBStatsLevel>,
    /// If not zero, dump stats to LOG every this many seconds. `None` means using RocksDB's
    /// default.
    pub stats_dump_period_sec: Option<u32>,
    /// Enable bloom filters with given space per key.
    pub bloom_filter_bits: Option<f64>,
    /// If not `None`, use hybrid ribbon filter policy.
    pub bloom_before_level: Option<i32>,
}

impl RocksdbConfig {
    /// Default block size is 4KB,
    const DEFAULT_BLOCK_SIZE: u64 = 4 * (1 << 10);
}

impl Default for RocksdbConfig {
    fn default() -> Self {
        Self {
            // Allow db to close old sst files, saving memory.
            max_open_files: 5000,
            // Max size WAL can accumulate per DB before a flush is forced. Useful when column
            // families are updated at non-uniform frequencies.
            max_total_wal_size: 512 << 20,
            // This includes jobs for flush and compaction.
            max_background_jobs: 4,
            // Not used. Only kept for backward compatibility.
            block_cache_size: 0,
            block_size: Self::DEFAULT_BLOCK_SIZE,
            index_type: IndexType::TwoLevelIndexSearch,
            partition_filters: true,
            // Count index/filter blocks in block cache usage by default.
            cache_index_and_filter_blocks: true,
            // L0 index/filter blocks are usually small and used frequently.
            pin_l0_filter_and_index_blocks_in_cache: true,
            // Enable but use a less detailed option by default since there might be some overhead.
            stats_level: Some(RocksDBStatsLevel::ExceptHistogramOrTimers),
            // Use RocksDB's default if not specified.
            stats_dump_period_sec: None,
            bloom_filter_bits: None,
            bloom_before_level: None,
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct RocksdbConfigs {
    // TODO(grao): Add RocksdbConfig for individual ledger DBs when necessary.
    pub ledger_db_config: RocksdbConfig,
    pub state_merkle_db_config: RocksdbConfig,
    pub state_kv_db_config: RocksdbConfig,
    pub index_db_config: RocksdbConfig,
    #[serde(default = "default_to_true")]
    pub enable_storage_sharding: bool,
    /// Attach trading-native storage on open: the position, order and
    /// collateral KV and JMT DBs, and the resident position and order
    /// indexes. The on-chain `TRADING_NATIVE`, `NATIVE_POSITION`,
    /// `NATIVE_ORDERBOOK` and `NATIVE_COLLATERAL` features gate the writes
    /// themselves.
    #[serde(default)]
    pub enable_trading_native: bool,
    /// Write only the last write to each key within a block to the state KV DB. Binaries that
    /// read such rows with a plain seek return stale values in the middle of a block, so a node
    /// with this on must not roll back to one without exact reads by version.
    #[serde(default)]
    pub squash_state_kv_writes_per_block: bool,
    pub high_priority_background_threads: i32,
    pub low_priority_background_threads: i32,
    /// The size of the single block cache shared by all the DB instances in `AptosDB`.
    pub shared_block_cache_size: usize,
}

impl RocksdbConfigs {
    /// Default block cache size is 24GB.
    pub const DEFAULT_BLOCK_CACHE_SIZE: usize = 24 * (1 << 30);
}

fn default_to_true() -> bool {
    true
}

impl Default for RocksdbConfigs {
    fn default() -> Self {
        Self {
            ledger_db_config: RocksdbConfig::default(),
            state_merkle_db_config: RocksdbConfig {
                max_total_wal_size: 256 << 20,
                ..Default::default()
            },
            state_kv_db_config: RocksdbConfig {
                bloom_filter_bits: Some(10.0),
                bloom_before_level: Some(2),
                max_total_wal_size: 256 << 20,
                ..Default::default()
            },
            index_db_config: RocksdbConfig {
                max_open_files: 1000,
                ..Default::default()
            },
            enable_storage_sharding: true,
            enable_trading_native: false,
            squash_state_kv_writes_per_block: false,
            high_priority_background_threads: 4,
            low_priority_background_threads: 4,
            shared_block_cache_size: Self::DEFAULT_BLOCK_CACHE_SIZE,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct HotStateConfig {
    /// Max number of items in each shard. Zero keeps the hot state empty.
    pub max_items_per_shard: usize,
    /// Max sum of key and value sizes in each shard, counting each key as its 32-byte hash, which is
    /// all the hot state keeps. Values vary a lot in size, so capping the item count alone doesn't
    /// bound memory usage.
    pub max_bytes_per_shard: usize,
    /// Every now and then refresh `hot_since_version` for hot items to prevent them from being
    /// evicted.
    pub refresh_interval_versions: u64,
    /// Whether to delete persisted data on disk on restart. Used during development.
    pub delete_on_restart: bool,
    /// Executor benchmark only, until all readers can serve values from hot state.
    #[serde(skip)]
    pub defer_cold_writes_to_eviction: bool,
}

impl Default for HotStateConfig {
    fn default() -> Self {
        Self {
            max_items_per_shard: 250_000,
            max_bytes_per_shard: 512 << 20,
            refresh_interval_versions: 100_000,
            delete_on_restart: true,
            defer_cold_writes_to_eviction: false,
        }
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct StorageConfig {
    pub backup_service_address: SocketAddr,
    pub backup_service_runtime_threads: Option<usize>,
    /// Top level directory to store the RocksDB
    pub dir: PathBuf,
    /// Hot state configuration
    pub hot_state_config: HotStateConfig,
    /// Storage pruning configuration
    pub storage_pruner_config: PrunerConfig,
    /// Subdirectory for storage in tests only
    #[serde(skip)]
    data_dir: PathBuf,
    /// AptosDB persists the state authentication structure off the critical path
    /// of transaction execution and batch up recent changes for performance. Once
    /// the number of buffered state updates exceeds this config, a dump of all
    /// buffered values into a snapshot is triggered. (Alternatively, if too many
    /// transactions have been processed since last dump, a new dump is processed
    /// as well.)
    pub buffered_state_target_items: usize,
    /// The max # of nodes for a lru cache shard.
    pub max_num_nodes_per_lru_cache_shard: usize,
    /// Rocksdb-specific configurations
    pub rocksdb_configs: RocksdbConfigs,
    /// Fine grained control for db paths of individal databases/shards.
    /// If not specificed, will use `dir` as default.
    /// Only allowed when sharding is enabled.
    db_path_overrides: Option<DbPathConfig>,
    /// ensure `ulimit -n`, set to 0 to not ensure.
    pub ensure_rlimit_nofile: u64,
    /// panic if failed to ensure `ulimit -n`
    pub assert_rlimit_nofile: bool,
}

pub const NO_OP_STORAGE_PRUNER_CONFIG: PrunerConfig = PrunerConfig {
    ledger_pruner_config: LedgerPrunerConfig {
        enable: false,
        prune_window: 0,
        batch_size: 0,
        user_pruning_window_offset: 0,
    },
    state_merkle_pruner_config: StateMerklePrunerConfig {
        enable: false,
        prune_window: 0,
        batch_size: 0,
    },
    epoch_snapshot_pruner_config: EpochSnapshotPrunerConfig {
        enable: false,
        prune_window: 0,
        batch_size: 0,
    },
    stale_node_cleanup_batch_size: 50_000,
};

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct LedgerPrunerConfig {
    /// Boolean to enable/disable the ledger pruner. The ledger pruner is responsible for pruning
    /// everything else except for states (e.g. transactions, events etc.)
    pub enable: bool,
    /// This is the default pruning window for any other store except for state store. State store
    /// being big in size, we might want to configure a smaller window for state store vs other
    /// store.
    pub prune_window: u64,
    /// Batch size of the versions to be sent to the ledger pruner - this is to avoid slowdown due to
    /// issuing too many DB calls and batch prune instead. For ledger pruner, this means the number
    /// of versions to prune a time.
    pub batch_size: usize,
    /// The offset for user pruning window to adjust
    pub user_pruning_window_offset: u64,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct StateMerklePrunerConfig {
    /// Boolean to enable/disable the state merkle pruner. The state merkle pruner is responsible
    /// for pruning state tree nodes.
    pub enable: bool,
    /// Window size in versions.
    pub prune_window: u64,
    /// Number of stale nodes to prune a time.
    pub batch_size: usize,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct EpochSnapshotPrunerConfig {
    pub enable: bool,
    /// Window size in versions, but only the snapshots at epoch ending versions are kept, because
    /// other snapshots are pruned by the state merkle pruner.
    pub prune_window: u64,
    /// Number of stale nodes to prune a time.
    pub batch_size: usize,
}

// Config for the epoch ending state pruner is actually in the same format as the state merkle
// pruner, but it has it's own type hence separate default values. This converts it to the same
// type, to use the same pruner implementation (but parameterized on the stale node index DB schema).
impl From<EpochSnapshotPrunerConfig> for StateMerklePrunerConfig {
    fn from(config: EpochSnapshotPrunerConfig) -> Self {
        Self {
            enable: config.enable,
            prune_window: config.prune_window,
            batch_size: config.batch_size,
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct PrunerConfig {
    pub ledger_pruner_config: LedgerPrunerConfig,
    pub state_merkle_pruner_config: StateMerklePrunerConfig,
    pub epoch_snapshot_pruner_config: EpochSnapshotPrunerConfig,
    /// Batch size for the one-time leaked stale node cleanup that runs on startup.
    /// Set to 0 to disable.
    pub stale_node_cleanup_batch_size: usize,
}

impl Default for PrunerConfig {
    fn default() -> Self {
        Self {
            ledger_pruner_config: LedgerPrunerConfig::default(),
            state_merkle_pruner_config: StateMerklePrunerConfig::default(),
            epoch_snapshot_pruner_config: EpochSnapshotPrunerConfig::default(),
            stale_node_cleanup_batch_size: 50_000,
        }
    }
}

impl Default for LedgerPrunerConfig {
    fn default() -> Self {
        LedgerPrunerConfig {
            enable: true,
            prune_window: 90_000_000,
            batch_size: 5_000,
            user_pruning_window_offset: 200_000,
        }
    }
}

impl Default for StateMerklePrunerConfig {
    fn default() -> Self {
        StateMerklePrunerConfig {
            enable: true,
            // This allows a block / chunk being executed to have access to a non-latest state tree.
            // It needs to be greater than the number of versions the state committing thread is
            // able to commit during the execution of the block / chunk. If the bad case indeed
            // happens due to this being too small, a node restart should recover it.
            // Still, defaulting to 1M to be super safe.
            prune_window: 1_000_000,
            // A 10k transaction block (touching 60k state values, in the case of the account
            // creation benchmark) on a 4B items DB (or 1.33B accounts) yields 300k JMT nodes
            batch_size: 1_000,
        }
    }
}

impl Default for EpochSnapshotPrunerConfig {
    fn default() -> Self {
        Self {
            enable: true,
            // This is based on ~5K TPS * 2h/epoch * 2 epochs. -- epoch ending snapshots are used
            // by state sync in fast sync mode.
            // The setting is in versions, not epochs, because this makes it behave more like other
            // pruners: a slower network will have longer history in db with the same pruner
            // settings, but the disk space take will be similar.
            // settings.
            prune_window: 80_000_000,
            // A 10k transaction block (touching 60k state values, in the case of the account
            // creation benchmark) on a 4B items DB (or 1.33B accounts) yields 300k JMT nodes
            batch_size: 1_000,
        }
    }
}

impl Default for StorageConfig {
    fn default() -> StorageConfig {
        StorageConfig {
            backup_service_address: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 6186),
            backup_service_runtime_threads: Some(2),
            dir: PathBuf::from("db"),
            hot_state_config: HotStateConfig::default(),
            // The prune window must at least out live a RPC request because its sub requests are
            // to return a consistent view of the DB at exactly same version. Considering a few
            // thousand TPS we are potentially going to achieve, and a few minutes a consistent view
            // of the DB might require, 10k (TPS)  * 100 (seconds)  =  1 Million might be a
            // conservatively safe minimal prune window. It'll take a few Gigabytes of disk space
            // depending on the size of an average account blob.
            storage_pruner_config: PrunerConfig::default(),
            data_dir: PathBuf::from("/opt/aptos/data"),
            rocksdb_configs: RocksdbConfigs::default(),
            db_path_overrides: None,
            buffered_state_target_items: BUFFERED_STATE_TARGET_ITEMS,
            max_num_nodes_per_lru_cache_shard: DEFAULT_MAX_NUM_NODES_PER_LRU_CACHE_SHARD,
            ensure_rlimit_nofile: 0,
            assert_rlimit_nofile: false,
        }
    }
}

impl StorageConfig {
    pub fn dir(&self) -> PathBuf {
        if self.dir.is_relative() {
            self.data_dir.join(&self.dir)
        } else {
            self.dir.clone()
        }
    }

    pub fn get_dir_paths(&self) -> StorageDirPaths {
        let default_dir = self.dir();
        let mut ledger_db_path = None;
        let mut state_kv_db_paths = ShardedDbPaths::default();
        let mut state_merkle_db_paths = ShardedDbPaths::default();
        let mut hot_state_kv_db_paths = ShardedDbPaths::default();
        let mut hot_state_merkle_db_paths = ShardedDbPaths::default();

        if let Some(db_path_overrides) = self.db_path_overrides.as_ref() {
            db_path_overrides
                .ledger_db_path
                .clone_into(&mut ledger_db_path);

            if let Some(state_kv_db_path) = db_path_overrides.state_kv_db_path.as_ref() {
                state_kv_db_paths = ShardedDbPaths::new(state_kv_db_path);
            }

            if let Some(state_merkle_db_path) = db_path_overrides.state_merkle_db_path.as_ref() {
                state_merkle_db_paths = ShardedDbPaths::new(state_merkle_db_path);
            }

            if let Some(hot_state_kv_db_path) = db_path_overrides.hot_state_kv_db_path.as_ref() {
                hot_state_kv_db_paths = ShardedDbPaths::new(hot_state_kv_db_path);
            }

            if let Some(hot_state_merkle_db_path) =
                db_path_overrides.hot_state_merkle_db_path.as_ref()
            {
                hot_state_merkle_db_paths = ShardedDbPaths::new(hot_state_merkle_db_path);
            }
        }

        StorageDirPaths::new(
            default_dir,
            ledger_db_path,
            state_kv_db_paths,
            state_merkle_db_paths,
            hot_state_kv_db_paths,
            hot_state_merkle_db_paths,
        )
    }

    pub fn set_data_dir(&mut self, data_dir: PathBuf) {
        self.data_dir = data_dir;
    }

    pub fn randomize_ports(&mut self) {
        self.backup_service_address
            .set_port(utils::get_available_port());
    }
}

#[derive(Debug)]
pub struct StorageDirPaths {
    default_path: PathBuf,
    ledger_db_path: Option<PathBuf>,
    state_kv_db_paths: ShardedDbPaths,
    state_merkle_db_paths: ShardedDbPaths,
    hot_state_kv_db_paths: ShardedDbPaths,
    hot_state_merkle_db_paths: ShardedDbPaths,
    position_db_paths: ShardedDbPaths,
    position_merkle_db_paths: ShardedDbPaths,
    order_db_paths: ShardedDbPaths,
    order_merkle_db_paths: ShardedDbPaths,
    collateral_db_paths: ShardedDbPaths,
    collateral_merkle_db_paths: ShardedDbPaths,
}

impl StorageDirPaths {
    pub fn default_root_path(&self) -> &PathBuf {
        &self.default_path
    }

    pub fn ledger_db_root_path(&self) -> &PathBuf {
        if let Some(ledger_db_path) = self.ledger_db_path.as_ref() {
            ledger_db_path
        } else {
            &self.default_path
        }
    }

    pub fn state_kv_db_metadata_root_path(&self) -> &PathBuf {
        self.state_kv_db_paths
            .metadata_path()
            .unwrap_or(&self.default_path)
    }

    pub fn state_kv_db_shard_root_path(&self, shard_id: usize) -> &PathBuf {
        self.state_kv_db_paths
            .shard_path(shard_id)
            .unwrap_or(&self.default_path)
    }

    pub fn state_merkle_db_metadata_root_path(&self) -> &PathBuf {
        self.state_merkle_db_paths
            .metadata_path()
            .unwrap_or(&self.default_path)
    }

    pub fn state_merkle_db_shard_root_path(&self, shard_id: usize) -> &PathBuf {
        self.state_merkle_db_paths
            .shard_path(shard_id)
            .unwrap_or(&self.default_path)
    }

    pub fn hot_state_kv_db_metadata_root_path(&self) -> &PathBuf {
        self.hot_state_kv_db_paths
            .metadata_path()
            .unwrap_or(&self.default_path)
    }

    pub fn hot_state_kv_db_shard_root_path(&self, shard_id: usize) -> &PathBuf {
        self.hot_state_kv_db_paths
            .shard_path(shard_id)
            .unwrap_or(&self.default_path)
    }

    pub fn hot_state_merkle_db_metadata_root_path(&self) -> &PathBuf {
        self.hot_state_merkle_db_paths
            .metadata_path()
            .unwrap_or(&self.default_path)
    }

    pub fn hot_state_merkle_db_shard_root_path(&self, shard_id: usize) -> &PathBuf {
        self.hot_state_merkle_db_paths
            .shard_path(shard_id)
            .unwrap_or(&self.default_path)
    }

    pub fn position_db_metadata_root_path(&self) -> &PathBuf {
        self.position_db_paths
            .metadata_path()
            .unwrap_or(&self.default_path)
    }

    pub fn position_db_shard_root_path(&self, shard_id: usize) -> &PathBuf {
        self.position_db_paths
            .shard_path(shard_id)
            .unwrap_or(&self.default_path)
    }

    pub fn position_merkle_db_metadata_root_path(&self) -> &PathBuf {
        self.position_merkle_db_paths
            .metadata_path()
            .unwrap_or(&self.default_path)
    }

    pub fn position_merkle_db_shard_root_path(&self, shard_id: usize) -> &PathBuf {
        self.position_merkle_db_paths
            .shard_path(shard_id)
            .unwrap_or(&self.default_path)
    }

    pub fn order_db_metadata_root_path(&self) -> &PathBuf {
        self.order_db_paths
            .metadata_path()
            .unwrap_or(&self.default_path)
    }

    pub fn order_db_shard_root_path(&self, shard_id: usize) -> &PathBuf {
        self.order_db_paths
            .shard_path(shard_id)
            .unwrap_or(&self.default_path)
    }

    pub fn order_merkle_db_metadata_root_path(&self) -> &PathBuf {
        self.order_merkle_db_paths
            .metadata_path()
            .unwrap_or(&self.default_path)
    }

    pub fn order_merkle_db_shard_root_path(&self, shard_id: usize) -> &PathBuf {
        self.order_merkle_db_paths
            .shard_path(shard_id)
            .unwrap_or(&self.default_path)
    }

    pub fn collateral_db_metadata_root_path(&self) -> &PathBuf {
        self.collateral_db_paths
            .metadata_path()
            .unwrap_or(&self.default_path)
    }

    pub fn collateral_db_shard_root_path(&self, shard_id: usize) -> &PathBuf {
        self.collateral_db_paths
            .shard_path(shard_id)
            .unwrap_or(&self.default_path)
    }

    pub fn collateral_merkle_db_metadata_root_path(&self) -> &PathBuf {
        self.collateral_merkle_db_paths
            .metadata_path()
            .unwrap_or(&self.default_path)
    }

    pub fn collateral_merkle_db_shard_root_path(&self, shard_id: usize) -> &PathBuf {
        self.collateral_merkle_db_paths
            .shard_path(shard_id)
            .unwrap_or(&self.default_path)
    }

    pub fn from_path<P: AsRef<Path>>(path: P) -> Self {
        Self {
            default_path: path.as_ref().to_path_buf(),
            ledger_db_path: None,
            state_kv_db_paths: Default::default(),
            state_merkle_db_paths: Default::default(),
            hot_state_kv_db_paths: Default::default(),
            hot_state_merkle_db_paths: Default::default(),
            position_db_paths: Default::default(),
            position_merkle_db_paths: Default::default(),
            order_db_paths: Default::default(),
            order_merkle_db_paths: Default::default(),
            collateral_db_paths: Default::default(),
            collateral_merkle_db_paths: Default::default(),
        }
    }

    fn new(
        default_path: PathBuf,
        ledger_db_path: Option<PathBuf>,
        state_kv_db_paths: ShardedDbPaths,
        state_merkle_db_paths: ShardedDbPaths,
        hot_state_kv_db_paths: ShardedDbPaths,
        hot_state_merkle_db_paths: ShardedDbPaths,
    ) -> Self {
        Self {
            default_path,
            ledger_db_path,
            state_kv_db_paths,
            state_merkle_db_paths,
            hot_state_kv_db_paths,
            hot_state_merkle_db_paths,
            position_db_paths: Default::default(),
            position_merkle_db_paths: Default::default(),
            order_db_paths: Default::default(),
            order_merkle_db_paths: Default::default(),
            collateral_db_paths: Default::default(),
            collateral_merkle_db_paths: Default::default(),
        }
    }
}

#[derive(Debug, Default)]
struct ShardedDbPaths {
    metadata_path: Option<PathBuf>,
    shard_paths: [Option<PathBuf>; 16],
}

impl ShardedDbPaths {
    fn new(config: &ShardedDbPathConfig) -> Self {
        let mut shard_paths = arr![None; 16];
        for (shard_id, shard_path) in config.get_shard_paths().expect("Invalid config.") {
            shard_paths[shard_id as usize] = Some(shard_path);
        }

        Self {
            metadata_path: config.metadata_path.clone(),
            shard_paths,
        }
    }

    fn metadata_path(&self) -> Option<&PathBuf> {
        self.metadata_path.as_ref()
    }

    fn shard_path(&self, shard_id: usize) -> Option<&PathBuf> {
        self.shard_paths[shard_id].as_ref()
    }
}

impl ConfigOptimizer for StorageConfig {
    fn optimize(
        node_config: &mut NodeConfig,
        local_config_yaml: &Value,
        _node_type: NodeType,
        chain_id: Option<ChainId>,
    ) -> Result<bool, Error> {
        let config = &mut node_config.storage;
        let config_yaml = &local_config_yaml["storage"];

        let mut modified_config = false;
        if let Some(chain_id) = chain_id {
            if (chain_id.is_testnet() || chain_id.is_mainnet())
                && config_yaml["ensure_rlimit_nofile"].is_null()
            {
                config.ensure_rlimit_nofile = 999_999;
                modified_config = true;
            }
            if chain_id.is_testnet() && config_yaml["assert_rlimit_nofile"].is_null() {
                config.assert_rlimit_nofile = true;
                modified_config = true;
            }
            if chain_id.is_devnet()
                && config_yaml["hot_state_config"]["delete_on_restart"].is_null()
            {
                config.hot_state_config.delete_on_restart = false;
                modified_config = true;
            }
            if chain_id.is_devnet()
                && config_yaml["rocksdb_configs"]["squash_state_kv_writes_per_block"].is_null()
            {
                config.rocksdb_configs.squash_state_kv_writes_per_block = true;
                modified_config = true;
            }
        }

        Ok(modified_config)
    }
}

impl ConfigSanitizer for StorageConfig {
    fn sanitize(
        node_config: &NodeConfig,
        _node_type: NodeType,
        _chain_id: Option<ChainId>,
    ) -> Result<(), Error> {
        let sanitizer_name = Self::get_sanitizer_name();
        let config = &node_config.storage;

        let ledger_prune_window = config
            .storage_pruner_config
            .ledger_pruner_config
            .prune_window;
        let state_merkle_prune_window = config
            .storage_pruner_config
            .state_merkle_pruner_config
            .prune_window;
        let epoch_snapshot_prune_window = config
            .storage_pruner_config
            .epoch_snapshot_pruner_config
            .prune_window;
        let user_pruning_window_offset = config
            .storage_pruner_config
            .ledger_pruner_config
            .user_pruning_window_offset;

        if ledger_prune_window < 50_000_000 {
            warn!("Ledger prune_window is too small, harming network data availability.");
        }
        if state_merkle_prune_window < 100_000 {
            warn!("State Merkle prune_window is too small, node might stop functioning.");
        }
        if epoch_snapshot_prune_window < 50_000_000 {
            warn!("Epoch snapshot prune_window is too small, harming network data availability.");
        }
        if user_pruning_window_offset > 1_000_000 {
            return Err(Error::ConfigSanitizerFailed(
                sanitizer_name,
                "user_pruning_window_offset too large, so big a buffer is unlikely necessary. Set something < 1 million.".to_string(),
            ));
        }
        if user_pruning_window_offset > ledger_prune_window {
            return Err(Error::ConfigSanitizerFailed(
                sanitizer_name,
                "user_pruning_window_offset is larger than the ledger prune window, the API will refuse to return any data.".to_string(),
            ));
        }

        if let Some(db_path_overrides) = config.db_path_overrides.as_ref() {
            if let Some(ledger_db_path) = db_path_overrides.ledger_db_path.as_ref() {
                if !ledger_db_path.is_absolute() {
                    return Err(Error::ConfigSanitizerFailed(
                        sanitizer_name,
                        format!(
                            "Path {ledger_db_path:?} in db_path_overrides is not an absolute path."
                        ),
                    ));
                }
            }

            if let Some(state_kv_db_path) = db_path_overrides.state_kv_db_path.as_ref() {
                if let Some(metadata_path) = state_kv_db_path.metadata_path.as_ref() {
                    if !metadata_path.is_absolute() {
                        return Err(Error::ConfigSanitizerFailed(
                            sanitizer_name,
                            format!("Path {metadata_path:?} in db_path_overrides is not an absolute path."),
                        ));
                    }
                }

                if let Err(e) = state_kv_db_path.get_shard_paths() {
                    return Err(Error::ConfigSanitizerFailed(sanitizer_name, e.to_string()));
                }
            }

            if let Some(state_merkle_db_path) = db_path_overrides.state_merkle_db_path.as_ref() {
                if let Some(metadata_path) = state_merkle_db_path.metadata_path.as_ref() {
                    if !metadata_path.is_absolute() {
                        return Err(Error::ConfigSanitizerFailed(
                            sanitizer_name,
                            format!("Path {metadata_path:?} in db_path_overrides is not an absolute path."),
                        ));
                    }
                }

                if let Err(e) = state_merkle_db_path.get_shard_paths() {
                    return Err(Error::ConfigSanitizerFailed(sanitizer_name, e.to_string()));
                }
            }

            if let Some(hot_state_merkle_db_path) =
                db_path_overrides.hot_state_merkle_db_path.as_ref()
            {
                if let Some(metadata_path) = hot_state_merkle_db_path.metadata_path.as_ref() {
                    if !metadata_path.is_absolute() {
                        return Err(Error::ConfigSanitizerFailed(
                            sanitizer_name,
                            format!("Path {metadata_path:?} in db_path_overrides is not an absolute path."),
                        ));
                    }
                }

                if let Err(e) = hot_state_merkle_db_path.get_shard_paths() {
                    return Err(Error::ConfigSanitizerFailed(sanitizer_name, e.to_string()));
                }
            }
        }

        Ok(())
    }
}

#[cfg(test)]
mod test {
    use super::{ShardPathConfig, ShardedDbPathConfig, StorageConfig};
    use crate::config::{config_optimizer::ConfigOptimizer, NodeConfig, NodeType, PrunerConfig};
    use aptos_types::chain_id::{ChainId, NamedChain};

    #[test]
    pub fn test_default_prune_window() {
        // These can be changed, but think twice -- make them safe for mainnet

        let config = PrunerConfig::default();
        assert!(config.ledger_pruner_config.prune_window >= 50_000_000);
        assert!(config.state_merkle_pruner_config.prune_window >= 100_000);
        assert!(config.epoch_snapshot_pruner_config.prune_window > 50_000_000);
    }

    #[test]
    pub fn test_sharded_db_path_config() {
        let path_overrides = ShardedDbPathConfig {
            metadata_path: Some("/disk0/db".into()),
            shard_paths: vec![
                ShardPathConfig {
                    shards: "2-4".into(),
                    path: "/disk1/db".into(),
                },
                ShardPathConfig {
                    shards: "8,10-11".into(),
                    path: "/disk2/db".into(),
                },
            ],
        };

        let shard_path_map = path_overrides.get_shard_paths().unwrap();
        assert_eq!(shard_path_map.len(), 6);
        assert_eq!(shard_path_map.get(&2), Some(&"/disk1/db".into()));
        assert_eq!(shard_path_map.get(&3), Some(&"/disk1/db".into()));
        assert_eq!(shard_path_map.get(&4), Some(&"/disk1/db".into()));
        assert_eq!(shard_path_map.get(&8), Some(&"/disk2/db".into()));
        assert_eq!(shard_path_map.get(&10), Some(&"/disk2/db".into()));
        assert_eq!(shard_path_map.get(&11), Some(&"/disk2/db".into()));
    }

    #[test]
    pub fn test_invalid_sharded_db_path_config() {
        let path_overrides = ShardedDbPathConfig {
            metadata_path: None,
            shard_paths: vec![ShardPathConfig {
                shards: "16".into(),
                path: "/disk1/db".into(),
            }],
        };

        assert!(path_overrides.get_shard_paths().is_err());

        let path_overrides = ShardedDbPathConfig {
            metadata_path: None,
            shard_paths: vec![ShardPathConfig {
                shards: "1".into(),
                path: "db".into(),
            }],
        };

        assert!(path_overrides.get_shard_paths().is_err());

        let path_overrides = ShardedDbPathConfig {
            metadata_path: None,
            shard_paths: vec![
                ShardPathConfig {
                    shards: "12".into(),
                    path: "/disk1/db".into(),
                },
                ShardPathConfig {
                    shards: "11-13".into(),
                    path: "/disk1/db".into(),
                },
            ],
        };

        assert!(path_overrides.get_shard_paths().is_err());
    }

    #[test]
    fn test_optimize_ensure_rlimit_nofile() {
        let mut node_config = NodeConfig::default();
        assert_eq!(node_config.storage.ensure_rlimit_nofile, 0);
        assert!(!node_config.storage.assert_rlimit_nofile);

        let yaml = serde_yaml::from_str(
            r#"
            storage:
              rocksdb_configs:
                enable_storage_sharding: true
            "#,
        )
        .unwrap();
        let modified_config = StorageConfig::optimize(
            &mut node_config,
            &yaml,
            NodeType::Validator,
            Some(ChainId::mainnet()),
        )
        .unwrap();
        assert!(modified_config);

        assert_eq!(node_config.storage.ensure_rlimit_nofile, 999_999);
        assert!(!node_config.storage.assert_rlimit_nofile);

        let modified_config = StorageConfig::optimize(
            &mut node_config,
            &yaml,
            NodeType::Validator,
            Some(ChainId::testnet()),
        )
        .unwrap();
        assert!(modified_config);

        assert_eq!(node_config.storage.ensure_rlimit_nofile, 999_999);
        assert!(node_config.storage.assert_rlimit_nofile);
    }

    #[test]
    fn test_optimize_delete_on_restart() {
        let yaml = serde_yaml::from_str(
            r#"
            storage:
              rocksdb_configs:
                enable_storage_sharding: true
            "#,
        )
        .unwrap();

        // Devnet disables it, including for the chain IDs devnet actually rotates through.
        for chain_id in [
            ChainId::new(NamedChain::DEVNET.id()),
            ChainId::new(30),
            ChainId::new(240),
        ] {
            let mut node_config = NodeConfig::default();
            assert!(node_config.storage.hot_state_config.delete_on_restart);

            let modified_config = StorageConfig::optimize(
                &mut node_config,
                &yaml,
                NodeType::Validator,
                Some(chain_id),
            )
            .unwrap();
            assert!(modified_config);
            assert!(!node_config.storage.hot_state_config.delete_on_restart);
        }

        // Other chains keep the default.
        for chain_id in [ChainId::mainnet(), ChainId::testnet(), ChainId::test()] {
            let mut node_config = NodeConfig::default();
            StorageConfig::optimize(&mut node_config, &yaml, NodeType::Validator, Some(chain_id))
                .unwrap();
            assert!(node_config.storage.hot_state_config.delete_on_restart);
        }

        // An explicit setting in the local config wins over the optimizer.
        let yaml = serde_yaml::from_str(
            r#"
            storage:
              hot_state_config:
                delete_on_restart: true
              rocksdb_configs:
                squash_state_kv_writes_per_block: true
            "#,
        )
        .unwrap();
        let mut node_config = NodeConfig::default();
        let modified_config = StorageConfig::optimize(
            &mut node_config,
            &yaml,
            NodeType::Validator,
            Some(ChainId::new(NamedChain::DEVNET.id())),
        )
        .unwrap();
        assert!(!modified_config);
        assert!(node_config.storage.hot_state_config.delete_on_restart);
    }

    #[test]
    fn test_optimize_squash_state_kv_writes_per_block() {
        let yaml = serde_yaml::from_str(
            r#"
            storage:
              rocksdb_configs:
                enable_storage_sharding: true
            "#,
        )
        .unwrap();

        // Devnet enables it, including for the chain IDs devnet actually rotates through.
        for chain_id in [
            ChainId::new(NamedChain::DEVNET.id()),
            ChainId::new(30),
            ChainId::new(240),
        ] {
            let mut node_config = NodeConfig::default();
            assert!(
                !node_config
                    .storage
                    .rocksdb_configs
                    .squash_state_kv_writes_per_block
            );

            let modified_config = StorageConfig::optimize(
                &mut node_config,
                &yaml,
                NodeType::Validator,
                Some(chain_id),
            )
            .unwrap();
            assert!(modified_config);
            assert!(
                node_config
                    .storage
                    .rocksdb_configs
                    .squash_state_kv_writes_per_block
            );
        }

        // Other chains keep the default.
        for chain_id in [ChainId::mainnet(), ChainId::testnet(), ChainId::test()] {
            let mut node_config = NodeConfig::default();
            StorageConfig::optimize(&mut node_config, &yaml, NodeType::Validator, Some(chain_id))
                .unwrap();
            assert!(
                !node_config
                    .storage
                    .rocksdb_configs
                    .squash_state_kv_writes_per_block
            );
        }

        // An explicit setting in the local config wins over the optimizer.
        let yaml = serde_yaml::from_str(
            r#"
            storage:
              hot_state_config:
                delete_on_restart: false
              rocksdb_configs:
                squash_state_kv_writes_per_block: false
            "#,
        )
        .unwrap();
        let mut node_config = NodeConfig::default();
        let modified_config = StorageConfig::optimize(
            &mut node_config,
            &yaml,
            NodeType::Validator,
            Some(ChainId::new(NamedChain::DEVNET.id())),
        )
        .unwrap();
        assert!(!modified_config);
        assert!(
            !node_config
                .storage
                .rocksdb_configs
                .squash_state_kv_writes_per_block
        );
    }
}

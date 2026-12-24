// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

use super::common::NAMESPACE;
use crate::collectors::common::MeasureLatency;
use aptos_infallible::Mutex;
use aptos_metrics_core::const_metric::ConstMetric;
use prometheus::{
    core::{Collector, Desc, Describer},
    proto::MetricFamily,
    Opts,
};
use std::{collections::HashSet, sync::Arc};
use sysinfo::{DiskRefreshKind, Disks};

const DISK_SUBSYSTEM: &str = "disk";

const TOTAL_SPACE: &str = "total_space";
const AVAILABLE_SPACE: &str = "available_space";

const NAME_LABEL: &str = "name";
const TYPE_LABEL: &str = "type";
const FILE_SYSTEM_LABEL: &str = "file_system";

fn disk_refresh_kind() -> DiskRefreshKind {
    DiskRefreshKind::nothing().with_kind().with_storage()
}

/// A Collector for exposing Disk metrics
pub(crate) struct DiskMetricsCollector {
    disks: Option<Arc<Mutex<Disks>>>,

    total_space: Desc,
    available_space: Desc,
}

impl DiskMetricsCollector {
    fn new() -> Self {
        let disks = Disks::new_with_refreshed_list_specifics(disk_refresh_kind())
            .ok()
            .map(|disks| Arc::new(Mutex::new(disks)));
        let total_space = Opts::new(TOTAL_SPACE, "Total disk size in bytes")
            .namespace(NAMESPACE)
            .subsystem(DISK_SUBSYSTEM)
            .variable_labels(vec![
                NAME_LABEL.into(),
                TYPE_LABEL.into(),
                FILE_SYSTEM_LABEL.into(),
            ])
            .describe()
            .unwrap();
        let available_space = Opts::new(AVAILABLE_SPACE, "Total available disk size in bytes")
            .namespace(NAMESPACE)
            .subsystem(DISK_SUBSYSTEM)
            .variable_labels(vec![
                NAME_LABEL.into(),
                TYPE_LABEL.into(),
                FILE_SYSTEM_LABEL.into(),
            ])
            .describe()
            .unwrap();

        Self {
            disks,
            total_space,
            available_space,
        }
    }
}

impl Default for DiskMetricsCollector {
    fn default() -> Self {
        DiskMetricsCollector::new()
    }
}

/// Keeps the first entry for each label set and drops later entries with the same labels.
fn dedup_by_labels<T>(
    entries: impl IntoIterator<Item = ([String; 3], T)>,
) -> Vec<([String; 3], T)> {
    let mut seen_labels = HashSet::new();
    entries
        .into_iter()
        .filter(|(labels, _)| seen_labels.insert(labels.clone()))
        .collect()
}

impl Collector for DiskMetricsCollector {
    fn desc(&self) -> Vec<&Desc> {
        vec![&self.total_space, &self.available_space]
    }

    fn collect(&self) -> Vec<MetricFamily> {
        let _measure = MeasureLatency::new("disk".into());

        let Some(disks) = &self.disks else {
            return Vec::new();
        };
        let mut disks = disks.lock();
        disks.refresh_specifics(true, disk_refresh_kind());

        let disks = disks
            .iter()
            // Older sysinfo versions skipped disks without a known size.
            .filter(|disk| disk.total_space() != 0)
            .map(|disk| {
                let labels = [
                    disk.name().to_string_lossy().into_owned(),
                    format!("{:?}", disk.kind()),
                    disk.file_system().to_string_lossy().into_owned(),
                ];
                (labels, (disk.total_space(), disk.available_space()))
            });

        // sysinfo lists one disk per mount point, so a device that is mounted at several paths
        // (bind mounts in a container, for example) shows up several times with the same labels.
        // Each label set is emitted once.
        dedup_by_labels(disks)
            .into_iter()
            .flat_map(|(labels, (total_space, available_space))| {
                let total_space = ConstMetric::new_counter(
                    self.total_space.clone(),
                    total_space as f64,
                    Some(&labels),
                )
                .unwrap();
                let available_space = ConstMetric::new_counter(
                    self.available_space.clone(),
                    available_space as f64,
                    Some(&labels),
                )
                .unwrap();

                vec![total_space, available_space]
            })
            .flat_map(|metric| metric.collect())
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::{dedup_by_labels, DiskMetricsCollector};
    use prometheus::Registry;

    fn labels(name: &str) -> [String; 3] {
        [name.to_string(), "SSD".to_string(), "ext4".to_string()]
    }

    #[test]
    fn test_dedup_by_labels_keeps_one_entry_per_label_set() {
        let entries = vec![
            (labels("/dev/md127"), 1),
            (labels("/dev/md127"), 2),
            (labels("/dev/nvme0n1p1"), 3),
            (labels("/dev/md127"), 4),
        ];

        assert_eq!(dedup_by_labels(entries), vec![
            (labels("/dev/md127"), 1),
            (labels("/dev/nvme0n1p1"), 3),
        ]);
    }

    #[test]
    fn test_disk_collector_register() {
        let collector = DiskMetricsCollector::default();

        let r = Registry::new();
        let res = r.register(Box::new(collector));
        assert!(res.is_ok());
    }
}

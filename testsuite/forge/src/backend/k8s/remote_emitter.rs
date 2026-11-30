// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Extra transaction emitter pods for load that one Forge runner cannot generate, for
//! example transactions with slow signature schemes. Each pod runs the standalone
//! `aptos-transaction-emitter` from the tools image of the build under test.

use crate::{create_k8s_client, Result};
use anyhow::{bail, Context};
use k8s_openapi::{
    api::{
        apps::v1::StatefulSet,
        core::v1::{
            Affinity, Container, Pod, PodAffinityTerm, PodAntiAffinity, PodSpec,
            ResourceRequirements, Toleration,
        },
    },
    apimachinery::pkg::{
        api::resource::Quantity,
        apis::meta::v1::{LabelSelector, LabelSelectorRequirement, ObjectMeta},
    },
};
use kube::api::{Api, DeleteParams, ListParams, PostParams};
use std::collections::BTreeMap;

const EMITTER_POD_LABEL: &str = "forge-emitter";
const EMITTER_BINARY: &str = "/usr/local/bin/aptos-transaction-emitter";

/// One emitter pod: its name and the arguments of `aptos-transaction-emitter emit-tx`.
pub struct RemoteEmitterPod {
    pub name: String,
    pub args: Vec<String>,
}

/// Returns the image of the tools build that matches the validators in `namespace`. The
/// tools image has the same registry and tag as the validator image.
pub async fn tools_image_for_validators(namespace: &str) -> Result<String> {
    let client = create_k8s_client().await?;
    let stateful_sets: Api<StatefulSet> = Api::namespaced(client, namespace);
    let list = stateful_sets
        .list(&ListParams::default().labels("app.kubernetes.io/name=validator"))
        .await
        .context("list validator stateful sets")?;
    for stateful_set in list.items {
        let containers = stateful_set
            .spec
            .and_then(|spec| spec.template.spec)
            .map(|spec| spec.containers)
            .unwrap_or_default();
        for container in containers {
            if container.name != "validator" {
                continue;
            }
            if let Some(image) = container.image {
                let (repository, tag) = image
                    .rsplit_once(':')
                    .with_context(|| format!("validator image has no tag: {}", image))?;
                let (registry, _) = repository
                    .rsplit_once('/')
                    .with_context(|| format!("validator image has no registry: {}", image))?;
                return Ok(format!("{}/tools:{}", registry, tag));
            }
        }
    }
    bail!("no validator image found in namespace {}", namespace)
}

/// Creates the emitter pods. Each pod gets `cpu` cores and `memory_gib` GiB, and runs on
/// a node with no validator, fullnode, or other emitter pod.
pub async fn create_remote_emitter_pods(
    namespace: &str,
    image: &str,
    cpu: u32,
    memory_gib: u32,
    pods: &[RemoteEmitterPod],
) -> Result<()> {
    let client = create_k8s_client().await?;
    let api: Api<Pod> = Api::namespaced(client, namespace);
    for pod in pods {
        api.create(
            &PostParams::default(),
            &emitter_pod(&pod.name, image, cpu, memory_gib, &pod.args),
        )
        .await
        .with_context(|| format!("create emitter pod {}", pod.name))?;
    }
    Ok(())
}

/// Returns the phase of each pod (for example Pending, Running, Succeeded, or Failed).
pub async fn remote_emitter_pod_phases(
    namespace: &str,
    names: &[String],
) -> Result<Vec<(String, String)>> {
    let client = create_k8s_client().await?;
    let api: Api<Pod> = Api::namespaced(client, namespace);
    let mut phases = Vec::with_capacity(names.len());
    for name in names {
        let phase = match api.get(name).await {
            Ok(pod) => pod
                .status
                .and_then(|status| status.phase)
                .unwrap_or_else(|| "Unknown".to_string()),
            Err(error) => format!("Error({})", error),
        };
        phases.push((name.clone(), phase));
    }
    Ok(phases)
}

/// Deletes the emitter pods. Pods that are already gone are ignored.
pub async fn delete_remote_emitter_pods(namespace: &str, names: &[String]) -> Result<()> {
    let client = create_k8s_client().await?;
    let api: Api<Pod> = Api::namespaced(client, namespace);
    for name in names {
        if let Err(error) = api.delete(name, &DeleteParams::default()).await {
            log::warn!("Failed to delete emitter pod {}: {}", name, error);
        }
    }
    Ok(())
}

fn emitter_pod(name: &str, image: &str, cpu: u32, memory_gib: u32, args: &[String]) -> Pod {
    let resources: BTreeMap<String, Quantity> = [
        ("cpu".to_string(), Quantity(cpu.to_string())),
        ("memory".to_string(), Quantity(format!("{}Gi", memory_gib))),
    ]
    .into_iter()
    .collect();
    let labels: BTreeMap<String, String> = [(
        "app.kubernetes.io/name".to_string(),
        EMITTER_POD_LABEL.to_string(),
    )]
    .into_iter()
    .collect();
    // With a coin source that is not the root account, the emitter asks for confirmation
    // on stdin before it spends, and it asks again forever when stdin is empty.
    let mut command = vec![
        "/bin/sh".to_string(),
        "-c".to_string(),
        "yes | \"$0\" emit-tx \"$@\"".to_string(),
        EMITTER_BINARY.to_string(),
    ];
    command.extend(args.iter().cloned());

    Pod {
        metadata: ObjectMeta {
            name: Some(name.to_string()),
            labels: Some(labels),
            ..ObjectMeta::default()
        },
        spec: Some(PodSpec {
            restart_policy: Some("Never".to_string()),
            containers: vec![Container {
                name: "emitter".to_string(),
                image: Some(image.to_string()),
                image_pull_policy: Some("IfNotPresent".to_string()),
                command: Some(command),
                resources: Some(ResourceRequirements {
                    requests: Some(resources.clone()),
                    limits: Some(resources),
                }),
                ..Container::default()
            }],
            // Same node pool as the Forge runner, which also generates load.
            tolerations: Some(vec![Toleration {
                effect: Some("NoExecute".to_string()),
                key: Some("aptos.org/nodepool".to_string()),
                value: Some("validators".to_string()),
                ..Toleration::default()
            }]),
            affinity: Some(Affinity {
                pod_anti_affinity: Some(PodAntiAffinity {
                    required_during_scheduling_ignored_during_execution: Some(vec![
                        PodAffinityTerm {
                            label_selector: Some(LabelSelector {
                                match_expressions: Some(vec![LabelSelectorRequirement {
                                    key: "app.kubernetes.io/name".to_string(),
                                    operator: "In".to_string(),
                                    values: Some(vec![
                                        "validator".to_string(),
                                        "fullnode".to_string(),
                                        EMITTER_POD_LABEL.to_string(),
                                    ]),
                                }]),
                                ..LabelSelector::default()
                            }),
                            topology_key: "kubernetes.io/hostname".to_string(),
                            ..PodAffinityTerm::default()
                        },
                    ]),
                    ..PodAntiAffinity::default()
                }),
                ..Affinity::default()
            }),
            ..PodSpec::default()
        }),
        ..Pod::default()
    }
}

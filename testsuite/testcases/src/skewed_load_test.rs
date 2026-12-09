// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

use crate::{two_traffics_test::run_inner_traffic, LoadDestination, NetworkLoadTest};
use aptos_forge::{
    success_criteria::SuccessCriteria, EmitJobRequest, NetworkContext, NetworkContextSynchronizer,
    NetworkTest, Result, Swarm, Test, TestReport,
};
use async_trait::async_trait;
use std::{sync::Arc, time::Duration};

/// A load test that sends most transactions to a few validators, as on mainnet. There, a few
/// validators get most user transactions, so they author most quorum store batches and send
/// most of the batch traffic.
///
/// The first `num_top` validators by index get `top_share_pct` percent of the load, and the
/// other validators share the rest. The emit job of the Forge config and the inner traffic
/// both use this skew.
pub struct SkewedLoadTest {
    pub num_top: usize,
    pub top_share_pct: usize,
    /// Traffic with its own success criteria next to the emit job of the Forge config, for
    /// example max load next to the constant-rate traffic that measures latency.
    pub inner_traffic: Option<(EmitJobRequest, SuccessCriteria)>,
}

impl SkewedLoadTest {
    fn destination(&self) -> LoadDestination {
        LoadDestination::SkewedValidators {
            num_top: self.num_top,
            top_share_pct: self.top_share_pct,
        }
    }
}

impl Test for SkewedLoadTest {
    fn name(&self) -> &'static str {
        "skewed load test"
    }
}

#[async_trait]
impl NetworkLoadTest for SkewedLoadTest {
    async fn setup<'a>(&self, _ctx: &mut NetworkContext<'a>) -> Result<LoadDestination> {
        Ok(self.destination())
    }

    async fn test(
        &self,
        swarm: Arc<tokio::sync::RwLock<Box<dyn Swarm>>>,
        report: &mut TestReport,
        duration: Duration,
    ) -> Result<()> {
        match &self.inner_traffic {
            Some((inner_traffic, inner_success_criteria)) => {
                run_inner_traffic(
                    self.name(),
                    swarm,
                    report,
                    self.destination(),
                    inner_traffic.clone(),
                    inner_success_criteria,
                    duration,
                )
                .await
            },
            None => {
                tokio::time::sleep(duration).await;
                Ok(())
            },
        }
    }
}

#[async_trait]
impl NetworkTest for SkewedLoadTest {
    async fn run<'a>(&self, ctx: NetworkContextSynchronizer<'a>) -> Result<()> {
        <dyn NetworkLoadTest>::run(self, ctx).await
    }
}

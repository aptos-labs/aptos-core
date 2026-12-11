// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! A one-validator local swarm with ML_DSA_44_SIGNATURE on or off from genesis.

use crate::smoke_test_environment::SwarmBuilder;
use aptos_forge::{AptosPublicInfo, LocalSwarm, Swarm};
use aptos_types::on_chain_config::{FeatureFlag, Features};
use std::sync::Arc;

pub(super) async fn setup_local_net(enable_ml_dsa_44: bool) -> (LocalSwarm, AptosPublicInfo) {
    let (swarm, mut _cli, _faucet) = SwarmBuilder::new_local(1)
        .with_init_genesis_config(Arc::new(move |conf| {
            let mut features = Features::default();
            if enable_ml_dsa_44 {
                features.enable(FeatureFlag::ML_DSA_44_SIGNATURE);
            } else {
                features.disable(FeatureFlag::ML_DSA_44_SIGNATURE);
            }
            conf.initial_features_override = Some(features);
        }))
        .with_aptos()
        .build_with_cli(0)
        .await;

    let info = swarm.aptos_public_info();
    (swarm, info)
}

// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

use super::{auth_key, fund_ed25519_account, key_file_migrate_args};
use crate::{aptos_cli::single_key_account::try_run, smoke_test_environment::SwarmBuilder};
use aptos_forge::Swarm;
use aptos_types::on_chain_config::{FeatureFlag, Features};
use std::sync::Arc;
use tempfile::TempDir;

#[tokio::test]
async fn test_pq_migrate_refused_while_slh_dsa_disabled() {
    let flag = FeatureFlag::SLH_DSA_SHA2_128S_SIGNATURE;
    let swarm = SwarmBuilder::new_local(1)
        .with_init_genesis_config(Arc::new(move |conf| {
            let mut features = Features::default();
            features.disable(flag);
            conf.initial_features_override = Some(features);
        }))
        .with_aptos()
        .build()
        .await;
    let mut info = swarm.aptos_public_info();
    let key_dir = TempDir::new().unwrap();
    let account = fund_ed25519_account(&mut info, &key_dir).await;
    let before = auth_key(&info, account.address).await;

    let args = key_file_migrate_args(&info, &account);
    let error = try_run(&args).await.expect_err(&args);

    assert!(error.contains(&format!("{flag:?}")), "{error}");
    assert_eq!(auth_key(&info, account.address).await, before);
}

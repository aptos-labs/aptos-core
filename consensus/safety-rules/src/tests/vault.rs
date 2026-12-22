// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

use crate::{tests::suite, PersistentSafetyStorage, SafetyRulesManager};
use aptos_secure_storage::{KVStorage, Storage, VaultStorage};
use aptos_types::validator_signer::ValidatorSigner;
use aptos_vault_client::dev::{self, ROOT_TOKEN};

/// A test for verifying VaultStorage properly supports the SafetyRule backend.  This test
/// depends on running Vault, which can be done by using the provided docker run script in
/// `docker/testutils/start_vault_container.sh`
#[test]
fn test() {
    if dev::test_host_safe().is_none() {
        return;
    }

    suite::run_test_suite(&safety_rules());
}

fn safety_rules() -> suite::Callback {
    Box::new(move || {
        // Each independent chain needs its own one-time signing state.
        let signer = ValidatorSigner::random(rand::random::<[u8; 32]>());
        let mut storage = Storage::from(VaultStorage::new(
            dev::test_host(),
            ROOT_TOKEN.to_string(),
            None,
            None,
            true,
            None,
            None,
        ));
        storage.reset_and_clear().unwrap();

        let waypoint = crate::test_utils::validator_signers_to_waypoint(&[&signer]);
        let storage = PersistentSafetyStorage::initialize(
            storage,
            signer.author(),
            signer.private_key().clone(),
            waypoint,
            true,
        );
        let safety_rules_manager = SafetyRulesManager::new_local(storage);
        let safety_rules = safety_rules_manager.client();
        (safety_rules, signer)
    })
}

// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

use crate::{test_utils, tests::suite, SafetyRulesManager};
use aptos_types::validator_signer::ValidatorSigner;

#[test]
fn test() {
    suite::run_test_suite_without_sig_check(&safety_rules());
}

fn safety_rules() -> suite::Callback {
    Box::new(move || {
        // Each independent chain needs its own one-time signing state.
        let signer = ValidatorSigner::random(rand::random::<[u8; 32]>());
        let storage = test_utils::test_storage(&signer);
        let safety_rules_manager = SafetyRulesManager::new_local(storage);
        let safety_rules = safety_rules_manager.client();
        (safety_rules, signer)
    })
}

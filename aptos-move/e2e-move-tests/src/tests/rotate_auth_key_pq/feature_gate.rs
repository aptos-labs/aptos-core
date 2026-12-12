// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Rotating to an ML-DSA-44 key while `ML_DSA_44_SIGNATURE` is off.

use super::rotation::{on_chain_auth_key, SINGLE_KEY_SCHEME};
use crate::MoveHarness;
use aptos_cached_packages::aptos_stdlib;
use aptos_crypto::{ml_dsa_44, Uniform};
use aptos_types::{
    on_chain_config::FeatureFlag,
    transaction::{authenticator::AnyPublicKey, ExecutionStatus, TransactionStatus},
};
use move_core_types::vm_status::AbortLocation;

/// Abort code of `single_key::E_PUBLIC_KEY_TYPE_NOT_ENABLED` (3), in the `invalid_state` category.
const E_PUBLIC_KEY_TYPE_NOT_ENABLED: u64 = 0x3_0003;

/// While `ML_DSA_44_SIGNATURE` is off, an account cannot be rotated to an ML-DSA-44 key, since the VM would reject
/// every transaction signed with it.
#[test]
fn rotate_auth_key_from_public_key_to_ml_dsa_44_feature_disabled() {
    // ML_DSA_44_SIGNATURE is in the default feature set, so disable it explicitly.
    let mut harness =
        MoveHarness::new_with_features(vec![], vec![FeatureFlag::ML_DSA_44_SIGNATURE]);
    let account = harness.new_account_with_key_pair();

    let private_key = ml_dsa_44::PrivateKey::generate_for_testing();
    let any_public_key = AnyPublicKey::ml_dsa_44(ml_dsa_44::PublicKey::from(&private_key));
    let status = harness.run_transaction_payload(
        &account,
        aptos_stdlib::account_rotate_authentication_key_from_public_key(
            SINGLE_KEY_SCHEME,
            any_public_key.to_bytes(),
        ),
    );
    match status {
        TransactionStatus::Keep(ExecutionStatus::MoveAbort {
            location: AbortLocation::Module(module_id),
            code,
            ..
        }) => {
            assert_eq!(module_id.name().as_str(), "single_key");
            assert_eq!(code, E_PUBLIC_KEY_TYPE_NOT_ENABLED);
        },
        status => panic!("expected a single_key abort, got {:?}", status),
    }
    assert_eq!(on_chain_auth_key(&harness, &account), account.auth_key());
}

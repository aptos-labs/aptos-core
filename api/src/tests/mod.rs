// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

mod account_abstraction_test;
mod accounts_test;
mod blocks_test;
mod converter_test;
mod event_v2_translation_test;
mod events_test;
mod function_value_test;
mod index_test;
mod invalid_post_request_test;
mod ml_dsa_44;
mod modules;
mod multisig_transactions_test;
mod nested_values_test;
mod objects;
mod option_test;
mod public_struct_enum_negative_test;
mod public_struct_enum_test;
mod resource_groups;
mod secp256k1_ecdsa;
mod signed_int_test;
mod simulation_test;
mod slh_dsa_sha2_128s;
mod state_test;
mod string_resource_test;
mod transaction_vector_test;
mod transactions_test;
mod view_function;
mod webauthn_secp256r1_ecdsa;

use aptos_api_test_context::{new_test_context_inner as super_new_test_context, TestContext};
use aptos_config::config::{internal_indexer_db_config::InternalIndexerDBConfig, NodeConfig};
use aptos_sdk::types::LocalAccount;
use std::path::PathBuf;

fn new_test_context(test_name: String) -> TestContext {
    new_test_context_with_config(test_name, NodeConfig::default(), false, false)
}

fn new_test_context_with_config(
    test_name: String,
    mut node_config: NodeConfig,
    use_txn_payload_v2_format: bool,
    use_orderless_transactions: bool,
) -> TestContext {
    node_config.indexer_db_config = InternalIndexerDBConfig::new(true, true, true, 0, true, 10);
    let test_context = super_new_test_context(
        test_name,
        node_config,
        false,
        None,
        use_txn_payload_v2_format,
        use_orderless_transactions,
    );
    let _ = test_context
        .get_indexer_reader()
        .unwrap()
        .wait_for_internal_indexer(0);
    test_context
}

fn new_test_context_with_orderless_flags(
    test_name: String,
    use_txn_payload_v2_format: bool,
    use_orderless_transactions: bool,
) -> TestContext {
    new_test_context_with_config(
        test_name,
        NodeConfig::default(),
        use_txn_payload_v2_format,
        use_orderless_transactions,
    )
}

/// Creates a test context and publishes the `public_struct_enum_test` Move package under a
/// fresh account, returning `(context, account)`.  Every test in
/// `public_struct_enum_test.rs` and `public_struct_enum_negative_test.rs` starts with
/// this same three-line setup.
async fn setup_public_struct_test(
    test_name: String,
    use_txn_payload_v2_format: bool,
    use_orderless_transactions: bool,
) -> (TestContext, LocalAccount) {
    let mut context = new_test_context_with_orderless_flags(
        test_name,
        use_txn_payload_v2_format,
        use_orderless_transactions,
    );
    let mut account = context.create_account().await;
    let account_addr = account.address();
    let named_addresses = vec![("account".to_string(), account_addr)];
    let path = PathBuf::from(std::env!("CARGO_MANIFEST_DIR"))
        .join("src/tests/move/public_struct_enum_test");
    let txn = TestContext::build_package_with_latest_language(path, named_addresses);
    context.publish_package(&mut account, txn).await;
    (context, account)
}

// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

use aptos_cached_packages::aptos_stdlib;
use aptos_crypto::{hash::CryptoHash, PrivateKey};
use aptos_executor::chunk_executor::ChunkExecutor;
use aptos_executor_test_helpers::{
    gen_block_id, gen_ledger_info_with_sigs, get_test_signed_transaction,
    integration_test_impl::{
        create_db_and_executor, test_execution_with_storage_impl, verify_committed_txn_status,
    },
};
use aptos_executor_types::{BlockExecutorTrait, ChunkExecutorTrait};
use aptos_storage_interface::{
    state_store::state_view::db_state_view::DbStateViewAtVersion, DbReaderWriter,
};
use aptos_types::{
    account_config::{aptos_test_root_address, AccountResource, CORE_CODE_ADDRESS},
    block_metadata::BlockMetadata,
    on_chain_config::{AptosVersion, Features, OnChainConfig, ValidatorSet},
    state_store::{state_key::StateKey, MoveResourceExt},
    test_helpers::transaction_test_helpers::TEST_BLOCK_EXECUTOR_ONCHAIN_CONFIG,
    transaction::{
        signature_verified_transaction::into_signature_verified_block, Transaction, WriteSetPayload,
    },
    trusted_state::TrustedState,
    validator_config::ValidatorConfig,
    validator_signer::ValidatorSigner,
};
use aptos_vm::aptos_vm::AptosVMBlockExecutor;
use move_core_types::parser::parse_struct_tag;
use std::{collections::BTreeSet, sync::Arc};

#[test]
fn test_genesis() {
    let path = aptos_temppath::TempPath::new();
    path.create_as_dir().unwrap();
    let genesis = aptos_vm_genesis::test_genesis_transaction();
    let (_, db, _executor, waypoint) = create_db_and_executor(path.path(), &genesis, false);

    let trusted_state = TrustedState::from_epoch_waypoint(waypoint);
    let state_proof = db.reader.get_state_proof(trusted_state.version()).unwrap();

    trusted_state.verify_and_ratchet(&state_proof).unwrap();
    let li = state_proof.latest_ledger_info();
    assert_eq!(li.version(), 0);

    let account_resource_path =
        StateKey::resource_typed::<AccountResource>(&CORE_CODE_ADDRESS).unwrap();
    let (aptos_framework_account_resource, state_proof) = db
        .reader
        .get_state_value_with_proof_by_version(&account_resource_path, 0)
        .unwrap();
    let latest_version = db.reader.get_latest_ledger_info_version().unwrap();
    assert_eq!(latest_version, 0);
    let txn_info = db
        .reader
        .get_transaction_info_iterator(0, 1)
        .unwrap()
        .next()
        .unwrap()
        .unwrap();
    state_proof
        .verify(
            txn_info.state_checkpoint_hash().unwrap(),
            account_resource_path.hash(),
            aptos_framework_account_resource.as_ref(),
        )
        .unwrap();
}

#[test]
#[cfg_attr(feature = "consensus-only-perf-test", ignore)]
fn test_reconfiguration() {
    // When executing a transaction emits a validator set change,
    // storage should propagate the new validator set

    let path = aptos_temppath::TempPath::new();
    path.create_as_dir().unwrap();
    let (genesis, validators) = aptos_vm_genesis::test_genesis_change_set_and_validators(Some(1));
    let genesis_key = &aptos_vm_genesis::GENESIS_KEYPAIR.0;
    let genesis_txn = Transaction::GenesisTransaction(WriteSetPayload::Direct(genesis));
    let (_, db, executor, _waypoint) = create_db_and_executor(path.path(), &genesis_txn, false);
    let parent_block_id = executor.committed_block_id();
    let signer = ValidatorSigner::new(
        validators[0].data.owner_address,
        Arc::new(validators[0].consensus_key.clone()),
    );
    let validator_account = signer.author();

    // test the current keys in the validator's account equals to the key in the validator set
    let state_proof = db.reader.get_state_proof(0).unwrap();
    let current_version = state_proof.latest_ledger_info().version();
    let db_state_view = db
        .reader
        .state_view_at_version(Some(current_version))
        .unwrap();

    assert_eq!(
        ValidatorSet::fetch_config(&db_state_view)
            .unwrap()
            .unwrap()
            .payload()
            .next()
            .unwrap()
            .consensus_public_key(),
        &ValidatorConfig::fetch_move_resource(&db_state_view, &validator_account)
            .unwrap()
            .unwrap()
            .consensus_public_key
    );

    // txn1 = give the validator some money so they can send a tx
    let txn1 = get_test_signed_transaction(
        aptos_test_root_address(),
        /* sequence_number = */ 0,
        genesis_key.clone(),
        genesis_key.public_key(),
        Some(aptos_stdlib::aptos_coin_mint(validator_account, 1_000_000)),
    );
    // txn2 = a dummy block prologue to bump the timer.
    let txn2 = Transaction::BlockMetadata(BlockMetadata::new(
        gen_block_id(1),
        0,
        1,
        validator_account,
        vec![0],
        vec![],
        300000001,
    ));

    // txn3 = set the aptos version for next epoch
    let txn3 = get_test_signed_transaction(
        aptos_test_root_address(),
        /* sequence_number = */ 1,
        genesis_key.clone(),
        genesis_key.public_key(),
        Some(aptos_stdlib::version_set_for_next_epoch(42)),
    );

    let txn4 = get_test_signed_transaction(
        aptos_test_root_address(),
        2,
        genesis_key.clone(),
        genesis_key.public_key(),
        Some(aptos_stdlib::aptos_governance_force_end_epoch_test_only()),
    );

    let txn_block = into_signature_verified_block(vec![txn1, txn2, txn3, txn4]);
    let block_id = gen_block_id(1);
    let vm_output = executor
        .execute_block(
            (block_id, txn_block.clone()).into(),
            parent_block_id,
            TEST_BLOCK_EXECUTOR_ONCHAIN_CONFIG,
        )
        .unwrap();

    // Make sure the execution result sees the reconfiguration
    assert!(
        vm_output.has_reconfiguration(),
        "StateComputeResult does not see a reconfiguration"
    );
    let ledger_info_with_sigs = gen_ledger_info_with_sigs(1, &vm_output, block_id, &[signer]);
    executor
        .commit_blocks(vec![block_id], ledger_info_with_sigs)
        .unwrap();

    let state_proof = db.reader.get_state_proof(0).unwrap();
    let latest_li = state_proof.latest_ledger_info();
    let current_version = latest_li.version();

    let t4 = db
        .reader
        .get_transaction_by_version(4, current_version, /*fetch_events=*/ true)
        .unwrap();
    verify_committed_txn_status(latest_li, &t4, &txn_block[3]).unwrap();

    let db_state_view = db
        .reader
        .state_view_at_version(Some(current_version))
        .unwrap();

    assert_eq!(
        AptosVersion::fetch_config(&db_state_view)
            .unwrap()
            .unwrap()
            .major,
        42
    );
}

#[test]
#[cfg_attr(feature = "consensus-only-perf-test", ignore)]
fn test_execution_with_storage() {
    test_execution_with_storage_impl();
}

#[test]
#[cfg_attr(feature = "consensus-only-perf-test", ignore)]
fn test_epilogue_hotness_survives_state_sync() {
    let (genesis, validators) = aptos_vm_genesis::test_genesis_change_set_and_validators(Some(1));
    let genesis_key = &aptos_vm_genesis::GENESIS_KEYPAIR.0;
    let genesis_txn = Transaction::GenesisTransaction(WriteSetPayload::Direct(genesis));

    let path = aptos_temppath::TempPath::new();
    path.create_as_dir().unwrap();
    let (_, db, executor, _waypoint) = create_db_and_executor(path.path(), &genesis_txn, false);
    let signer = ValidatorSigner::new(
        validators[0].data.owner_address,
        Arc::new(validators[0].consensus_key.clone()),
    );

    // Same as consensus and the chunk executor, take the features from the chain.
    let features = Features::fetch_config(&db.reader.state_view_at_version(Some(0)).unwrap())
        .unwrap()
        .unwrap();
    assert!(features.is_hotness_in_epilogue_enabled());
    let onchain_config = TEST_BLOCK_EXECUTOR_ONCHAIN_CONFIG.with_features(&features);

    let block_id = gen_block_id(1);
    let txns = into_signature_verified_block(vec![
        Transaction::BlockMetadata(BlockMetadata::new(
            block_id,
            1,
            0,
            signer.author(),
            vec![0],
            vec![],
            1,
        )),
        get_test_signed_transaction(
            aptos_test_root_address(),
            /* sequence_number = */ 0,
            genesis_key.clone(),
            genesis_key.public_key(),
            Some(aptos_stdlib::aptos_coin_mint(signer.author(), 1_000_000)),
        ),
    ]);
    let output = executor
        .execute_block(
            (block_id, txns).into(),
            executor.committed_block_id(),
            onchain_config,
        )
        .unwrap();
    let li = gen_ledger_info_with_sigs(1, &output, block_id, &[signer]);
    executor.commit_blocks(vec![block_id], li.clone()).unwrap();
    let version = li.ledger_info().version();

    let epilogue_hotness = |db: &DbReaderWriter| {
        let txn = db
            .reader
            .get_transaction_iterator(version, 1)
            .unwrap()
            .next()
            .unwrap()
            .unwrap();
        let Transaction::BlockEpilogue(payload) = txn else {
            panic!("Expected block epilogue, got: {:?}", txn);
        };
        let write_set = db
            .reader
            .get_write_set_iterator(version, 1)
            .unwrap()
            .next()
            .unwrap()
            .unwrap();
        let hotness: BTreeSet<_> = write_set.hotness_keys().cloned().collect();
        let to_make_hot = payload.try_get_keys_to_make_hot().unwrap();
        assert!(hotness.is_superset(to_make_hot));
        // Only the epilogue reads it, so it comes from the epilogue's execution, not the payload.
        let epilogue_read = StateKey::resource(
            &CORE_CODE_ADDRESS,
            &parse_struct_tag("0x1::stake::PendingTransactionFee").unwrap(),
        )
        .unwrap();
        assert!(!to_make_hot.contains(&epilogue_read));
        assert!(hotness.contains(&epilogue_read));
        hotness
    };
    let expected = epilogue_hotness(&db);
    assert!(!expected.is_empty());

    let txn_list = db
        .reader
        .get_transactions(1, version, version, false)
        .unwrap();
    let output_list = db
        .reader
        .get_transaction_outputs(1, version, version)
        .unwrap();
    for by_execution in [true, false] {
        let path = aptos_temppath::TempPath::new();
        path.create_as_dir().unwrap();
        let (_, synced_db, _, _) = create_db_and_executor(path.path(), &genesis_txn, false);
        let chunk_executor = ChunkExecutor::<AptosVMBlockExecutor>::new(synced_db.clone());
        if by_execution {
            chunk_executor
                .execute_chunk(txn_list.clone(), &li, None)
                .unwrap();
        } else {
            chunk_executor
                .apply_chunk(output_list.clone(), &li, None)
                .unwrap();
        }
        chunk_executor.commit_chunk().unwrap();
        assert_eq!(epilogue_hotness(&synced_db), expected);
    }
}

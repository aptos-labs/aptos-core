#[test_only]
module aptos_framework::pq_network_config_tests {
    use std::features;
    use std::vector;
    use aptos_framework::pq_network_config;
    use aptos_framework::stake;

    const SUITE_X25519_MLKEM768: u16 = 1;
    const SUITE_X25519_MLKEM1024: u16 = 2;
    const MLKEM768_PUBLIC_KEY_LEN: u64 = 1184;
    const MLKEM1024_PUBLIC_KEY_LEN: u64 = 1568;

    fun make_bytes(len: u64, fill: u8): vector<u8> {
        let v = vector::empty<u8>();
        let i = 0;
        while (i < len) {
            v.push_back(fill);
            i += 1;
        };
        v
    }

    fun setup_test_validator(
        aptos_framework: &signer,
        validator: &signer,
        enable_feature: bool,
    ) {
        stake::initialize_for_test(aptos_framework);
        pq_network_config::initialize(aptos_framework);

        let (_sk, pk, pop) = stake::generate_identity();
        stake::initialize_test_validator(&pk, &pop, validator, 100, true, true);

        if (enable_feature) {
            features::change_feature_flags_for_testing(
                aptos_framework,
                vector[features::get_pq_network_config_feature()],
                vector[],
            );
        };
    }

    #[test(aptos_framework = @0x1, validator = @0x123)]
    #[expected_failure(abort_code = 0x30001, location = aptos_framework::pq_network_config)]
    fun test_update_rejected_when_feature_disabled(
        aptos_framework: &signer,
        validator: &signer,
    ) {
        setup_test_validator(aptos_framework, validator, false);
        let pk768 = make_bytes(MLKEM768_PUBLIC_KEY_LEN, 1);
        pq_network_config::update_pq_network_keys(
            validator,
            @0x123,
            vector[SUITE_X25519_MLKEM768],
            vector[pk768],
            vector[],
            vector[],
        );
    }

    #[test(aptos_framework = @0x1, validator = @0x123, intruder = @0x456)]
    #[expected_failure(abort_code = 0x40009, location = aptos_framework::stake)]
    fun test_update_rejected_for_non_operator(
        aptos_framework: &signer,
        validator: &signer,
        intruder: &signer,
    ) {
        setup_test_validator(aptos_framework, validator, true);
        let pk768 = make_bytes(MLKEM768_PUBLIC_KEY_LEN, 1);
        pq_network_config::update_pq_network_keys(
            intruder,
            @0x123,
            vector[SUITE_X25519_MLKEM768],
            vector[pk768],
            vector[],
            vector[],
        );
    }

    #[test(aptos_framework = @0x1, validator = @0x123)]
    #[expected_failure(abort_code = 0x10004, location = aptos_framework::pq_network_config)]
    fun test_update_rejects_invalid_suite(
        aptos_framework: &signer,
        validator: &signer,
    ) {
        setup_test_validator(aptos_framework, validator, true);
        let pk = make_bytes(MLKEM768_PUBLIC_KEY_LEN, 1);
        pq_network_config::update_pq_network_keys(
            validator,
            @0x123,
            vector[99],
            vector[pk],
            vector[],
            vector[],
        );
    }

    #[test(aptos_framework = @0x1, validator = @0x123)]
    #[expected_failure(abort_code = 0x10005, location = aptos_framework::pq_network_config)]
    fun test_update_rejects_wrong_length(
        aptos_framework: &signer,
        validator: &signer,
    ) {
        setup_test_validator(aptos_framework, validator, true);
        let bad_pk = make_bytes(MLKEM768_PUBLIC_KEY_LEN - 1, 1);
        pq_network_config::update_pq_network_keys(
            validator,
            @0x123,
            vector[SUITE_X25519_MLKEM768],
            vector[bad_pk],
            vector[],
            vector[],
        );
    }

    #[test(aptos_framework = @0x1, validator = @0x123)]
    #[expected_failure(abort_code = 0x10003, location = aptos_framework::pq_network_config)]
    fun test_update_rejects_more_than_two_keys(
        aptos_framework: &signer,
        validator: &signer,
    ) {
        setup_test_validator(aptos_framework, validator, true);
        pq_network_config::update_pq_network_keys(
            validator,
            @0x123,
            vector[SUITE_X25519_MLKEM768, SUITE_X25519_MLKEM768, SUITE_X25519_MLKEM768],
            vector[
                make_bytes(MLKEM768_PUBLIC_KEY_LEN, 1),
                make_bytes(MLKEM768_PUBLIC_KEY_LEN, 2),
                make_bytes(MLKEM768_PUBLIC_KEY_LEN, 3),
            ],
            vector[],
            vector[],
        );
    }

    #[test(aptos_framework = @0x1, validator = @0x123)]
    #[expected_failure(abort_code = 0x10006, location = aptos_framework::pq_network_config)]
    fun test_update_rejects_duplicate_keys(
        aptos_framework: &signer,
        validator: &signer,
    ) {
        setup_test_validator(aptos_framework, validator, true);
        let pk = make_bytes(MLKEM768_PUBLIC_KEY_LEN, 7);
        pq_network_config::update_pq_network_keys(
            validator,
            @0x123,
            vector[SUITE_X25519_MLKEM768, SUITE_X25519_MLKEM768],
            vector[pk, pk],
            vector[],
            vector[],
        );
    }

    #[test(aptos_framework = @0x1, validator = @0x123)]
    fun test_update_rotation_and_epoch_snapshot(
        aptos_framework: &signer,
        validator: &signer,
    ) {
        setup_test_validator(aptos_framework, validator, true);

        let pk768 = make_bytes(MLKEM768_PUBLIC_KEY_LEN, 1);
        let pk1024 = make_bytes(MLKEM1024_PUBLIC_KEY_LEN, 2);
        let fn_pk768 = make_bytes(MLKEM768_PUBLIC_KEY_LEN, 3);

        pq_network_config::update_pq_network_keys(
            validator,
            @0x123,
            vector[SUITE_X25519_MLKEM768, SUITE_X25519_MLKEM1024],
            vector[pk768, pk1024],
            vector[SUITE_X25519_MLKEM768],
            vector[fn_pk768],
        );

        // Before epoch boundary, snapshot is still empty.
        assert!(pq_network_config::get_active_validator_count() == 0, 1);

        // After epoch boundary, active validator's PQ keys are published.
        pq_network_config::on_new_epoch_for_test();
        assert!(pq_network_config::get_active_validator_count() == 1, 2);
        let (addr, val_key_len, fn_key_len) = pq_network_config::get_active_validator_info(0);
        assert!(addr == @0x123, 3);
        assert!(val_key_len == 2, 4);
        assert!(fn_key_len == 1, 5);
        assert!(pq_network_config::get_active_validator_suite_id(0, 0) == SUITE_X25519_MLKEM768, 6);
        assert!(pq_network_config::get_active_validator_suite_id(0, 1) == SUITE_X25519_MLKEM1024, 7);

        // Rollback: clearing keys removes validator from next epoch's snapshot.
        pq_network_config::update_pq_network_keys(
            validator,
            @0x123,
            vector[],
            vector[],
            vector[],
            vector[],
        );
        pq_network_config::on_new_epoch_for_test();
        assert!(pq_network_config::get_active_validator_count() == 0, 8);
    }

    #[test(aptos_framework = @0x1, validator = @0x123)]
    fun test_feature_disable_clears_validator_pq_network_set_on_next_epoch(
        aptos_framework: &signer,
        validator: &signer,
    ) {
        setup_test_validator(aptos_framework, validator, true);

        let pk768 = make_bytes(MLKEM768_PUBLIC_KEY_LEN, 9);
        pq_network_config::update_pq_network_keys(
            validator,
            @0x123,
            vector[SUITE_X25519_MLKEM768],
            vector[pk768],
            vector[],
            vector[],
        );
        pq_network_config::on_new_epoch_for_test();
        assert!(pq_network_config::get_active_validator_count() == 1, 1);

        // Governance kill switch: disable PQ_NETWORK_CONFIG and advance epoch.
        features::change_feature_flags_for_testing(
            aptos_framework,
            vector[],
            vector[features::get_pq_network_config_feature()],
        );
        pq_network_config::on_new_epoch_for_test();
        assert!(pq_network_config::get_active_validator_count() == 0, 2);
    }

    #[test(aptos_framework = @0x1, validator = @0x123)]
    fun test_collect_infos_respects_size_limit(
        aptos_framework: &signer,
        validator: &signer,
    ) {
        setup_test_validator(aptos_framework, validator, true);
        pq_network_config::update_pq_network_keys(
            validator,
            @0x123,
            vector[SUITE_X25519_MLKEM768, SUITE_X25519_MLKEM1024],
            vector[make_bytes(MLKEM768_PUBLIC_KEY_LEN, 1), make_bytes(MLKEM1024_PUBLIC_KEY_LEN, 2)],
            vector[SUITE_X25519_MLKEM768],
            vector[make_bytes(MLKEM768_PUBLIC_KEY_LEN, 3)],
        );

        let entry_size = 34 + 3 * 4 + 2 * MLKEM768_PUBLIC_KEY_LEN + MLKEM1024_PUBLIC_KEY_LEN;
        let addrs = vector[@0x123, @0x123, @0x123];

        // Everything fits exactly
        let (count, remaining) = pq_network_config::collect_infos_for_test(addrs, 3 * entry_size);
        assert!(count == 3 && remaining == 0, 1);

        // The last entry is one byte too large and must be skipped rather than aborting
        let (count, remaining) = pq_network_config::collect_infos_for_test(addrs, 3 * entry_size - 1);
        assert!(count == 2 && remaining == entry_size - 1, 2);

        let (count, _) = pq_network_config::collect_infos_for_test(addrs, 0);
        assert!(count == 0, 3);
    }
}

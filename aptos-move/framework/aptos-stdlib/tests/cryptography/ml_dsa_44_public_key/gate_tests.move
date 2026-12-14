#[test_only]
module aptos_std::ml_dsa_44_public_key_gate_tests {
    use aptos_std::ml_dsa_44_public_key_fixtures::ml_dsa_44_any_pk;
    use aptos_std::single_key;
    use std::features;

    #[test(fx = @std)]
    #[expected_failure(abort_code = 0x30003, location = single_key)]
    fun test_ml_dsa_44_public_key_feature_disabled(fx: signer) {
        features::change_feature_flags_for_testing(&fx, vector[], vector[features::get_ml_dsa_44_signature_feature()]);
        single_key::new_public_key_from_bytes(ml_dsa_44_any_pk());
    }
}

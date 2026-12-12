#[test_only]
module aptos_std::pq_public_key_gate_tests {
    use aptos_std::pq_public_key_fixtures::{ml_dsa_44_any_pk, slh_dsa_sha2_128s_any_pk};
    use aptos_std::single_key;
    use std::features;

    #[test(fx = @std)]
    #[expected_failure(abort_code = 0x30003, location = single_key)]
    fun test_slh_dsa_sha2_128s_public_key_feature_disabled(fx: signer) {
        features::change_feature_flags_for_testing(
            &fx,
            vector[features::get_ml_dsa_44_signature_feature()],
            vector[features::get_slh_dsa_sha2_128s_signature_feature()]
        );
        single_key::new_public_key_from_bytes(slh_dsa_sha2_128s_any_pk());
    }

    #[test(fx = @std)]
    #[expected_failure(abort_code = 0x30003, location = single_key)]
    fun test_ml_dsa_44_public_key_feature_disabled(fx: signer) {
        features::change_feature_flags_for_testing(
            &fx,
            vector[features::get_slh_dsa_sha2_128s_signature_feature()],
            vector[features::get_ml_dsa_44_signature_feature()]
        );
        single_key::new_public_key_from_bytes(ml_dsa_44_any_pk());
    }

    #[test(fx = @std)]
    #[expected_failure(abort_code = 0x30003, location = single_key)]
    fun test_ml_dsa_44_feature_checked_before_key_bytes(fx: signer) {
        // With the flag off, the abort happens before the key bytes are read, so even a malformed key gets the
        // not-enabled error rather than a length error.
        features::change_feature_flags_for_testing(&fx, vector[], vector[features::get_ml_dsa_44_signature_feature()]);
        single_key::new_public_key_from_bytes(x"069f0a");
    }
}

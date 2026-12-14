#[test_only]
module aptos_std::ml_dsa_44_public_key_gate_tests {
    use aptos_std::ml_dsa_44_public_key_fixtures::{ed25519_any_pk, ml_dsa_44_any_pk};
    use aptos_std::single_key;
    use std::bcs;
    use std::features;

    #[test(fx = @std)]
    #[expected_failure(abort_code = 0x30003, location = single_key)]
    fun test_ml_dsa_44_public_key_feature_disabled(fx: signer) {
        features::change_feature_flags_for_testing(&fx, vector[], vector[features::get_ml_dsa_44_signature_feature()]);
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

    #[test(fx = @std)]
    fun test_existing_types_parse_with_ml_dsa_44_feature_disabled(fx: signer) {
        features::change_feature_flags_for_testing(&fx, vector[], vector[features::get_ml_dsa_44_signature_feature()]);
        let ed25519_pk = single_key::new_public_key_from_bytes(ed25519_any_pk());
        assert!(bcs::to_bytes(&ed25519_pk) == ed25519_any_pk(), 1);
        let keyless_pk = single_key::new_public_key_from_bytes(
            x"031b68747470733a2f2f6163636f756e74732e676f6f676c652e636f6d2086bc0a0a825eb6337ca1e8a3157e490eac8df23d5cef25d9641ad5e7edc1d514"
        );
        assert!(single_key::is_keyless_or_federated_keyless_public_key(&keyless_pk), 2);
    }
}

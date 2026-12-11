#[test_only]
module aptos_std::pq_public_key_gate_scope_tests {
    use aptos_std::pq_public_key_fixtures::{
        ed25519_any_pk, ml_dsa_44_any_pk, ml_dsa_44_auth_key, slh_dsa_sha2_128s_any_pk, slh_dsa_sha2_128s_auth_key
    };
    use aptos_std::single_key;
    use std::bcs;
    use std::features;

    #[test(fx = @std)]
    fun test_slh_dsa_sha2_128s_feature_disabled_other_types_parse(fx: signer) {
        features::change_feature_flags_for_testing(
            &fx,
            vector[features::get_ml_dsa_44_signature_feature()],
            vector[features::get_slh_dsa_sha2_128s_signature_feature()]
        );
        let ml_dsa_pk = single_key::new_public_key_from_bytes(ml_dsa_44_any_pk());
        assert!(ml_dsa_pk.to_authentication_key() == ml_dsa_44_auth_key(), 1);
        let ed25519_pk = single_key::new_public_key_from_bytes(ed25519_any_pk());
        assert!(bcs::to_bytes(&ed25519_pk) == ed25519_any_pk(), 2);
    }

    #[test(fx = @std)]
    fun test_ml_dsa_44_feature_disabled_other_types_parse(fx: signer) {
        features::change_feature_flags_for_testing(
            &fx,
            vector[features::get_slh_dsa_sha2_128s_signature_feature()],
            vector[features::get_ml_dsa_44_signature_feature()]
        );
        let slh_dsa_pk = single_key::new_public_key_from_bytes(slh_dsa_sha2_128s_any_pk());
        assert!(slh_dsa_pk.to_authentication_key() == slh_dsa_sha2_128s_auth_key(), 1);
        let ed25519_pk = single_key::new_public_key_from_bytes(ed25519_any_pk());
        assert!(bcs::to_bytes(&ed25519_pk) == ed25519_any_pk(), 2);
    }

    #[test(fx = @std)]
    fun test_existing_types_parse_with_pq_features_disabled(fx: signer) {
        features::change_feature_flags_for_testing(
            &fx,
            vector[],
            vector[features::get_slh_dsa_sha2_128s_signature_feature(), features::get_ml_dsa_44_signature_feature()]
        );
        let ed25519_pk = single_key::new_public_key_from_bytes(ed25519_any_pk());
        assert!(bcs::to_bytes(&ed25519_pk) == ed25519_any_pk(), 1);
        let keyless_pk = single_key::new_public_key_from_bytes(
            x"031b68747470733a2f2f6163636f756e74732e676f6f676c652e636f6d2086bc0a0a825eb6337ca1e8a3157e490eac8df23d5cef25d9641ad5e7edc1d514"
        );
        assert!(single_key::is_keyless_or_federated_keyless_public_key(&keyless_pk), 2);
    }
}

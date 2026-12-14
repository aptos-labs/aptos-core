#[test_only]
module aptos_std::ml_dsa_44_any_public_key_tests {
    use aptos_std::ml_dsa_44;
    use aptos_std::ml_dsa_44_public_key_fixtures::{
        enable_ml_dsa_44_public_keys, ml_dsa_44_any_pk, ml_dsa_44_auth_key
    };
    use aptos_std::single_key;
    use std::bcs;

    #[test(fx = @std)]
    fun test_ml_dsa_44_public_key(fx: signer) {
        enable_ml_dsa_44_public_keys(&fx);
        let any_pk = single_key::new_public_key_from_bytes(ml_dsa_44_any_pk());
        // Serializing it again gives back the Rust encoding, so the variant index is 6.
        assert!(bcs::to_bytes(&any_pk) == ml_dsa_44_any_pk(), 1);
        assert!(!single_key::is_keyless_or_federated_keyless_public_key(&any_pk), 2);
        assert!(any_pk.to_authentication_key() == ml_dsa_44_auth_key(), 3);

        let raw_pk = ml_dsa_44_any_pk().slice(3, 1315);
        assert!(ml_dsa_44::new_public_key_from_bytes(raw_pk).public_key_to_bytes() == raw_pk, 4);
    }

    #[test]
    #[expected_failure(abort_code = 0x10001, location = ml_dsa_44)]
    fun test_ml_dsa_44_public_key_one_byte_short() {
        // The raw 1312-byte key without its last byte: 1311 bytes.
        ml_dsa_44::new_public_key_from_bytes(ml_dsa_44_any_pk().slice(3, 1314));
    }
}

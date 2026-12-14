#[test_only]
module aptos_std::ml_dsa_44_signature_verify_tests {
    use aptos_std::ml_dsa_44;
    use aptos_std::ml_dsa_44_signature_fixtures::{
        golden_message, golden_public_key, golden_signature, set_ml_dsa_44_natives
    };

    #[test(fx = @std)]
    fun test_golden_signature_verifies(fx: signer) {
        set_ml_dsa_44_natives(&fx, true);
        let sig = ml_dsa_44::new_signature_from_bytes(golden_signature());
        let pk = ml_dsa_44::new_public_key_from_bytes(golden_public_key());
        assert!(ml_dsa_44::signature_verify(&sig, &pk, golden_message()), 1);
        assert!(sig.signature_to_bytes() == golden_signature(), 2);
    }

    #[test(fx = @std)]
    fun test_golden_signature_fails_on_other_message(fx: signer) {
        set_ml_dsa_44_natives(&fx, true);
        let sig = ml_dsa_44::new_signature_from_bytes(golden_signature());
        let pk = ml_dsa_44::new_public_key_from_bytes(golden_public_key());
        assert!(!ml_dsa_44::signature_verify(&sig, &pk, b"hello aptos!"), 1);
    }

    #[test]
    #[expected_failure(abort_code = 0x10002, location = ml_dsa_44)]
    fun test_signature_one_byte_short() {
        // The golden signature without its last byte: 2419 bytes.
        ml_dsa_44::new_signature_from_bytes(golden_signature().slice(0, 2419));
    }
}

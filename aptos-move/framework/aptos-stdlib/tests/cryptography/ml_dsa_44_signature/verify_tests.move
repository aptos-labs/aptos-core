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

    #[test(fx = @std)]
    fun test_generated_key_signs_and_verifies(fx: signer) {
        set_ml_dsa_44_natives(&fx, true);
        let (sk, pk) = ml_dsa_44::generate_keys();
        let sig = ml_dsa_44::sign_arbitrary_bytes(&sk, b"hello aptos");
        assert!(ml_dsa_44::signature_verify(&sig, &pk, b"hello aptos"), 1);
        assert!(!ml_dsa_44::signature_verify(&sig, &pk, b"hello aptos!"), 2);

        // Signing is randomized: a second signature on the same message differs, and also verifies.
        let sig2 = ml_dsa_44::sign_arbitrary_bytes(&sk, b"hello aptos");
        assert!(sig2.signature_to_bytes() != sig.signature_to_bytes(), 3);
        assert!(ml_dsa_44::signature_verify(&sig2, &pk, b"hello aptos"), 4);

        // Another key pair's public key does not verify it.
        let (_, other_pk) = ml_dsa_44::generate_keys();
        assert!(other_pk.public_key_to_bytes() != pk.public_key_to_bytes(), 5);
        assert!(!ml_dsa_44::signature_verify(&sig, &other_pk, b"hello aptos"), 6);
    }

    #[test]
    #[expected_failure(abort_code = 0x10002, location = ml_dsa_44)]
    fun test_signature_one_byte_short() {
        // The golden signature without its last byte: 2419 bytes.
        ml_dsa_44::new_signature_from_bytes(golden_signature().slice(0, 2419));
    }
}

#[test_only]
module aptos_std::ml_dsa_44_signature_gate_tests {
    use aptos_std::ml_dsa_44;
    use aptos_std::ml_dsa_44_signature_fixtures::{
        golden_message, golden_public_key, golden_signature, set_ml_dsa_44_natives
    };

    #[test(fx = @std)]
    #[expected_failure(abort_code = 0x30003, location = ml_dsa_44)]
    fun test_verify_aborts_when_feature_disabled(fx: signer) {
        // ML_DSA_44_NATIVES is in the default feature set, so disable it explicitly.
        set_ml_dsa_44_natives(&fx, false);
        let sig = ml_dsa_44::new_signature_from_bytes(golden_signature());
        let pk = ml_dsa_44::new_public_key_from_bytes(golden_public_key());
        ml_dsa_44::signature_verify(&sig, &pk, golden_message());
    }
}

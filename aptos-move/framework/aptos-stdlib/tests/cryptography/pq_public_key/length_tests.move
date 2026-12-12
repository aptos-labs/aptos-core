#[test_only]
module aptos_std::pq_public_key_length_tests {
    use aptos_std::ml_dsa_44;
    use aptos_std::pq_public_key_fixtures::{enable_pq_public_keys, repeat_byte};
    use aptos_std::single_key;
    use aptos_std::slh_dsa_sha2_128s;

    #[test(fx = @std)]
    #[expected_failure(abort_code = 0x10001, location = slh_dsa_sha2_128s)]
    fun test_slh_dsa_sha2_128s_public_key_too_short(fx: signer) {
        enable_pq_public_keys(&fx);
        // Type 5, ULEB128 length 31, then 31 bytes.
        let bytes = x"051f";
        bytes.append(repeat_byte(0x12, 31));
        single_key::new_public_key_from_bytes(bytes);
    }

    #[test(fx = @std)]
    #[expected_failure(abort_code = 0x10001, location = slh_dsa_sha2_128s)]
    fun test_slh_dsa_sha2_128s_public_key_too_long(fx: signer) {
        enable_pq_public_keys(&fx);
        // Type 5, ULEB128 length 33, then 33 bytes.
        let bytes = x"0521";
        bytes.append(repeat_byte(0x12, 33));
        single_key::new_public_key_from_bytes(bytes);
    }

    #[test(fx = @std)]
    #[expected_failure(abort_code = 0x10001, location = ml_dsa_44)]
    fun test_ml_dsa_44_public_key_too_short(fx: signer) {
        enable_pq_public_keys(&fx);
        // Type 6, ULEB128 length 1311 (0x9f0a), then 1311 bytes.
        let bytes = x"069f0a";
        bytes.append(repeat_byte(0x44, 1311));
        single_key::new_public_key_from_bytes(bytes);
    }

    #[test(fx = @std)]
    #[expected_failure(abort_code = 0x10001, location = ml_dsa_44)]
    fun test_ml_dsa_44_public_key_too_long(fx: signer) {
        enable_pq_public_keys(&fx);
        // Type 6, ULEB128 length 1313 (0xa10a), then 1313 bytes.
        let bytes = x"06a10a";
        bytes.append(repeat_byte(0x44, 1313));
        single_key::new_public_key_from_bytes(bytes);
    }
}

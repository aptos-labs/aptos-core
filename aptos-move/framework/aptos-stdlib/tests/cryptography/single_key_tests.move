#[test_only]
module aptos_std::single_key_tests {
    use aptos_std::single_key;
    use aptos_std::slh_dsa_sha2_128s;

    #[test]
    #[expected_failure(abort_code = 0x10002, location = single_key)]
    fun test_deserialize_fails_for_extra_bytes() {
        let pk_bytes: vector<u8> = x"031b68747470733a2f2f6163636f756e74732e676f6f676c652e636f6d2086bc0a0a825eb6337ca1e8a3157e490eac8df23d5cef25d9641ad5e7edc1d514";
        pk_bytes.push_back(0x01);
        let _any_pk = single_key::new_public_key_from_bytes(pk_bytes);
    }

    #[test]
    fun test_get_authentication_key() {
        let pk_bytes: vector<u8> = x"031b68747470733a2f2f6163636f756e74732e676f6f676c652e636f6d2086bc0a0a825eb6337ca1e8a3157e490eac8df23d5cef25d9641ad5e7edc1d514";
        let any_pk = single_key::new_public_key_from_bytes(pk_bytes);
        assert!(
            any_pk.to_authentication_key() == x"69d542afebf0387b5e4fcb447b79e3fa9b9aaadba4697b51b90b8d7b9649d159",
            std::error::invalid_state(1)
        );
    }

    #[test]
    fun test_slh_dsa_sha2_128s_roundtrip_and_authentication_key() {
        let pk_bytes: vector<u8> = x"0520000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f";
        let any_pk = single_key::new_public_key_from_bytes(pk_bytes);
        assert!(std::bcs::to_bytes(&any_pk) == pk_bytes);
        assert!(!single_key::is_keyless_or_federated_keyless_public_key(&any_pk));

        let slh_pk = slh_dsa_sha2_128s::new_public_key_from_bytes(x"000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f");
        assert!(single_key::from_slh_dsa_sha2_128s_public_key(slh_pk) == any_pk);

        assert!(
            any_pk.to_authentication_key() == x"b1315d771cda0499886795f59360be9e15dec99cb21248da2765632184887d2a"
        );
    }

    #[test]
    #[expected_failure(abort_code = 0x10001, location = slh_dsa_sha2_128s)]
    fun test_slh_dsa_sha2_128s_wrong_length_fails() {
        // Length prefix 31 instead of 32.
        let pk_bytes: vector<u8> = x"051f000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e";
        let _any_pk = single_key::new_public_key_from_bytes(pk_bytes);
    }
}

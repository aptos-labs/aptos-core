#[test_only]
module aptos_std::multi_key_tests {
    use aptos_std::single_key;
    use aptos_std::multi_key;
    use aptos_std::ml_dsa_44_public_key_fixtures;
    use std::bcs;
    use std::features;

    /// A 2-of-2 MultiKey [Ed25519, ML-DSA-44]: `bcs::to_bytes(&MultiKey)` from the Rust implementation, with the
    /// Ed25519 key from `Ed25519PrivateKey::try_from(&[0x25u8; 32][..])` and the ML-DSA-44 key from
    /// `ml_dsa_44::PrivateKey::try_from(&[0x44u8; 32][..])`. Its authentication key in the test below is
    /// `AuthenticationKey::multi_key(..)` from Rust.
    const ED25519_AND_ML_DSA_44_MULTI_KEY: vector<u8> = x"020020bed7d2ab668da3efad613998f06f7abf7875f3a6b7677a9f3ce947d77d7760a606a00a07e3ccae024193641e8004af70090845943eefd5679feb13e5d4419a88b3055b6b02ec394eb70fb9764bf46ba6155d44018bd0566dc3dc5ff84a8f03473f8af5a0c17b09e9e4f0b96137ada56d253d2333cbd287084aa5c86a4b68fe66c30648044cc5615ce01981362ffd807c0209299c8c82afb0ab77e1d07eba0a49a88b33096a290f59a4829c9373501c7778c63d2c02b600e0a9ac3a52b934ae09e83acc956abff541b443b7b789e2d4883f9cf61d96978244e5f574edf636395d15d66e97a2e7c08392883fb1bf3602c17b2c97635f10ae510af0b9e2746ac7066127982d3b2f4075f51b923293ca29aaf0fe9c910e420032b5416924b85770cb9ae98e906f1f1b1f564dbd3a1338917721fbcbdda257db4f243ee1cb543b86496e65a5dbed4c159ba410d7235977350d655174f979d2e8fd4205ee4486c06391c9dd50a651e4ad74082f8c106130a81f17dca82c2c82cadee84dd2f246fe2e86c043dee888e55686424f2eaa09a4b406dc6606117a66d41a0cd10945d69afb5e01b89ec23cb68f45cd8936ad0ec54fa9046d463dc1db7c00cb6ff9a29c52e1d01f7664387d48a0e85d7ade5bebc0d93182fbf57bdc95db4b3ba482e446b0a00e6bc06c0768b35d67287af9c7231faf01878a4f6973dcf5362d15c91eab85025980d0859015e04b783dab96f0447f1e8216124bae04732197025bdd7989ef0b605300a5e30dbf6e3b8b2de454619a522df2f9bf568a721696ebea30242079e19e0410e1f3e284953a1f7d610fb623feabd2b79e7cf95640fb0a52aea7e1637ff0c2b3dd45567f12cf4e4bb7e1b24da8989d57888be918a75853fe05daed921581afbb008f27950f13198aca09afbf65816e5c1a741ecff8c535df42e955374ed70f0e658c727035fd72e729a02fed6451fc1d2687449f3d25fef7d7922c3b2b6b63f90c21ca5c42edf460b0138f853c538d9fd1580617120c4ab7818b2c4d7a5fcbf944098f284ab2d537bbb42fa77c4420d01426753c0f37b444f1828499de12f843db9bb4cbc045c60869f65a87cb9b913543700e2d86e77c8fe423c5b495e33b75f6b0a27cbdfaf018a06c22c8fd350d29fd1dc7b33dd2f6cfc84593cef7f4fbadee155b1f989ded020e069b13fd56bfd6c68d1703699e8b738c353b1bc6d40204a23c0cecae5c1a7a7518b37aed9196ac60ee679e24abc758f3910df4bed5c6e2eefc695fe285af51bf2e206df71ab8b9f985f378d6060ecbda685e735a11298aac7c34b314dec5f1ac84c7b1668a17ff5a93d4180448b3adc8d271f85b04a0ade6b64b9d485cdba43a6e85b93396fb95f610138f5b60959a7ef83671229a7fd6df2744bbfc81f5e311acc3003d560f5db2e0b8205478ac07c2a629d2cd8d7d6311fdbc3aaa8ed14ed3b34844c93a7015662cea2d6c410b1d82aa3946a4d07607346eb8327ec997a3c79cdba43153bde20fc6661d1e1e22187a847af6e195409e3a3cf52f95ca2288326d509c8ef83b644a7b47a4a6ae8b1361c63bbd5b82c36a2fb6325de54125af27a2acca6501a33866d7de8cccdda6ea6f9af8b7dcbcc4097429718f72c8f232cc28c5c1e4019db2cbf592645a2a5a99a6b1dab22b945e401e0d697f61d9dc988f7a0d54375d21428d795d75948f0bba3a89504d7d516b71659d4ce0989ebec6037581b537631a9d24a6b627495df2ddc20f59411df820ddd996f478a8b6fab144dd2c43f10cebfbd123c5d126ef1a7189d8472ff08f88709cf2de2574e10560f4519afd3bda9353b30ff019c058e2938d8cf8d92f9b189f3e49d00fa7dd73d8c755ae929abd8be90b16a5217cd99408653aacea7e4375446f02";

    #[test]
    fun test_construct_multi_key() {
        let pk1 = single_key::new_public_key_from_bytes(x"0020aa9b5e7acc48169fdc3809b614532a5a675cf7d4c80cd4aea732b47e328bda1a");
        let pk2 = single_key::new_public_key_from_bytes(x"0020bd182d6e3f4ad1daf0d94e53daaece63ebd571d8a8e0098a02a4c0b4ecc7c99e");
        let multi_key = multi_key::new_multi_key_from_single_keys(vector[pk1, pk2], 1);
        let mk_bytes: vector<u8> = x"020020aa9b5e7acc48169fdc3809b614532a5a675cf7d4c80cd4aea732b47e328bda1a0020bd182d6e3f4ad1daf0d94e53daaece63ebd571d8a8e0098a02a4c0b4ecc7c99e01";
        assert!(bcs::to_bytes(&multi_key) == mk_bytes);
    }

    #[test]
    #[expected_failure(abort_code = 0x10003, location = multi_key)]
    fun test_construct_multi_key_bad_input_signatures_required_too_large() {
        let pk1 = single_key::new_public_key_from_bytes(x"0020aa9b5e7acc48169fdc3809b614532a5a675cf7d4c80cd4aea732b47e328bda1a");
        let pk2 = single_key::new_public_key_from_bytes(x"0020bd182d6e3f4ad1daf0d94e53daaece63ebd571d8a8e0098a02a4c0b4ecc7c99e");
        let _multi_key = multi_key::new_multi_key_from_single_keys(vector[pk1, pk2], 3);
    }

    #[test]
    #[expected_failure(abort_code = 0x10001, location = multi_key)]
    fun test_construct_multi_key_bad_input_no_keys() {
        let _multi_key = multi_key::new_multi_key_from_single_keys(vector[], 1);
    }

    #[test]
    fun test_construct_multi_key_from_bytes() {
        let mk_bytes: vector<u8> = x"020020aa9b5e7acc48169fdc3809b614532a5a675cf7d4c80cd4aea732b47e328bda1a0020bd182d6e3f4ad1daf0d94e53daaece63ebd571d8a8e0098a02a4c0b4ecc7c99e01";
        let multi_key = multi_key::new_public_key_from_bytes(mk_bytes);
        assert!(bcs::to_bytes(&multi_key) == mk_bytes, std::error::invalid_state(1));
    }

    #[test]
    #[expected_failure(abort_code = 0x10004, location = multi_key)]
    fun test_construct_multi_key_from_bytes_bad_input_extra_bytes() {
        let mk_bytes: vector<u8> = x"020020aa9b5e7acc48169fdc3809b614532a5a675cf7d4c80cd4aea732b47e328bda1a0020bd182d6e3f4ad1daf0d94e53daaece63ebd571d8a8e0098a02a4c0b4ecc7c99e01";
        mk_bytes.push_back(0x01);
        let _multi_key = multi_key::new_public_key_from_bytes(mk_bytes);
    }

    #[test(fx = @std)]
    fun test_ed25519_and_ml_dsa_44_multi_key(fx: signer) {
        ml_dsa_44_public_key_fixtures::enable_ml_dsa_44_public_keys(&fx);
        let mk_bytes = ED25519_AND_ML_DSA_44_MULTI_KEY;
        let multi_key = multi_key::new_public_key_from_bytes(mk_bytes);
        assert!(bcs::to_bytes(&multi_key) == mk_bytes, 1);
        assert!(multi_key.to_authentication_key() == x"114a306f0a70e9b5f1b32afc9c7eb586e768f30f0d32428b5c174e31e07ffb7b", 2);
    }

    #[test(fx = @std)]
    #[expected_failure(abort_code = 0x30003, location = single_key)]
    fun test_ed25519_and_ml_dsa_44_multi_key_feature_disabled(fx: signer) {
        // MultiKey parsing goes through `single_key`, so it rejects ML-DSA-44 keys while the flag is off.
        features::change_feature_flags_for_testing(&fx, vector[], vector[features::get_ml_dsa_44_signature_feature()]);
        multi_key::new_public_key_from_bytes(ED25519_AND_ML_DSA_44_MULTI_KEY);
    }

    #[test]
    fun test_get_authentication_key() {
        let mk_bytes: vector<u8> = x"02031b68747470733a2f2f6163636f756e74732e676f6f676c652e636f6d2086bc0a0a825eb6337ca1e8a3157e490eac8df23d5cef25d9641ad5e7edc1d51400205da515f392de68080051559c9d9898f5feb377f0b0f15d43fd01c98f0a63b0d801";
        let multi_key = multi_key::new_public_key_from_bytes(mk_bytes);
        assert!(
            multi_key.to_authentication_key() == x"c7ab91daf558b00b1f81207b702349a74029dddfbf0e99d54b3d7675714a61de",
        );
    }

    #[test]
    fun test_ed25519_and_slh_dsa_sha2_128s_multi_key() {
        let mk_bytes: vector<u8> = x"020020aa9b5e7acc48169fdc3809b614532a5a675cf7d4c80cd4aea732b47e328bda1a0520000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f02";
        let multi_key = multi_key::new_public_key_from_bytes(mk_bytes);
        assert!(bcs::to_bytes(&multi_key) == mk_bytes);
        assert!(
            multi_key.to_authentication_key() == x"66673ab68880cfcc529c0e720f802bb0b273961fbf1a58205a7ad34642c56639",
        );
    }
}

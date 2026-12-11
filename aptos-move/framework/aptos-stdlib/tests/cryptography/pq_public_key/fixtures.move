#[test_only]
module aptos_std::pq_public_key_fixtures {
    use std::features;

    // The post-quantum vectors below were produced by the Rust implementation, from these deterministic keys:
    //  - SLH-DSA-SHA2-128s: `slh_dsa_sha2_128s::PrivateKey::try_from(&[0x12u8; 48][..])`
    //  - ML-DSA-44: `ml_dsa_44::PrivateKey::try_from(&[0x44u8; 32][..])` (the 32-byte FIPS 204 seed)
    // The `*_ANY_PK` constants are `bcs::to_bytes(&AnyPublicKey::..)` and the `*_AUTH_KEY` constants are
    // `AuthenticationKey::any_key(AnyPublicKey::..)`, both from `aptos_types::transaction::authenticator`.

    /// `AnyPublicKey::SlhDsa_Sha2_128s`: variant index 5, ULEB128 length 32 (0x20), then the 32-byte public key.
    const SLH_DSA_SHA2_128S_ANY_PK: vector<u8> = x"0520121212121212121212121212121212127e32a41484c64b268053059d69f2ca68";
    const SLH_DSA_SHA2_128S_AUTH_KEY: vector<u8> = x"238bbce8415a68c0d7fadd5ceb3a332b9a453034c81c3e19dab66af4b60a3449";

    /// `AnyPublicKey::MlDsa44`: variant index 6, ULEB128 length 1312 (0xa00a), then the 1312-byte public key.
    const ML_DSA_44_ANY_PK: vector<u8> = x"06a00a07e3ccae024193641e8004af70090845943eefd5679feb13e5d4419a88b3055b6b02ec394eb70fb9764bf46ba6155d44018bd0566dc3dc5ff84a8f03473f8af5a0c17b09e9e4f0b96137ada56d253d2333cbd287084aa5c86a4b68fe66c30648044cc5615ce01981362ffd807c0209299c8c82afb0ab77e1d07eba0a49a88b33096a290f59a4829c9373501c7778c63d2c02b600e0a9ac3a52b934ae09e83acc956abff541b443b7b789e2d4883f9cf61d96978244e5f574edf636395d15d66e97a2e7c08392883fb1bf3602c17b2c97635f10ae510af0b9e2746ac7066127982d3b2f4075f51b923293ca29aaf0fe9c910e420032b5416924b85770cb9ae98e906f1f1b1f564dbd3a1338917721fbcbdda257db4f243ee1cb543b86496e65a5dbed4c159ba410d7235977350d655174f979d2e8fd4205ee4486c06391c9dd50a651e4ad74082f8c106130a81f17dca82c2c82cadee84dd2f246fe2e86c043dee888e55686424f2eaa09a4b406dc6606117a66d41a0cd10945d69afb5e01b89ec23cb68f45cd8936ad0ec54fa9046d463dc1db7c00cb6ff9a29c52e1d01f7664387d48a0e85d7ade5bebc0d93182fbf57bdc95db4b3ba482e446b0a00e6bc06c0768b35d67287af9c7231faf01878a4f6973dcf5362d15c91eab85025980d0859015e04b783dab96f0447f1e8216124bae04732197025bdd7989ef0b605300a5e30dbf6e3b8b2de454619a522df2f9bf568a721696ebea30242079e19e0410e1f3e284953a1f7d610fb623feabd2b79e7cf95640fb0a52aea7e1637ff0c2b3dd45567f12cf4e4bb7e1b24da8989d57888be918a75853fe05daed921581afbb008f27950f13198aca09afbf65816e5c1a741ecff8c535df42e955374ed70f0e658c727035fd72e729a02fed6451fc1d2687449f3d25fef7d7922c3b2b6b63f90c21ca5c42edf460b0138f853c538d9fd1580617120c4ab7818b2c4d7a5fcbf944098f284ab2d537bbb42fa77c4420d01426753c0f37b444f1828499de12f843db9bb4cbc045c60869f65a87cb9b913543700e2d86e77c8fe423c5b495e33b75f6b0a27cbdfaf018a06c22c8fd350d29fd1dc7b33dd2f6cfc84593cef7f4fbadee155b1f989ded020e069b13fd56bfd6c68d1703699e8b738c353b1bc6d40204a23c0cecae5c1a7a7518b37aed9196ac60ee679e24abc758f3910df4bed5c6e2eefc695fe285af51bf2e206df71ab8b9f985f378d6060ecbda685e735a11298aac7c34b314dec5f1ac84c7b1668a17ff5a93d4180448b3adc8d271f85b04a0ade6b64b9d485cdba43a6e85b93396fb95f610138f5b60959a7ef83671229a7fd6df2744bbfc81f5e311acc3003d560f5db2e0b8205478ac07c2a629d2cd8d7d6311fdbc3aaa8ed14ed3b34844c93a7015662cea2d6c410b1d82aa3946a4d07607346eb8327ec997a3c79cdba43153bde20fc6661d1e1e22187a847af6e195409e3a3cf52f95ca2288326d509c8ef83b644a7b47a4a6ae8b1361c63bbd5b82c36a2fb6325de54125af27a2acca6501a33866d7de8cccdda6ea6f9af8b7dcbcc4097429718f72c8f232cc28c5c1e4019db2cbf592645a2a5a99a6b1dab22b945e401e0d697f61d9dc988f7a0d54375d21428d795d75948f0bba3a89504d7d516b71659d4ce0989ebec6037581b537631a9d24a6b627495df2ddc20f59411df820ddd996f478a8b6fab144dd2c43f10cebfbd123c5d126ef1a7189d8472ff08f88709cf2de2574e10560f4519afd3bda9353b30ff019c058e2938d8cf8d92f9b189f3e49d00fa7dd73d8c755ae929abd8be90b16a5217cd99408653aacea7e4375446f";
    const ML_DSA_44_AUTH_KEY: vector<u8> = x"3d194178566c953b93053869d98e6d2faebaea5b706802bfb0a5b11b7fefb886";

    /// `AnyPublicKey::Ed25519`: variant index 0, ULEB128 length 32, then the public key of
    /// `Ed25519PrivateKey::try_from(&[0x25u8; 32][..])`.
    const ED25519_ANY_PK: vector<u8> = x"0020bed7d2ab668da3efad613998f06f7abf7875f3a6b7677a9f3ce947d77d7760a6";

    public fun slh_dsa_sha2_128s_any_pk(): vector<u8> { SLH_DSA_SHA2_128S_ANY_PK }

    public fun slh_dsa_sha2_128s_auth_key(): vector<u8> { SLH_DSA_SHA2_128S_AUTH_KEY }

    public fun ml_dsa_44_any_pk(): vector<u8> { ML_DSA_44_ANY_PK }

    public fun ml_dsa_44_auth_key(): vector<u8> { ML_DSA_44_AUTH_KEY }

    public fun ed25519_any_pk(): vector<u8> { ED25519_ANY_PK }

    /// Enables the feature flags that let `single_key` parse SLH-DSA-SHA2-128s and ML-DSA-44 public keys.
    public fun enable_pq_public_keys(fx: &signer) {
        features::change_feature_flags_for_testing(
            fx,
            vector[features::get_slh_dsa_sha2_128s_signature_feature(), features::get_ml_dsa_44_signature_feature()],
            vector[]
        );
    }

    /// `len` copies of `byte`, for building malformed keys.
    public fun repeat_byte(byte: u8, len: u64): vector<u8> {
        let bytes = vector[];
        for (i in 0..len) {
            bytes.push_back(byte);
        };
        bytes
    }
}

/// This module implements the ML-DSA-44 post-quantum signature scheme (FIPS 204): its public key and signature types,
/// and verification of signatures over arbitrary bytes. The public key type also lets ML-DSA-44 keys be represented in
/// `single_key::AnyPublicKey` and `multi_key::MultiKey`.
///
/// Verification is pure ML-DSA (not HashML-DSA) with an empty context string, the same as for ML-DSA-44 transaction
/// signatures. It is available once the `ML_DSA_44_NATIVES` feature flag is on and the gas schedule is at gas feature
/// version 57 or later, which prices the native.
///
/// The message is verified exactly as given, with no domain separation. Applications must make sure that what they
/// ask users to sign cannot be mistaken for another application's messages, or for an Aptos transaction's signing
/// message (a `CryptoHasher` seed followed by BCS bytes).

module aptos_std::ml_dsa_44 {
    use std::features;

    /// Wrong number of bytes were given as input when deserializing an ML-DSA-44 public key.
    const E_WRONG_PUBKEY_SIZE: u64 = 1;

    /// Wrong number of bytes were given as input when deserializing an ML-DSA-44 signature.
    const E_WRONG_SIGNATURE_SIZE: u64 = 2;

    /// The native function for signature verification is not enabled yet: the `ML_DSA_44_NATIVES` feature flag is off,
    /// or the gas schedule is below gas feature version 57.
    const E_NATIVE_FUN_NOT_AVAILABLE: u64 = 3;

    /// The size of a serialized ML-DSA-44 public key, in bytes: rho (32 bytes) followed by the packed t1 (1280 bytes).
    const PUBLIC_KEY_NUM_BYTES: u64 = 1312;

    /// The size of a serialized ML-DSA-44 signature, in bytes: the commitment hash (32 bytes), the packed z (2304 bytes)
    /// and the hint (84 bytes).
    const SIGNATURE_NUM_BYTES: u64 = 2420;

    /// A 1312-byte ML-DSA-44 public key. Every 1312-byte string decodes to a public key, so the length is the only
    /// thing to check.
    struct PublicKey has copy, drop, store {
        bytes: vector<u8>
    }

    /// A purported 2420-byte ML-DSA-44 signature. Only its length is checked here; `signature_verify` checks the rest.
    struct Signature has copy, drop, store {
        bytes: vector<u8>
    }

    #[test_only]
    /// An ML-DSA-44 private key for signing in tests: its 32-byte FIPS 204 key-generation seed.
    struct SecretKey has drop {
        bytes: vector<u8>
    }

    /// Parses the input 1312 bytes as an ML-DSA-44 public key.
    public fun new_public_key_from_bytes(bytes: vector<u8>): PublicKey {
        assert!(bytes.length() == PUBLIC_KEY_NUM_BYTES, std::error::invalid_argument(E_WRONG_PUBKEY_SIZE));
        PublicKey { bytes }
    }

    /// Serializes a PublicKey struct to 1312 bytes.
    public fun public_key_to_bytes(self: &PublicKey): vector<u8> {
        self.bytes
    }

    /// Parses the input 2420 bytes as a purported ML-DSA-44 signature.
    public fun new_signature_from_bytes(bytes: vector<u8>): Signature {
        assert!(bytes.length() == SIGNATURE_NUM_BYTES, std::error::invalid_argument(E_WRONG_SIGNATURE_SIZE));
        Signature { bytes }
    }

    /// Serializes a Signature struct to 2420 bytes.
    public fun signature_to_bytes(self: &Signature): vector<u8> {
        self.bytes
    }

    /// Returns true if `signature` is a valid ML-DSA-44 signature on `message` under `public_key` (pure ML-DSA, empty
    /// context string), and false otherwise. Aborts with `E_NATIVE_FUN_NOT_AVAILABLE` if the `ML_DSA_44_NATIVES` feature
    /// flag is off or the gas schedule is below gas feature version 57.
    public fun signature_verify(signature: &Signature, public_key: &PublicKey, message: vector<u8>): bool {
        assert!(features::ml_dsa_44_natives_enabled(), std::error::invalid_state(E_NATIVE_FUN_NOT_AVAILABLE));
        signature_verify_internal(signature.bytes, public_key.bytes, message)
    }

    /// Returns whether `signature` verifies on `message` under `public_key`; false if either has the wrong length.
    /// Costs a fixed amount of gas plus an amount per byte of `message`. Aborts with `E_NATIVE_FUN_NOT_AVAILABLE` below gas
    /// feature version 57, whose gas schedule has no price for it.
    native fun signature_verify_internal(signature: vector<u8>, public_key: vector<u8>, message: vector<u8>): bool;

    #[test_only]
    /// Generates an ML-DSA-44 key pair from fresh randomness.
    public fun generate_keys(): (SecretKey, PublicKey) {
        let (sk_bytes, pk_bytes) = generate_keys_internal();
        (SecretKey { bytes: sk_bytes }, PublicKey { bytes: pk_bytes })
    }

    #[test_only]
    /// Signs `message` under `sk` the way `signature_verify` verifies: pure ML-DSA-44 with an empty context string.
    /// Signing is randomized, so signing the same message twice gives different signatures.
    public fun sign_arbitrary_bytes(sk: &SecretKey, message: vector<u8>): Signature {
        Signature { bytes: sign_internal(sk.bytes, message) }
    }

    #[test_only]
    /// Generates an ML-DSA-44 key pair: the 32-byte seed and the 1312-byte public key.
    native fun generate_keys_internal(): (vector<u8>, vector<u8>);

    #[test_only]
    /// Signs `message` under the key with the 32-byte seed `sk`, returning a 2420-byte signature.
    native fun sign_internal(sk: vector<u8>, message: vector<u8>): vector<u8>;
}

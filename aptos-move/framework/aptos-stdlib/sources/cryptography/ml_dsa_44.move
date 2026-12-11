/// This module defines the public key type of the ML-DSA-44 post-quantum signature scheme (FIPS 204).
///
/// Its only purpose is to let ML-DSA-44 public keys be represented in `single_key::AnyPublicKey` and
/// `multi_key::MultiKey`. Transaction signatures are checked by the VM before execution, so no signature verification
/// is exposed here.

module aptos_std::ml_dsa_44 {

    //
    // Error codes
    //

    /// Wrong number of bytes were given as input when deserializing an ML-DSA-44 public key.
    const E_WRONG_PUBKEY_SIZE: u64 = 1;

    //
    // Constants
    //

    /// The size of a serialized ML-DSA-44 public key, in bytes: rho (32 bytes) followed by the packed t1 (1280 bytes).
    const PUBLIC_KEY_NUM_BYTES: u64 = 1312;

    //
    // Structs
    //

    /// A 1312-byte ML-DSA-44 public key. Every 1312-byte string decodes to a public key, so the length is the only
    /// thing to check.
    struct PublicKey has copy, drop, store {
        bytes: vector<u8>
    }

    //
    // Functions
    //

    /// Parses the input 1312 bytes as an ML-DSA-44 public key.
    public fun new_public_key_from_bytes(bytes: vector<u8>): PublicKey {
        assert!(bytes.length() == PUBLIC_KEY_NUM_BYTES, std::error::invalid_argument(E_WRONG_PUBKEY_SIZE));
        PublicKey { bytes }
    }

    /// Serializes a PublicKey struct to 1312 bytes.
    public fun public_key_to_bytes(self: &PublicKey): vector<u8> {
        self.bytes
    }
}

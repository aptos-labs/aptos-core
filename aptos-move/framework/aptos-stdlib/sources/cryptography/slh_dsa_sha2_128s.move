/// This module implements public keys for the SLH-DSA-SHA2-128s post-quantum signature scheme
/// (FIPS 205), so that they can be represented as `single_key::AnyPublicKey`s (e.g., inside a `multi_key::MultiKey`).
///
/// Note: Signature verification is not exposed in Move; SLH-DSA signatures are only verified natively as part of
/// transaction authentication.

module aptos_std::slh_dsa_sha2_128s {

    /// An error occurred while deserializing, for example due to wrong input size.
    const E_DESERIALIZE: u64 = 1;

    /// The size of a serialized SLH-DSA-SHA2-128s public key, in bytes.
    const PUBLIC_KEY_NUM_BYTES: u64 = 32;

    /// An SLH-DSA-SHA2-128s public key. There is no validation beyond the length check: any 32 bytes are a valid
    /// public key.
    struct PublicKey has copy, drop, store {
        bytes: vector<u8>
    }

    /// Parses the input 32 bytes as an SLH-DSA-SHA2-128s public key.
    public fun new_public_key_from_bytes(bytes: vector<u8>): PublicKey {
        assert!(bytes.length() == PUBLIC_KEY_NUM_BYTES, std::error::invalid_argument(E_DESERIALIZE));
        PublicKey { bytes }
    }

    /// Serializes a PublicKey struct to 32 bytes.
    public fun public_key_to_bytes(pk: &PublicKey): vector<u8> {
        pk.bytes
    }
}

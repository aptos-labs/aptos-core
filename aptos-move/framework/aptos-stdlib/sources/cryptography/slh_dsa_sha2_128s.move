/// This module defines the public key type of the SLH-DSA-SHA2-128s post-quantum signature scheme (FIPS 205).
///
/// Its only purpose is to let SLH-DSA-SHA2-128s public keys be represented in `single_key::AnyPublicKey` and
/// `multi_key::MultiKey`. Transaction signatures are checked by the VM before execution, so no signature verification
/// is exposed here.

module aptos_std::slh_dsa_sha2_128s {

    //
    // Error codes
    //

    /// Wrong number of bytes were given as input when deserializing an SLH-DSA-SHA2-128s public key.
    const E_WRONG_PUBKEY_SIZE: u64 = 1;

    //
    // Constants
    //

    /// The size of a serialized SLH-DSA-SHA2-128s public key, in bytes: PK.seed (16 bytes) followed by PK.root (16 bytes).
    const PUBLIC_KEY_NUM_BYTES: u64 = 32;

    //
    // Structs
    //

    /// A 32-byte SLH-DSA-SHA2-128s public key. Every 32-byte string is a well-formed public key, so the length is the
    /// only thing to check.
    struct PublicKey has copy, drop, store {
        bytes: vector<u8>
    }

    //
    // Functions
    //

    /// Parses the input 32 bytes as an SLH-DSA-SHA2-128s public key.
    public fun new_public_key_from_bytes(bytes: vector<u8>): PublicKey {
        assert!(bytes.length() == PUBLIC_KEY_NUM_BYTES, std::error::invalid_argument(E_WRONG_PUBKEY_SIZE));
        PublicKey { bytes }
    }

    /// Serializes a PublicKey struct to 32 bytes.
    public fun public_key_to_bytes(self: &PublicKey): vector<u8> {
        self.bytes
    }
}

spec aptos_std::ml_dsa_44 {

    spec new_public_key_from_bytes(bytes: vector<u8>): PublicKey {
        aborts_if len(bytes) != PUBLIC_KEY_NUM_BYTES;
        ensures result == PublicKey { bytes };
    }

    spec new_signature_from_bytes(bytes: vector<u8>): Signature {
        aborts_if len(bytes) != SIGNATURE_NUM_BYTES;
        ensures result == Signature { bytes };
    }

    spec signature_verify(signature: &Signature, public_key: &PublicKey, message: vector<u8>): bool {
        pragma opaque;
        aborts_if !features::spec_is_enabled(features::ML_DSA_44_NATIVES);
        ensures result == spec_signature_verify_internal(signature.bytes, public_key.bytes, message);
    }

    // ----------------
    // Native functions
    // ----------------

    spec signature_verify_internal(
        signature: vector<u8>,
        public_key: vector<u8>,
        message: vector<u8>
    ): bool {
        pragma opaque;
        // The native also aborts below gas feature version 57, which the prover does not model, like running out of
        // gas.
        aborts_if false;
        ensures result == spec_signature_verify_internal(signature, public_key, message);
    }

    /// # Helper functions

    spec fun spec_signature_verify_internal(
        signature: vector<u8>,
        public_key: vector<u8>,
        message: vector<u8>
    ): bool;
}

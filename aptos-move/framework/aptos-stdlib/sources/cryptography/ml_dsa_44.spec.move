spec aptos_std::ml_dsa_44 {

    // ----------------
    // Native functions
    // ----------------

    spec signature_verify_internal(
        signature: vector<u8>,
        public_key: vector<u8>,
        message: vector<u8>
    ): bool {
        pragma opaque;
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

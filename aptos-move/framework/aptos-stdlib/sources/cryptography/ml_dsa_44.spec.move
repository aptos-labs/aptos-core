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

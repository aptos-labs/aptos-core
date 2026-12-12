spec aptos_std::ml_dsa_44 {
    spec new_public_key_from_bytes(bytes: vector<u8>): PublicKey {
        aborts_if len(bytes) != PUBLIC_KEY_NUM_BYTES;
        ensures result == PublicKey { bytes };
    }

    spec public_key_to_bytes(self: &PublicKey): vector<u8> {
        aborts_if false;
        ensures result == self.bytes;
    }
}

script {
    use aptos_framework::aptos_governance;
    use std::error;
    use std::features;

    const ESLH_DSA_NOT_ENABLED: u64 = 1;

    fun main(proposal_id: u64) {
        // Reconfiguration can be asynchronous. Wait for the active feature set to change
        // before advancing the proposal to the step that disables EC signatures.
        assert!(
            features::slh_dsa_sha2_128s_signature_enabled(),
            error::invalid_state(ESLH_DSA_NOT_ENABLED)
        );
        let _framework_signer = aptos_governance::resolve_multi_step_proposal(
            proposal_id,
            @0x1,
            {{ script_hash }},
        );
    }
}

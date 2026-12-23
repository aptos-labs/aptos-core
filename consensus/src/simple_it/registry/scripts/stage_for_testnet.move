// Testnet transaction used only by the local validator swarm.
script {
    use aptos_framework::aptos_governance;
    use aptos_framework::simple_it_registry;

    fun main(root: &signer, target: u64, digest: vector<u8>) {
        let framework = aptos_governance::get_signer_testnet_only(root, @aptos_framework);
        simple_it_registry::set_for_next_epoch(&framework, target, digest);
    }
}

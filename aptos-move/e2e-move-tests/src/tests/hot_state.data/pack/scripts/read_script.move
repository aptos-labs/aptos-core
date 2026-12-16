script {
    use aptos_framework::coin;
    use aptos_framework::aptos_coin::AptosCoin;

    /// Reads a plain resource under `target` and framework coin state via `coin::supply`.
    /// Nothing is written, so the read resource must be promoted to hot state.
    fun main(target: address) {
        0xcafe::read_helper::read_plain(target);
        let _ = coin::supply<AptosCoin>();
    }
}

spec aptos_framework::pq_network_config {
    spec module {
        pragma verify = true;
    }

    spec initialize_if_needed(framework: &signer) {
        pragma opaque;
        include system_addresses::AbortsIfNotAptosFramework { account: framework };
        modifies global<PendingValidatorPqConfigs>(@aptos_framework);
        modifies global<ValidatorPqNetworkSet>(@aptos_framework);
        ensures exists<PendingValidatorPqConfigs>(@aptos_framework);
        ensures exists<ValidatorPqNetworkSet>(@aptos_framework);
    }

    spec initialize(framework: &signer) {
        pragma opaque;
        include system_addresses::AbortsIfNotAptosFramework { account: framework };
        modifies global<PendingValidatorPqConfigs>(@aptos_framework);
        modifies global<ValidatorPqNetworkSet>(@aptos_framework);
        ensures exists<PendingValidatorPqConfigs>(@aptos_framework);
        ensures exists<ValidatorPqNetworkSet>(@aptos_framework);
    }

    spec on_new_epoch {
        pragma opaque;
        modifies global<ValidatorPqNetworkSet>(@aptos_framework);
        aborts_if false;
    }

    spec collect_infos {
        pragma verify = false;
        pragma opaque;
        aborts_if false;
    }

    spec update_pq_network_keys {
        pragma verify = false;
    }

    spec build_and_validate_keys {
        pragma verify = false;
    }

    spec expected_key_len {
        pragma verify = false;
    }
}

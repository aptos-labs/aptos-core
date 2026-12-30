spec aptos_framework::account_abstraction {
    spec module {
        pragma verify = false;
    }

    /// The value of `using_dispatchable_authenticator(addr)`.
    spec fun spec_using_dispatchable_authenticator(addr: address): bool {
        exists<DispatchableAuthenticator>(
            object::spec_create_user_derived_object_address(addr, @aptos_fungible_asset)
        )
    }

    spec fun spec_dispatchable_authenticate(
        account: signer,
        signing_data: AbstractionAuthData,
        function: &FunctionInfo
    ): signer;

    spec dispatchable_authenticate(account: signer, signing_data: AbstractionAuthData, function: &FunctionInfo): signer {
        pragma opaque;
        // Calls arbitrary Move code, which may emit events.
        pragma emits_is_partial;
        ensures [abstract] result == spec_dispatchable_authenticate(account, signing_data, function);
    }

    // Opaque, mirroring the native it replaces.
    spec dispatch_authenticate_hook(account: signer, signing_data: AbstractionAuthData, function: &FunctionInfo): signer {
        pragma opaque;
        // Calls arbitrary Move code, which may emit events.
        pragma emits_is_partial;
        ensures [abstract] result == spec_dispatchable_authenticate(account, signing_data, function);
    }
}

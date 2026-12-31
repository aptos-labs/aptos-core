/// A registry of names, which shows how to prove that a part of global storage is only changed by certain functions.
///
/// Claim: the map from names to owners of an existing registry remains unchanged in all functions except `register`.
/// If `register` does not abort, it adds exactly one entry to the map. It also emits an event which describes the entry,
/// but the specification does not cover the event.
module name_registry::name_registry {
    use aptos_framework::event;
    use aptos_std::table::{Self, Table};
    use std::signer;
    use std::string::String;

    /// The caller is not the admin of the registry.
    const ENOT_ADMIN: u64 = 1;
    /// The registry does not accept new names.
    const EPAUSED: u64 = 2;
    /// The name is already registered.
    const ENAME_TAKEN: u64 = 3;

    struct Registry has key {
        admin: address,
        paused: bool,
        owners: Table<String, address>,
    }

    #[event]
    /// Describes the entry which `register` adds to `owners`.
    struct NameRegistered has drop, store {
        registry: address,
        name: String,
        owner: address,
    }

    public entry fun create_registry(admin: &signer) {
        move_to(
            admin,
            Registry { admin: signer::address_of(admin), paused: false, owners: table::new() }
        );
    }

    /// The only function which changes `owners`.
    public entry fun register(account: &signer, registry: address, name: String) {
        let state = &mut Registry[registry];
        assert!(!state.paused, EPAUSED);
        assert!(!state.owners.contains(name), ENAME_TAKEN);
        let owner = signer::address_of(account);
        state.owners.add(name, owner);
        event::emit(NameRegistered { registry, name, owner });
    }

    public entry fun set_paused(account: &signer, registry: address, paused: bool) {
        assert_admin(account, registry);
        Registry[registry].paused = paused;
    }

    public entry fun transfer_admin(account: &signer, registry: address, new_admin: address) {
        assert_admin(account, registry);
        Registry[registry].admin = new_admin;
    }

    #[view]
    public fun owner_of(registry: address, name: String): address {
        *Registry[registry].owners.borrow(name)
    }

    fun assert_admin(account: &signer, registry: address) {
        assert!(Registry[registry].admin == signer::address_of(account), ENOT_ADMIN);
    }

    // =================================================================================================================
    // Specification

    /// The map of every registry which exists before the call is the same after it.
    spec schema OwnersUnchanged {
        ensures forall addr: address where old(exists<Registry>(addr)):
            exists<Registry>(addr) && Registry[addr].owners == old(Registry[addr].owners);
    }

    /// `apply` adds the schema to each function of this module, including private ones and those added later. As only
    /// this module can access `Registry` in global storage, this covers all code. Functions which call `register` need
    /// to be listed after `except` as well.
    spec module {
        apply OwnersUnchanged to * except register;
    }

    /// `register` is exempt from the schema, so its specification tells how it changes the map.
    spec register(account: &signer, registry: address, name: String) {
        let owner = signer::address_of(account);
        let owners = Registry[registry].owners;
        let post post_owners = Registry[registry].owners;
        aborts_if !exists<Registry>(registry);
        aborts_if Registry[registry].paused;
        aborts_if table::spec_contains(owners, name);
        ensures post_owners == table::spec_set(owners, name, owner);
        ensures forall addr: address where addr != registry && old(exists<Registry>(addr)):
            exists<Registry>(addr) && Registry[addr].owners == old(Registry[addr].owners);
    }
}

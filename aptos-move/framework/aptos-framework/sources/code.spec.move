spec aptos_framework::code {
    /// <high-level-req>
    /// No.: 1
    /// Requirement: Updating a package should fail if the user is not the owner of it.
    /// Criticality: Critical
    /// Implementation: The publish_package function may only be able to update the package if the signer is the actual
    /// owner of the package.
    /// Enforcement: The Aptos upgrade native functions have been manually audited.
    ///
    /// No.: 2
    /// Requirement: The arbitrary upgrade policy should never be used.
    /// Criticality: Critical
    /// Implementation: There should never be a pass of an arbitrary upgrade policy to the
    /// request_publish native function.
    /// Enforcement: Formally verified via [high-level-req-2.1](publish_package) and
    /// [high-level-req-2.2](publish_package_to_object) that it aborts if package.upgrade_policy.policy == 0.
    ///
    /// No.: 3
    /// Requirement: Should perform accurate compatibility checks when the policy indicates
    /// compatibility, ensuring it meets the required conditions.
    /// Criticality: Critical
    /// Implementation: Specifies if it should perform compatibility checks for upgrades. The check
    /// only passes if a new module has (a) the same public functions, and (b) for existing resources,
    /// no layout change.
    /// Enforcement: The Move upgradability patterns have been manually audited.
    ///
    /// No.: 4
    /// Requirement: Package upgrades should abide by policy change rules. In particular, The new
    /// upgrade policy must be equal to or stricter when compared to the old one. The original
    /// upgrade policy must not be immutable. The new package must contain all modules contained
    /// in the old package.
    /// Criticality: Medium
    /// Implementation: A package may only be updated using the publish_package function when the
    /// check_upgradability function returns true.
    /// Enforcement: Formally verified via [high-level-req-4.1](check_upgradability) that it aborts if the original
    /// policy is immutable and via [high-level-req-4.2](check_upgradability) that it aborts if the new policy is
    /// weaker. Audited that the new package contains all modules of the old one.
    ///
    /// No.: 5
    /// Requirement: The upgrade policy of a package must not exceed the strictness level imposed by
    /// its dependencies.
    /// Criticality: Medium
    /// Implementation: The upgrade_policy of a package may only be less than its dependencies
    /// throughout the upgrades. In addition, the native code properly restricts the use of
    /// dependencies outside the passed-in metadata.
    /// Enforcement: This has been manually audited.
    ///
    /// No.: 6
    /// Requirement: The extension for package metadata is currently unused.
    /// Criticality: Medium
    /// Implementation: The extension field in PackageMetadata should be unused.
    /// Enforcement: Data invariant on the extension field has been manually audited.
    ///
    /// No.: 7
    /// Requirement: The upgrade number of a package increases incrementally in a monotonic manner
    /// with each subsequent upgrade.
    /// Criticality: Low
    /// Implementation: On each upgrade of a particular package, the publish_package function
    /// updates the upgrade_number for that package.
    /// Enforcement: Post condition on upgrade_number has been manually audited.
    /// </high-level-req>
    ///
    spec module {
        pragma verify = true;
        pragma aborts_if_is_partial;
    }

    spec request_publish {
        // TODO: temporary mockup.
        pragma opaque;
    }

    spec request_publish_with_allowed_deps {
        // TODO: temporary mockup.
        pragma opaque;
    }

    spec initialize(aptos_framework: &signer, package_owner: &signer, metadata: PackageMetadata) {
        pragma opaque;
        pragma aborts_if_is_partial = false;
        let aptos_addr = signer::address_of(aptos_framework);
        let owner_addr = signer::address_of(package_owner);
        modifies global<PackageRegistry>(owner_addr);
        aborts_if !system_addresses::is_aptos_framework_address(aptos_addr);
        ensures exists<PackageRegistry>(owner_addr);
    }

    spec publish_package(owner: &signer, pack: PackageMetadata, code: vector<vector<u8>>) {
        let addr = signer::address_of(owner);
        modifies global<PackageRegistry>(addr);
        /// [high-level-req-2.1]
        aborts_if pack.upgrade_policy.policy <= upgrade_policy_arbitrary().policy;
    }

    spec publish_package_txn {
    }

    spec check_upgradability(old_pack: &PackageMetadata, new_pack: &PackageMetadata, new_modules: &vector<String>) {
        pragma aborts_if_is_partial = false;
        /// [high-level-req-4.1]
        aborts_if old_pack.upgrade_policy.policy >= upgrade_policy_immutable().policy;
        /// [high-level-req-4.2]
        aborts_if !can_change_upgrade_policy_to(old_pack.upgrade_policy, new_pack.upgrade_policy);
        // Every module of the old package must be kept.
        aborts_if exists i in 0..len(old_pack.modules): !vector::spec_contains(new_modules, old_pack.modules[i].name);
    }

    spec get_module_names(pack: &PackageMetadata): vector<String> {
        pragma aborts_if_is_partial = false;
        pragma opaque;
        aborts_if [abstract] false;
        ensures [abstract] len(result) == len(pack.modules);
        ensures [abstract] forall i in 0..len(result): result[i] == pack.modules[i].name;
    }

    /// The deserialized package must not use the arbitrary upgrade policy.
    spec publish_package_to_object(
        owner: &signer,
        code_object: &signer,
        metadata_serialized: vector<u8>,
        code: vector<vector<u8>>
    ) {
        let pack = util::spec_from_bytes<PackageMetadata>(metadata_serialized);
        /// [high-level-req-2.2]
        aborts_if pack.upgrade_policy.policy <= upgrade_policy_arbitrary().policy;
    }

    spec freeze_code_object(publisher: &signer, code_object: Object<PackageRegistry>) {
        let code_object_addr = code_object.inner;
        aborts_if !exists<object::ObjectCore>(code_object_addr);
        aborts_if !exists<PackageRegistry>(code_object_addr);
        aborts_if !object::is_owner(code_object, signer::address_of(publisher));

        modifies global<PackageRegistry>(code_object_addr);
    }
}

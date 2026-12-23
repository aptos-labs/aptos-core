/// Governance can stage one authenticated key manifest for the next
/// epoch. A validator restarting during that epoch still needs its entry
/// after governance has staged the following epoch.
module aptos_framework::simple_it_registry {
    use std::error;
    use aptos_framework::reconfiguration;
    use aptos_framework::system_addresses;

    const EWRONG_EPOCH: u64 = 1;
    const EINVALID_COMMITMENT: u64 = 2;

    struct Manifest has copy, drop, store {
        epoch: u64,
        digest: vector<u8>,
    }

    struct Registry has key {
        previous: Manifest,
        next: Manifest,
    }

    public fun set_for_next_epoch(
        framework: &signer,
        target: u64,
        digest: vector<u8>,
    ) acquires Registry {
        schedule(framework, reconfiguration::current_epoch(), target, digest);
    }

    fun schedule(
        framework: &signer,
        current: u64,
        target: u64,
        digest: vector<u8>,
    ) acquires Registry {
        system_addresses::assert_aptos_framework(framework);
        assert!(target == current + 1, error::invalid_argument(EWRONG_EPOCH));
        assert!(digest.length() == 32, error::invalid_argument(EINVALID_COMMITMENT));
        let next = Manifest { epoch: target, digest };
        if (exists<Registry>(@aptos_framework)) {
            let registry = borrow_global_mut<Registry>(@aptos_framework);
            if (registry.next.epoch == current) {
                registry.previous = registry.next;
            };
            registry.next = next;
        } else {
            move_to(framework, Registry {
                previous: Manifest { epoch: 0, digest: vector[] },
                next,
            });
        };
    }

    #[test(framework = @aptos_framework)]
    fun test_staging_preserves_current(framework: &signer) acquires Registry {
        let a = x"0101010101010101010101010101010101010101010101010101010101010101";
        let b = x"0202020202020202020202020202020202020202020202020202020202020202";
        schedule(framework, 5, 6, a);
        schedule(framework, 6, 7, a);
        schedule(framework, 6, 7, b);
        let registry = borrow_global<Registry>(@aptos_framework);
        assert!(registry.previous.epoch == 6 && registry.previous.digest == a, 0);
        assert!(registry.next.epoch == 7 && registry.next.digest == b, 1);
    }

    #[test(framework = @aptos_framework)]
    #[expected_failure(abort_code = 0x10001, location = Self)]
    fun test_reject_current_epoch(framework: &signer) acquires Registry {
        schedule(framework, 5, 5, vector[]);
    }

    #[test(framework = @aptos_framework)]
    #[expected_failure(abort_code = 0x10002, location = Self)]
    fun test_reject_bad_digest(framework: &signer) acquires Registry {
        schedule(framework, 5, 6, vector[]);
    }

    #[test(other = @0x123)]
    #[expected_failure(abort_code = 0x50003, location = aptos_framework::system_addresses)]
    fun test_reject_wrong_signer(other: &signer) acquires Registry {
        schedule(other, 5, 6, x"0101010101010101010101010101010101010101010101010101010101010101");
    }
}

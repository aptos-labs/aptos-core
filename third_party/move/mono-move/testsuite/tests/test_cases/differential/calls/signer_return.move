// Checks that a returned signer displays as its address, `address_of` reads
// the supplied address through `&signer`, and `same<signer>` returns false
// for references to signers with different addresses.

// RUN: publish
module 0x42::signer_return {
    public fun pass(account: signer): signer { account }

    public fun address_of_ref(account: &signer): address {
        std::signer::address_of(account)
    }

    public fun same<T>(left: &T, right: &T): bool { left == right }
}

// RUN: execute 0x42::signer_return::pass --args 0x42
// CHECK: results: 0x42

// RUN: execute 0x42::signer_return::address_of_ref --args 0x7
// CHECK: results: 0x7

// RUN: execute 0x42::signer_return::same --type-args signer --args 0x7, 0x8
// CHECK: results: false

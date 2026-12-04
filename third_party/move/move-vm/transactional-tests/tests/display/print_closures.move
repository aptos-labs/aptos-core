//# publish
module 0x42::print_closures {
    struct Holder has key {
        capture_first: |u64|u64 has copy + drop + store,
        capture_ends: |u64|u64 has copy + drop + store,
        capture_none: |u64, u64, u64|u64 has copy + drop + store,
    }

    #[persistent]
    fun add2(first: u64, second: u64): u64 {
        first + second
    }

    #[persistent]
    fun add3(first: u64, second: u64, third: u64): u64 {
        first + second + third
    }

    public fun store(account: signer) {
        move_to(&account, Holder {
            capture_first: |provided| add2(5, provided),
            capture_ends: |provided| add3(5, provided, 7),
            capture_none: add3,
        })
    }
}

//# run 0x42::print_closures::store --signers 0x42

//# view --address 0x42 --resource 0x42::print_closures::Holder

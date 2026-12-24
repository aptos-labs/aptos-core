// Republishing changes `Holder` from one `u64` field to a `u8` followed by a
// `u64`. The second micro-op listing must use those new field types and offsets.
// Executing `sum(5)` after each publish also checks the two definitions.
// The original returns 6 and the replacement returns 7.

// RUN: publish --print(micro-ops)
module 0x42::reshaped {
    struct Holder has drop {
        first: u64,
    }

    public fun sum(input: u64): u64 {
        let holder = Holder { first: input };
        holder.first + 1
    }
}

// RUN: execute 0x42::reshaped::sum --args 5
// CHECK: results: 6

// RUN: publish --print(micro-ops)
module 0x42::reshaped {
    struct Holder has drop {
        first: u8,
        second: u64,
    }

    public fun sum(input: u64): u64 {
        let holder = Holder { first: 2, second: input };
        (holder.first as u64) + holder.second
    }
}

// RUN: execute 0x42::reshaped::sum --args 5
// CHECK: results: 7

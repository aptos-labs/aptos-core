module 0xcafe::wide_layout {
    use aptos_std::table::{Self, Table};

    /// A type whose layout spans many modules. None of them is needed to run the functions below,
    /// so they are only loaded to build the layout.
    struct Wide has key, store {
        f0: 0xcafe::leaf_0::Leaf,
        f1: 0xcafe::leaf_1::Leaf,
        f2: 0xcafe::leaf_2::Leaf,
        f3: 0xcafe::leaf_3::Leaf,
        f4: 0xcafe::leaf_4::Leaf,
        f5: 0xcafe::leaf_5::Leaf,
        f6: 0xcafe::leaf_6::Leaf,
        f7: 0xcafe::leaf_7::Leaf,
        f8: 0xcafe::leaf_8::Leaf,
        f9: 0xcafe::leaf_9::Leaf,
        f10: 0xcafe::leaf_10::Leaf,
        f11: 0xcafe::leaf_11::Leaf,
        f12: 0xcafe::leaf_12::Leaf,
        f13: 0xcafe::leaf_13::Leaf,
        f14: 0xcafe::leaf_14::Leaf,
        f15: 0xcafe::leaf_15::Leaf,
        f16: 0xcafe::leaf_16::Leaf,
        f17: 0xcafe::leaf_17::Leaf,
        f18: 0xcafe::leaf_18::Leaf,
        f19: 0xcafe::leaf_19::Leaf,
        f20: 0xcafe::leaf_20::Leaf,
        f21: 0xcafe::leaf_21::Leaf,
        f22: 0xcafe::leaf_22::Leaf,
        f23: 0xcafe::leaf_23::Leaf,
        f24: 0xcafe::leaf_24::Leaf,
        f25: 0xcafe::leaf_25::Leaf,
        f26: 0xcafe::leaf_26::Leaf,
        f27: 0xcafe::leaf_27::Leaf,
        f28: 0xcafe::leaf_28::Leaf,
        f29: 0xcafe::leaf_29::Leaf,
    }

    /// The layout of a table's value type is built by the table natives.
    struct WideTable has key { entries: Table<u64, Wide> }

    public entry fun init(account: &signer) {
        move_to(account, Wide {
            f0: 0xcafe::leaf_0::new(),
            f1: 0xcafe::leaf_1::new(),
            f2: 0xcafe::leaf_2::new(),
            f3: 0xcafe::leaf_3::new(),
            f4: 0xcafe::leaf_4::new(),
            f5: 0xcafe::leaf_5::new(),
            f6: 0xcafe::leaf_6::new(),
            f7: 0xcafe::leaf_7::new(),
            f8: 0xcafe::leaf_8::new(),
            f9: 0xcafe::leaf_9::new(),
            f10: 0xcafe::leaf_10::new(),
            f11: 0xcafe::leaf_11::new(),
            f12: 0xcafe::leaf_12::new(),
            f13: 0xcafe::leaf_13::new(),
            f14: 0xcafe::leaf_14::new(),
            f15: 0xcafe::leaf_15::new(),
            f16: 0xcafe::leaf_16::new(),
            f17: 0xcafe::leaf_17::new(),
            f18: 0xcafe::leaf_18::new(),
            f19: 0xcafe::leaf_19::new(),
            f20: 0xcafe::leaf_20::new(),
            f21: 0xcafe::leaf_21::new(),
            f22: 0xcafe::leaf_22::new(),
            f23: 0xcafe::leaf_23::new(),
            f24: 0xcafe::leaf_24::new(),
            f25: 0xcafe::leaf_25::new(),
            f26: 0xcafe::leaf_26::new(),
            f27: 0xcafe::leaf_27::new(),
            f28: 0xcafe::leaf_28::new(),
            f29: 0xcafe::leaf_29::new(),
        });
        move_to(account, WideTable { entries: table::new() });
    }

    public entry fun read(target: address) {
        let _ = exists<Wide>(target);
    }

    public entry fun read_table(target: address) acquires WideTable {
        let _ = table::contains(&borrow_global<WideTable>(target).entries, 0);
    }
}

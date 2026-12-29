// Copyright © Aptos Foundation
// SPDX-License-Identifier: Apache-2.0

// flag: --language-version=2.4

// `choose` in a proof `let` binding is rejected with a clear error.
module 0x42::proof_choose_in_let {
    fun nested_choose_incorrect(x: u64): u64 {
        x
    }
    spec nested_choose_incorrect {
        ensures result == x;
    } proof {
        let k = choose j: u64 where j == x;
        let m = choose i: u64 where i == k;
        assert m == x;
    }

    fun conditional_choose_incorrect(x: u64): u64 {
        x
    }
    spec conditional_choose_incorrect {
        ensures result == x;
    } proof {
        if (x > 0) {
            let k = choose j: u64 where j < x;
            assert k < x;
        }
    }
}

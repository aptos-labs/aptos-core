// flag: --language-version=2.4
// exclude_for: lean
// The expected output of this test is specific to the Boogie backend.
// A spec variable declared in one module, written by an opaque function of a second module,
// observed by a caller in a third. Functions named `*_invalid` state a false claim.
module 0x42::vars {
    spec module {
        global total: num;
    }
}

module 0x42::lib {
    public fun add() {
        spec { update 0x42::vars::total = 0x42::vars::total + 1; };
    }
    spec add {
        pragma opaque;
        aborts_if false;
    }

    public fun add_pinned() {
        spec { update 0x42::vars::total = 0x42::vars::total + 1; };
    }
    spec add_pinned {
        pragma opaque;
        aborts_if false;
        ensures 0x42::vars::total == old(0x42::vars::total) + 1;
    }
}

module 0x42::client {
    use 0x42::lib;

    fun call_add_invalid() { lib::add() }
    spec call_add_invalid { ensures 0x42::vars::total == old(0x42::vars::total); }

    fun call_add_pinned() { lib::add_pinned() }
    spec call_add_pinned { ensures 0x42::vars::total == old(0x42::vars::total) + 1; }
}

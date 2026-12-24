module 0x42::TestModule {
    struct R has key { x: u64 }
}

spec 0x42::TestModule {
    spec R {
        invariant y > 0;
    }
}

spec 0x42::TestModule {
    spec module {
        pragma verify = true;
    }
}

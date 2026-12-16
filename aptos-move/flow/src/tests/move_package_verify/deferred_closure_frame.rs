// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

use crate::tests::common;

/// `apply` is opaque, unverified and says nothing about memory, so it leaves the frame of
/// its closure parameter to its call sites. `bump` hands it a closure that writes a
/// resource. The Move Prover accepts this package, so the model built for the tool has to
/// accept it too: built under the stricter rule, the call fails to compile.
#[tokio::test]
async fn move_package_verify_deferred_closure_frame() {
    let pkg = common::make_package("deferred", &[(
        "deferred",
        "module 0xCAFE::deferred {
    struct R has key { v: u64 }

    fun apply(f: |u64| u64 has copy + drop, y: u64): u64 {
        f(y)
    }
    spec apply {
        pragma opaque;
        pragma verify = false;
    }

    fun set(y: u64): u64 acquires R {
        borrow_global_mut<R>(@0xCAFE).v = y;
        y
    }

    fun bump(): u64 acquires R {
        let before = borrow_global<R>(@0xCAFE).v;
        apply(|z| set(z), before + 1)
    }
    spec bump {
        pragma aborts_if_is_partial;
        aborts_if !exists<R>(@0xCAFE);
    }
}",
    )]);
    let dir = pkg.path().to_str().unwrap();
    let client = common::make_client().await;
    let result = common::call_tool(
        &client,
        "move_package_verify",
        serde_json::json!({ "package_path": dir }),
    )
    .await;
    let formatted = common::format_tool_result(&result);
    common::check_baseline(file!(), &formatted);
}

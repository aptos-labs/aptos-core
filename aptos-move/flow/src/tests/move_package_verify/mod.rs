// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

mod deferred_closure_frame;
mod error_limit;
mod exclude_function;
mod exclude_invalid_function;
mod exclude_module;
mod filter_dependency_module;
mod filter_equals_exclude;
mod filter_function;
mod filter_invalid;
mod filter_invalid_function;
mod filter_module;
mod filter_module_exclude_function;
mod filter_module_excludes_all_funcs;
mod functions;
mod loop_invariant_evidence;
mod malformed_prover_toml;
mod prover_toml_sanitization;
mod timeout_zero;
mod verify_failure;
mod verify_success;
mod with_errors;

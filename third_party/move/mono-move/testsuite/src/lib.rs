// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Library for the mono-move differential, snapshot, and unit test harnesses.

pub mod compile;
pub mod engine;
pub mod extensions;
pub mod matcher;
pub mod parser;
pub mod perturb;
pub mod print_sections;
pub mod programs;
pub mod resource_provider;
pub mod runner;
pub mod transactional_adapter;
pub mod transactional_session;
pub mod v1_test_natives;

pub use compile::{
    assemble_masm_source, compile, compile_move_path, compile_move_script, compile_move_source,
    compile_move_stdlib, find_module, function_def_index, sole_bytecode_offset, SourceKind,
};
pub use engine::{
    build_natives, with_loaded_module, with_loaded_mono_function, with_mono_function, MonoRunner,
    RunResult,
};
pub use mono_move_unit_test_backend::InMemoryModuleProvider;
pub use runner::{finalize_events_v1, finalize_events_v2};
pub use transactional_adapter::{run_transactional_test, supports_source};
pub use transactional_session::{
    ArgumentError, PublishError, RunError, RunOutcome, RunReport, TransactionalSession,
};

// Parts of the file are Copyright (c) The Diem Core Contributors
// Parts of the file are Copyright (c) The Move Contributors
// Parts of the file are Copyright (c) Aptos Foundation
// All Aptos Foundation code and content is licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

#![forbid(unsafe_code)]

use crate::{
    tasks::{
        taskify_with_sources, InitCommand, PrintBytecodeCommand, PrintBytecodeInputChoice,
        PublishCommand, RunCommand, SyntaxChoice, TaskCommand, TaskInput, ViewCommand,
    },
    vm_test_harness::{CrossCompileTarget, PrecompiledFilesModules, TestRunConfig},
};
use anyhow::{anyhow, bail, Result};
use clap::Parser;
use either::Either;
use legacy_move_compiler::{compiled_unit::AnnotatedCompiledUnit, shared::NumericalAddress};
use move_asm::assembler;
use move_binary_format::{
    file_format::{CompiledModule, CompiledScript},
    file_format_common::VERSION_MAX,
};
use move_command_line_common::{
    address::ParsedAddress,
    files::{
        DECOMPILED_EXTENSION, DISASSEMBLED_EXTENSION, LEAN_EXTENSION, MOVE_ASM_EXTENSION,
        MOVE_EXTENSION, RUST_EXTENSION,
    },
    testing::{add_exp_suffix, add_update_baseline_fix, format_diff, read_env_update_baseline},
    types::ParsedType,
    values::{ParsableValue, ParsedValue},
};
use move_compiler_v2::Experiment;
use move_core_types::{
    account_address::AccountAddress,
    identifier::{IdentStr, Identifier},
    language_storage::{ModuleId, StructTag, TypeTag},
    value::MoveTypeLayout,
};
use move_model::{metadata::LanguageVersion, model::GlobalEnv};
use move_symbol_pool::Symbol;
use move_vm_runtime::move_vm::SerializedReturnValues;
use move_vm_types::values::Value;
use regex::Regex;
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    fmt::{Debug, Write as FmtWrite},
    fs,
    io::Write,
    path::{Path, PathBuf},
    str::FromStr,
};
use tempfile::NamedTempFile;

pub struct ProcessedModule {
    module: CompiledModule,
    source_file: Option<(String, NamedTempFile)>,
}

pub struct CompiledState<'a> {
    pre_compiled_deps_v2: &'a PrecompiledFilesModules,
    pre_compiled_ids: BTreeSet<(AccountAddress, String)>,
    compiled_module_named_address_mapping: BTreeMap<ModuleId, Symbol>,
    pub named_address_mapping: BTreeMap<String, NumericalAddress>,
    default_named_address_mapping: Option<NumericalAddress>,
    modules: BTreeMap<ModuleId, ProcessedModule>,
    temp_file_mapping: BTreeMap<String, String>,
    cross_compiled: BTreeMap<SyntaxChoice, Vec<String>>,
}

impl CompiledState<'_> {
    pub fn resolve_named_address(&self, s: &str) -> AccountAddress {
        if let Some(addr) = self
            .named_address_mapping
            .get(s)
            .or(self.default_named_address_mapping.as_ref())
        {
            return AccountAddress::new(addr.into_bytes());
        }
        panic!("Failed to resolve named address '{}'", s)
    }

    pub fn resolve_address(&self, addr: &ParsedAddress) -> AccountAddress {
        match addr {
            ParsedAddress::Named(named_addr) => self.resolve_named_address(named_addr.as_str()),
            ParsedAddress::Numerical(addr) => addr.into_inner(),
        }
    }

    pub fn resolve_signers(&self, signers: Vec<ParsedAddress>) -> Vec<AccountAddress> {
        signers
            .into_iter()
            .map(|signer| self.resolve_address(&signer))
            .collect()
    }

    pub fn resolve_args<Extra: ParsableValue>(
        &self,
        args: Vec<ParsedValue<Extra>>,
    ) -> Result<Vec<Extra::ConcreteValue>> {
        args.into_iter()
            .map(|arg| arg.into_concrete_value(&|s| Some(self.resolve_named_address(s))))
            .collect()
    }

    pub fn resolve_type_args(&self, type_args: Vec<ParsedType>) -> Result<Vec<TypeTag>> {
        type_args
            .into_iter()
            .map(|arg| arg.into_type_tag(&|s| Some(self.resolve_named_address(s))))
            .collect()
    }
}

pub(crate) fn merge_output(left: Option<String>, right: Option<String>) -> Option<String> {
    match (left, right) {
        (None, right) => right,
        (left, None) => left,
        (Some(mut left), Some(right)) => {
            left.push_str(&right);
            Some(left)
        },
    }
}

pub trait MoveTestAdapter<'a>: Sized {
    type ExtraPublishArgs: Parser + Debug;
    type ExtraValueArgs: ParsableValue + Debug;
    type ExtraRunArgs: Parser + Debug;
    type Subcommand: Parser + Debug;
    type ExtraInitArgs: Parser + Debug;

    fn deserialize(&self, bytes: &[u8], layout: &MoveTypeLayout) -> Option<Value>;
    fn compiled_state(&mut self) -> &mut CompiledState<'a>;
    fn default_syntax(&self) -> SyntaxChoice;
    fn known_attributes(&self) -> &BTreeSet<String>;
    fn run_config(&self) -> TestRunConfig {
        TestRunConfig::new(LanguageVersion::default(), vec![])
    }
    fn init(
        default_syntax: SyntaxChoice,
        run_config: TestRunConfig,
        pre_compiled_deps_v2: &'a PrecompiledFilesModules,
        init_data: Option<TaskInput<(InitCommand, Self::ExtraInitArgs)>>,
    ) -> (Self, Option<String>);
    fn publish_module(
        &mut self,
        module: CompiledModule,
        named_addr_opt: Option<Identifier>,
        gas_budget: Option<u64>,
        extra: Self::ExtraPublishArgs,
    ) -> Result<(Option<String>, CompiledModule)>;
    fn execute_script(
        &mut self,
        script: CompiledScript,
        type_args: Vec<TypeTag>,
        signers: Vec<ParsedAddress>,
        args: Vec<<<Self as MoveTestAdapter<'a>>::ExtraValueArgs as ParsableValue>::ConcreteValue>,
        gas_budget: Option<u64>,
        extra: Self::ExtraRunArgs,
    ) -> Option<String>;
    fn call_function(
        &mut self,
        module: &ModuleId,
        function: &IdentStr,
        type_args: Vec<TypeTag>,
        signers: Vec<ParsedAddress>,
        args: Vec<<<Self as MoveTestAdapter<'a>>::ExtraValueArgs as ParsableValue>::ConcreteValue>,
        gas_budget: Option<u64>,
        extra: Self::ExtraRunArgs,
    ) -> Option<String>;
    fn view_data(
        &mut self,
        address: AccountAddress,
        module: &ModuleId,
        resource: &IdentStr,
        type_args: Vec<TypeTag>,
    ) -> Result<String>;

    fn handle_subcommand(
        &mut self,
        subcommand: TaskInput<Self::Subcommand>,
    ) -> Result<Option<String>>;

    fn compile_module(
        &mut self,
        syntax: SyntaxChoice,
        data: Option<NamedTempFile>,
        start_line: usize,
        command_lines_stop: usize,
    ) -> Result<(
        NamedTempFile,
        Option<Symbol>,
        CompiledModule,
        Option<String>,
    )> {
        let (data, named_addr_opt, module, _opt_model, warnings_opt) =
            self.compile_module_default(syntax, data, start_line, command_lines_stop)?;
        Ok((data, named_addr_opt, module, warnings_opt))
    }

    fn compile_module_default(
        &mut self,
        syntax: SyntaxChoice,
        data: Option<NamedTempFile>,
        start_line: usize,
        command_lines_stop: usize,
    ) -> Result<(
        NamedTempFile,
        Option<Symbol>,
        CompiledModule,
        Option<GlobalEnv>,
        Option<String>,
    )> {
        let data = match data {
            Some(f) => f,
            None => panic!(
                "Expected a module text block following 'publish' starting on lines {}-{}",
                start_line, command_lines_stop
            ),
        };
        let source_path = data.path().to_str().unwrap().to_owned();
        self.register_temp_filename(&data);
        let data = match syntax {
            SyntaxChoice::Source => temp_with_extension(data, MOVE_EXTENSION)?,
            SyntaxChoice::Verex => temp_with_extension(data, LEAN_EXTENSION)?,
            // A Rust block is already named after its crate by `taskify`.
            SyntaxChoice::Rust => temp_with_extension(data, RUST_EXTENSION)?,
            SyntaxChoice::ASM => data,
        };
        // Keep an extension-normalized compiler input associated with the
        // original task file. This both redacts diagnostics on failures and
        // preserves stable TEMPFILE numbering for cross-compiled sources.
        self.register_temp_filename_alias(&data, &source_path);
        let data_path = data.path().to_str().unwrap();
        let run_config = self.run_config();
        let state = self.compiled_state();
        let (named_addr_opt, module, opt_model, warnings_opt) = match syntax {
            SyntaxChoice::Source | SyntaxChoice::Verex | SyntaxChoice::Rust => {
                // It is possible that a module gets republished. In this case, we need to filter
                // existing pre-compiled dependencies to remove old module. Because we do not know
                // in advance the module we are compiling, we need to see if the module matches the
                // one already compiled. This special case is sufficient for testing, and in case
                // match is not found, compiler should complain when seeing a duplicate symbol.
                let code = std::fs::read_to_string(data_path)
                    .expect("the source block was written to its compiler input");
                let published = published_module_id(
                    syntax,
                    Path::new(data_path),
                    &code,
                    &state.named_address_mapping,
                );
                let deps = state
                    .source_files()
                    .filter_map(|(dep_id, path)| match &published {
                        Some(id) => id.ne(dep_id).then(|| path.to_owned()),
                        None => Some(path.to_owned()),
                    })
                    .collect::<Vec<_>>();

                let (unit, opt_model, warnings_opt) = {
                    compile_source_unit_v2(
                        state.pre_compiled_deps_v2,
                        state.named_address_mapping.clone(),
                        &deps,
                        data_path.to_owned(),
                        self.known_attributes(),
                        run_config.language_version,
                        run_config.experiments,
                        syntax == SyntaxChoice::Verex || syntax == SyntaxChoice::Rust,
                    )?
                };
                let (named_addr_opt, module) = match unit {
                    AnnotatedCompiledUnit::Module(annot_module) => {
                        let (named_addr_opt, _id) = annot_module.module_id();
                        (
                            named_addr_opt.map(|n| n.value),
                            annot_module.named_module.module,
                        )
                    },
                    AnnotatedCompiledUnit::Script(_) => panic!(
                        "Expected a module text block, not a script, following 'publish' \
                         starting on lines {}-{}",
                        start_line, command_lines_stop
                    ),
                };
                (named_addr_opt, module, opt_model, warnings_opt)
            },
            SyntaxChoice::ASM => {
                let module = compile_asm_module(state.dep_modules(), data_path)?;
                (None, module, None, None)
            },
        };
        self.register_temp_filename(&data);
        Ok((data, named_addr_opt, module, opt_model, warnings_opt))
    }

    fn compile_script(
        &mut self,
        syntax: SyntaxChoice,
        data: Option<NamedTempFile>,
        start_line: usize,
        command_lines_stop: usize,
    ) -> Result<(CompiledScript, Option<String>)> {
        let (compiled_script, _opt_model, warnings_opt) =
            self.compile_script_default(syntax, data, start_line, command_lines_stop)?;
        Ok((compiled_script, warnings_opt))
    }

    fn compile_script_default(
        &mut self,
        syntax: SyntaxChoice,
        data: Option<NamedTempFile>,
        start_line: usize,
        command_lines_stop: usize,
    ) -> Result<(CompiledScript, Option<GlobalEnv>, Option<String>)> {
        let data = match data {
            Some(f) => f,
            None => panic!(
                "Expected a script text block following 'run' starting on lines {}-{}",
                start_line, command_lines_stop
            ),
        };
        let data_path = data.path().to_str().unwrap();
        let run_config = self.run_config();
        let state = self.compiled_state();
        let (script, opt_model, warning_opt) = match syntax {
            SyntaxChoice::Source => {
                let (unit, opt_model, warning_opt) = {
                    compile_source_unit_v2(
                        state.pre_compiled_deps_v2,
                        state.named_address_mapping.clone(),
                        &state
                            .source_files()
                            .map(|(_, path)| path)
                            .cloned()
                            .collect::<Vec<_>>(),
                        data_path.to_owned(),
                        self.known_attributes(),
                        run_config.language_version,
                        run_config.experiments,
                        false,
                    )?
                };
                match unit {
                    AnnotatedCompiledUnit::Script(annot_script) => (annot_script.named_script.script, opt_model, warning_opt),
                    AnnotatedCompiledUnit::Module(_) => panic!(
                        "Expected a script text block, not a module, following 'run' starting on lines {}-{}",
                        start_line, command_lines_stop
                    ),
                }
            },
            SyntaxChoice::ASM => {
                let script = compile_asm_script(state.dep_modules(), data_path)?;
                (script, None, None)
            },
            SyntaxChoice::Verex => bail!("Verex XIR currently represents modules, not scripts"),
            SyntaxChoice::Rust => bail!("a Rust crate represents modules, not scripts"),
        };
        Ok((script, opt_model, warning_opt))
    }

    fn handle_command(
        &mut self,
        task: TaskInput<
            TaskCommand<
                Self::ExtraInitArgs,
                Self::ExtraPublishArgs,
                Self::ExtraValueArgs,
                Self::ExtraRunArgs,
                Self::Subcommand,
            >,
        >,
    ) -> Result<Option<String>> {
        let TaskInput {
            command,
            name,
            number,
            source,
            start_line,
            command_lines_stop,
            stop_line,
            data,
        } = task;
        if let Some(data) = &data {
            self.register_temp_filename(data);
        }
        // Record task for cross-compilation targets
        match command {
            TaskCommand::Init { .. } => {
                panic!("The 'init' command is optional. But if used, it must be the first command")
            },
            TaskCommand::PrintBytecode(PrintBytecodeCommand { input, syntax }) => {
                let syntax = syntax.unwrap_or_else(|| self.default_syntax());
                let result = match input {
                    PrintBytecodeInputChoice::Script => {
                        let (script, _warning_opt) =
                            self.compile_script(syntax, data, start_line, command_lines_stop)?;
                        self.cross_compile_task(&source);
                        self.cross_compile_script(&script)
                            .unwrap_or_else(|e| panic!("cross-compilation failed: {}", e));
                        move_asm::disassembler::disassemble_script(String::new(), &script)?
                    },
                    PrintBytecodeInputChoice::Module => {
                        let (_data, _named_addr_opt, module, _warnings_opt) =
                            self.compile_module(syntax, data, start_line, command_lines_stop)?;
                        self.cross_compile_task(&source);
                        self.cross_compile_module(&module)
                            .unwrap_or_else(|e| panic!("cross-compilation failed: {}", e));
                        move_asm::disassembler::disassemble_module(String::new(), &module)?
                    },
                };
                Ok(Some(result))
            },
            TaskCommand::Publish(
                PublishCommand {
                    gas_budget,
                    syntax,
                    print_bytecode,
                },
                extra_args,
            ) => {
                let syntax = syntax.unwrap_or_else(|| self.default_syntax());
                let (data, named_addr_opt, module, warnings_opt) =
                    self.compile_module(syntax, data, start_line, command_lines_stop)?;
                self.register_temp_filename(&data);
                // If bytecode printing is enabled, call the disassembler.
                let printed = if print_bytecode {
                    let out = move_asm::disassembler::disassemble_module(String::new(), &module)?;
                    Some(format!(
                        "\n== BEGIN Bytecode ==\n{}\n== END Bytecode ==",
                        out
                    ))
                } else {
                    None
                };
                self.cross_compile_task(&source);
                self.cross_compile_module(&module)
                    .unwrap_or_else(|e| panic!("cross-compilation failed: {}", e));
                let (mut output, module) = self.publish_module(
                    module,
                    named_addr_opt.map(|s| Identifier::new(s.as_str()).unwrap()),
                    gas_budget,
                    extra_args,
                )?;
                if print_bytecode {
                    output = merge_output(output, printed);
                }
                let data_path = data.path().to_str().unwrap();
                self.compiled_state().add_with_source_file(
                    named_addr_opt,
                    module,
                    (data_path.to_owned(), data),
                );
                Ok(merge_output(warnings_opt, output))
            },
            TaskCommand::Run(
                RunCommand {
                    signers,
                    args,
                    type_args,
                    gas_budget,
                    syntax,
                    name: None,
                    print_bytecode,
                    exec_group: _,
                },
                extra_args,
            ) => {
                let syntax = syntax.unwrap_or_else(|| self.default_syntax());
                let (script, warning_opt) =
                    self.compile_script(syntax, data, start_line, command_lines_stop)?;
                let printed = if print_bytecode {
                    let out = move_asm::disassembler::disassemble_script(String::new(), &script)?;
                    Some(format!(
                        "\n== BEGIN Bytecode ==\n{}\n== END Bytecode ==",
                        out
                    ))
                } else {
                    None
                };
                self.cross_compile_task(&source);
                self.cross_compile_script(&script)
                    .unwrap_or_else(|e| panic!("cross-compilation failed: {}", e));
                let args = self.compiled_state().resolve_args(args)?;
                let type_args = self.compiled_state().resolve_type_args(type_args)?;
                let mut output =
                    self.execute_script(script, type_args, signers, args, gas_budget, extra_args);
                if print_bytecode {
                    output = merge_output(output, printed);
                }
                Ok(merge_output(warning_opt, output))
            },
            TaskCommand::Run(
                RunCommand {
                    signers,
                    args,
                    type_args,
                    gas_budget,
                    syntax,
                    name: Some((raw_addr, module_name, name)),
                    print_bytecode: _,
                    exec_group: _,
                },
                extra_args,
            ) => {
                assert!(
                    syntax.is_none(),
                    "syntax flag meaningless with function execution"
                );
                self.cross_compile_task(&source);
                let addr = self.compiled_state().resolve_address(&raw_addr);
                let module_id = ModuleId::new(addr, module_name);
                let type_args = self.compiled_state().resolve_type_args(type_args)?;
                let args = self.compiled_state().resolve_args(args)?;
                let output = self.call_function(
                    &module_id,
                    name.as_ident_str(),
                    type_args,
                    signers,
                    args,
                    gas_budget,
                    extra_args,
                );
                Ok(output)
            },
            TaskCommand::View(ViewCommand { address, resource }) => {
                self.cross_compile_task(&source);
                let state: &CompiledState<'a> = self.compiled_state();
                let StructTag {
                    address: module_addr,
                    module,
                    name,
                    type_args: type_arguments,
                } = resource
                    .into_struct_tag(&|s| Some(state.resolve_named_address(s)))
                    .unwrap();
                let module_id = ModuleId::new(module_addr, module);
                let address = self.compiled_state().resolve_address(&address);
                Ok(Some(self.view_data(
                    address,
                    &module_id,
                    name.as_ident_str(),
                    type_arguments,
                )?))
            },
            TaskCommand::Subcommand(c) => {
                self.cross_compile_task(&source);
                self.handle_subcommand(TaskInput {
                    command: c,
                    name,
                    number,
                    source,
                    start_line,
                    command_lines_stop,
                    stop_line,
                    data,
                })
            },
        }
    }

    fn cross_compile_task(&mut self, source: &str) {
        // Record task for cross-compilation targets
        for target in &self.run_config().cross_compilation_targets {
            // Cleanup source of logging comment
            let cleaned_source = if let Some(i) = source.find("[") {
                source[0..i].trim()
            } else {
                source.trim()
            };
            let cleaned_source = cleaned_source
                .replace("--syntax=move", "")
                .replace("--syntax=masm", "")
                .replace("--syntax=lean", "");

            let lines = self
                .compiled_state()
                .cross_compiled
                .entry(target.syntax)
                .or_default();
            if lines.last().map(|l| !l.is_empty()).unwrap_or(false) {
                lines.push("".to_string())
            }
            lines.push(format!("//# {}", cleaned_source))
        }
    }

    fn cross_compile_module(&mut self, module: &CompiledModule) -> Result<()> {
        for target in &self.run_config().cross_compilation_targets {
            let source = match target.syntax {
                SyntaxChoice::Source => {
                    let options = move_decompiler::Options {
                        language_version: Some(LanguageVersion::latest()),
                        script: false,
                        ..move_decompiler::Options::default()
                    };
                    let mut decompiler = move_decompiler::Decompiler::new(options);
                    let mut pseudo_source_bytes = vec![]; // required for source-map
                    module.serialize_for_version(Some(VERSION_MAX), &mut pseudo_source_bytes)?;
                    let empty_source_map =
                        decompiler.empty_source_map("cross-compile", &pseudo_source_bytes);
                    decompiler.decompile_module(module.clone(), empty_source_map)?
                },
                SyntaxChoice::ASM => {
                    let mut out = String::new();
                    move_asm::disassembler::disassemble_module(&mut out, module)?;
                    out
                },
                SyntaxChoice::Verex => unreachable!("Verex is not a cross-compilation target"),
                SyntaxChoice::Rust => unreachable!("Rust is not a cross-compilation target"),
            };
            self.compiled_state()
                .cross_compiled
                .entry(target.syntax)
                .or_default()
                .push(source);
        }
        Ok(())
    }

    fn cross_compile_script(&mut self, script: &CompiledScript) -> Result<()> {
        for target in &self.run_config().cross_compilation_targets {
            let source = match target.syntax {
                SyntaxChoice::Source => {
                    let options = move_decompiler::Options {
                        language_version: Some(LanguageVersion::latest()),
                        script: true,
                        ..move_decompiler::Options::default()
                    };
                    let mut decompiler = move_decompiler::Decompiler::new(options);
                    let mut pseudo_source_bytes = vec![]; // required for source-map
                    script.serialize_for_version(Some(VERSION_MAX), &mut pseudo_source_bytes)?;
                    let empty_source_map =
                        decompiler.empty_source_map("cross-compile", &pseudo_source_bytes);
                    decompiler.decompile_script(script.clone(), empty_source_map)?
                },
                SyntaxChoice::ASM => {
                    let mut out = String::new();
                    move_asm::disassembler::disassemble_script(&mut out, script)?;
                    out
                },
                SyntaxChoice::Verex => unreachable!("Verex is not a cross-compilation target"),
                SyntaxChoice::Rust => unreachable!("Rust is not a cross-compilation target"),
            };
            self.compiled_state()
                .cross_compiled
                .entry(target.syntax)
                .or_default()
                .push(source);
        }
        Ok(())
    }

    fn register_temp_filename(&mut self, data: &NamedTempFile) {
        let data_path = data.path().to_str().unwrap();
        if !data_path.is_empty() {
            let compiled_state = self.compiled_state();
            let mapping = &mut compiled_state.temp_file_mapping;
            if !mapping.contains_key(data_path) {
                mapping.insert(data_path.to_owned(), next_temp_filename(mapping));
            }
        }
    }

    fn register_temp_filename_alias(&mut self, data: &NamedTempFile, alias: &str) {
        let data_path = data.path().to_str().unwrap();
        if data_path.is_empty() || data_path == alias {
            return;
        }
        let compiled_state = self.compiled_state();
        let mapping = &mut compiled_state.temp_file_mapping;
        if let Some(alias_name) = mapping.get(alias).cloned() {
            mapping.entry(data_path.to_owned()).or_insert(alias_name);
        } else if !mapping.contains_key(data_path) {
            mapping.insert(data_path.to_owned(), next_temp_filename(mapping));
        }
    }

    fn rewrite_temp_filenames(&mut self, output: String) -> String {
        let default_syntax = self.default_syntax();
        let compiled_state = self.compiled_state();
        let mapping = &mut compiled_state.temp_file_mapping;
        let mut result_string = output;
        for (source, target) in mapping.iter() {
            result_string = result_string.replace(source, target);
        }
        if default_syntax == SyntaxChoice::Rust {
            result_string = normalize_rust_driver_diagnostic(
                result_string,
                configured_rust_driver().as_deref(),
            );
        }
        result_string
    }

    fn display_return_values(&self, return_values: SerializedReturnValues) -> Option<String> {
        let SerializedReturnValues {
            mutable_reference_outputs,
            return_values,
        } = return_values;
        let mut output = vec![];
        if !mutable_reference_outputs.is_empty() {
            let values = mutable_reference_outputs
                .iter()
                .map(|(idx, bytes, layout)| {
                    let value = self.deserialize(bytes, layout).unwrap();
                    (idx, value)
                })
                .collect::<Vec<_>>();
            let printed = values
                .iter()
                .map(|(idx, v)| {
                    let mut buf = String::new();
                    move_vm_types::values::debug::print_value(&mut buf, v).unwrap();
                    format!("local#{}: {}", idx, buf)
                })
                .collect::<Vec<_>>()
                .join(", ");
            output.push(format!("mutable inputs after call: {}", printed))
        };
        if !return_values.is_empty() {
            let values = return_values
                .iter()
                .map(|(bytes, layout)| self.deserialize(bytes, layout).unwrap())
                .collect::<Vec<_>>();
            let printed = values
                .iter()
                .map(|v| {
                    let mut buf = String::new();
                    move_vm_types::values::debug::print_value(&mut buf, v).unwrap();
                    buf
                })
                .collect::<Vec<_>>()
                .join(", ");
            output.push(format!("return values: {}", printed))
        };
        if output.is_empty() {
            None
        } else {
            Some(output.join("\n"))
        }
    }
}

impl<'a> CompiledState<'a> {
    pub fn new(
        named_address_mapping: BTreeMap<String, NumericalAddress>,
        pre_compiled_deps_v2: &'a PrecompiledFilesModules,
        default_named_address_mapping: Option<NumericalAddress>,
    ) -> Self {
        let pre_compiled_ids = pre_compiled_deps_v2
            .get_pre_compiled_modules()
            .into_iter()
            .map(|annot_module| {
                let ident = annot_module.module_ident();
                (
                    ident.value.address.into_addr_bytes().into_inner(),
                    ident.value.module.to_string(),
                )
            })
            .collect();
        let mut state = Self {
            pre_compiled_deps_v2,
            pre_compiled_ids,
            modules: BTreeMap::new(),
            compiled_module_named_address_mapping: BTreeMap::new(),
            named_address_mapping,
            default_named_address_mapping,
            temp_file_mapping: BTreeMap::new(),
            cross_compiled: BTreeMap::new(),
        };
        for annot_module in pre_compiled_deps_v2.get_pre_compiled_modules() {
            let (named_addr_opt, _id) = annot_module.module_id();
            state.add_precompiled(
                named_addr_opt.map(|n| n.value),
                annot_module.named_module.module.clone(),
            );
        }
        state
    }

    pub fn dep_modules(&self) -> impl Iterator<Item = &CompiledModule> {
        self.modules.values().map(|pmod| &pmod.module)
    }

    pub fn source_files(&self) -> impl Iterator<Item = (&ModuleId, &String)> {
        self.modules
            .iter()
            .filter_map(|(id, pmod)| Some((id, &pmod.source_file.as_ref()?.0)))
    }

    pub fn add_with_source_file(
        &mut self,
        named_addr_opt: Option<Symbol>,
        module: CompiledModule,
        source_file: (String, NamedTempFile),
    ) {
        let id = module.self_id();
        self.check_not_precompiled(&id);
        if let Some(named_addr) = named_addr_opt {
            self.compiled_module_named_address_mapping
                .insert(id.clone(), named_addr);
        }

        let processed = ProcessedModule {
            module,
            source_file: Some(source_file),
        };
        self.modules.insert(id, processed);
    }

    pub fn add_without_source_file(
        &mut self,
        named_addr_opt: Option<Symbol>,
        module: CompiledModule,
    ) {
        let id = module.self_id();
        self.check_not_precompiled(&id);
        if let Some(named_addr) = named_addr_opt {
            self.compiled_module_named_address_mapping
                .insert(id.clone(), named_addr);
        }

        let processed = ProcessedModule {
            module,
            source_file: None,
        };
        self.modules.insert(id, processed);
    }

    pub fn add_and_generate_interface_file(&mut self, module: CompiledModule) {
        let id = module.self_id();
        self.check_not_precompiled(&id);
        let interface_file = NamedTempFile::new().unwrap();
        let path = interface_file.path().to_str().unwrap().to_owned();
        let (_id, interface_text) =
            legacy_move_compiler::interface_generator::write_module_to_string(
                &self.compiled_module_named_address_mapping,
                &module,
            )
            .unwrap();
        interface_file
            .reopen()
            .unwrap()
            .write_all(interface_text.as_bytes())
            .unwrap();
        let source_file = Some((path, interface_file));
        let processed = ProcessedModule {
            module,
            source_file,
        };
        self.modules.insert(id, processed);
    }

    fn add_precompiled(&mut self, named_addr_opt: Option<Symbol>, module: CompiledModule) {
        let id = module.self_id();
        if let Some(named_addr) = named_addr_opt {
            self.compiled_module_named_address_mapping
                .insert(id.clone(), named_addr);
        }
        let processed = ProcessedModule {
            module,
            source_file: None,
        };
        self.modules.insert(id, processed);
    }

    pub fn is_precompiled_dep(&self, id: &ModuleId) -> bool {
        let addr = *id.address();
        let name = id.name().to_string();
        self.pre_compiled_ids.contains(&(addr, name))
    }

    fn check_not_precompiled(&self, id: &ModuleId) {
        assert!(
            !self.is_precompiled_dep(id),
            "Error publishing module: '{}'. \
             Re-publishing modules in pre-compiled lib is not yet supported",
            id
        );
    }
}

fn next_temp_filename(mapping: &BTreeMap<String, String>) -> String {
    match mapping.values().collect::<BTreeSet<_>>().len() {
        0 => "TEMPFILE".to_string(),
        idx => format!("TEMPFILE{idx}"),
    }
}

fn configured_rust_driver() -> Option<String> {
    let path = std::env::var_os("VEREX_RUST_MOVE")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            move_compiler_v2::verex::verex_root()
                .ok()
                .map(|root| root.join("verex-rust-move/.lake/build/bin/verex-rust-move"))
        })?;
    Some(path.to_string_lossy().into_owned())
}

fn normalize_rust_driver_diagnostic(output: String, driver: Option<&str>) -> String {
    let Some(driver) = driver else {
        return output;
    };
    let mut normalized = output;
    for suffix in [
        " failed on `",
        " exited with unexpected status ",
        " was terminated by a signal on `",
    ] {
        let from = format!("`{driver}`{suffix}");
        let to = format!("`verex-rust-move`{suffix}");
        normalized = normalized.replace(&from, &to);
    }
    normalized
}

fn is_external_attribute(attribute: &syn::Attribute) -> bool {
    if !matches!(attribute.style, syn::AttrStyle::Outer) || attribute.path.leading_colon.is_some() {
        return false;
    }
    let segments = attribute
        .path
        .segments
        .iter()
        .map(|segment| {
            matches!(segment.arguments, syn::PathArguments::None).then(|| segment.ident.to_string())
        })
        .collect::<Option<Vec<_>>>();
    matches!(
        segments
            .as_deref()
            .map(|names| names.iter().map(String::as_str).collect::<Vec<_>>())
            .as_deref(),
        Some(["external"] | ["mv", "external"])
    )
}

fn rust_published_module_name(code: &str, crate_name: &str) -> Option<String> {
    let parsed = syn::parse_file(code).ok()?;
    let owned = parsed
        .items
        .into_iter()
        .filter_map(|item| match item {
            syn::Item::Mod(module) if !module.attrs.iter().any(is_external_attribute) => {
                Some(module.ident.to_string())
            },
            _ => None,
        })
        .collect::<Vec<_>>();
    owned
        .iter()
        .find(|name| name.as_str() == crate_name)
        .cloned()
        .or_else(|| owned.into_iter().next())
}

/// The module a source block publishes, where its text determines it.
///
/// Only a republished module needs this: its stale source must leave the
/// dependencies. [`None`] keeps them all, which the compiler rejects as a
/// duplicate symbol if the module really was republished.
fn published_module_id(
    syntax: SyntaxChoice,
    path: &Path,
    code: &str,
    named_address_mapping: &BTreeMap<String, NumericalAddress>,
) -> Option<ModuleId> {
    match syntax {
        SyntaxChoice::Source | SyntaxChoice::Verex => {
            let re = Regex::new(r"module\s+(0x[0-9a-fA-F]+::[A-Za-z]\w*)\s*\{")
                .expect("the module pattern compiles");
            re.captures(code.trim())
                .and_then(|captures| ModuleId::from_str(&captures[1]).ok())
        },
        // A Rust crate's modules are Move modules at the address its name
        // denotes, so the id is that address and the name of the crate's
        // top-level owned module. Both are read from the parsed crate-level
        // items: the crate name is the file name (`taskify` wrote the block
        // under it), and an external module carries `#[mv::external(..)]`.
        SyntaxChoice::Rust => {
            let crate_name = path.file_stem()?.to_str()?.replace('-', "_");
            let address = named_address_mapping.get(&crate_name)?;
            let module = rust_published_module_name(code, &crate_name)?;
            Some(ModuleId::new(
                AccountAddress::new(address.into_bytes()),
                Identifier::new(module).ok()?,
            ))
        },
        SyntaxChoice::ASM => None,
    }
}

fn temp_with_extension(data: NamedTempFile, extension: &str) -> Result<NamedTempFile> {
    if data.path().extension().and_then(|ext| ext.to_str()) == Some(extension) {
        return Ok(data);
    }
    let suffix = format!(".{extension}");
    let mut result = tempfile::Builder::new().suffix(&suffix).tempfile()?;
    std::io::copy(&mut data.reopen()?, result.as_file_mut())?;
    Ok(result)
}

fn compile_source_unit_v2(
    pre_compiled_deps: &PrecompiledFilesModules,
    named_address_mapping: BTreeMap<String, NumericalAddress>,
    deps: &[String],
    path: String,
    known_attributes: &BTreeSet<String>,
    language_version: LanguageVersion,
    experiments: Vec<(String, bool)>,
    include_error_detail: bool,
) -> Result<(AnnotatedCompiledUnit, Option<GlobalEnv>, Option<String>)> {
    let all_deps = {
        // The v2 compiler does not really support precompiled programs, so we must include all the
        // dependent sources with their directories here.
        let mut dirs: BTreeSet<_> = pre_compiled_deps
            .filenames()
            .iter()
            .filter_map(|file_name| {
                Path::new(file_name.as_str())
                    .parent()
                    .map(|p| p.to_string_lossy().to_string())
            })
            .collect();
        remove_sub_dirs(&mut dirs);
        dirs.extend(deps.iter().cloned());
        dirs.into_iter().collect::<Vec<_>>()
    };

    let mut options = move_compiler_v2::Options {
        sources: vec![path],
        dependencies: all_deps,
        named_address_mapping: named_address_mapping
            .into_iter()
            .map(|(alias, addr)| format!("{}={}", alias, addr))
            .collect(),
        known_attributes: known_attributes.clone(),
        language_version: Some(language_version),
        ..move_compiler_v2::Options::default()
    };
    for (exp, value) in experiments {
        options = options.set_experiment(exp, value)
    }
    if options.experiment_on(Experiment::COMPILE_FOR_TESTING) {
        options.compile_test_code = true
    }
    let mut error_writer = termcolor::Buffer::no_color();
    let result = {
        let mut emitter = options.error_emitter(&mut error_writer);
        move_compiler_v2::run_move_compiler(emitter.as_mut(), options)
    };
    let error_str = String::from_utf8_lossy(&error_writer.into_inner()).to_string();
    let (model, mut units) = result.map_err(|error| {
        if include_error_detail || error_str.is_empty() {
            anyhow::anyhow!("compilation errors:\n {}\n{error:#}", error_str)
        } else {
            anyhow::anyhow!("compilation errors:\n {}", error_str)
        }
    })?;
    let unit = if units.len() != 1 {
        anyhow::bail!("expected either one script or one module")
    } else {
        units.pop().unwrap()
    };
    if error_str.is_empty() {
        Ok((unit, Some(model), None))
    } else {
        Ok((unit, None, Some(error_str)))
    }
}

fn remove_sub_dirs(dirs: &mut BTreeSet<String>) {
    for dir in dirs.clone() {
        for other_dir in dirs.clone() {
            if dir != other_dir && dir.starts_with(&other_dir) {
                dirs.remove(&dir);
                break;
            }
        }
    }
}

fn compile_asm_module<'a>(
    deps: impl Iterator<Item = &'a CompiledModule>,
    path: &str,
) -> Result<CompiledModule> {
    if let Either::Left(m) = compile_asm(deps, path)? {
        Ok(m)
    } else {
        bail!("expected a module but found a script")
    }
}

fn compile_asm_script<'a>(
    deps: impl Iterator<Item = &'a CompiledModule>,
    path: &str,
) -> Result<CompiledScript> {
    if let Either::Right(s) = compile_asm(deps, path)? {
        Ok(s)
    } else {
        bail!("expected a script but found a module")
    }
}

fn compile_asm<'a>(
    deps: impl Iterator<Item = &'a CompiledModule>,
    path: &str,
) -> Result<assembler::ModuleOrScript> {
    let options = assembler::Options::default();
    let source = fs::read_to_string(path)?;
    assembler::assemble(&options, &source, deps)
        .map_err(|diags| anyhow!(assembler::diag_to_string("test", &source, diags)))
}

pub fn run_test_impl<'a, Adapter>(
    config: TestRunConfig,
    path: &Path,
    pre_compiled_deps_v2: &'a PrecompiledFilesModules,
    exp_suffix: &Option<String>,
) -> Result<(), Box<dyn std::error::Error>>
where
    Adapter: MoveTestAdapter<'a>,
{
    run_test_impl_with_baseline::<Adapter>(
        config,
        path,
        pre_compiled_deps_v2,
        &BaselineTarget::beside_source(exp_suffix.clone()),
    )
}

/// Runs a test against an explicit [`BaselineTarget`].
pub fn run_test_impl_with_baseline<'a, Adapter>(
    mut config: TestRunConfig,
    path: &Path,
    pre_compiled_deps_v2: &'a PrecompiledFilesModules,
    baseline: &BaselineTarget,
) -> Result<(), Box<dyn std::error::Error>>
where
    Adapter: MoveTestAdapter<'a>,
{
    let extension = path.extension().unwrap().to_str().unwrap();
    let default_syntax = match extension {
        MOVE_EXTENSION | DECOMPILED_EXTENSION => SyntaxChoice::Source,
        MOVE_ASM_EXTENSION | DISASSEMBLED_EXTENSION => SyntaxChoice::ASM,
        LEAN_EXTENSION => SyntaxChoice::Verex,
        RUST_EXTENSION => SyntaxChoice::Rust,
        _ => {
            panic!("unexpected extensions `{}`", extension)
        },
    };

    let mut output = String::new();
    // The private directories of Rust source blocks are owned here, so they
    // outlive the adapter whose state reads those sources and are removed
    // with the test.
    let (tasks, _source_directories) = taskify_with_sources::<
        TaskCommand<
            Adapter::ExtraInitArgs,
            Adapter::ExtraPublishArgs,
            Adapter::ExtraValueArgs,
            Adapter::ExtraRunArgs,
            Adapter::Subcommand,
        >,
    >(path)?;
    let mut tasks = tasks.into_iter().collect::<VecDeque<_>>();
    assert!(!tasks.is_empty());
    let num_tasks = tasks.len();
    writeln!(
        &mut output,
        "processed {} task{}",
        num_tasks,
        if num_tasks > 1 { "s" } else { "" }
    )
    .unwrap();
    let first_task = tasks.pop_front().unwrap();
    let (init_opt, init_task_source_opt) = match &first_task.command {
        TaskCommand::Init(_, _) => {
            let source = first_task.source.clone();
            (
                Some(first_task.map(|known| match known {
                    TaskCommand::Init(command, extra_args) => (command, extra_args),
                    _ => unreachable!(),
                })),
                Some(source),
            )
        },
        _ => {
            tasks.push_front(first_task);
            (None, None)
        },
    };
    let (mut adapter, result_opt) = Adapter::init(
        default_syntax,
        config.clone(),
        pre_compiled_deps_v2,
        init_opt,
    );
    if let Some(source) = init_task_source_opt {
        adapter.cross_compile_task(&source)
    }
    if let Some(result) = result_opt {
        writeln!(output, "\ninit:\n{}", result)?;
    }
    for task in tasks {
        handle_known_task(&mut output, &mut adapter, task);
    }

    handle_expected_output(path, output, baseline, read_env_update_baseline())?;

    config.cross_compilation_targets.clear();
    for target in &adapter.run_config().cross_compilation_targets {
        let source_lines = adapter
            .compiled_state()
            .cross_compiled
            .remove(&target.syntax)
            .unwrap_or_default();
        if !source_lines.is_empty() {
            let path = handle_cross_compiled_output(path, target, &source_lines)?;
            if target.run_after {
                // The artifact's baseline sits beside it, named by the target's
                // own suffix, under the policy already in force.
                run_test_impl_with_baseline::<Adapter>(
                    config.clone(),
                    &path,
                    pre_compiled_deps_v2,
                    &baseline.beside(target.suffix.clone()),
                )?
            }
        }
    }
    Ok(())
}

fn handle_known_task<'a, Adapter: MoveTestAdapter<'a>>(
    output: &mut String,
    adapter: &mut Adapter,
    task: TaskInput<
        TaskCommand<
            Adapter::ExtraInitArgs,
            Adapter::ExtraPublishArgs,
            Adapter::ExtraValueArgs,
            Adapter::ExtraRunArgs,
            Adapter::Subcommand,
        >,
    >,
) {
    let task_number = task.number;
    let task_name = task.name.to_owned();
    let start_line = task.start_line;
    let stop_line = task.stop_line;
    if let Some(data) = &task.data {
        adapter.register_temp_filename(data);
    }
    if adapter.run_config().echo {
        writeln!(
            output,
            "task {} lines {}-{}: {}",
            task_number, start_line, stop_line, task.source
        )
        .unwrap();
    }
    let result = adapter.handle_command(task);
    let result_string = match result {
        Ok(None) => return,
        Ok(Some(s)) => s,
        Err(e) => format!("Error: {}", e),
    };
    let result_string = adapter.rewrite_temp_filenames(result_string);
    assert!(!result_string.is_empty());
    if !adapter.run_config().echo {
        // Print this only if echo is off. With
        // echo this info is already printed.
        write!(
            output,
            "\ntask {} '{}'. lines {}-{}:\n",
            task_number, task_name, start_line, stop_line
        )
        .unwrap();
    }
    writeln!(output, "{}", result_string).unwrap();
}

fn handle_cross_compiled_output(
    test_path: &Path,
    target: &CrossCompileTarget,
    output: &[String],
) -> Result<PathBuf> {
    let ending = match target.syntax {
        SyntaxChoice::Source => DECOMPILED_EXTENSION,
        SyntaxChoice::ASM => DISASSEMBLED_EXTENSION,
        SyntaxChoice::Verex => unreachable!("Verex is not a cross-compilation target"),
        SyntaxChoice::Rust => unreachable!("Rust is not a cross-compilation target"),
    };
    let file_name = test_path
        .with_extension(ending)
        .file_name()
        .expect("file name")
        .to_string_lossy()
        .to_string();
    let mut path = test_path.parent().expect("parent_directory").to_path_buf();
    path.push("round-trip");
    path.push(file_name);
    let mut text = output.join("\n");
    text.insert_str(
        0,
        &format!(
            "//**** Cross-compiled for `{}` syntax from `{}`\n\n",
            target.syntax,
            test_path.display()
        ),
    );
    write_creating_parent(&path, &text)?;
    Ok(path)
}

/// Controls whether a suite may create or update a baseline.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpdatePolicy {
    /// Never creates or updates the baseline. An update request is ignored;
    /// missing baselines and mismatches still fail.
    Forbidden,
    /// Updates an existing baseline but never creates one.
    ExistingOnly,
    /// Creates or updates the baseline.
    CreateOrUpdate,
    /// Always writes the output to the baseline path, creating missing parent
    /// directories. Callers use this mode to capture output without a comparison
    /// or a baseline-update request.
    AlwaysWrite,
}

impl UpdatePolicy {
    /// Whether the output is written to the baseline instead of compared with
    /// it, given whether an update is requested and the baseline exists.
    fn writes(self, update_requested: bool, exists: bool) -> bool {
        match self {
            UpdatePolicy::Forbidden => false,
            UpdatePolicy::ExistingOnly => update_requested && exists,
            UpdatePolicy::CreateOrUpdate => update_requested,
            UpdatePolicy::AlwaysWrite => true,
        }
    }

    /// Why the baseline could not be created, for a missing-file failure.
    fn cannot_create_hint(self) -> &'static str {
        match self {
            UpdatePolicy::Forbidden => {
                "\nThis baseline is owned by another test suite and cannot be created from here; \
                 add the test to the owning suite first."
            },
            UpdatePolicy::ExistingOnly => {
                "\nThis baseline overrides another suite's, so it must be declared in the \
                 exception manifest before it can be written."
            },
            UpdatePolicy::CreateOrUpdate | UpdatePolicy::AlwaysWrite => "",
        }
    }
}

/// Where a test's expected output lives.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BaselineLocation {
    /// Beside the test source, using the suffix or `exp` by default.
    BesideSource { suffix: Option<String> },
    /// At an explicit path.
    At(PathBuf),
}

/// Where a test's expected output lives, and whether this suite may write it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BaselineTarget {
    pub location: BaselineLocation,
    pub update_policy: UpdatePolicy,
}

impl BaselineTarget {
    /// A source-adjacent baseline that may be created or updated.
    pub fn beside_source(suffix: Option<String>) -> Self {
        Self::beside_source_with(suffix, UpdatePolicy::CreateOrUpdate)
    }

    /// The baseline beside its source, under an explicit policy.
    pub fn beside_source_with(suffix: Option<String>, update_policy: UpdatePolicy) -> Self {
        Self {
            location: BaselineLocation::BesideSource { suffix },
            update_policy,
        }
    }

    /// A baseline at `path`, under an explicit policy.
    pub fn at(path: impl Into<PathBuf>, update_policy: UpdatePolicy) -> Self {
        Self {
            location: BaselineLocation::At(path.into()),
            update_policy,
        }
    }

    /// A source-adjacent target that preserves the current update policy.
    fn beside(&self, suffix: Option<String>) -> Self {
        Self::beside_source_with(suffix, self.update_policy)
    }

    fn path(&self, test_path: &Path) -> PathBuf {
        match &self.location {
            BaselineLocation::BesideSource { suffix } => {
                add_exp_suffix(test_path, suffix.as_deref())
            },
            BaselineLocation::At(path) => path.clone(),
        }
    }
}

/// Writes `text` to `path`, creating parent directories as needed for
/// override baselines and cross-compiled outputs.
fn write_creating_parent(path: &Path, text: &str) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, text)?;
    Ok(())
}

/// Compares `output` with `target`, or writes it to the baseline when an update
/// is requested and permitted, or always under [`UpdatePolicy::AlwaysWrite`].
/// Passing `update_requested` explicitly keeps policy behavior testable without
/// changing the process environment.
fn handle_expected_output(
    test_path: &Path,
    output: impl AsRef<str>,
    target: &BaselineTarget,
    update_requested: bool,
) -> Result<()> {
    let output = output.as_ref();
    assert!(!output.is_empty());
    let exp_path = target.path(test_path);

    if target
        .update_policy
        .writes(update_requested, exp_path.exists())
    {
        write_creating_parent(&exp_path, output)?;
        return Ok(());
    }

    if !exp_path.exists() {
        match target.update_policy {
            UpdatePolicy::CreateOrUpdate => write_creating_parent(&exp_path, "")?,
            UpdatePolicy::Forbidden | UpdatePolicy::ExistingOnly => anyhow::bail!(
                "missing baseline `{}` for `{}`{}",
                exp_path.display(),
                test_path.display(),
                target.update_policy.cannot_create_hint(),
            ),
            UpdatePolicy::AlwaysWrite => unreachable!("an always-written baseline is not compared"),
        }
    }
    let expected_output = std::fs::read_to_string(&exp_path)?
        .replace("\r\n", "\n")
        .replace('\r', "\n");
    if output != expected_output {
        let msg = format!(
            "Expected errors differ from actual errors (for `{}`):\n{}",
            test_path.display(),
            format_diff(expected_output, output),
        );
        match target.update_policy {
            UpdatePolicy::CreateOrUpdate | UpdatePolicy::ExistingOnly => {
                anyhow::bail!(add_update_baseline_fix(msg))
            },
            UpdatePolicy::Forbidden => anyhow::bail!(
                "{msg}\nThis baseline is owned by another test suite, so the output above is a \
                 divergence between the two suites' implementations. Either make this suite \
                 produce the recorded output, or record the divergence in this suite's own \
                 override baseline; the shared baseline cannot be updated from here."
            ),
            UpdatePolicy::AlwaysWrite => unreachable!("an always-written baseline is not compared"),
        }
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod baseline_tests {
    use super::*;
    use tempfile::TempDir;

    fn check(
        exp_path: &Path,
        output: &str,
        update_policy: UpdatePolicy,
        update_requested: bool,
    ) -> Result<()> {
        handle_expected_output(
            Path::new("some/test.move"),
            output,
            &BaselineTarget::at(exp_path, update_policy),
            update_requested,
        )
    }

    #[test]
    fn a_forbidden_baseline_is_not_written_even_when_an_update_is_requested() {
        let dir = TempDir::new().unwrap();
        let exp = dir.path().join("test.exp");
        std::fs::write(&exp, "recorded").unwrap();

        let error = check(&exp, "different", UpdatePolicy::Forbidden, true).unwrap_err();
        assert!(
            error.to_string().contains("cannot be updated from here"),
            "unexpected error: {error}"
        );
        assert_eq!(std::fs::read_to_string(&exp).unwrap(), "recorded");
    }

    #[test]
    fn a_forbidden_baseline_that_matches_passes_even_under_an_update_request() {
        // Ignoring a forbidden update must not turn a match into a failure.
        let dir = TempDir::new().unwrap();
        let exp = dir.path().join("test.exp");
        std::fs::write(&exp, "recorded").unwrap();

        check(&exp, "recorded", UpdatePolicy::Forbidden, true).unwrap();
        assert_eq!(std::fs::read_to_string(&exp).unwrap(), "recorded");
    }

    #[test]
    fn a_forbidden_baseline_that_is_missing_fails_without_being_created() {
        let dir = TempDir::new().unwrap();
        let exp = dir.path().join("test.exp");

        let error = check(&exp, "output", UpdatePolicy::Forbidden, false).unwrap_err();
        assert!(
            error.to_string().contains("missing baseline"),
            "unexpected error: {error}"
        );
        assert!(
            !exp.exists(),
            "a compare-only run must not create baselines"
        );
    }

    #[test]
    fn a_mismatch_against_a_forbidden_baseline_does_not_suggest_updating_it() {
        let dir = TempDir::new().unwrap();
        let exp = dir.path().join("test.exp");
        std::fs::write(&exp, "recorded").unwrap();

        let error = check(&exp, "different", UpdatePolicy::Forbidden, false).unwrap_err();
        let message = error.to_string();
        assert!(
            !message.contains("UB=1"),
            "unexpected suggestion: {message}"
        );
        assert!(message.contains("cannot be updated from here"));
    }

    #[test]
    fn an_existing_only_baseline_is_updated_but_never_created() {
        let dir = TempDir::new().unwrap();
        let present = dir.path().join("present.exp");
        std::fs::write(&present, "old").unwrap();
        check(&present, "new", UpdatePolicy::ExistingOnly, true).unwrap();
        assert_eq!(std::fs::read_to_string(&present).unwrap(), "new");

        let absent = dir.path().join("absent.exp");
        let error = check(&absent, "new", UpdatePolicy::ExistingOnly, true).unwrap_err();
        assert!(
            error.to_string().contains("exception manifest"),
            "unexpected error: {error}"
        );
        assert!(!absent.exists());
    }

    #[test]
    fn a_mismatching_existing_only_baseline_suggests_updating_not_declaring() {
        // The file exists, so it is already declared; the remedy is `UB=1`.
        let dir = TempDir::new().unwrap();
        let exp = dir.path().join("test.exp");
        std::fs::write(&exp, "recorded").unwrap();

        let error = check(&exp, "different", UpdatePolicy::ExistingOnly, false).unwrap_err();
        let message = error.to_string();
        assert!(message.contains("UB=1"), "unexpected message: {message}");
        assert!(
            !message.contains("exception manifest"),
            "an existing override is already declared: {message}"
        );
    }

    #[test]
    fn an_owned_baseline_keeps_the_legacy_write_and_empty_create_behavior() {
        let dir = TempDir::new().unwrap();

        // An update request replaces an existing owned baseline.
        let exp = dir.path().join("test.exp");
        std::fs::write(&exp, "old").unwrap();
        check(&exp, "new", UpdatePolicy::CreateOrUpdate, true).unwrap();
        assert_eq!(std::fs::read_to_string(&exp).unwrap(), "new");

        // A missing baseline is created empty, then compared against, so the
        // first run of a new test reports its whole output as a diff.
        let fresh = dir.path().join("fresh.exp");
        let error = check(&fresh, "output", UpdatePolicy::CreateOrUpdate, false).unwrap_err();
        assert!(error.to_string().contains("UB=1"));
        assert_eq!(std::fs::read_to_string(&fresh).unwrap(), "");
    }

    #[test]
    fn an_always_written_baseline_records_the_output_without_comparing() {
        let dir = TempDir::new().unwrap();
        for update_requested in [false, true] {
            // A missing baseline is created with the output, directory included.
            let fresh = dir
                .path()
                .join(format!("fresh{update_requested}/nested/test.exp"));
            check(
                &fresh,
                "output",
                UpdatePolicy::AlwaysWrite,
                update_requested,
            )
            .unwrap();
            assert_eq!(std::fs::read_to_string(&fresh).unwrap(), "output");

            // A different baseline is replaced, not reported as a mismatch.
            let exp = dir.path().join(format!("test{update_requested}.exp"));
            std::fs::write(&exp, "old").unwrap();
            check(&exp, "new", UpdatePolicy::AlwaysWrite, update_requested).unwrap();
            assert_eq!(std::fs::read_to_string(&exp).unwrap(), "new");
        }
    }

    #[test]
    fn a_created_baseline_gets_its_directory() {
        let dir = TempDir::new().unwrap();
        let exp = dir.path().join("corpus/nested/test.exp");
        check(&exp, "output", UpdatePolicy::CreateOrUpdate, true).unwrap();
        assert_eq!(std::fs::read_to_string(&exp).unwrap(), "output");
    }

    #[test]
    fn a_matching_output_passes_under_every_policy() {
        let dir = TempDir::new().unwrap();
        for (index, policy) in [
            UpdatePolicy::Forbidden,
            UpdatePolicy::ExistingOnly,
            UpdatePolicy::CreateOrUpdate,
            UpdatePolicy::AlwaysWrite,
        ]
        .into_iter()
        .enumerate()
        {
            let exp = dir.path().join(format!("test{index}.exp"));
            std::fs::write(&exp, "same").unwrap();
            check(&exp, "same", policy, false).unwrap();
        }
    }

    #[test]
    fn a_source_adjacent_target_derives_its_path_from_the_source() {
        assert_eq!(
            BaselineTarget::beside_source(None).path(Path::new("a/b.move")),
            PathBuf::from("a/b.exp")
        );
        assert_eq!(
            BaselineTarget::beside_source(Some("optimize.exp".to_owned()))
                .path(Path::new("a/b.move")),
            PathBuf::from("a/b.optimize.exp")
        );
    }

    #[test]
    fn rust_driver_diagnostic_normalization_preserves_unrelated_text() {
        let configured = "/home/user/verex/verex-rust-move/.lake/build/bin/verex-rust-move";
        let output = format!(
            "`{configured}` failed on `TEMPFILE1`:\n\
             note: see `/other/path/verex-rust-move` and `{configured}` in prose\n\
             `/other/path/verex-rust-move` failed on `TEMPFILE1`:\n"
        );
        let normalized = normalize_rust_driver_diagnostic(output, Some(configured));
        assert_eq!(
            normalized,
            "`verex-rust-move` failed on `TEMPFILE1`:\n\
             note: see `/other/path/verex-rust-move` and `/home/user/verex/verex-rust-move/.lake/build/bin/verex-rust-move` in prose\n\
             `/other/path/verex-rust-move` failed on `TEMPFILE1`:\n"
        );
    }

    #[test]
    fn rust_published_module_parses_crate_items_across_layouts_and_fixtures() {
        let mut addresses = BTreeMap::new();
        addresses.insert(
            "my_crate".to_owned(),
            NumericalAddress::parse_str("0x42").unwrap(),
        );
        let resolve = |code: &str| {
            published_module_id(
                SyntaxChoice::Rust,
                Path::new("/tmp/my-crate.rs"),
                code,
                &addresses,
            )
            .map(|id| id.short_str_lossless())
        };

        // Multi-line external binding with bodyless functions before an owned module with a non-crate name.
        assert_eq!(
            resolve(
                "#[mv::external(user)]\npub mod opaque { pub struct Opaque { value: u64 } pub fn make(value: u64) -> Opaque; }\n\
                 #[external(std)]\nmod string { pub fn utf8(bytes: Vec<u8>); }\n\
                 pub mod vault { pub fn run() -> u64 { 1 } }\n"
            ),
            Some("0x42::vault".to_owned())
        );

        // Single-line `#[mv::external(user)] pub mod opaque {}` followed by owned `pub mod vault {}`.
        assert_eq!(
            resolve(
                "#[mv::external(user)] pub mod opaque { pub fn make(v: u64) -> u64; }\n\
                 pub mod vault { pub fn run() -> u64 { 1 } }\n"
            ),
            Some("0x42::vault".to_owned())
        );

        // Same-line external and owned module declarations, and leading whitespace on top-level items.
        assert_eq!(
            resolve(
                "  #[mv::external(user)] pub mod opaque {}   pub mod vault { pub mod nested {} }\n"
            ),
            Some("0x42::vault".to_owned())
        );

        // Leading whitespace on a top-level owned module after an indented external module.
        assert_eq!(
            resolve(
                "    #[mv::external(user)]\n    pub mod opaque {\n        pub fn make() -> u64;\n    }\n\
                     pub(crate) mod vault {\n        pub mod inner {}\n    }\n"
            ),
            Some("0x42::vault".to_owned())
        );

        // Nested modules inside an external module or comments/strings are not crate-level modules.
        assert_eq!(
            resolve(
                "// pub mod comment_fake {}\n\
                 /* pub mod block_comment_fake {} */\n\
                 #[mv::external(user)] pub mod opaque { pub mod nested_inside_external {} }\n"
            ),
            None
        );

        // Every `.rs` transactional fixture's Rust publish task parses via `syn::parse_file`
        // and resolves to its owned crate module.
        let corpus = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../move-compiler-v2/transactional-tests/tests/verex-rust");
        let mut fixture_count = 0usize;
        for entry in std::fs::read_dir(&corpus).expect("verex-rust transactional corpus exists") {
            let path = entry.unwrap().path();
            if path.extension().and_then(|ext| ext.to_str()) != Some("rs") {
                continue;
            }
            let stem = path.file_stem().unwrap().to_str().unwrap();
            let text = std::fs::read_to_string(&path).unwrap();
            for block in text.split("//# publish").skip(1) {
                let first_line = block.lines().next().unwrap_or("");
                if first_line.contains("--syntax=move") {
                    continue;
                }
                let code = block
                    .lines()
                    .skip(1)
                    .take_while(|line| !line.trim_start().starts_with("//#"))
                    .collect::<Vec<_>>()
                    .join("\n");
                assert!(
                    syn::parse_file(&code).is_ok(),
                    "syn::parse_file rejected Rust publish block in `{}`",
                    path.display()
                );
                assert_eq!(
                    rust_published_module_name(&code, stem).as_deref(),
                    Some(stem),
                    "unexpected module name in `{}`",
                    path.display()
                );
                fixture_count += 1;
            }
        }
        assert!(
            fixture_count >= 41,
            "expected at least 41 Rust publish blocks, saw {fixture_count}"
        );
    }
}

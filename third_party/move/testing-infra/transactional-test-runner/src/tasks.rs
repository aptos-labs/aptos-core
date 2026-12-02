// Parts of the file are Copyright (c) The Diem Core Contributors
// Parts of the file are Copyright (c) The Move Contributors
// Parts of the file are Copyright (c) Aptos Foundation
// All Aptos Foundation code and content is licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

#![forbid(unsafe_code)]

use crate::templates::TemplateContext;
use anyhow::{anyhow, bail, Result};
use clap::*;
use legacy_move_compiler::shared::NumericalAddress;
use move_command_line_common::{
    address::ParsedAddress,
    files::{LEAN_EXTENSION, MOVE_ASM_EXTENSION, MOVE_EXTENSION, RUST_EXTENSION},
    types::{ParsedStructType, ParsedType},
    values::{ParsableValue, ParsedValue},
};
use move_core_types::identifier::Identifier;
use std::{
    convert::TryInto,
    fmt,
    fmt::{Debug, Formatter},
    fs,
    path::Path,
    str::FromStr,
};
use tempfile::{NamedTempFile, TempDir};

#[derive(Debug)]
pub struct TaskInput<Command> {
    pub command: Command,
    pub name: String,
    pub number: usize,
    pub source: String,
    pub start_line: usize,
    pub command_lines_stop: usize,
    pub stop_line: usize,
    pub data: Option<NamedTempFile>,
}

/// Preprocesses command tokens so that negative number values for `--args` use the
/// `--args=VALUE` syntax. This avoids clap interpreting `-1i64` as a flag.
///
/// For example, `["--args", "-1i64", "2u64"]` becomes `["--args=-1i64", "--args=2u64"]`.
fn preprocess_args_with_negative_numbers(tokens: Vec<&str>) -> Vec<String> {
    let mut result: Vec<String> = Vec::with_capacity(tokens.len());
    let mut i = 0;
    while i < tokens.len() {
        if tokens[i] == "--args" {
            i += 1;
            // Collect values that belong to --args: anything that isn't a flag or `--`.
            let mut values = vec![];
            while i < tokens.len() && is_args_value(tokens[i]) {
                values.push(tokens[i]);
                i += 1;
            }
            let has_negative = values.iter().any(|v| v.starts_with('-'));
            if has_negative {
                // Use --args=VALUE for all values so clap doesn't interpret
                // negative numbers like `-1i64` as flags.
                for v in values {
                    result.push(format!("--args={}", v));
                }
            } else {
                result.push("--args".to_string());
                for v in values {
                    result.push(v.to_string());
                }
            }
        } else {
            result.push(tokens[i].to_string());
            i += 1;
        }
    }
    result
}

/// Returns true if `s` looks like a value for `--args` rather than a flag or `--` terminator.
/// Values are tokens that don't start with `-`, or tokens that start with `-` followed by a
/// digit (i.e., negative numbers like `-1i64`).
fn is_args_value(s: &str) -> bool {
    !s.starts_with('-') || (s.len() > 1 && s.as_bytes()[1].is_ascii_digit())
}

/// The tasks of a test file, for a caller which does not take the private
/// directories of their source blocks.
///
/// Only a Rust test has one, so this is the whole behaviour for every other
/// syntax. Such a directory is persisted instead of removed, because a task's
/// source file must outlive the task; [`taskify_with_sources`] hands it to a
/// caller which owns it for the test instead.
pub fn taskify<Command: Debug + Parser>(filename: &Path) -> Result<Vec<TaskInput<Command>>> {
    let (tasks, source_directories) = taskify_with_sources(filename)?;
    for directory in source_directories {
        let _ = directory.keep();
    }
    Ok(tasks)
}

/// The tasks of a test file, with the private directories holding the source
/// blocks which need a name of their own. They are removed when the returned
/// value is dropped, so a caller keeps them for as long as the test state
/// which reads those sources.
#[allow(clippy::needless_collect)]
pub fn taskify_with_sources<Command: Debug + Parser>(
    filename: &Path,
) -> Result<(Vec<TaskInput<Command>>, Vec<TempDir>)> {
    use regex::Regex;
    use std::io::Write;
    // checks whether there is a tera statement or comment header
    let re_is_tera = Regex::new(r"(?m)^\s*\{(%|#)").unwrap();
    // checks for lines that are entirely whitespace
    let re_whitespace = Regex::new(r"^\s*$").unwrap();
    let extension = filename.extension().and_then(|ext| ext.to_str());
    let is_lean = extension == Some(LEAN_EXTENSION);
    let is_rust = extension == Some(RUST_EXTENSION);
    // Checks for ordinary source comments. Lean additionally uses `--`.
    // here the next character is whitespace or an ASCII character other than #
    let comment_pattern = if is_lean {
        r"^\s*(?://|--)(\s|[\x20-\x22]|[[\x24-\x7E]])"
    } else {
        r"^\s*//(\s|[\x20-\x22]|[[\x24-\x7E]])"
    };
    let re_comment = Regex::new(comment_pattern).unwrap();
    // Checks for transactional commands. Verex sources may use `--#`, which
    // is also a valid Lean line comment; retain `//#` for compatibility.
    // cutting leading/trailing whitespace
    // capturing the command text
    let command_pattern = if is_lean {
        r"^\s*(?://#|--#)\s*(.*)\s*$"
    } else {
        r"^\s*//#\s*(.*)\s*$"
    };
    let re_command_text = Regex::new(command_pattern).unwrap();

    let mut file_content = fs::read_to_string(filename)?;
    if re_is_tera.is_match(&file_content) {
        let template_context = TemplateContext::default();
        file_content = template_context.expand(&file_content)?
    }
    let lines: Vec<String> = file_content.lines().map(|s| s.to_owned()).collect();

    let lines_iter = lines.into_iter().enumerate().map(|(idx, l)| (idx + 1, l));
    let skipped_whitespace = lines_iter.skip_while(|(_line_number, line)| {
        re_whitespace.is_match(line) || re_comment.is_match(line)
    });
    let mut bucketed_lines = vec![];
    let mut cur_commands = vec![];
    let mut cur_text = vec![];
    let mut in_command = true;
    for (line_number, line) in skipped_whitespace {
        if let Some(captures) = re_command_text.captures(&line) {
            if !in_command {
                bucketed_lines.push((cur_commands, cur_text));
                cur_commands = vec![];
                cur_text = vec![];
                in_command = true;
            }
            let command_text = match captures.len() {
                1 => continue,
                2 => captures.get(1).unwrap().as_str().to_string(),
                n => panic!("COMMAND_TEXT captured {}. expected 1 or 2", n),
            };
            if command_text.is_empty() {
                continue;
            }
            cur_commands.push((line_number, command_text))
        } else if re_whitespace.is_match(&line) {
            in_command = false;
            continue;
        } else {
            in_command = false;
            cur_text.push((line_number, line))
        }
    }
    bucketed_lines.push((cur_commands, cur_text));

    if bucketed_lines.is_empty() {
        return Ok((vec![], vec![]));
    }

    let mut tasks = vec![];
    let mut source_directories = vec![];
    for (number, (commands, text)) in bucketed_lines.into_iter().enumerate() {
        if commands.is_empty() {
            assert!(number == 0);
            bail!("No initial command")
        }

        let start_line = commands.first().unwrap().0;
        let command_lines_stop = commands.last().unwrap().0;
        let mut command_source = "".to_owned();
        for (line_number, text) in commands {
            assert!(!text.is_empty(), "{}: {}", line_number, text);
            command_source = format!("{} {}", command_source, text);
        }
        let command_text = format!("task {}", command_source);
        if let Some((_, line)) = text.first() {
            // Append first text line for better context
            if !line.is_empty() {
                command_source = format!("{} [{}]", command_source, line)
            }
        }
        let command_split = command_text.split_ascii_whitespace().collect::<Vec<_>>();
        let name_opt = command_split.get(1).map(|s| (*s).to_owned());
        let command_split = preprocess_args_with_negative_numbers(command_split);
        let command = match Command::try_parse_from(command_split) {
            Ok(command) => command,
            Err(e) => {
                let mut spit_iter = command_text.split_ascii_whitespace();
                // skip 'task'
                spit_iter.next();
                let help_command = match spit_iter.next() {
                    None => vec!["task", "--help"],
                    Some(c) => vec!["task", c, "--help"],
                };
                let help = match Command::try_parse_from(help_command) {
                    Ok(_) => panic!(),
                    Err(e) => e,
                };
                bail!(
                    "Invalid command. Got error {}\nLines {} - {}.\n{}",
                    e,
                    start_line,
                    command_lines_stop,
                    help
                )
            },
        };
        let name = name_opt.unwrap();

        let stop_line = if text.is_empty() {
            command_lines_stop
        } else {
            text[text.len() - 1].0
        };

        let file_text_vec = (0..command_lines_stop)
            .map(|_| String::new())
            .chain(text.into_iter().map(|(_ln, l)| l))
            .collect::<Vec<String>>();
        let data = if file_text_vec.iter().all(|s| re_whitespace.is_match(s)) {
            None
        } else {
            let content = file_text_vec.join("\n");
            let data = if is_rust {
                let directory = tempfile::Builder::new()
                    .prefix("verex-rust-task-")
                    .tempdir()?;
                let file = rust_source_file(filename, directory.path())?;
                source_directories.push(directory);
                file
            } else {
                // Preserve the test's source extension. Compiler frontends use
                // it to distinguish Move, MASM, and Verex source blocks.
                let suffix = filename
                    .extension()
                    .and_then(|ext| ext.to_str())
                    .map(|ext| format!(".{ext}"))
                    .unwrap_or_default();
                tempfile::Builder::new().suffix(&suffix).tempfile()?
            };
            data.reopen()?.write_all(content.as_bytes())?;
            Some(data)
        };

        tasks.push(TaskInput {
            command,
            name,
            number,
            source: command_source,
            start_line,
            command_lines_stop,
            stop_line,
            data,
        })
    }
    Ok((tasks, source_directories))
}

/// The file a Rust source block is written to, named after the test file.
///
/// The crate name of a single-file Rust source is its file name, and the crate
/// name is the Move named address of the crate's modules, so the block cannot
/// go into a randomly named temporary file. It goes under that exact name
/// into `directory`, one per block, which the caller owns for as long as the
/// test state which reads the source.
fn rust_source_file(filename: &Path, directory: &Path) -> Result<NamedTempFile> {
    let stem = filename
        .file_stem()
        .and_then(|stem| stem.to_str())
        .ok_or_else(|| anyhow!("test file `{}` has no crate name", filename.display()))?;
    Ok(tempfile::Builder::new()
        .prefix(stem)
        .suffix(&format!(".{RUST_EXTENSION}"))
        .rand_bytes(0)
        .tempfile_in(directory)?)
}

impl<T> TaskInput<T> {
    pub fn map<U>(self, f: impl FnOnce(T) -> U) -> TaskInput<U> {
        let Self {
            command,
            name,
            number,
            source,
            start_line,
            command_lines_stop,
            stop_line,
            data,
        } = self;
        TaskInput {
            command: f(command),
            name,
            number,
            source,
            start_line,
            command_lines_stop,
            stop_line,
            data,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum SyntaxChoice {
    Source,
    ASM,
    Verex,
    /// Rust contract sources, compiled to Move XIR. Like [`SyntaxChoice::Verex`]
    /// a source syntax only: neither scripts nor cross-compilation.
    Rust,
}

/// When printing bytecode, the input program must either be a script or a module.
#[derive(Debug, Copy, Clone, ValueEnum)]
pub enum PrintBytecodeInputChoice {
    Script,
    Module,
}

/// Translates the given Move module or script into bytecode, then prints a textual
/// representation of that bytecode.
#[derive(Debug, Parser)]
pub struct PrintBytecodeCommand {
    /// The kind of input: either a script, or a module.
    #[clap(long = "input", value_enum, ignore_case = true, default_value_t = PrintBytecodeInputChoice::Script)]
    pub input: PrintBytecodeInputChoice,
    /// Select Move source ("move"), Move Assembler ("masm"), Verex source
    /// ("lean"), or Rust source ("rs"). Is inferred
    /// from filename if absent.
    #[clap(long = "syntax")]
    pub syntax: Option<SyntaxChoice>,
}

#[derive(Debug, Parser)]
pub struct InitCommand {
    /// Supply a space-separated list of name=number addresses.
    #[clap(
        long = "addresses",
        value_parser = legacy_move_compiler::shared::parse_named_address,
        num_args = 0..,
    )]
    pub named_addresses: Vec<(String, NumericalAddress)>,
}

#[derive(Debug, Parser)]
pub struct PublishCommand {
    #[clap(long = "gas-budget")]
    pub gas_budget: Option<u64>,
    #[clap(long = "syntax")]
    pub syntax: Option<SyntaxChoice>,
    #[clap(long = "print-bytecode")]
    pub print_bytecode: bool,
}

#[derive(Debug, Parser)]
pub struct RunCommand<ExtraValueArgs: ParsableValue> {
    #[clap(
        long = "signers",
        alias = "signer",
        value_parser = ParsedAddress::parse,
        num_args = 0..
    )]
    pub signers: Vec<ParsedAddress>,
    #[clap(
        long = "args",
        value_parser = ParsedValue::<ExtraValueArgs>::parse,
        num_args = 0..,
    )]
    pub args: Vec<ParsedValue<ExtraValueArgs>>,
    #[clap(
        long = "type-args",
        value_parser = ParsedType::parse,
        num_args = 0..,
    )]
    pub type_args: Vec<ParsedType>,
    #[clap(long = "gas-budget")]
    pub gas_budget: Option<u64>,
    #[clap(long = "syntax")]
    pub syntax: Option<SyntaxChoice>,
    #[clap(name = "NAME", value_parser = parse_qualified_module_access)]
    pub name: Option<(ParsedAddress, Identifier, Identifier)>,
    #[clap(long = "print-bytecode")]
    pub print_bytecode: bool,
    #[clap(
        long = "exec-group",
        alias = "exec_group",
        help = "Allow to group transactions into the same block."
    )]
    pub exec_group: Option<u64>,
}

#[derive(Debug, Parser)]
pub struct ViewCommand {
    #[clap(long = "address", value_parser = ParsedAddress::parse)]
    pub address: ParsedAddress,
    #[clap(long = "resource", value_parser = ParsedStructType::parse)]
    pub resource: ParsedStructType,
}

#[derive(Debug)]
pub enum TaskCommand<
    ExtraInitArgs: Parser,
    ExtraPublishArgs: Parser,
    ExtraValueArgs: ParsableValue,
    ExtraRunArgs: Parser,
    SubCommands: Parser,
> {
    Init(InitCommand, ExtraInitArgs),
    PrintBytecode(PrintBytecodeCommand),
    Publish(PublishCommand, ExtraPublishArgs),
    Run(RunCommand<ExtraValueArgs>, ExtraRunArgs),
    View(ViewCommand),
    Subcommand(SubCommands),
}

impl<
        ExtraInitArgs: Parser,
        ExtraPublishArgs: Parser,
        ExtraValueArgs: ParsableValue,
        ExtraRunArgs: Parser,
        SubCommands: Parser,
    > FromArgMatches
    for TaskCommand<ExtraInitArgs, ExtraPublishArgs, ExtraValueArgs, ExtraRunArgs, SubCommands>
{
    fn from_arg_matches(matches: &ArgMatches) -> Result<Self, Error> {
        Ok(match matches.subcommand() {
            Some(("init", matches)) => TaskCommand::Init(
                FromArgMatches::from_arg_matches(matches)?,
                FromArgMatches::from_arg_matches(matches)?,
            ),
            Some(("print-bytecode", matches)) => {
                TaskCommand::PrintBytecode(FromArgMatches::from_arg_matches(matches)?)
            },
            Some(("publish", matches)) => TaskCommand::Publish(
                FromArgMatches::from_arg_matches(matches)?,
                FromArgMatches::from_arg_matches(matches)?,
            ),
            Some(("run", matches)) => TaskCommand::Run(
                FromArgMatches::from_arg_matches(matches)?,
                FromArgMatches::from_arg_matches(matches)?,
            ),
            Some(("view", matches)) => {
                TaskCommand::View(FromArgMatches::from_arg_matches(matches)?)
            },
            _ => TaskCommand::Subcommand(SubCommands::from_arg_matches(matches)?),
        })
    }

    fn update_from_arg_matches(&mut self, matches: &ArgMatches) -> Result<(), Error> {
        *self = Self::from_arg_matches(matches)?;
        Ok(())
    }
}

impl<
        ExtraInitArgs: Parser,
        ExtraPublishArgs: Parser,
        ExtraValueArgs: ParsableValue,
        ExtraRunArgs: Parser,
        SubCommands: Parser,
    > CommandFactory
    for TaskCommand<ExtraInitArgs, ExtraPublishArgs, ExtraValueArgs, ExtraRunArgs, SubCommands>
{
    fn command() -> Command {
        SubCommands::command()
            .name("Task Command")
            .subcommand(InitCommand::augment_args(ExtraInitArgs::command()).name("init"))
            .subcommand(PrintBytecodeCommand::command().name("print-bytecode"))
            .subcommand(PublishCommand::augment_args(ExtraPublishArgs::command()).name("publish"))
            .subcommand(
                RunCommand::<ExtraValueArgs>::augment_args(ExtraRunArgs::command()).name("run"),
            )
            .subcommand(ViewCommand::command().name("view"))
    }

    fn command_for_update() -> Command {
        todo!()
    }
}
// Note: this needs to be manually implemented because clap cannot handle generic tuples
// with more than 1 element currently.
//
// The code is a simplified version of what `#[derive(Parser)` would generate had it worked.
// (`cargo expand` is useful in printing out the derived code.)
//
impl<
        ExtraInitArgs: Parser,
        ExtraPublishArgs: Parser,
        ExtraValueArgs: ParsableValue,
        ExtraRunArgs: Parser,
        SubCommands: Parser,
    > Parser
    for TaskCommand<ExtraInitArgs, ExtraPublishArgs, ExtraValueArgs, ExtraRunArgs, SubCommands>
{
}

#[derive(Debug, Parser)]
pub struct EmptyCommand {}

fn parse_qualified_module_access(s: &str) -> Result<(ParsedAddress, Identifier, Identifier)> {
    let [addr_str, module_str, struct_str]: [&str; 3] =
        s.split("::").collect::<Vec<_>>().try_into().map_err(|e| {
            anyhow!(
                "Invalid module access. \
                 Expected 3 distinct parts, address, module, and struct. Got error {:?}",
                e
            )
        })?;
    let addr = ParsedAddress::parse(addr_str)?;
    let module = Identifier::new(module_str)?;
    let struct_ = Identifier::new(struct_str)?;
    Ok((addr, module, struct_))
}

impl fmt::Display for SyntaxChoice {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            SyntaxChoice::Source => MOVE_EXTENSION,
            SyntaxChoice::ASM => MOVE_ASM_EXTENSION,
            SyntaxChoice::Verex => LEAN_EXTENSION,
            SyntaxChoice::Rust => RUST_EXTENSION,
        })
    }
}

impl FromStr for SyntaxChoice {
    type Err = anyhow::Error;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            MOVE_EXTENSION => Ok(SyntaxChoice::Source),
            MOVE_ASM_EXTENSION => Ok(SyntaxChoice::ASM),
            LEAN_EXTENSION => Ok(SyntaxChoice::Verex),
            RUST_EXTENSION => Ok(SyntaxChoice::Rust),
            _ => Err(anyhow!(
                "Invalid syntax choice. Expected '{}', '{}', '{}', or '{}'",
                MOVE_EXTENSION,
                MOVE_ASM_EXTENSION,
                LEAN_EXTENSION,
                RUST_EXTENSION
            )),
        }
    }
}

impl FromStr for PrintBytecodeInputChoice {
    type Err = anyhow::Error;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "script" => Ok(PrintBytecodeInputChoice::Script),
            "module" => Ok(PrintBytecodeInputChoice::Module),
            _ => Err(anyhow!(
                "Invalid input choice. Expected 'script' or 'module'"
            )),
        }
    }
}

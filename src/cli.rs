//! Command-line interface argument parsing, subcommand dispatch, and pipe-safe output.

omnicoach_arch::architecture_component!(Cli);

use std::ffi::OsString;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};

use clap::error::ErrorKind as ClapErrorKind;
use clap::{Args, Parser, Subcommand, ValueEnum};

use crate::code_lint::graph::{
    FindQueryOptions, GraphOptions, OutputFormat as GraphOutputFormat, ProjectDepth,
    SliceQueryOptions, generate_graph, run_find_query, run_slice_query,
};
use crate::code_lint::project::ProjectConfig;
use crate::code_lint::runner::{
    ArchitectureReport, LintOptions, UnreadableFile, run_architecture_check, run_code_lint,
};
use crate::command_lint::contract::{CommandContext, SandboxMode};
use crate::command_lint::runner::run_command_lint;
use crate::config::Config;
use crate::diagnostic::{Diagnostic, OutputFormat, print_diagnostics};
use crate::hook::{AntigravityEvent, run_antigravity_hook};
use crate::rule_catalog::{
    DiscoveryArgs, architecture_report_footer, code_report_footer, command_report_footer,
};
use crate::rule_selection::{
    ConfigOverrides, load_architecture_config_for_paths, load_command_config, load_config_for_paths,
};

/// Exit status returned when all checks succeed, `arch --if-configured` finds no declared
/// architecture, or a discovery/help flag is rendered.
pub const EXIT_SUCCESS: u8 = 0;

/// Exit status returned when one or more lint violations are reported.
pub const EXIT_VIOLATIONS: u8 = 1;

/// Exit status returned on CLI usage errors, invalid configuration, or unreadable files.
pub const EXIT_ERROR: u8 = 2;

const CLI_BIN_NAME: &str = env!("CARGO_PKG_NAME");

/// Parses `args` (including `argv[0]`) and executes the `omnicoach` CLI in-process, returning the
/// process exit code ([`EXIT_SUCCESS`], [`EXIT_VIOLATIONS`], or [`EXIT_ERROR`]) without calling
/// [`std::process::exit`].
#[must_use]
pub fn run_from_args<I, T>(args: I) -> u8
where
    I: IntoIterator<Item = T>,
    T: Into<OsString> + Clone,
{
    let cli = match CliArgs::try_parse_from(args) {
        Ok(parsed) => parsed,
        Err(clap_error) => return handle_clap_error(&clap_error),
    };

    match dispatch(cli) {
        Ok(code) => code,
        Err(error) => {
            let _ = writeln!(io::stderr().lock(), "Error: {error}");
            EXIT_ERROR
        }
    }
}

fn handle_clap_error(clap_error: &clap::Error) -> u8 {
    map_clap_exit_code(clap_error.kind(), clap_error.print())
}

fn map_clap_exit_code(kind: ClapErrorKind, print_result: io::Result<()>) -> u8 {
    if let Err(io_error) = print_result
        && io_error.kind() != io::ErrorKind::BrokenPipe
    {
        return EXIT_ERROR;
    }
    match kind {
        ClapErrorKind::DisplayHelp | ClapErrorKind::DisplayVersion => EXIT_SUCCESS,
        _ => EXIT_ERROR,
    }
}

#[derive(Parser, Debug)]
#[command(
    name = CLI_BIN_NAME,
    bin_name = CLI_BIN_NAME,
    version,
    about = "Static code analysis and command workflow coach"
)]
struct CliArgs {
    #[command(subcommand)]
    subcommand: Option<DomainCommand>,

    /// Output format for diagnostics
    #[arg(long, global = true, value_enum, default_value_t = OutputFormat::Plain)]
    format: OutputFormat,

    #[command(flatten)]
    diff: DiffArgs,

    #[command(flatten)]
    config: ConfigPathArgs,

    #[command(flatten)]
    selection: RuleSelectionArgs,

    #[command(flatten)]
    discovery: DiscoveryArgs,
}

fn dispatch(cli: CliArgs) -> anyhow::Result<u8> {
    let format = cli.format;
    let discovery = cli.discovery;
    let command = resolve_command(cli.subcommand, cli.config, cli.selection, cli.diff)?;
    if let Some(output) = discovery.render(&command.discovery_overrides()) {
        write_stdout_ignoring_broken_pipe(output?.as_bytes())?;
        return Ok(EXIT_SUCCESS);
    }

    match command {
        ResolvedCommand::Architecture {
            paths,
            config_path,
            empty_policy,
        } => {
            let project_config = load_architecture(&paths, config_path.as_deref())?;
            run_architecture(&paths, &project_config, format, empty_policy)
        }
        ResolvedCommand::Hook { agent } => {
            match agent {
                HookAgent::Antigravity { event } => {
                    run_hook(|input| run_antigravity_hook(event, input))?;
                }
            }
            Ok(EXIT_SUCCESS)
        }
        ResolvedCommand::Code { options, overrides } => {
            let config = load(
                |effective| load_config_for_paths(&options.paths, effective),
                &overrides,
            )?;
            run_code(&options, &config, format)
        }
        ResolvedCommand::Command {
            cmd,
            bypass_sandbox,
            scratch_dir,
            overrides,
        } => {
            let config = load(load_command_config, &overrides)?;
            let Some(command) = cmd else {
                return Err(anyhow::anyhow!(
                    "missing required `--cmd` argument for `command`"
                ));
            };
            let sandbox_mode = if bypass_sandbox {
                SandboxMode::Bypassed
            } else {
                SandboxMode::Sandboxed
            };
            run_command_check(
                &command,
                sandbox_mode,
                scratch_dir.as_deref(),
                &config,
                format,
            )
        }
        ResolvedCommand::Graph { query, config_path } => {
            let overrides = ConfigOverrides {
                config_path,
                ..ConfigOverrides::default()
            };
            let config = load(
                |effective| load_config_for_paths(query.target_paths(), effective),
                &overrides,
            )?;
            run_graph(query, &config.project.as_code_project_config())
        }
    }
}

enum ResolvedCommand {
    Architecture {
        paths: Vec<PathBuf>,
        config_path: Option<PathBuf>,
        empty_policy: EmptyArchitecturePolicy,
    },
    Code {
        options: LintOptions,
        overrides: ConfigOverrides,
    },
    Command {
        cmd: Option<String>,
        bypass_sandbox: bool,
        scratch_dir: Option<PathBuf>,
        overrides: ConfigOverrides,
    },
    Graph {
        query: ResolvedGraphQuery,
        config_path: Option<PathBuf>,
    },
    Hook {
        agent: HookAgent,
    },
}

impl ResolvedCommand {
    fn discovery_overrides(&self) -> ConfigOverrides {
        match self {
            Self::Code { overrides, .. } | Self::Command { overrides, .. } => overrides.clone(),
            Self::Architecture { config_path, .. } | Self::Graph { config_path, .. } => {
                ConfigOverrides {
                    config_path: config_path.clone(),
                    ..ConfigOverrides::default()
                }
            }
            Self::Hook { .. } => ConfigOverrides::default(),
        }
    }
}

enum ResolvedGraphQuery {
    Overview(GraphOptions),
    Find(FindQueryOptions),
    Slice(SliceQueryOptions),
}

impl ResolvedGraphQuery {
    fn target_paths(&self) -> &[PathBuf] {
        match self {
            Self::Overview(options) => &options.paths,
            Self::Find(options) => &options.paths,
            Self::Slice(options) => &options.paths,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EmptyArchitecturePolicy {
    FailClosed,
    Skip,
}

#[derive(Subcommand, Debug)]
enum DomainCommand {
    /// Verify whole-project architectural conformance contracts
    #[command(name = "arch")]
    Architecture(ArchitectureArgs),
    /// Inspect source files and directories
    Code(CodeArgs),
    /// Validate an intercepted shell command string
    Command(CommandArgs),
    /// [ALPHA — experimental, under active investigation & design; format may change at any time]
    /// Generate a multi-level abstraction graph for files or directories
    Graph(GraphArgs),
    /// Handle a coding agent's lifecycle hook event from stdin
    Hook(HookArgs),
}

#[derive(Args, Debug)]
struct HookArgs {
    #[command(subcommand)]
    agent: HookAgent,
}

/// Agent whose hook protocol the payload on stdin follows.
#[derive(Subcommand, Debug)]
enum HookAgent {
    /// Antigravity (`hooks.json`)
    Antigravity {
        /// Lifecycle event that invoked the hook
        #[arg(value_enum)]
        event: AntigravityEvent,
    },
}

/// Arguments for `omnicoach arch`.
#[derive(Args, Debug)]
struct ArchitectureArgs {
    /// Paths to verify (expands to each enclosing project)
    #[arg(default_value = ".")]
    paths: Vec<PathBuf>,

    #[command(flatten)]
    config: ConfigPathArgs,

    /// Skip and exit 0 with a note in plain output when no architecture declaration is found (conflicts with `--config`)
    #[arg(long, conflicts_with = "config_path")]
    if_configured: bool,
}

#[derive(Args, Debug)]
struct CodeArgs {
    /// Paths to inspect
    #[arg(default_value = ".")]
    paths: Vec<PathBuf>,

    #[command(flatten)]
    diff: DiffArgs,

    #[command(flatten)]
    config: ConfigPathArgs,

    #[command(flatten)]
    selection: RuleSelectionArgs,
}

#[derive(Args, Debug)]
struct CommandArgs {
    /// Shell command string to validate
    #[arg(long, required_unless_present_any = ["list_rules", "list_tags", "explain"])]
    cmd: Option<String>,

    /// Validate command under sandbox-bypass rules
    #[arg(long)]
    bypass_sandbox: bool,

    /// Active session scratch directory for scratch-scoped command rules
    #[arg(long, value_name = "PATH")]
    scratch_dir: Option<PathBuf>,

    #[command(flatten)]
    config: ConfigPathArgs,

    #[command(flatten)]
    selection: RuleSelectionArgs,
}

#[derive(Args, Debug)]
#[command(args_conflicts_with_subcommands = true)]
struct GraphArgs {
    #[command(subcommand)]
    query: Option<GraphQueryCommand>,

    /// Paths to inspect
    #[arg(default_value = ".")]
    paths: Vec<PathBuf>,

    /// Hierarchy depth (`module`, `public`, or `full`); defaults to `full` for a single file and
    /// `module` for a directory or several files
    #[arg(long, value_enum)]
    depth: Option<GraphDepthArg>,

    /// Omit language signatures and emit compact bidirectional nodes (`F2` instead of `F3`)
    #[arg(long)]
    no_signatures: bool,

    #[command(flatten)]
    config: ConfigPathArgs,
}

#[derive(ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
enum GraphDepthArg {
    /// Component and module headers only (`Component -> Module`)
    Module,
    /// Component, module, and public surface declarations (`Component -> Module -> pub items`)
    Public,
    /// Full ownership clusters, private helpers, and type methods (`Component -> Module -> Owner -> items`)
    Full,
}

#[derive(Subcommand, Debug)]
enum GraphQueryCommand {
    /// Search declarations by name, path segment, or signature
    Find(FindArgs),
    /// Render a 1-hop neighborhood slice (`<-` call sites, `->` stubs, and cluster) around a symbol
    Slice(SliceArgs),
}

#[derive(Args, Debug)]
struct FindArgs {
    /// Substring or path pattern to match
    pattern: String,

    /// Paths to search
    #[arg(default_value = ".")]
    paths: Vec<PathBuf>,

    /// Maximum number of matches to return
    #[arg(long, default_value_t = 20)]
    limit: usize,

    #[command(flatten)]
    config: ConfigPathArgs,
}

#[derive(Args, Debug)]
struct SliceArgs {
    /// One or more symbol names (`foo`, `Type::method`, or `module::Type::method`)
    #[arg(required = true, num_args = 1..)]
    symbols: Vec<String>,

    /// Paths to search (repeatable; defaults to `.`)
    #[arg(long = "path", value_name = "PATH")]
    paths: Vec<PathBuf>,

    /// Neighborhood expansion depth (`1` = direct callers/callees, `2..=4` = multi-hop)
    #[arg(long, default_value_t = 1)]
    hops: usize,

    /// Approximate total token budget for the slice invocation (`1 token ~= 4 bytes`)
    #[arg(long, default_value_t = 2000)]
    budget: usize,

    #[command(flatten)]
    config: ConfigPathArgs,
}

#[derive(Args, Debug, Default, Clone)]
struct DiffArgs {
    /// Run linter only on files/lines changed in VCS
    #[arg(long)]
    diff: bool,

    /// Run linter comparing against a custom revision/commit (implies --diff)
    #[arg(long)]
    diff_rev: Option<String>,
}

impl DiffArgs {
    const fn has_any(&self) -> bool {
        self.diff || self.diff_rev.is_some()
    }

    fn into_lint_options(self, paths: Vec<PathBuf>, top: Self) -> LintOptions {
        LintOptions {
            paths,
            diff: self.diff || top.diff,
            diff_rev: self.diff_rev.or(top.diff_rev),
        }
    }
}

#[derive(Args, Debug, Default, Clone)]
struct ConfigPathArgs {
    /// Path to the configuration file (overrides `.omnicoach.toml` discovery)
    #[arg(long = "config", value_name = "PATH")]
    config_path: Option<PathBuf>,
}

#[derive(Args, Debug, Default, Clone)]
struct RuleSelectionArgs {
    /// Comma-separated rule or tag selectors to enable (overrides `select` and `ignore` in `.omnicoach.toml`)
    #[arg(long, value_delimiter = ',', value_name = "SELECTOR")]
    select: Option<Vec<String>>,

    /// Comma-separated rule or tag selectors to disable
    #[arg(long, value_delimiter = ',', value_name = "SELECTOR")]
    ignore: Vec<String>,
}

impl RuleSelectionArgs {
    const fn has_any(&self) -> bool {
        self.select.is_some() || !self.ignore.is_empty()
    }
}

fn resolve_command(
    subcommand: Option<DomainCommand>,
    top_config: ConfigPathArgs,
    top_selection: RuleSelectionArgs,
    top_diff: DiffArgs,
) -> anyhow::Result<ResolvedCommand> {
    let Some(subcommand) = subcommand else {
        return Ok(ResolvedCommand::Code {
            options: top_diff.into_lint_options(vec![PathBuf::from(".")], DiffArgs::default()),
            overrides: ConfigOverrides {
                config_path: top_config.config_path,
                select: top_selection.select,
                ignore: top_selection.ignore,
            },
        });
    };

    match subcommand {
        DomainCommand::Architecture(args) => {
            if top_selection.has_any() || top_diff.has_any() {
                anyhow::bail!(
                    "`omnicoach arch` always checks the full project with all architecture checks \
                     and does not accept `--select`, `--ignore`, `--diff`, or `--diff-rev`"
                );
            }
            let config_path = merge_config_path(top_config.config_path, args.config.config_path)?;
            let empty_policy = match (config_path.is_some(), args.if_configured) {
                // `ArchitectureArgs::if_configured` rejects subcommand `--config` in clap; this
                // branch guards top-level `--config <PATH> arch --if-configured`.
                (true, true) => {
                    anyhow::bail!(
                        "`omnicoach arch` does not accept `--if-configured` together with `--config`"
                    );
                }
                (false, true) => EmptyArchitecturePolicy::Skip,
                (_, false) => EmptyArchitecturePolicy::FailClosed,
            };
            Ok(ResolvedCommand::Architecture {
                paths: args.paths,
                config_path,
                empty_policy,
            })
        }
        DomainCommand::Hook(args) => {
            if top_config.config_path.is_some() || top_selection.has_any() || top_diff.has_any() {
                anyhow::bail!(
                    "`omnicoach hook` does not accept `--config`, `--select`, `--ignore`, \
                     `--diff`, or `--diff-rev`"
                );
            }
            Ok(ResolvedCommand::Hook { agent: args.agent })
        }
        DomainCommand::Code(args) => {
            let overrides =
                merge_config_overrides(top_config, args.config, top_selection, args.selection)?;
            let options = args.diff.into_lint_options(args.paths, top_diff);
            Ok(ResolvedCommand::Code { options, overrides })
        }
        DomainCommand::Command(args) => {
            if top_diff.has_any() {
                anyhow::bail!("`omnicoach command` does not accept `--diff` or `--diff-rev`");
            }
            let overrides =
                merge_config_overrides(top_config, args.config, top_selection, args.selection)?;
            Ok(ResolvedCommand::Command {
                cmd: args.cmd,
                bypass_sandbox: args.bypass_sandbox,
                scratch_dir: args.scratch_dir,
                overrides,
            })
        }
        DomainCommand::Graph(args) => {
            if top_selection.has_any() || top_diff.has_any() {
                anyhow::bail!(
                    "`omnicoach graph` does not accept `--select`, `--ignore`, `--diff`, or \
                     `--diff-rev`"
                );
            }
            resolve_graph_command(args, top_config.config_path)
        }
    }
}

fn resolve_graph_command(
    args: GraphArgs,
    top_config_path: Option<PathBuf>,
) -> anyhow::Result<ResolvedCommand> {
    let (query, sub_config_path) = match args.query {
        None => (
            ResolvedGraphQuery::Overview(GraphOptions {
                paths: args.paths,
                depth: args.depth.map(|depth| match depth {
                    GraphDepthArg::Module => ProjectDepth::ModuleOnly,
                    GraphDepthArg::Public => ProjectDepth::PublicSurface,
                    GraphDepthArg::Full => ProjectDepth::Full,
                }),
                format: if args.no_signatures {
                    GraphOutputFormat::CompactBi
                } else {
                    GraphOutputFormat::AnnotatedStubs
                },
            }),
            args.config.config_path,
        ),
        Some(GraphQueryCommand::Find(find_args)) => (
            ResolvedGraphQuery::Find(FindQueryOptions {
                pattern: find_args.pattern,
                paths: find_args.paths,
                limit: find_args.limit,
            }),
            find_args.config.config_path,
        ),
        Some(GraphQueryCommand::Slice(slice_args)) => (
            ResolvedGraphQuery::Slice(SliceQueryOptions {
                symbols: slice_args.symbols,
                paths: slice_args.paths,
                hops: slice_args.hops,
                budget: slice_args.budget,
            }),
            slice_args.config.config_path,
        ),
    };
    let config_path = merge_config_path(top_config_path, sub_config_path)?;
    Ok(ResolvedCommand::Graph { query, config_path })
}

fn merge_config_overrides(
    top_config: ConfigPathArgs,
    sub_config: ConfigPathArgs,
    top_selection: RuleSelectionArgs,
    sub_selection: RuleSelectionArgs,
) -> anyhow::Result<ConfigOverrides> {
    let config_path = merge_config_path(top_config.config_path, sub_config.config_path)?;
    let select = match (top_selection.select, sub_selection.select) {
        (Some(mut top), Some(sub)) => {
            top.extend(sub);
            Some(top)
        }
        (Some(selected), None) | (None, Some(selected)) => Some(selected),
        (None, None) => None,
    };
    let mut ignore = top_selection.ignore;
    ignore.extend(sub_selection.ignore);
    Ok(ConfigOverrides {
        config_path,
        select,
        ignore,
    })
}

fn merge_config_path(
    top: Option<PathBuf>,
    sub: Option<PathBuf>,
) -> anyhow::Result<Option<PathBuf>> {
    match (top, sub) {
        (Some(_), Some(_)) => {
            anyhow::bail!("`--config` cannot be specified both before and after a subcommand")
        }
        (Some(path), None) | (None, Some(path)) => Ok(Some(path)),
        (None, None) => Ok(None),
    }
}

/// Loads the configuration with `loader` and prints its warnings to stderr.
fn load<E: std::fmt::Display>(
    loader: impl FnOnce(&ConfigOverrides) -> Result<Config, E>,
    overrides: &ConfigOverrides,
) -> anyhow::Result<Config> {
    let config = loader(overrides)
        .map_err(|error| anyhow::anyhow!("Failed to load configuration: {error}"))?;
    print_config_warnings(&config.warnings);
    Ok(config)
}

fn load_architecture(
    paths: &[PathBuf],
    config_path: Option<&Path>,
) -> anyhow::Result<ProjectConfig> {
    let loaded = load_architecture_config_for_paths(paths, config_path)
        .map_err(|error| anyhow::anyhow!("Failed to load configuration: {error}"))?;
    print_config_warnings(&loaded.warnings);
    Ok(loaded.project)
}

fn print_config_warnings(warnings: &[String]) {
    for warning in warnings {
        let _ = writeln!(io::stderr().lock(), "Warning: {warning}");
    }
}

/// Reads the hook payload from stdin and prints the response, failing open (no output) on any
/// error so a malformed payload never blocks the agent.
fn run_hook<E: std::fmt::Display>(
    handle: impl FnOnce(&str) -> Result<String, E>,
) -> io::Result<()> {
    run_hook_io(io::stdin(), io::stdout().lock(), handle)
}

fn run_hook_io<R: io::Read, W: io::Write, E: std::fmt::Display>(
    reader: R,
    stdout: W,
    handle: impl FnOnce(&str) -> Result<String, E>,
) -> io::Result<()> {
    let input = match io::read_to_string(reader) {
        Ok(input) => input,
        Err(error) => {
            let _ = writeln!(
                io::stderr().lock(),
                "[omnicoach hook] failed to read stdin: {error}"
            );
            return Ok(());
        }
    };
    match handle(&input) {
        Ok(output) if !output.is_empty() => write_line_ignoring_broken_pipe(stdout, &output)?,
        Ok(_) => {}
        Err(error) => {
            let _ = writeln!(
                io::stderr().lock(),
                "[omnicoach hook] ignoring invalid hook input: {error}"
            );
        }
    }
    Ok(())
}

fn run_architecture(
    paths: &[PathBuf],
    project_config: &ProjectConfig,
    format: OutputFormat,
    empty_policy: EmptyArchitecturePolicy,
) -> anyhow::Result<u8> {
    let report = run_architecture_check(paths, project_config)?;
    if report.project_count == 0 {
        return handle_empty_architecture(paths, &report, format, empty_policy);
    }

    if !report.diagnostics.is_empty() {
        print_diagnostics(&report.diagnostics, format)?;
    }
    print_unreadable_files(&report.unreadable_files);
    if format == OutputFormat::Plain {
        let suppressed_suffix = if report.suppressed_count == 0 {
            String::new()
        } else {
            format!(", {} suppressed", report.suppressed_count)
        };
        if !report.diagnostics.is_empty() {
            let footer = architecture_report_footer(CLI_BIN_NAME, &report.diagnostics);
            write_stdout_line_ignoring_broken_pipe(&footer)?;
            let summary = format!(
                "Architecture FAILED: {} project(s) ({} component(s)), {} violation(s){suppressed_suffix}.",
                report.project_count,
                report.component_count,
                report.diagnostics.len(),
            );
            write_stdout_line_ignoring_broken_pipe(&summary)?;
        } else if report.unreadable_files.is_empty() {
            let summary = format!(
                "Architecture OK: {} project(s) ({} component(s)), 0 violations{suppressed_suffix}.",
                report.project_count, report.component_count,
            );
            write_stdout_line_ignoring_broken_pipe(&summary)?;
        }
        if !report.unconfigured_roots.is_empty() {
            let roots = format_unconfigured_roots(&report.unconfigured_roots);
            let note = format!(
                "Note: {} other project root(s) have no architecture declaration: {roots}",
                report.unconfigured_roots.len(),
            );
            write_stdout_line_ignoring_broken_pipe(&note)?;
        }
    }
    Ok(report_exit_code(
        !report.unreadable_files.is_empty(),
        !report.diagnostics.is_empty(),
    ))
}

fn handle_empty_architecture(
    paths: &[PathBuf],
    report: &ArchitectureReport,
    format: OutputFormat,
    policy: EmptyArchitecturePolicy,
) -> anyhow::Result<u8> {
    match policy {
        EmptyArchitecturePolicy::FailClosed => {
            let joined_paths = format_paths(paths);
            anyhow::bail!(
                "no architecture declaration found under {joined_paths} (expected \
                 `src/architecture.rs` with `define_architecture!` or `[[architecture.components]]` \
                 in `.omnicoach.toml`)"
            );
        }
        EmptyArchitecturePolicy::Skip => {
            if format == OutputFormat::Plain {
                let note = if report.unconfigured_roots.is_empty() {
                    let joined_paths = format_paths(paths);
                    format!(
                        "Note: no architecture declaration found under {joined_paths}; skipping."
                    )
                } else {
                    let roots = format_unconfigured_roots(&report.unconfigured_roots);
                    format!(
                        "Note: no architecture declaration found (unconfigured project root(s): {roots}); skipping."
                    )
                };
                write_stdout_line_ignoring_broken_pipe(&note)?;
            }
            Ok(EXIT_SUCCESS)
        }
    }
}

fn format_unconfigured_roots(unconfigured_roots: &[PathBuf]) -> String {
    let working_dir = std::env::current_dir().ok();
    unconfigured_roots
        .iter()
        .map(|root| {
            working_dir
                .as_deref()
                .and_then(|dir| root.strip_prefix(dir).ok())
                .map_or(root.as_path(), |relative| {
                    if relative.as_os_str().is_empty() {
                        Path::new(".")
                    } else {
                        relative
                    }
                })
                .to_string_lossy()
                .into_owned()
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn format_paths(paths: &[PathBuf]) -> String {
    paths
        .iter()
        .map(|path| path.display().to_string())
        .collect::<Vec<_>>()
        .join(", ")
}

fn run_code(options: &LintOptions, config: &Config, format: OutputFormat) -> anyhow::Result<u8> {
    let report = run_code_lint(options, config)?;

    if !report.diagnostics.is_empty() {
        print_diagnostics(&report.diagnostics, format)?;
        if format == OutputFormat::Plain {
            let footer = code_report_footer(CLI_BIN_NAME, &report.diagnostics);
            write_stdout_line_ignoring_broken_pipe(&footer)?;
        }
    }
    print_unreadable_files(&report.unreadable_files);
    let exit_code = report_exit_code(
        !report.unreadable_files.is_empty(),
        !report.diagnostics.is_empty(),
    );
    if exit_code == EXIT_SUCCESS && format == OutputFormat::Plain {
        write_stdout_line_ignoring_broken_pipe("All checks passed!")?;
    }
    Ok(exit_code)
}

fn print_unreadable_files(unreadable_files: &[UnreadableFile]) {
    for unreadable in unreadable_files {
        let _ = writeln!(
            io::stderr().lock(),
            "Error: Failed to read file '{}': {}",
            unreadable.path.display(),
            unreadable.error
        );
    }
}

const fn report_exit_code(has_unreadable: bool, has_violations: bool) -> u8 {
    if has_unreadable {
        EXIT_ERROR
    } else if has_violations {
        EXIT_VIOLATIONS
    } else {
        EXIT_SUCCESS
    }
}

fn run_command_check(
    command: &str,
    sandbox_mode: SandboxMode,
    scratch_dir: Option<&Path>,
    config: &Config,
    format: OutputFormat,
) -> anyhow::Result<u8> {
    let working_dir = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let mut context = CommandContext::new(working_dir).with_sandbox_mode(sandbox_mode);
    if let Some(dir) = scratch_dir {
        context = context.with_scratch_dir(dir);
    }
    let diagnostics = run_command_lint(command, config, &context);
    render_command_diagnostics(&diagnostics, format)
}

fn render_command_diagnostics(
    diagnostics: &[Diagnostic],
    format: OutputFormat,
) -> anyhow::Result<u8> {
    if !diagnostics.is_empty() {
        print_diagnostics(diagnostics, format)?;
        if format == OutputFormat::Plain {
            let footer = command_report_footer(CLI_BIN_NAME, diagnostics);
            write_stdout_line_ignoring_broken_pipe(&footer)?;
        }
        return Ok(EXIT_VIOLATIONS);
    }
    Ok(EXIT_SUCCESS)
}

fn run_graph(query: ResolvedGraphQuery, project_config: &ProjectConfig) -> anyhow::Result<u8> {
    let output = match query {
        ResolvedGraphQuery::Overview(options) => generate_graph(&options, project_config)?,
        ResolvedGraphQuery::Find(options) => run_find_query(&options, project_config)?,
        ResolvedGraphQuery::Slice(options) => run_slice_query(&options, project_config)?,
    };
    write_stdout_ignoring_broken_pipe(output.as_bytes())?;
    Ok(EXIT_SUCCESS)
}

fn write_stdout_line_ignoring_broken_pipe(line: &str) -> io::Result<()> {
    write_line_ignoring_broken_pipe(io::stdout().lock(), line)
}

fn write_stdout_ignoring_broken_pipe(bytes: &[u8]) -> io::Result<()> {
    write_ignoring_broken_pipe(io::stdout().lock(), bytes)
}

fn write_line_ignoring_broken_pipe<W: io::Write>(mut writer: W, line: &str) -> io::Result<()> {
    let result = writer
        .write_all(line.as_bytes())
        .and_then(|()| writer.write_all(b"\n"))
        .and_then(|()| writer.flush());
    if let Err(error) = result
        && error.kind() != io::ErrorKind::BrokenPipe
    {
        return Err(error);
    }
    Ok(())
}

fn write_ignoring_broken_pipe<W: io::Write>(mut writer: W, bytes: &[u8]) -> io::Result<()> {
    if let Err(error) = writer.write_all(bytes).and_then(|()| writer.flush())
        && error.kind() != io::ErrorKind::BrokenPipe
    {
        return Err(error);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::io;

    use std::path::PathBuf;

    use clap::error::ErrorKind as ClapErrorKind;

    use crate::diagnostic::{
        Diagnostic, OutputFormat, RuleName, SourceLocation, SourceSpan, ViolationMessage,
    };

    use super::{
        CliArgs, DiffArgs, EXIT_ERROR, EXIT_SUCCESS, EXIT_VIOLATIONS, dispatch, handle_clap_error,
        map_clap_exit_code, render_command_diagnostics, resolve_command, run_from_args,
        run_hook_io, write_ignoring_broken_pipe, write_line_ignoring_broken_pipe,
    };

    #[test]
    fn cli_args_preserves_omnicoach_bin_name_across_wrapper_argv0() {
        let error =
            clap::Parser::try_parse_from(["/site-packages/omnicoach/__main__.py", "--help"])
                .map(|_: CliArgs| ())
                .unwrap_err();

        let rendered = error.render().to_string();
        assert!(
            rendered.contains("Usage: omnicoach [OPTIONS] [COMMAND]"),
            "unexpected help output: {rendered}"
        );
    }

    #[rstest::rstest]
    #[case::version(&["omnicoach", "--version"], EXIT_SUCCESS)]
    #[case::help(&["omnicoach", "--help"], EXIT_SUCCESS)]
    #[case::list_rules(&["omnicoach", "--list-rules"], EXIT_SUCCESS)]
    #[case::list_tags(&["omnicoach", "--list-tags"], EXIT_SUCCESS)]
    #[case::explain(&["omnicoach", "--select", "single-letter-name", "--explain", "single-letter-name"], EXIT_SUCCESS)]
    #[case::explain_multiple(&["omnicoach", "--select", "single-letter-name", "--explain", "single-letter-name", "sleep-in-tests"], EXIT_SUCCESS)]
    #[case::explain_unknown(&["omnicoach", "--explain", "no-such-rule"], EXIT_ERROR)]
    #[case::explain_multiple_with_unknown(&["omnicoach", "--explain", "single-letter-name", "no-such-rule"], EXIT_ERROR)]
    #[case::command_clean(&["omnicoach", "--select", "command", "command", "--cmd", "cargo test"], EXIT_SUCCESS)]
    #[case::command_pipeline_sandboxed(&["omnicoach", "--select", "unsandboxed-shell-pipeline", "command", "--cmd", "jj status | head -n 5"], EXIT_SUCCESS)]
    #[case::command_pipeline_bypass_sandbox(&["omnicoach", "--select", "unsandboxed-shell-pipeline", "command", "--bypass-sandbox", "--cmd", "jj status | head -n 5"], EXIT_VIOLATIONS)]
    #[case::command_rm_without_scratch_dir(&["omnicoach", "--select", "rm-in-scratch", "command", "--cmd", "rm -f /session/scratch/status.txt"], EXIT_SUCCESS)]
    #[case::command_rm_with_scratch_dir(&["omnicoach", "--select", "rm-in-scratch", "command", "--scratch-dir", "/session/scratch", "--cmd", "rm -f /session/scratch/status.txt"], EXIT_VIOLATIONS)]
    #[case::command_missing_cmd(&["omnicoach", "command"], EXIT_ERROR)]
    #[case::unknown_flag(&["omnicoach", "--unknown-flag"], EXIT_ERROR)]
    #[case::invalid_selector(&["omnicoach", "--select", "not-a-valid-selector", "command", "--cmd", "cargo test"], EXIT_ERROR)]
    fn run_from_args_handles_discovery_commands_and_errors(
        #[case] args: &[&str],
        #[case] expected: u8,
    ) {
        let (_dir, config_path) = empty_temp_config();
        let mut full_args: Vec<String> = vec![
            args[0].to_owned(),
            "--config".to_owned(),
            config_path.display().to_string(),
        ];
        full_args.extend(args[1..].iter().map(|arg| (*arg).to_owned()));

        assert_eq!(run_from_args(full_args), expected);
    }

    #[rstest::rstest]
    #[case::clean_plain("def compute_total() -> int:\n    return 0\n", &["--select", "single-letter-name", "code"], EXIT_SUCCESS)]
    #[case::clean_json("def compute_total() -> int:\n    return 0\n", &["--select", "single-letter-name", "--format", "json", "code"], EXIT_SUCCESS)]
    #[case::violation_plain("k = 1\n", &["--select", "single-letter-name", "code"], EXIT_VIOLATIONS)]
    #[case::violation_json("k = 1\n", &["--select", "single-letter-name", "--format", "json", "code"], EXIT_VIOLATIONS)]
    #[case::graph_default("def compute_total() -> int:\n    return 0\n", &["graph"], EXIT_SUCCESS)]
    #[case::graph_module("def compute_total() -> int:\n    return 0\n", &["graph", "--depth", "module"], EXIT_SUCCESS)]
    #[case::graph_public_compact("def compute_total() -> int:\n    return 0\n", &["graph", "--depth", "public", "--no-signatures"], EXIT_SUCCESS)]
    #[case::graph_full("def compute_total() -> int:\n    return 0\n", &["graph", "--depth", "full"], EXIT_SUCCESS)]
    #[case::graph_find("def compute_total() -> int:\n    return 0\n", &["graph", "find", "compute_total"], EXIT_SUCCESS)]
    #[case::graph_slice("def compute_total() -> int:\n    return 0\n", &["graph", "slice", "compute_total", "--path"], EXIT_SUCCESS)]
    fn run_from_args_reports_file_and_graph_outcomes(
        #[case] source: &str,
        #[case] prefix_args: &[&str],
        #[case] expected: u8,
    ) {
        let (dir, config_path) = empty_temp_config();
        let target = dir.path().join("sample.py");
        std::fs::write(&target, source).unwrap();
        let mut args: Vec<&str> = vec!["omnicoach", "--config", config_path.to_str().unwrap()];
        args.extend_from_slice(prefix_args);
        args.push(target.to_str().unwrap());

        assert_eq!(run_from_args(args), expected);
    }

    #[test]
    fn run_from_args_returns_error_on_missing_file() {
        let (dir, config_path) = empty_temp_config();
        let missing = dir.path().join("does_not_exist.py");

        assert_eq!(
            run_from_args([
                "omnicoach",
                "--config",
                config_path.to_str().unwrap(),
                "--select",
                "single-letter-name",
                "code",
                missing.to_str().unwrap()
            ]),
            EXIT_ERROR
        );
    }

    #[rstest::rstest]
    #[case::empty_plain(false, OutputFormat::Plain, EXIT_SUCCESS)]
    #[case::violation_plain(true, OutputFormat::Plain, EXIT_VIOLATIONS)]
    #[case::violation_json(true, OutputFormat::Json, EXIT_VIOLATIONS)]
    fn render_command_diagnostics_returns_expected_exit_code(
        #[case] has_violation: bool,
        #[case] format: OutputFormat,
        #[case] expected: u8,
    ) {
        let sample = [Diagnostic::new(
            RuleName("edit-of-described-commit"),
            ViolationMessage::new("Summary", "Rationale", "Suggestion"),
            SourceLocation::virtual_span("<command>", "jj edit @", SourceSpan::new(0, 9)),
        )];
        let slice = &sample[..usize::from(has_violation)];

        assert_eq!(render_command_diagnostics(slice, format).unwrap(), expected);
    }

    #[rstest::rstest]
    #[case::broken_pipe_on_write(FailStage::Write, io::ErrorKind::BrokenPipe, true, "")]
    #[case::broken_pipe_on_flush(FailStage::Flush, io::ErrorKind::BrokenPipe, true, "hi")]
    #[case::permission_denied_on_write(
        FailStage::Write,
        io::ErrorKind::PermissionDenied,
        false,
        ""
    )]
    #[case::permission_denied_on_flush(
        FailStage::Flush,
        io::ErrorKind::PermissionDenied,
        false,
        "hi"
    )]
    fn write_ignoring_broken_pipe_filters_only_broken_pipe_and_flushes(
        #[case] stage: FailStage,
        #[case] kind: io::ErrorKind,
        #[case] expect_ok: bool,
        #[case] expected_written: &str,
    ) {
        let mut writer = RecordingWriter::new(stage, kind);
        let result = write_ignoring_broken_pipe(&mut writer, b"hi");

        assert_eq!(result.is_ok(), expect_ok);
        assert_eq!(String::from_utf8_lossy(&writer.buf), expected_written);
        assert!(stage == FailStage::Write || writer.flushed);
    }

    #[rstest::rstest]
    #[case::broken_pipe_on_write(FailStage::Write, io::ErrorKind::BrokenPipe, true, "")]
    #[case::broken_pipe_on_flush(FailStage::Flush, io::ErrorKind::BrokenPipe, true, "hi\n")]
    #[case::permission_denied_on_write(
        FailStage::Write,
        io::ErrorKind::PermissionDenied,
        false,
        ""
    )]
    #[case::permission_denied_on_flush(
        FailStage::Flush,
        io::ErrorKind::PermissionDenied,
        false,
        "hi\n"
    )]
    fn write_line_ignoring_broken_pipe_appends_newline_flushes_and_filters_broken_pipe(
        #[case] stage: FailStage,
        #[case] kind: io::ErrorKind,
        #[case] expect_ok: bool,
        #[case] expected_written: &str,
    ) {
        let mut writer = RecordingWriter::new(stage, kind);
        let result = write_line_ignoring_broken_pipe(&mut writer, "hi");

        assert_eq!(result.is_ok(), expect_ok);
        assert_eq!(String::from_utf8_lossy(&writer.buf), expected_written);
        assert!(stage == FailStage::Write || writer.flushed);
    }

    #[test]
    fn handle_clap_error_maps_help_and_usage_kinds() {
        let help_error = clap::Command::new("omnicoach")
            .error(clap::error::ErrorKind::DisplayHelp, "simulated help");
        let usage_error = clap::Command::new("omnicoach").error(
            clap::error::ErrorKind::UnknownArgument,
            "simulated unknown argument",
        );

        assert_eq!(handle_clap_error(&help_error), EXIT_SUCCESS);
        assert_eq!(handle_clap_error(&usage_error), EXIT_ERROR);
    }

    #[rstest::rstest]
    #[case::help_ok(ClapErrorKind::DisplayHelp, None, EXIT_SUCCESS)]
    #[case::version_ok(ClapErrorKind::DisplayVersion, None, EXIT_SUCCESS)]
    #[case::help_broken_pipe(
        ClapErrorKind::DisplayHelp,
        Some(io::ErrorKind::BrokenPipe),
        EXIT_SUCCESS
    )]
    #[case::help_io_failure(
        ClapErrorKind::DisplayHelp,
        Some(io::ErrorKind::PermissionDenied),
        EXIT_ERROR
    )]
    #[case::usage_ok(ClapErrorKind::UnknownArgument, None, EXIT_ERROR)]
    fn map_clap_exit_code_handles_broken_pipe_and_io_errors(
        #[case] kind: ClapErrorKind,
        #[case] error_kind: Option<io::ErrorKind>,
        #[case] expected: u8,
    ) {
        let print_result = error_kind.map_or(Ok(()), |io_kind| {
            Err(io::Error::new(io_kind, "simulated print error"))
        });

        assert_eq!(map_clap_exit_code(kind, print_result), expected);
    }

    #[rstest::rstest]
    #[case::neither_diff(false, false, None, None, false, None)]
    #[case::subcommand_diff_only(true, false, Some("sub"), None, true, Some("sub"))]
    #[case::toplevel_diff_only(false, true, None, Some("top"), true, Some("top"))]
    #[case::both_diffs_subcommand_rev_wins(true, true, Some("sub"), Some("top"), true, Some("sub"))]
    fn diff_args_merges_subcommand_and_toplevel_diff_flags(
        #[case] sub_diff: bool,
        #[case] top_diff: bool,
        #[case] sub_rev: Option<&str>,
        #[case] top_rev: Option<&str>,
        #[case] expected_diff: bool,
        #[case] expected_rev: Option<&str>,
    ) {
        let sub = DiffArgs {
            diff: sub_diff,
            diff_rev: sub_rev.map(str::to_owned),
        };
        let top = DiffArgs {
            diff: top_diff,
            diff_rev: top_rev.map(str::to_owned),
        };
        let options = sub.into_lint_options(vec![PathBuf::from("src")], top);

        assert_eq!(options.diff, expected_diff);
        assert_eq!(options.diff_rev.as_deref(), expected_rev);
    }

    #[rstest::rstest]
    #[case::arch(&["omnicoach", "arch", "--help"], true, false)]
    #[case::graph(&["omnicoach", "graph", "--help"], true, false)]
    #[case::graph_find(&["omnicoach", "graph", "find", "--help"], true, false)]
    #[case::graph_slice(&["omnicoach", "graph", "slice", "--help"], true, false)]
    #[case::hook(&["omnicoach", "hook", "--help"], false, false)]
    #[case::hook_antigravity(&["omnicoach", "hook", "antigravity", "--help"], false, false)]
    #[case::code(&["omnicoach", "code", "--help"], true, true)]
    #[case::command(&["omnicoach", "command", "--help"], true, true)]
    fn subcommand_help_scopes_config_and_rule_selection_flags(
        #[case] args: &[&str],
        #[case] expect_config: bool,
        #[case] expect_selection: bool,
    ) {
        let rendered = clap::Parser::try_parse_from(args)
            .map(|_: CliArgs| ())
            .unwrap_err()
            .render()
            .to_string();

        assert_eq!(
            rendered.contains("--config <PATH>"),
            expect_config,
            "{rendered}"
        );
        assert_eq!(
            rendered.contains("--select <SELECTOR>"),
            expect_selection,
            "{rendered}"
        );
        assert_eq!(
            rendered.contains("--ignore <SELECTOR>"),
            expect_selection,
            "{rendered}"
        );
    }

    #[rstest::rstest]
    #[case::graph_sub_select(&["omnicoach", "graph", "--select", "naming"], "unexpected argument")]
    #[case::graph_sub_ignore(&["omnicoach", "graph", "--ignore", "naming"], "unexpected argument")]
    #[case::hook_sub_config(&["omnicoach", "hook", "--config", "a.toml", "antigravity", "pre-tool-use"], "unexpected argument")]
    #[case::hook_sub_select(&["omnicoach", "hook", "--select", "naming", "antigravity", "pre-tool-use"], "unexpected argument")]
    #[case::arch_sub_select(&["omnicoach", "arch", "--select", "naming"], "unexpected argument")]
    #[case::arch_sub_ignore(&["omnicoach", "arch", "--ignore", "naming"], "unexpected argument")]
    #[case::arch_sub_config_conflicts_with_if_configured(&["omnicoach", "arch", "--config", "a.toml", "--if-configured"], "cannot be used with")]
    fn cli_args_rejects_out_of_scope_subcommand_flags_at_parse_time(
        #[case] args: &[&str],
        #[case] expected_fragment: &str,
    ) {
        let error = clap::Parser::try_parse_from(args)
            .map(|_: CliArgs| ())
            .unwrap_err()
            .render()
            .to_string();

        assert!(error.contains(expected_fragment), "{error}");
    }

    #[rstest::rstest]
    #[case::graph_top_select(&["omnicoach", "--select", "naming", "graph"], "`omnicoach graph` does not accept")]
    #[case::graph_top_diff(&["omnicoach", "--diff", "graph"], "`omnicoach graph` does not accept")]
    #[case::command_top_diff(&["omnicoach", "--diff", "command", "--cmd", "cargo test"], "`omnicoach command` does not accept")]
    #[case::command_top_diff_rev(&["omnicoach", "--diff-rev", "@-", "command", "--cmd", "cargo test"], "`omnicoach command` does not accept")]
    #[case::hook_top_config(&["omnicoach", "--config", "a.toml", "hook", "antigravity", "pre-tool-use"], "`omnicoach hook` does not accept")]
    #[case::hook_top_select(&["omnicoach", "--select", "naming", "hook", "antigravity", "pre-tool-use"], "`omnicoach hook` does not accept")]
    #[case::hook_top_diff(&["omnicoach", "--diff", "hook", "antigravity", "pre-tool-use"], "`omnicoach hook` does not accept")]
    #[case::code_duplicate_config(&["omnicoach", "--config", "a.toml", "code", "--config", "b.toml"], "cannot be specified both before and after")]
    #[case::command_duplicate_config(&["omnicoach", "--config", "a.toml", "command", "--config", "b.toml", "--cmd", "cargo test"], "cannot be specified both before and after")]
    #[case::arch_duplicate_config(&["omnicoach", "--config", "a.toml", "arch", "--config", "b.toml"], "cannot be specified both before and after")]
    #[case::graph_duplicate_top_and_sub_config(&["omnicoach", "--config", "a.toml", "graph", "--config", "b.toml"], "cannot be specified both before and after")]
    #[case::graph_duplicate_top_and_find_config(&["omnicoach", "--config", "a.toml", "graph", "find", "--config", "b.toml", "compute_total"], "cannot be specified both before and after")]
    #[case::graph_duplicate_top_and_slice_config(&["omnicoach", "--config", "a.toml", "graph", "slice", "--config", "b.toml", "compute_total"], "cannot be specified both before and after")]
    #[case::arch_top_select_with_explain(&["omnicoach", "--select", "naming", "arch", "--explain", "single-letter-name"], "`omnicoach arch` always checks")]
    #[case::arch_top_config_with_if_configured_and_list(&["omnicoach", "--config", "a.toml", "arch", "--if-configured", "--list-rules"], "does not accept `--if-configured` together with `--config`")]
    fn dispatch_rejects_incompatible_and_duplicate_flags(
        #[case] args: &[&str],
        #[case] expected_fragment: &str,
    ) {
        let parsed: CliArgs = clap::Parser::try_parse_from(args).expect("parse cli args");
        let error = dispatch(parsed).expect_err("dispatch should reject incompatible flags");

        assert!(error.to_string().contains(expected_fragment), "{error}");
    }

    #[rstest::rstest]
    #[case::bare_top_level(
        &["omnicoach", "--config", "top.toml", "--select", "naming", "--ignore", "testing"],
        Some("top.toml"),
        Some(&["naming"][..]),
        &["testing"][..],
    )]
    #[case::code_combines_top_and_sub_selection(
        &["omnicoach", "--config", "cfg.toml", "--select", "naming", "--ignore", "opinionated", "code", "--select", "testing", "--ignore", "safety"],
        Some("cfg.toml"),
        Some(&["naming", "testing"][..]),
        &["opinionated", "safety"][..],
    )]
    #[case::code(
        &["omnicoach", "code", "--config", "code.toml", "--select", "naming", "--ignore", "testing"],
        Some("code.toml"),
        Some(&["naming"][..]),
        &["testing"][..],
    )]
    #[case::command(
        &["omnicoach", "command", "--config", "cmd.toml", "--select", "command", "--list-rules"],
        Some("cmd.toml"),
        Some(&["command"][..]),
        &[][..],
    )]
    #[case::arch(
        &["omnicoach", "arch", "--config", "arch.toml", "--explain", "single-letter-name"],
        Some("arch.toml"),
        None,
        &[][..],
    )]
    #[case::graph(
        &["omnicoach", "graph", "--config", "graph.toml", "--explain", "single-letter-name"],
        Some("graph.toml"),
        None,
        &[][..],
    )]
    #[case::graph_find(
        &["omnicoach", "graph", "find", "--config", "find.toml", "item"],
        Some("find.toml"),
        None,
        &[][..],
    )]
    #[case::graph_slice(
        &["omnicoach", "graph", "slice", "--config", "slice.toml", "item"],
        Some("slice.toml"),
        None,
        &[][..],
    )]
    #[case::hook(
        &["omnicoach", "hook", "antigravity", "pre-tool-use", "--list-rules"],
        None,
        None,
        &[][..],
    )]
    fn resolved_command_discovery_overrides_forwards_subcommand_flags(
        #[case] args: &[&str],
        #[case] expected_config: Option<&str>,
        #[case] expected_select: Option<&[&str]>,
        #[case] expected_ignore: &[&str],
    ) {
        let parsed: CliArgs = clap::Parser::try_parse_from(args).expect("parse cli args");
        let resolved = resolve_command(
            parsed.subcommand,
            parsed.config,
            parsed.selection,
            parsed.diff,
        )
        .expect("resolve command");
        let overrides = resolved.discovery_overrides();

        assert_eq!(
            overrides.config_path.as_deref(),
            expected_config.map(std::path::Path::new)
        );
        assert_eq!(
            overrides.select,
            expected_select.map(|items| items.iter().copied().map(str::to_owned).collect())
        );
        assert_eq!(
            overrides.ignore,
            expected_ignore
                .iter()
                .copied()
                .map(str::to_owned)
                .collect::<Vec<_>>()
        );
    }

    #[rstest::rstest]
    #[case::top_config_graph(&["--config", "{cfg}", "graph", "{target}"], EXIT_SUCCESS)]
    #[case::graph_config(&["graph", "--config", "{cfg}", "{target}"], EXIT_SUCCESS)]
    #[case::top_config_graph_find(&["--config", "{cfg}", "graph", "find", "compute_total", "{target}"], EXIT_SUCCESS)]
    #[case::graph_find_config(&["graph", "find", "--config", "{cfg}", "compute_total", "{target}"], EXIT_SUCCESS)]
    #[case::top_config_graph_slice(&["--config", "{cfg}", "graph", "slice", "compute_total", "--path", "{target}"], EXIT_SUCCESS)]
    #[case::graph_slice_config(&["graph", "slice", "--config", "{cfg}", "compute_total", "--path", "{target}"], EXIT_SUCCESS)]
    #[case::code_subcommand_config_overrides_broken_repo_and_ignores_rule(&["code", "--config", "{cfg}", "{violation_target}"], EXIT_SUCCESS)]
    #[case::code_subcommand_select_overrides_config_ignore(&["code", "--config", "{cfg}", "--select", "single-letter-name", "{violation_target}"], EXIT_VIOLATIONS)]
    #[case::code_subcommand_ignore_suppresses_selected_tag(&["code", "--config", "{cfg}", "--select", "naming", "--ignore", "single-letter-name", "{violation_target}"], EXIT_SUCCESS)]
    #[case::command_subcommand_config_ignores_rule(&["command", "--config", "{cfg}", "--scratch-dir", "/session/scratch", "--cmd", "rm -f /session/scratch/status.txt"], EXIT_SUCCESS)]
    #[case::command_subcommand_select_overrides_config_ignore(&["command", "--config", "{cfg}", "--select", "rm-in-scratch", "--scratch-dir", "/session/scratch", "--cmd", "rm -f /session/scratch/status.txt"], EXIT_VIOLATIONS)]
    #[case::command_subcommand_ignore_suppresses_selected_tag(&["command", "--config", "{cfg}", "--select", "command", "--ignore", "rm-in-scratch", "--scratch-dir", "/session/scratch", "--cmd", "rm -f /session/scratch/status.txt"], EXIT_SUCCESS)]
    fn run_from_args_accepts_scoped_config_placements(
        #[case] template: &[&str],
        #[case] expected: u8,
    ) {
        let config_dir = tempfile::tempdir().unwrap();
        let config_path = config_dir.path().join("override.toml");
        std::fs::write(
            &config_path,
            "ignore = [\"single-letter-name\", \"rm-in-scratch\"]\n",
        )
        .unwrap();
        let target_dir = tempfile::tempdir().unwrap();
        std::fs::write(
            target_dir.path().join(".omnicoach.toml"),
            "select = [\"nonexistent-rule\"]\n",
        )
        .unwrap();
        let target = target_dir.path().join("sample.py");
        std::fs::write(&target, "def compute_total() -> int:\n    return 0\n").unwrap();
        let violation_target = target_dir.path().join("violation.py");
        std::fs::write(&violation_target, "k = 1\n").unwrap();
        let config_arg = config_path.display().to_string();
        let target_path = target.display().to_string();
        let violation_path = violation_target.display().to_string();
        let mut args = vec!["omnicoach".to_owned()];
        args.extend(template.iter().map(|part| {
            part.replace("{cfg}", &config_arg)
                .replace("{target}", &target_path)
                .replace("{violation_target}", &violation_path)
        }));

        assert_eq!(run_from_args(args), expected);
    }

    #[rstest::rstest]
    #[case::empty_response_writes_zero_bytes(Ok(String::new()), "")]
    #[case::non_empty_response_writes_line(Ok(r#"{"decision":"deny"}"#.to_owned()), "{\"decision\":\"deny\"}\n")]
    #[case::handler_error_fails_open_writing_zero_bytes(Err("bad payload"), "")]
    fn run_hook_io_writes_only_non_empty_responses_and_fails_open(
        #[case] outcome: Result<String, &'static str>,
        #[case] expected_stdout: &str,
    ) {
        let mut stdout = Vec::new();
        run_hook_io(io::Cursor::new(b"{}"), &mut stdout, |_input| outcome).unwrap();

        assert_eq!(String::from_utf8(stdout).unwrap(), expected_stdout);
    }

    #[test]
    fn run_from_args_discovers_target_repo_omnicoach_toml_for_code_graph_and_explicit_config() {
        let external_repo = tempfile::tempdir().unwrap();
        let scripts_dir = external_repo.path().join("scripts");
        let app_dir = external_repo.path().join("app");
        std::fs::create_dir_all(&scripts_dir).unwrap();
        std::fs::create_dir_all(&app_dir).unwrap();
        let external_config = external_repo.path().join(".omnicoach.toml");
        std::fs::write(
            &external_config,
            indoc::indoc! {r#"
                select = ["single-letter-name"]

                [per-file-ignores]
                "scripts/**" = ["single-letter-name"]
            "#},
        )
        .unwrap();
        let ignored_script = scripts_dir.join("run.py");
        let flagged_app = app_dir.join("main.py");
        std::fs::write(&ignored_script, "k = 1\n").unwrap();
        std::fs::write(&flagged_app, "k = 1\n").unwrap();

        let auto_ignored = run_from_args(["omnicoach", "code", ignored_script.to_str().unwrap()]);
        let auto_flagged = run_from_args(["omnicoach", "code", flagged_app.to_str().unwrap()]);
        let explicit_ignored = run_from_args([
            "omnicoach",
            "--config",
            external_config.to_str().unwrap(),
            "code",
            ignored_script.to_str().unwrap(),
        ]);
        let graph_auto =
            run_from_args(["omnicoach", "graph", external_repo.path().to_str().unwrap()]);
        assert_eq!(auto_ignored, EXIT_SUCCESS);
        assert_eq!(auto_flagged, EXIT_VIOLATIONS);
        assert_eq!(explicit_ignored, EXIT_SUCCESS);
        assert_eq!(graph_auto, EXIT_SUCCESS);
    }

    #[test]
    fn run_from_args_graph_subcommands_honor_target_repo_omnicoach_toml() {
        let broken_repo = tempfile::tempdir().unwrap();
        let broken_src = broken_repo.path().join("src");
        std::fs::create_dir_all(&broken_src).unwrap();
        std::fs::write(
            broken_repo.path().join(".omnicoach.toml"),
            "select = [\"nonexistent-rule\"]\n",
        )
        .unwrap();
        std::fs::write(broken_src.join("lib.rs"), "pub fn item() -> usize { 1 }\n").unwrap();
        let broken_path = broken_repo.path().to_str().unwrap();

        let broken_graph = run_from_args(["omnicoach", "graph", broken_path]);
        let broken_find = run_from_args(["omnicoach", "graph", "find", "item", broken_path]);
        let broken_slice =
            run_from_args(["omnicoach", "graph", "slice", "item", "--path", broken_path]);

        assert_eq!(broken_graph, EXIT_ERROR);
        assert_eq!(broken_find, EXIT_ERROR);
        assert_eq!(broken_slice, EXIT_ERROR);
    }

    fn empty_temp_config() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let config_path = dir.path().join(".omnicoach.toml");
        std::fs::write(&config_path, "").unwrap();
        (dir, config_path)
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum FailStage {
        Write,
        Flush,
    }

    struct RecordingWriter {
        buf: Vec<u8>,
        flushed: bool,
        stage: FailStage,
        kind: io::ErrorKind,
    }

    impl RecordingWriter {
        const fn new(stage: FailStage, kind: io::ErrorKind) -> Self {
            Self {
                buf: Vec::new(),
                flushed: false,
                stage,
                kind,
            }
        }
    }

    impl io::Write for RecordingWriter {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            if self.stage == FailStage::Write {
                return Err(io::Error::new(self.kind, "simulated write failure"));
            }
            self.buf.extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            self.flushed = true;
            Err(io::Error::new(self.kind, "simulated flush failure"))
        }
    }
}

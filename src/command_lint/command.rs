//! Intercepted shell command parsing and generic CLI argument classification.

architecture_component!(CommandLintCommand);

mod cli_args;
mod model;
mod shell;
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
mod wrappers;

pub(super) use self::cli_args::{
    CliSpec, FlagName, LastOptionValue, OptionOrder, ParsedCli, PreSubcommandSpec, StrictCliSpec,
    SubcommandCliSchema, extract_leading_global_flags,
};
pub use self::model::{
    CommandArg, CommandRedirect, EnvAssignment, InterceptedCommand, RedirectKind, RedirectTarget,
    ShellScope, WordExpansion,
};
pub(super) use self::model::{
    ExecutionUnit, FdRedirect, FileWriteMode, FileWriteTarget, STDIN_FD, STDOUT_FD,
};
pub use self::shell::ParsedCommand;

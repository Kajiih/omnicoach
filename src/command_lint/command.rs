//! Intercepted shell command parsing and generic CLI argument classification.

omnicoach_arch::architecture_component!(CommandLintCommand);

mod cli_args;
mod model;
mod shell;
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
mod wrappers;

pub(super) use self::cli_args::{
    CliSpec, FlagName, LastOptionValue, PreSubcommandSpec, SubcommandCliSchema,
    extract_leading_global_flags,
};
pub(crate) use self::cli_args::{OptionOrder, ParsedCli, StrictCliSpec};
pub use self::model::{
    CommandArg, CommandRedirect, EnvAssignment, InterceptedCommand, RedirectKind, RedirectTarget,
    ShellComment, ShellScope, WordExpansion,
};
pub(super) use self::model::{
    ExecutionUnit, FdRedirect, FileWriteMode, FileWriteTarget, STDIN_FD, STDOUT_FD,
};
pub use self::shell::ParsedCommand;

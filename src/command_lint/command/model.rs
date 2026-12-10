//! Parser-agnostic domain types representing parsed shell commands, arguments, redirections,
//! and enclosing shell scopes.

use std::path::{Path, PathBuf};

use crate::diagnostic::SourceSpan;
use crate::paths::{is_rooted_path, lexical_normalize, resolve_against_cwd};

/// Standard input file descriptor (`0`).
pub(in crate::command_lint) const STDIN_FD: u32 = 0;

/// Standard output file descriptor (`1`).
pub(in crate::command_lint) const STDOUT_FD: u32 = 1;

const VIRTUAL_DEVICE_ROOTS: &[&str] = &["dev", "proc", "sys"];

/// A POSIX §2.3 Rule 9 shell comment (`# ...` to end of line) parsed from the outer script.
///
/// Extracted outside words, quotes, command substitutions, arithmetic headers, and here-document
/// bodies (including comments inside compound blocks, subshells, and process substitutions).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShellComment {
    /// UTF-8 byte span starting at `#` and excluding any trailing `\r` or `\n`.
    pub span: SourceSpan,
    /// Raw comment text starting with `#` (excluding trailing line endings).
    pub text: String,
}

/// Representation of a single intercepted CLI command invocation within a
/// [`crate::command_lint::command::ParsedCommand`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InterceptedCommand {
    /// Full UTF-8 byte span of this simple command (including env assignments, args, and redirects).
    pub span: SourceSpan,
    /// Invoked program word (e.g. `jj` or `/usr/bin/jj`).
    pub program: CommandArg,
    /// Positional and flag arguments (excluding leading env assignments and I/O redirects).
    pub arguments: Vec<CommandArg>,
    /// Leading `NAME=VALUE` or `NAME+=VALUE` environment variable assignments.
    pub env_assignments: Vec<EnvAssignment>,
    /// Input/output redirections (`> file`, `2>&1`, `<<EOF`, etc.) attached to this command.
    pub redirects: Vec<CommandRedirect>,
    /// Enclosing shell scopes from outermost to innermost.
    pub enclosing_scopes: Vec<ShellScope>,
    /// Working directory state accumulated from preceding in-scope `cd` builtins.
    pub(super) working_dir: WorkingDirState,
    /// `true` when an enclosing construct (pipeline, substitution, coprocess, function definition,
    /// or compound-command stdout redirection) diverts or captures this command's inherited stdout.
    pub(super) stdout_diverted: bool,
    /// Multi-stage pipeline slot when this simple command is a direct stage of a pipeline.
    pub(super) pipeline_membership: Option<PipelineMembership>,
}

impl InterceptedCommand {
    /// Unquoted program name as written (e.g. `"jj"` or `"/usr/bin/jj"`).
    #[must_use]
    pub fn program_name(&self) -> &str {
        &self.program.text
    }

    /// Base file name of the invoked program (e.g. `"jj"` from `"/usr/bin/jj"`).
    #[must_use]
    pub fn program_base_name(&self) -> &str {
        self.program.executable_base_name()
    }

    /// Resolves this command's effective working directory from `base_dir`, applying any
    /// preceding in-scope `cd` builtins and an optional explicit `override_dir` (such as `jj -R`),
    /// normalized lexically.
    ///
    /// Returns `None` when a preceding dynamic or environment-dependent `cd` left the effective
    /// working directory statically unknown (unless `override_dir` is rooted), or when
    /// `override_dir` is empty.
    #[must_use]
    pub(crate) fn resolve_working_dir(
        &self,
        base_dir: &Path,
        override_dir: Option<&Path>,
    ) -> Option<PathBuf> {
        if let Some(target) = override_dir {
            if target.as_os_str().is_empty() {
                return None;
            }
            if is_rooted_path(target) {
                return Some(lexical_normalize(target));
            }
        }
        let offset = self.working_dir.known_offset()?;
        let after_cd = resolve_against_cwd(offset, Some(base_dir));
        Some(match override_dir {
            Some(target) => resolve_against_cwd(target, Some(&after_cd)),
            None => after_cd,
        })
    }

    /// Resolves the effective redirection outcome for file descriptor `fd` by folding
    /// [`Self::redirects`] left to right under POSIX and Bash semantics.
    ///
    /// Returns `None` when no redirection modifies `fd` (including POSIX no-op self-duplications
    /// `n>&n` / `n<&n` and Bash self-moves `n>&n-` / `n<&n-`).
    #[must_use]
    pub(in crate::command_lint) fn fd_redirect(&self, fd: u32) -> Option<FdRedirect<'_>> {
        let mut outcome = None;
        for redirect in &self.redirects {
            if let Some(next) = redirect.effect_on_fd(fd) {
                outcome = Some(next);
            }
        }
        outcome
    }

    /// Returns `true` when an enclosing shell construct diverts or captures this command's
    /// inherited stdout before its own [`Self::redirects`] are applied.
    #[must_use]
    pub(in crate::command_lint) const fn is_stdout_diverted(&self) -> bool {
        self.stdout_diverted
    }

    /// Returns `true` when the program word, any CLI argument, or any leading environment
    /// assignment value contains dynamic shell expansions (excluding [`Self::redirects`]).
    #[must_use]
    pub(in crate::command_lint) fn has_dynamic_word(&self) -> bool {
        self.program.is_dynamic()
            || self.arguments.iter().any(CommandArg::is_dynamic)
            || self
                .env_assignments
                .iter()
                .any(|assignment| assignment.value.is_dynamic())
    }
}

/// A single shell word (program name or CLI argument) with unquoted text and span.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandArg {
    /// Unquoted text value (e.g. `feat: msg` for `"feat: msg"`).
    pub text: String,
    /// UTF-8 byte span in [`crate::command_lint::command::ParsedCommand::source`].
    pub span: SourceSpan,
    /// Shell expansion class of this word ([`WordExpansion::Static`], [`WordExpansion::GlobOnly`],
    /// or [`WordExpansion::Dynamic`]).
    pub expansion: WordExpansion,
    /// Byte length of the leading prefix of [`Self::text`] that precedes any shell expansion.
    pub(super) static_prefix_len: usize,
}

impl CommandArg {
    /// Returns `true` if this word contains any shell expansion (unquoted globs, `$VAR`, `$(...)`,
    /// `$((...))`, `~`, `<(...)` / `>(...)` process substitutions, brace expansions, escaped
    /// `$'...'` ANSI-C quotes, or `$"..."` locale-translated strings).
    #[must_use]
    pub const fn is_dynamic(&self) -> bool {
        !matches!(self.expansion, WordExpansion::Static)
    }

    /// Leading prefix of [`Self::text`] that precedes any shell expansion.
    #[must_use]
    pub(crate) fn static_prefix(&self) -> &str {
        self.text
            .get(..self.static_prefix_len)
            .unwrap_or(&self.text)
    }

    /// Returns `true` when this argument names a non-empty static file path outside Unix kernel
    /// virtual filesystems (`/dev`, `/proc`, or `/sys`).
    #[must_use]
    pub(in crate::command_lint) fn is_static_file_path(&self) -> bool {
        !self.is_dynamic() && !self.text.is_empty() && !self.is_virtual_device_path()
    }

    /// Returns `true` if [`Self::text`] lexically resolves to or beneath a Unix kernel virtual
    /// filesystem root (`/dev`, `/proc`, or `/sys`).
    ///
    /// Resolves POSIX `/`-separated segments directly rather than through host [`Path`] so leading
    /// `//` (such as `//dev/null`) is never misinterpreted as a Windows UNC share.
    #[must_use]
    fn is_virtual_device_path(&self) -> bool {
        if !self.text.starts_with('/') {
            return false;
        }
        let mut stack = Vec::new();
        for segment in self.text.split('/') {
            match segment {
                "" | "." => {}
                ".." => {
                    stack.pop();
                }
                normal => stack.push(normal),
            }
        }
        stack
            .first()
            .is_some_and(|root| VIRTUAL_DEVICE_ROOTS.contains(root))
    }

    /// Base executable file name of [`Self::text`] (e.g. `"jj"` for `"/usr/bin/jj"`).
    #[must_use]
    fn executable_base_name(&self) -> &str {
        Path::new(&self.text)
            .file_name()
            .and_then(|file_name| file_name.to_str())
            .unwrap_or(&self.text)
    }
}

/// Shell expansion class of a parsed [`CommandArg`] word.
///
/// Ordered monotonically from least to most dynamic (`Static < GlobOnly < Dynamic`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum WordExpansion {
    /// Purely literal text (including quoted `*`, `?`, `[`, backslash-free `$'...'`, and
    /// backslash escapes).
    Static,
    /// Contains unquoted glob metacharacters (`*`, `?`, `[`) with no parameter, command,
    /// arithmetic, tilde, process, brace, escaped ANSI-C, or locale-translation expansions.
    GlobOnly,
    /// Contains at least one parameter, command, arithmetic, tilde, process, brace,
    /// backslash-escaped `$'...'` ANSI-C quote, `$"..."` locale-translated string, or a word
    /// whose expansion parse failed.
    Dynamic,
}

/// Leading `NAME=VALUE` or `NAME+=VALUE` environment variable assignment on a command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnvAssignment {
    /// Variable name (or `name[index]` for indexed array element assignments).
    pub name: String,
    /// Assigned value word.
    pub value: CommandArg,
    /// `true` when the `+=` append operator was used.
    pub append: bool,
    /// UTF-8 byte span of the full `NAME=VALUE` assignment token in
    /// [`crate::command_lint::command::ParsedCommand::source`].
    pub span: SourceSpan,
}

/// An I/O redirection attached to a command (`> file`, `>> file`, `2>&1`, `<<EOF`, etc.).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandRedirect {
    /// Explicit file descriptor number preceding the operator (e.g. `Some(2)` in `2>&1`).
    pub fd: Option<u32>,
    /// Kind of redirection operator.
    pub kind: RedirectKind,
    /// Target of the redirection (file path, file descriptor, heredoc, herestring, or subshell).
    pub target: RedirectTarget,
    /// UTF-8 byte span of the redirection in
    /// [`crate::command_lint::command::ParsedCommand::source`].
    pub span: SourceSpan,
}

impl CommandRedirect {
    /// Returns `true` when this redirection modifies file descriptor `fd` (writes, reads,
    /// closes, moves, or duplicates onto it; no-op self-duplications such as `1>&1` return
    /// `false`).
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    pub(super) const fn modifies_fd(&self, fd: u32) -> bool {
        self.effect_on_fd(fd).is_some()
    }

    const fn effect_on_fd(&self, fd: u32) -> Option<FdRedirect<'_>> {
        match self.kind {
            RedirectKind::OutputAndError => {
                self.combined_write_effect(fd, FileWriteMode::Overwrite)
            }
            RedirectKind::AppendOutputAndError => {
                self.combined_write_effect(fd, FileWriteMode::Append)
            }
            RedirectKind::DuplicateInput | RedirectKind::DuplicateOutput => {
                self.duplicate_effect_on_fd(fd)
            }
            _ => self.single_fd_effect(fd),
        }
    }

    const fn combined_write_effect(&self, fd: u32, mode: FileWriteMode) -> Option<FdRedirect<'_>> {
        if fd != STDOUT_FD && fd != 2 {
            return None;
        }
        match &self.target {
            RedirectTarget::File(target) => {
                Some(FdRedirect::WriteFile(FileWriteTarget { target, mode }))
            }
            _ => None,
        }
    }

    const fn duplicate_effect_on_fd(&self, fd: u32) -> Option<FdRedirect<'_>> {
        let target_fd = match self.kind {
            RedirectKind::DuplicateInput => self.target_fd_or(STDIN_FD),
            _ => self.target_fd_or(STDOUT_FD),
        };
        match &self.target {
            RedirectTarget::Fd(source_fd) if target_fd == fd && *source_fd != fd => {
                Some(FdRedirect::DuplicateFd)
            }
            RedirectTarget::Close if target_fd == fd => Some(FdRedirect::Close),
            RedirectTarget::MoveFd(source_fd) if target_fd == fd && *source_fd == fd => None,
            RedirectTarget::MoveFd(source_fd) if *source_fd == fd => Some(FdRedirect::Close),
            RedirectTarget::MoveFd(_) if target_fd == fd => Some(FdRedirect::DuplicateFd),
            RedirectTarget::File(_)
                if target_fd == fd
                    || (self.fd.is_none()
                        && matches!(self.kind, RedirectKind::DuplicateOutput)
                        && fd == 2) =>
            {
                Some(FdRedirect::UnresolvedDuplicate)
            }
            _ => None,
        }
    }

    const fn single_fd_effect(&self, fd: u32) -> Option<FdRedirect<'_>> {
        let default_fd = match self.kind {
            RedirectKind::Read
            | RedirectKind::ReadWrite
            | RedirectKind::HereDoc
            | RedirectKind::HereString => STDIN_FD,
            _ => STDOUT_FD,
        };
        if self.target_fd_or(default_fd) != fd {
            return None;
        }
        match (self.kind, &self.target) {
            (RedirectKind::Write | RedirectKind::Clobber, RedirectTarget::File(target)) => {
                Some(FdRedirect::WriteFile(FileWriteTarget {
                    target,
                    mode: FileWriteMode::Overwrite,
                }))
            }
            (RedirectKind::Append, RedirectTarget::File(target)) => {
                Some(FdRedirect::WriteFile(FileWriteTarget {
                    target,
                    mode: FileWriteMode::Append,
                }))
            }
            (RedirectKind::Read, RedirectTarget::File(target)) => {
                Some(FdRedirect::ReadFile(target))
            }
            (RedirectKind::ReadWrite, RedirectTarget::File(_)) => Some(FdRedirect::ReadWriteFile),
            (
                RedirectKind::HereDoc,
                RedirectTarget::HereDoc {
                    body,
                    has_expansion,
                    ..
                },
            ) => Some(FdRedirect::HereDoc {
                body: body.as_str(),
                has_expansion: *has_expansion,
            }),
            (RedirectKind::HereString, RedirectTarget::HereString(arg)) => {
                Some(FdRedirect::HereString(arg))
            }
            (
                RedirectKind::Read
                | RedirectKind::ReadWrite
                | RedirectKind::Write
                | RedirectKind::Append
                | RedirectKind::Clobber,
                RedirectTarget::ProcessSubstitution { .. },
            ) => Some(FdRedirect::ProcessSubstitution),
            _ => None,
        }
    }

    const fn target_fd_or(&self, default: u32) -> u32 {
        match self.fd {
            Some(fd) => fd,
            None => default,
        }
    }
}

/// Operator kind for a [`CommandRedirect`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RedirectKind {
    /// `< file`
    Read,
    /// `> file`
    Write,
    /// `>> file`
    Append,
    /// `>| file`
    Clobber,
    /// `<> file`
    ReadWrite,
    /// `<& fd`
    DuplicateInput,
    /// `>& fd`
    DuplicateOutput,
    /// `&> file` or `>& file`
    OutputAndError,
    /// `&>> file`
    AppendOutputAndError,
    /// `<<EOF` or `<<-EOF`
    HereDoc,
    /// `<<< word`
    HereString,
}

/// Resolved per-descriptor outcome of a command's redirection list for one file descriptor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::command_lint) enum FdRedirect<'a> {
    /// Redirected to a file for writing (`>`, `>>`, `>|`, `&>`, `&>>`, bare `>&`).
    WriteFile(FileWriteTarget<'a>),
    /// Redirected to a file for reading (`<`).
    ReadFile(&'a CommandArg),
    /// Opened read-write without truncation (`<>`).
    ReadWriteFile,
    /// Fed from a here-document (`<<` or `<<-`).
    HereDoc {
        /// Unexpanded body content.
        body: &'a str,
        /// `true` when the delimiter is unquoted and the body contains dynamic shell expansions.
        has_expansion: bool,
    },
    /// Fed from a here-string (`<<<`).
    HereString(&'a CommandArg),
    /// Duplicated or moved from another file descriptor (`n>&m`, `n<&m`, or destination `n` of `n>&m-`).
    DuplicateFd,
    /// Explicitly closed (`n>&-`, `n<&-`, or source descriptor `m` of `n>&m-` / `n<&m-`).
    Close,
    /// Redirected to a process substitution (`>(...)` or `<(...)`).
    ProcessSubstitution,
    /// Duplication with a non-descriptor word target (`2>&foo`, `>&"$FD"`, `<&foo`).
    UnresolvedDuplicate,
}

/// Target file operand and write mode for a file-targeting output redirection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::command_lint) struct FileWriteTarget<'a> {
    /// Target filename word.
    pub target: &'a CommandArg,
    /// Whether the redirection overwrites or appends.
    pub mode: FileWriteMode,
}

/// How a file-targeting output redirection writes to its target path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::command_lint) enum FileWriteMode {
    /// Truncates or creates the file (`>`, `>|`, `&>`, bare `>&`).
    Overwrite,
    /// Appends to the file (`>>`, `&>>`).
    Append,
}

/// Target operand of a [`CommandRedirect`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RedirectTarget {
    /// Filename or word target (`> out.txt`).
    File(CommandArg),
    /// Numeric file descriptor target (`2>&1`).
    Fd(u32),
    /// Closing a file descriptor (`>&-` or `<&-`).
    Close,
    /// Moving a file descriptor and closing the source (`>&2-` or `<&3-`).
    MoveFd(u32),
    /// Here-document body and delimiter (`<<EOF ... EOF`).
    HereDoc {
        /// Delimiter word (`EOF`).
        delimiter: String,
        /// Unexpanded body content.
        body: String,
        /// `true` when the delimiter is unquoted and the body contains dynamic shell expansions.
        has_expansion: bool,
        /// Span of the delimiter and body.
        span: SourceSpan,
    },
    /// Here-string word (`<<< "input"`).
    HereString(CommandArg),
    /// Process substitution target (`> >(cmd)` or `< <(cmd)`).
    ProcessSubstitution {
        /// Span of the `<(...)` or `>(...)` subshell.
        span: SourceSpan,
    },
}

/// Structural shell scope enclosing an [`InterceptedCommand`] or multi-stage shell pipeline.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShellScope {
    /// Enclosing multi-stage pipeline (`a | b` or `a |& b`).
    Pipeline,
    /// Sequential or conditional list (`a && b`, `a || b`, `a ; b`).
    ChainedList,
    /// Asynchronous background list (`cmd &`).
    Background,
    /// Subshell (`( ... )`).
    Subshell,
    /// Compound block (`{ ...; }`, `if`, `for`, `while`, `until`, `case`, or function body).
    CompoundBlock,
    /// Command substitution (`$(...)` or `` `...` ``).
    CommandSubstitution,
    /// Process substitution (`<(...)` or `>(...)`).
    ProcessSubstitution,
}

/// Multi-stage pipeline identity and stage position for a direct pipeline stage command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct PipelineMembership {
    pub(super) pipeline_index: usize,
    pub(super) stage_index: usize,
}

/// Ordered stages of a multi-stage shell pipeline (`a | b | c`).
///
/// Each slot holds `Some(command_index)` when that stage is an [`InterceptedCommand`] simple
/// command, or `None` for compound commands, functions, extended tests, and redirect-only simple
/// commands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct CommandPipeline {
    /// Full UTF-8 byte span enclosing every stage and any leading `time` / `!` prefixes.
    pub(super) span: SourceSpan,
    /// Enclosing shell scopes wrapping this pipeline in outermost-to-innermost order.
    pub(super) enclosing_scopes: Vec<ShellScope>,
    /// Lowered simple-command indices in pipeline order, or `None` for non-simple stages.
    pub(super) stages: Vec<Option<usize>>,
}

/// A multi-stage shell pipeline (`a | b` or `a |& b`) extracted from a shell command line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::command_lint) struct ShellPipeline<'a> {
    pipeline: &'a CommandPipeline,
    commands: &'a [InterceptedCommand],
}

impl<'a> ShellPipeline<'a> {
    pub(super) const fn new(
        pipeline: &'a CommandPipeline,
        commands: &'a [InterceptedCommand],
    ) -> Self {
        Self { pipeline, commands }
    }

    /// Full UTF-8 byte span enclosing every stage and any leading `time` / `!` prefixes.
    #[must_use]
    pub(in crate::command_lint) const fn span(&self) -> SourceSpan {
        self.pipeline.span
    }

    /// Structural shell scopes enclosing this pipeline in outermost-to-innermost order.
    #[must_use]
    pub(in crate::command_lint) fn enclosing_scopes(&self) -> &'a [ShellScope] {
        &self.pipeline.enclosing_scopes
    }

    pub(super) fn as_simple(&self) -> Option<SimplePipeline<'a>> {
        let stages: Option<Vec<&InterceptedCommand>> = self
            .pipeline
            .stages
            .iter()
            .map(|stage| stage.and_then(|index| self.commands.get(index)))
            .collect();
        SimplePipeline::from_stages(self.pipeline.span, stages?)
    }
}

/// A multi-stage shell pipeline whose stages are all simple commands (at least two stages).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::command_lint) struct SimplePipeline<'a> {
    span: SourceSpan,
    first: &'a InterceptedCommand,
    middle: Vec<&'a InterceptedCommand>,
    last: &'a InterceptedCommand,
}

impl<'a> SimplePipeline<'a> {
    pub(super) fn from_stages(
        span: SourceSpan,
        stages: Vec<&'a InterceptedCommand>,
    ) -> Option<Self> {
        let mut iter = stages.into_iter();
        let first = iter.next()?;
        let last = iter.next_back()?;
        let middle = iter.collect();
        Some(Self {
            span,
            first,
            middle,
            last,
        })
    }

    /// First (producer) stage of the pipeline.
    #[must_use]
    pub(in crate::command_lint) const fn first(&self) -> &'a InterceptedCommand {
        self.first
    }

    /// Downstream stages following [`Self::first`], ending with the final consumer.
    pub(in crate::command_lint) fn rest(
        &self,
    ) -> impl Iterator<Item = &'a InterceptedCommand> + '_ {
        self.middle
            .iter()
            .copied()
            .chain(std::iter::once(self.last))
    }

    /// Returns `true` when an enclosing shell construct diverts the pipeline's final stdout.
    #[must_use]
    pub(in crate::command_lint) const fn is_stdout_diverted(&self) -> bool {
        self.last.is_stdout_diverted()
    }

    /// Full UTF-8 byte span enclosing every stage and any leading `time` / `!` prefixes.
    #[must_use]
    pub(in crate::command_lint) const fn span(&self) -> SourceSpan {
        self.span
    }
}

/// A command execution unit yielded in execution order by
/// [`crate::command_lint::command::ParsedCommand::execution_units`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::command_lint) enum ExecutionUnit<'a> {
    /// A simple command that is not a direct stage of a multi-stage pipeline.
    Standalone(&'a InterceptedCommand),
    /// A multi-stage pipeline whose stages are all simple commands.
    SimplePipeline(SimplePipeline<'a>),
}

/// Statically tracked working-directory offset relative to the session's initial directory, or
/// `None` when a dynamic or environment-dependent `cd` invalidated tracking.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct WorkingDirState(Option<PathBuf>);

impl WorkingDirState {
    fn known_offset(&self) -> Option<&Path> {
        self.0.as_deref()
    }
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
impl WorkingDirState {
    pub(super) const fn initial() -> Self {
        Self(Some(PathBuf::new()))
    }

    pub(super) const fn unknown() -> Self {
        Self(None)
    }

    pub(super) fn apply_static_cd(&mut self, target: &Path) {
        if is_rooted_path(target) {
            self.0 = Some(target.to_path_buf());
        } else if let Some(current) = &mut self.0 {
            current.push(target);
        }
    }

    pub(super) fn merge(&mut self, other: &Self) {
        if self != other {
            self.0 = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::ParsedCommand;
    use super::*;

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum ExpectedFd<'a> {
        None,
        WriteFile(&'a str, FileWriteMode),
        ReadFile(&'a str),
        ReadWriteFile,
        HereDoc { body: &'a str, has_expansion: bool },
        HereString(&'a str),
        DuplicateFd,
        Close,
        ProcessSubstitution,
        UnresolvedDuplicate,
    }

    fn project_fd_redirect(outcome: Option<FdRedirect<'_>>) -> ExpectedFd<'_> {
        match outcome {
            None => ExpectedFd::None,
            Some(FdRedirect::WriteFile(found)) => {
                ExpectedFd::WriteFile(found.target.text.as_str(), found.mode)
            }
            Some(FdRedirect::ReadFile(target)) => ExpectedFd::ReadFile(target.text.as_str()),
            Some(FdRedirect::ReadWriteFile) => ExpectedFd::ReadWriteFile,
            Some(FdRedirect::HereDoc {
                body,
                has_expansion,
            }) => ExpectedFd::HereDoc {
                body,
                has_expansion,
            },
            Some(FdRedirect::HereString(arg)) => ExpectedFd::HereString(arg.text.as_str()),
            Some(FdRedirect::DuplicateFd) => ExpectedFd::DuplicateFd,
            Some(FdRedirect::Close) => ExpectedFd::Close,
            Some(FdRedirect::ProcessSubstitution) => ExpectedFd::ProcessSubstitution,
            Some(FdRedirect::UnresolvedDuplicate) => ExpectedFd::UnresolvedDuplicate,
        }
    }

    #[test]
    fn executable_base_name_strips_unix_directory_prefix() {
        let bare = CommandArg {
            text: String::from("jj"),
            span: SourceSpan::new(0, 2),
            expansion: WordExpansion::Static,
            static_prefix_len: 2,
        };
        let qualified = CommandArg {
            text: String::from("/usr/bin/jj"),
            span: SourceSpan::new(0, 11),
            expansion: WordExpansion::Static,
            static_prefix_len: 11,
        };
        assert_eq!(bare.executable_base_name(), "jj");
        assert_eq!(qualified.executable_base_name(), "jj");
    }

    #[rstest::rstest]
    #[case::dev_null("/dev/null", true)]
    #[case::double_slash_dev_null("//dev/null", true)]
    #[case::triple_slash_dev_null("///dev/null", true)]
    #[case::double_slash_normalized_into_dev("//tmp/../dev/null", true)]
    #[case::cur_dir_in_dev("/dev/./null", true)]
    #[case::parent_clamped_at_root("/../../dev/null", true)]
    #[case::dev_root("/dev", true)]
    #[case::proc_stack("/proc/123/stack", true)]
    #[case::sys_class("/sys/class/leds/x", true)]
    #[case::normalized_into_dev("/tmp/../dev/null", true)]
    #[case::dev_prefix_file("/dev_notes.txt", false)]
    #[case::parent_escape_out_of_dev("/dev/../etc/hosts", false)]
    #[case::relative_dev("dev/null", false)]
    #[case::root_only("/", false)]
    #[case::empty("", false)]
    #[case::backslash_path(r"\dev\null", false)]
    fn is_virtual_device_path_classifies_kernel_pseudo_roots(
        #[case] path: &str,
        #[case] expected: bool,
    ) {
        let arg = CommandArg {
            text: path.to_owned(),
            span: SourceSpan::new(0, path.len()),
            expansion: WordExpansion::Static,
            static_prefix_len: path.len(),
        };
        assert_eq!(arg.is_virtual_device_path(), expected, "path: {path}");
    }

    #[rstest::rstest]
    #[case::static_command("FOO=bar sed -i 's/a/b/' file.rs", false)]
    #[case::dynamic_program(r#""/bin/$DIR/sed" -i 's/a/b/' file.rs"#, true)]
    #[case::dynamic_argument(r#"sed -i "$EXPR" file.rs"#, true)]
    #[case::dynamic_env_value("X=$(date) sed -i 's/a/b/' file.rs", true)]
    #[case::dynamic_redirect_excluded(r#"cat a.txt > "$OUT""#, false)]
    fn has_dynamic_word_inspects_program_arguments_and_env(
        #[case] script: &str,
        #[case] expected: bool,
    ) {
        let parsed = ParsedCommand::new(script);
        assert_eq!(parsed.commands()[0].has_dynamic_word(), expected);
    }

    #[rstest::rstest]
    #[case::regular_file("src/lib.rs", WordExpansion::Static, 10, true)]
    #[case::empty_path("", WordExpansion::Static, 0, false)]
    #[case::glob_expansion("src/*.rs", WordExpansion::GlobOnly, 4, false)]
    #[case::dynamic_expansion("$HOME/notes.txt", WordExpansion::Dynamic, 0, false)]
    #[case::dev_null("/dev/null", WordExpansion::Static, 9, false)]
    #[case::proc_fd("/proc/self/fd/0", WordExpansion::Static, 15, false)]
    #[case::sys_node("/sys/class/leds/x", WordExpansion::Static, 17, false)]
    #[case::escaped_dev("/dev/../etc/hosts", WordExpansion::Static, 17, true)]
    fn is_static_file_path_filters_dynamic_empty_and_virtual_devices(
        #[case] text: &str,
        #[case] expansion: WordExpansion,
        #[case] static_prefix_len: usize,
        #[case] expected: bool,
    ) {
        let arg = CommandArg {
            text: text.to_owned(),
            span: SourceSpan::new(0, text.len()),
            expansion,
            static_prefix_len,
        };
        assert_eq!(arg.is_static_file_path(), expected, "text: {text}");
    }

    #[rstest::rstest]
    #[case::implicit_write_fd1(
        "echo hi > f",
        1,
        ExpectedFd::WriteFile("f", FileWriteMode::Overwrite)
    )]
    #[case::explicit_write_fd1(
        "echo hi 1> f",
        1,
        ExpectedFd::WriteFile("f", FileWriteMode::Overwrite)
    )]
    #[case::append_fd1("echo hi >> f", 1, ExpectedFd::WriteFile("f", FileWriteMode::Append))]
    #[case::clobber_fd1(
        "echo hi >| f",
        1,
        ExpectedFd::WriteFile("f", FileWriteMode::Overwrite)
    )]
    #[case::stderr_write_leaves_fd1_unset("echo hi 2> f", 1, ExpectedFd::None)]
    #[case::stderr_write_sets_fd2(
        "echo hi 2> f",
        2,
        ExpectedFd::WriteFile("f", FileWriteMode::Overwrite)
    )]
    #[case::later_write_wins(
        "echo hi > a > b",
        1,
        ExpectedFd::WriteFile("b", FileWriteMode::Overwrite)
    )]
    #[case::later_dup_to_stderr_overrides_fd1("echo hi > f >&2", 1, ExpectedFd::DuplicateFd)]
    #[case::later_write_overrides_stderr_dup(
        "echo hi >&2 > f",
        1,
        ExpectedFd::WriteFile("f", FileWriteMode::Overwrite)
    )]
    #[case::self_dup_fd1_after_write_is_noop(
        "echo hi > f 1>&1",
        1,
        ExpectedFd::WriteFile("f", FileWriteMode::Overwrite)
    )]
    #[case::self_dup_fd1_after_close_keeps_close("echo hi >&- 1>&1", 1, ExpectedFd::Close)]
    #[case::self_dup_fd1_alone_is_none("echo hi 1>&1", 1, ExpectedFd::None)]
    #[case::self_dup_fd0_after_heredoc_is_noop(
        indoc::indoc! {"
            cat <<'EOF' 0<&0 > f
            hi
            EOF"},
        0,
        ExpectedFd::HereDoc { body: "hi\n", has_expansion: false }
    )]
    #[case::self_move_fd1_after_write_is_noop(
        "echo hi > f 1>&1-",
        1,
        ExpectedFd::WriteFile("f", FileWriteMode::Overwrite)
    )]
    #[case::close_stdout("echo hi >&-", 1, ExpectedFd::Close)]
    #[case::close_stdin("cat <&-", 0, ExpectedFd::Close)]
    #[case::close_stderr_leaves_fd1_unset("echo hi 2>&-", 1, ExpectedFd::None)]
    #[case::move_fd2_to_stdout_sets_fd1("echo hi >&2-", 1, ExpectedFd::DuplicateFd)]
    #[case::move_fd2_to_stdout_closes_fd2("echo hi >&2-", 2, ExpectedFd::Close)]
    #[case::move_closes_source_fd1("echo hi > f 2>&1-", 1, ExpectedFd::Close)]
    #[case::move_sets_dest_fd2("echo hi > f 2>&1-", 2, ExpectedFd::DuplicateFd)]
    #[case::move_leaves_unrelated_fd3_unset("echo hi > f 2>&1-", 3, ExpectedFd::None)]
    #[case::move_closes_source_fd0(
        indoc::indoc! {"
            cat <<'EOF' 3<&0-
            hi
            EOF"},
        0,
        ExpectedFd::Close
    )]
    #[case::move_sets_dest_fd3(
        indoc::indoc! {"
            cat <<'EOF' 3<&0-
            hi
            EOF"},
        3,
        ExpectedFd::DuplicateFd
    )]
    #[case::write_after_move_reopens_fd1(
        "echo hi > f 2>&1- > g",
        1,
        ExpectedFd::WriteFile("g", FileWriteMode::Overwrite)
    )]
    #[case::ampersand_write_leaves_fd0_unset("echo hi &> f", 0, ExpectedFd::None)]
    #[case::ampersand_write_sets_fd1(
        "echo hi &> f",
        1,
        ExpectedFd::WriteFile("f", FileWriteMode::Overwrite)
    )]
    #[case::ampersand_write_sets_fd2(
        "echo hi &> f",
        2,
        ExpectedFd::WriteFile("f", FileWriteMode::Overwrite)
    )]
    #[case::ampersand_write_leaves_fd3_unset("echo hi &> f", 3, ExpectedFd::None)]
    #[case::ampersand_append_leaves_fd0_unset("echo hi &>> f", 0, ExpectedFd::None)]
    #[case::ampersand_append_sets_fd1(
        "echo hi &>> f",
        1,
        ExpectedFd::WriteFile("f", FileWriteMode::Append)
    )]
    #[case::ampersand_append_sets_fd2(
        "echo hi &>> f",
        2,
        ExpectedFd::WriteFile("f", FileWriteMode::Append)
    )]
    #[case::ampersand_append_leaves_fd3_unset("echo hi &>> f", 3, ExpectedFd::None)]
    #[case::bare_ampersand_write_sets_fd1(
        "echo hi >& f",
        1,
        ExpectedFd::WriteFile("f", FileWriteMode::Overwrite)
    )]
    #[case::bare_ampersand_write_sets_fd2(
        "echo hi >& f",
        2,
        ExpectedFd::WriteFile("f", FileWriteMode::Overwrite)
    )]
    #[case::bare_read_write_leaves_fd1_unset("echo hi <> f", 1, ExpectedFd::None)]
    #[case::bare_read_write_sets_fd0("echo hi <> f", 0, ExpectedFd::ReadWriteFile)]
    #[case::explicit_fd1_read_write_is_not_truncating_write(
        "echo hi 1<> f",
        1,
        ExpectedFd::ReadWriteFile
    )]
    #[case::write_then_dup_err_keeps_fd1_write(
        "echo hi > f 2>&1",
        1,
        ExpectedFd::WriteFile("f", FileWriteMode::Overwrite)
    )]
    #[case::write_then_dup_err_sets_fd2_to_dup("echo hi > f 2>&1", 2, ExpectedFd::DuplicateFd)]
    #[case::explicit_fd_dup_word_is_unresolved(
        "echo hi 2>&foo",
        2,
        ExpectedFd::UnresolvedDuplicate
    )]
    #[case::explicit_fd_dup_word_leaves_fd1_unset("echo hi 2>&foo", 1, ExpectedFd::None)]
    #[case::bare_dynamic_dup_is_unresolved(
        r#"echo hi >&"$FD""#,
        1,
        ExpectedFd::UnresolvedDuplicate
    )]
    #[case::bare_dynamic_dup_overrides_fd2(
        r#"echo hi 2> err.log >&"$OUT""#,
        2,
        ExpectedFd::UnresolvedDuplicate
    )]
    #[case::bare_dynamic_dup_leaves_fd0_unset(r#"echo hi >&"$OUT""#, 0, ExpectedFd::None)]
    #[case::bare_dynamic_dup_leaves_fd3_unset(r#"echo hi >&"$OUT""#, 3, ExpectedFd::None)]
    #[case::explicit_fd1_dynamic_dup_leaves_fd2_intact(
        r#"echo hi 2> err.log 1>&"$FD""#,
        2,
        ExpectedFd::WriteFile("err.log", FileWriteMode::Overwrite)
    )]
    #[case::bare_input_dup_word_is_unresolved("cat <&foo", 0, ExpectedFd::UnresolvedDuplicate)]
    #[case::bare_input_dup_word_leaves_fd2_intact(
        "cat 2> err.log <&foo",
        2,
        ExpectedFd::WriteFile("err.log", FileWriteMode::Overwrite)
    )]
    #[case::read_after_heredoc_overrides_fd0(
        indoc::indoc! {"
            cat <<'EOF' < a.txt
            hi
            EOF"},
        0,
        ExpectedFd::ReadFile("a.txt")
    )]
    #[case::later_read_redirect_wins("cat < a.txt < b.txt", 0, ExpectedFd::ReadFile("b.txt"))]
    #[case::heredoc_after_read_overrides_fd0(
        indoc::indoc! {"
            cat < a.txt <<'EOF'
            hi
            EOF"},
        0,
        ExpectedFd::HereDoc { body: "hi\n", has_expansion: false }
    )]
    #[case::expanding_heredoc_preserves_flag(
        indoc::indoc! {"
            cat <<EOF
            $HOME
            EOF"},
        0,
        ExpectedFd::HereDoc { body: "$HOME\n", has_expansion: true }
    )]
    #[case::fd3_heredoc_leaves_fd0_unset(
        indoc::indoc! {"
            cat 3<<'EOF'
            hi
            EOF"},
        0,
        ExpectedFd::None
    )]
    #[case::fd3_heredoc_sets_fd3(
        indoc::indoc! {"
            cat 3<<'EOF'
            hi
            EOF"},
        3,
        ExpectedFd::HereDoc { body: "hi\n", has_expansion: false }
    )]
    #[case::herestring_sets_fd0("cat <<< hi", 0, ExpectedFd::HereString("hi"))]
    #[case::herestring_leaves_fd1_unset("cat <<< hi", 1, ExpectedFd::None)]
    #[case::output_process_substitution_fd1("echo hi > >(cat)", 1, ExpectedFd::ProcessSubstitution)]
    #[case::input_process_substitution_fd0("cat < <(echo hi)", 0, ExpectedFd::ProcessSubstitution)]
    fn fd_redirect_follows_left_to_right_posix_and_bash_order(
        #[case] script: &str,
        #[case] fd: u32,
        #[case] expected: ExpectedFd<'_>,
    ) {
        let parsed = ParsedCommand::new(script);
        let cmd = &parsed.commands()[0];
        let actual = project_fd_redirect(cmd.fd_redirect(fd));
        assert_eq!(actual, expected, "script: `{script}`, fd: {fd}");
    }
}

//! The command rule contract ([`CommandRule`]) and execution context ([`CommandContext`], [`CommandEnv`]).

omnicoach_arch::architecture_component!(CommandLintContract);

use std::path::{Path, PathBuf};

use crate::command_lint::command::{InterceptedCommand, ParsedCommand};
use crate::command_lint::vcs::{CachedJjSession, CommitSummary, JjClient, JjRepository};
use crate::diagnostic::{Diagnostic, SourceSpan};
use crate::rule_declaration::{CommandExample, Declaration};

/// Execution metadata describing the environment in which an intercepted command line runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandContext {
    working_dir: PathBuf,
    sandbox_mode: SandboxMode,
    scratch_dir: Option<PathBuf>,
}

impl CommandContext {
    /// Creates a command execution context rooted at `working_dir` with sandboxing enabled.
    #[must_use]
    pub fn new(working_dir: impl Into<PathBuf>) -> Self {
        Self {
            working_dir: working_dir.into(),
            sandbox_mode: SandboxMode::Sandboxed,
            scratch_dir: None,
        }
    }

    /// Returns this context updated with `sandbox_mode`.
    #[must_use]
    pub const fn with_sandbox_mode(mut self, sandbox_mode: SandboxMode) -> Self {
        self.sandbox_mode = sandbox_mode;
        self
    }

    /// Returns this context updated with the active session's scratch directory.
    ///
    /// Stores `Some(path)` when `scratch_dir` is non-empty, and clears the configured scratch
    /// directory to `None` when passed an empty path.
    #[must_use]
    pub fn with_scratch_dir(mut self, scratch_dir: impl Into<PathBuf>) -> Self {
        let path = scratch_dir.into();
        self.scratch_dir = (!path.as_os_str().is_empty()).then_some(path);
        self
    }

    /// Returns whether the command executes inside or outside the terminal sandbox.
    #[must_use]
    pub(crate) const fn sandbox_mode(&self) -> SandboxMode {
        self.sandbox_mode
    }

    /// Returns the active session's scratch directory, if configured.
    #[must_use]
    pub(crate) fn scratch_dir(&self) -> Option<&Path> {
        self.scratch_dir.as_deref()
    }

    /// Returns the base working directory in which the command line executes.
    #[must_use]
    fn working_dir(&self) -> &Path {
        &self.working_dir
    }
}

/// Whether an intercepted shell command executes inside or outside the terminal sandbox.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SandboxMode {
    /// Standard sandboxed execution (default).
    #[default]
    Sandboxed,
    /// Execution explicitly bypassing the terminal sandbox (for example `BypassSandbox: true`
    /// or `--bypass-sandbox`).
    Bypassed,
}

/// External execution environment available to command lint rules beyond the parsed shell AST.
pub struct CommandEnv<'a> {
    jj_session: CachedJjSession<'a>,
    context: &'a CommandContext,
}

impl<'a> CommandEnv<'a> {
    /// Creates a command environment backed by `jj_client` and borrowing `context`.
    #[must_use]
    pub(crate) fn new(jj_client: &'a dyn JjClient, context: &'a CommandContext) -> Self {
        Self {
            jj_session: CachedJjSession::new(jj_client),
            context,
        }
    }

    /// Returns whether the command executes inside or outside the terminal sandbox.
    #[must_use]
    pub(super) const fn sandbox_mode(&self) -> SandboxMode {
        self.context.sandbox_mode()
    }

    /// Returns the active session's scratch directory, if configured.
    #[must_use]
    pub(super) fn scratch_dir(&self) -> Option<&Path> {
        self.context.scratch_dir()
    }

    /// Returns the base working directory in which the command line executes.
    #[must_use]
    pub(super) fn working_dir(&self) -> &Path {
        self.context.working_dir()
    }

    /// Evaluates `revset` against the effective repository directory for `command` (accounting for
    /// in-scope `cd` builtins and any explicit `jj -R` / `--repository` `repository` override).
    ///
    /// # Errors
    ///
    /// Returns an error if the target directory is statically unresolvable or if the underlying
    /// [`JjClient`] fails to evaluate `revset`.
    pub(crate) fn query_jj_revisions(
        &self,
        command: &InterceptedCommand,
        repository: &JjRepository,
        revset: &str,
    ) -> Result<Vec<CommitSummary>, String> {
        let override_dir = match repository {
            JjRepository::Inherited => None,
            JjRepository::Static(path) => Some(path.as_path()),
            JjRepository::Unresolvable => {
                return Err("cannot resolve dynamic repository override".to_owned());
            }
        };
        let repo_dir = command
            .resolve_working_dir(self.context.working_dir(), override_dir)
            .ok_or_else(|| "cannot resolve command working directory".to_owned())?;
        self.jj_session.query_revisions(&repo_dir, revset)
    }
}

/// Whether a command rule's hook denial may be escalated to user confirmation (`ForceAsk`)
/// via an explicit `# omni:ask[<rule>] -- <reason>` shell comment directive.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum HookEscalation {
    /// Hook denials cannot be escalated; the agent must rewrite the command.
    #[default]
    DenyOnly,
    /// Hook denials downgrade from `Deny` to `ForceAsk` when the command carries an explicit
    /// `# omni:ask[<rule>] -- <reason>` directive naming this rule with a non-empty reason.
    AllowForceAsk,
}

/// A rule that analyzes intercepted shell commands: its declaration, hook escalation policy, and
/// the function that finds its violations.
///
/// A command rule file exposes one `pub const` `CommandRule`, listed in `COMMAND_RULES`
/// (`src/command_lint/rules.rs`) and verified by `command_rule_test!`.
#[derive(Clone, Copy)]
pub struct CommandRule {
    /// Name, template, options, classification, and user-facing documentation.
    pub declaration: Declaration<(), &'static [CommandExample]>,
    /// Whether agent hooks may escalate violations of this rule to `ForceAsk`.
    pub hook_escalation: HookEscalation,
    /// Finds the rule's violations in a parsed shell command line.
    pub(super) check: fn(&Self, &ParsedCommand, &CommandEnv<'_>) -> Vec<Diagnostic>,
}

impl CommandRule {
    /// Constructs a synthetic [`CommandRule`] for unit tests outside `command_lint`.
    #[cfg(test)]
    #[must_use]
    pub(crate) const fn new_for_test(
        declaration: Declaration<(), &'static [CommandExample]>,
        check: fn(&Self, &ParsedCommand, &CommandEnv<'_>) -> Vec<Diagnostic>,
    ) -> Self {
        Self {
            declaration,
            hook_escalation: HookEscalation::DenyOnly,
            check,
        }
    }

    /// Finds the rule's violations in `parsed`.
    #[must_use]
    pub(crate) fn check_command(
        &self,
        parsed: &ParsedCommand,
        env: &CommandEnv<'_>,
    ) -> Vec<Diagnostic> {
        (self.check)(self, parsed, env)
    }

    /// Renders a [`Diagnostic`] at `span` in `parsed` using this rule's violation template.
    #[must_use]
    pub(super) fn diagnostic_at(
        &self,
        parsed: &ParsedCommand,
        span: SourceSpan,
        params: &[(&str, &str)],
    ) -> Diagnostic {
        self.declaration
            .render_diagnostic(params, parsed.to_source_location(span))
    }
}

//! Rule-selection, per-rule override, and user-global hook approval configuration resolved from
//! `.omnicoach.toml` or `~/.config/omnicoach/config.toml`.

omnicoach_arch::architecture_component!(Config);

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use crate::code_lint::project::{
    ContextConfig, ProjectConfig, ProjectConfigScope, normalize_path_for_glob,
};
use crate::diagnostic::RuleName;
use crate::rule_declaration::RuleOverrides;

/// Configuration settings resolved from `.omnicoach.toml` by `rule_selection::parse_config`.
#[derive(Debug, Default, Clone)]
pub struct Config {
    /// Rules disabled by `select` and `ignore`.
    pub disabled_rules: HashSet<RuleName>,
    /// Validated `[rules.<name>]` options, keyed by rule.
    pub rule_overrides: HashMap<RuleName, RuleOverrides>,
    /// Project layout and path context (`test-patterns`, `source-roots`), plus repository-only
    /// `[architecture]` settings when loaded from a repository or explicit config file.
    pub project: ResolvedProjectConfig,
    /// Opt-in hook approval settings (default-disabled; stripped when loaded from a repository file).
    pub hook: HookConfig,
    /// Per-file rule ignores: glob patterns paired with the rules they disable.
    pub per_file_ignores: Vec<(globset::GlobMatcher, HashSet<RuleName>)>,
    /// Problems that do not prevent loading, one message each, such as a `select` or
    /// `ignore` entry that changes no rule's outcome.
    pub warnings: Vec<String>,
}

/// Project layout and path-context settings resolved from either a repository/explicit config
/// or user-global fallback configuration (`~/.config/omnicoach/config.toml`).
///
/// Only [`Self::Repository`] can hold `[architecture]` settings or pass directly to
/// repository-only entrypoints such as `run_architecture_check`; [`Self::Global`] carries only
/// path-context settings (`[context]`) and the fallback root directory.
#[derive(Debug, Clone)]
pub enum ResolvedProjectConfig {
    /// Discovered from repository `.omnicoach.toml`, supplied via `--config`, or defaults.
    Repository(ProjectConfig),
    /// Loaded from user-global `~/.config/omnicoach/config.toml` fallback (`[context]` only).
    Global {
        /// Path context classifier and import source-root settings.
        context: ContextConfig,
        /// Directory anchoring relative path globs and `source-roots`.
        root_dir: Option<PathBuf>,
    },
}

impl Default for ResolvedProjectConfig {
    fn default() -> Self {
        Self::Repository(ProjectConfig::default())
    }
}

impl ResolvedProjectConfig {
    /// Returns the configuration root directory anchoring relative path globs and `source-roots`.
    #[must_use]
    pub(crate) fn root_dir(&self) -> Option<&Path> {
        match self {
            Self::Repository(project) => project.root_dir.as_deref(),
            Self::Global { root_dir, .. } => root_dir.as_deref(),
        }
    }

    /// Replaces the configuration root directory.
    pub(crate) fn set_root_dir(&mut self, next_root: PathBuf) {
        match self {
            Self::Repository(project) => project.root_dir = Some(next_root),
            Self::Global { root_dir, .. } => *root_dir = Some(next_root),
        }
    }

    /// Returns true if `path` matches any configured test pattern.
    #[must_use]
    pub(crate) fn is_test_path(&self, path: &Path) -> bool {
        self.context()
            .test_patterns
            .is_match(self.normalize_path_for_glob(path))
    }

    /// Normalizes `path` relative to [`Self::root_dir`] for glob matching.
    #[must_use]
    pub(crate) fn normalize_path_for_glob(&self, path: &Path) -> String {
        normalize_path_for_glob(path, self.root_dir())
    }

    /// Projects this configuration into a [`ProjectConfig`] for code and graph consumers that
    /// honor user-global `[context]` fallback while keeping `[architecture]` unset for global
    /// fallback.
    #[must_use]
    pub(crate) fn as_code_project_config(&self) -> Cow<'_, ProjectConfig> {
        match self {
            Self::Repository(project) => Cow::Borrowed(project),
            Self::Global { context, root_dir } => Cow::Owned(ProjectConfig {
                context: context.clone(),
                root_dir: root_dir.clone(),
                architecture: None,
                scope: ProjectConfigScope::Discovered,
            }),
        }
    }

    const fn context(&self) -> &ContextConfig {
        match self {
            Self::Repository(project) => &project.context,
            Self::Global { context, .. } => context,
        }
    }
}

/// Opt-in agent hook policy configuration.
///
/// `omnicoach hook` loads this section only from user-global configuration
/// (`~/.config/omnicoach/config.toml` / `$XDG_CONFIG_HOME/omnicoach/config.toml`); repository
/// `.omnicoach.toml` files have `[hook]` stripped with a warning, while `rule_selection` retains
/// `[hook]` for explicit `ConfigOverrides::config_path` callers (such as `omnicoach command --config`
/// validation).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, serde::Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct HookConfig {
    /// Approval automation settings for `rm`, `rmdir`, and `unlink` tool calls.
    #[serde(default)]
    pub rm: HookRmConfig,
}

/// Opt-in hook approval settings for `rm`, `rmdir`, and `unlink` tool calls.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, serde::Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct HookRmConfig {
    /// Auto-approve strictly verified, standalone, sandboxed `rm`, `rmdir`, or `unlink` calls
    /// targeting entries strictly beneath `/tmp` (and OS-owned `$TMPDIR`).
    #[serde(default)]
    pub auto_approve_in_tmp: bool,
    /// Auto-approve strictly verified, standalone, sandboxed `rm` or `unlink` calls when the
    /// working-copy commit (`@`) of their jj workspace tracks every file they delete: regular file
    /// operands, and with `rm -r`, every file and symlink beneath directory operands.
    #[serde(default)]
    pub auto_approve_jj_tracked: bool,
    /// Emit `force_ask` for any `rm`, `rmdir`, or `unlink` command that was neither denied by a
    /// coaching rule nor auto-approved.
    #[serde(default)]
    pub force_ask_others: bool,
}

impl Config {
    /// Returns true if the given path matches any configured test pattern.
    #[must_use]
    pub fn is_test_path(&self, path: &Path) -> bool {
        self.project.is_test_path(path)
    }

    /// Returns true if the given rule is enabled in this configuration.
    #[must_use]
    pub fn is_rule_enabled(&self, rule: RuleName) -> bool {
        !self.disabled_rules.contains(&rule)
    }

    /// Returns true if the given rule is enabled for a specific file path.
    #[must_use]
    pub fn is_rule_enabled_for_path(&self, rule: RuleName, path: &Path) -> bool {
        if !self.is_rule_enabled(rule) {
            return false;
        }
        if self.per_file_ignores.is_empty() {
            return true;
        }

        let normalized = self.project.normalize_path_for_glob(path);
        !self
            .per_file_ignores
            .iter()
            .any(|(matcher, rules)| matcher.is_match(&normalized) && rules.contains(&rule))
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::code_lint::project::compile_glob;

    const LOGGING_RULE: RuleName = RuleName("mock-logging-rule");
    const STYLE_RULE: RuleName = RuleName("mock-style-rule");

    #[test]
    fn test_disabled_rules_and_per_file_ignores() {
        let config = Config {
            disabled_rules: HashSet::from([LOGGING_RULE]),
            per_file_ignores: vec![(
                compile_glob("tests/**").unwrap().compile_matcher(),
                HashSet::from([STYLE_RULE]),
            )],
            ..Default::default()
        };

        assert!(!config.is_rule_enabled(LOGGING_RULE));
        assert!(!config.is_rule_enabled_for_path(STYLE_RULE, Path::new("tests/my_test.rs")));
        assert!(config.is_rule_enabled_for_path(STYLE_RULE, Path::new("src/lib.rs")));
    }

    #[test]
    fn test_root_dir_strips_prefix_for_per_file_ignores() {
        let config = Config {
            per_file_ignores: vec![(
                compile_glob("tests/**").unwrap().compile_matcher(),
                HashSet::from([STYLE_RULE]),
            )],
            project: ResolvedProjectConfig::Repository(ProjectConfig {
                root_dir: Some(PathBuf::from("/repo")),
                ..ProjectConfig::default()
            }),
            ..Default::default()
        };

        // Absolute path under root
        assert!(!config.is_rule_enabled_for_path(STYLE_RULE, Path::new("/repo/tests/cli.rs")));
        assert!(config.is_rule_enabled_for_path(STYLE_RULE, Path::new("/repo/src/lib.rs")));

        // Path relative to root
        assert!(!config.is_rule_enabled_for_path(STYLE_RULE, Path::new("tests/cli.rs")));
        assert!(config.is_rule_enabled_for_path(STYLE_RULE, Path::new("src/lib.rs")));
    }
}

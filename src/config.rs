//! Rule-selection, per-rule override, and user-global hook approval configuration resolved from
//! `.omnicoach.toml` or `~/.config/omnicoach/config.toml`.

omnicoach_arch::architecture_component!(Config);

use std::collections::{HashMap, HashSet};
use std::path::Path;

use crate::code_lint::project::ProjectConfig;
use crate::diagnostic::RuleName;
use crate::rule_declaration::RuleOverrides;

/// Configuration settings resolved from `.omnicoach.toml` by `rule_selection::parse_config`.
#[derive(Debug, Default, Clone)]
pub struct Config {
    /// Rules disabled by `select` and `ignore`.
    pub disabled_rules: HashSet<RuleName>,
    /// Validated `[rules.<name>]` options, keyed by rule.
    pub rule_overrides: HashMap<RuleName, RuleOverrides>,
    /// Project layout, path context (`test-patterns`, `source-roots`), and `[architecture]` settings.
    pub project: ProjectConfig,
    /// Opt-in hook approval settings (default-disabled; stripped when loaded from a repository file).
    pub hook: HookConfig,
    /// Per-file rule ignores: glob patterns paired with the rules they disable.
    pub per_file_ignores: Vec<(globset::GlobMatcher, HashSet<RuleName>)>,
    /// Problems that do not prevent loading, one message each, such as a `select` or
    /// `ignore` entry that changes no rule's outcome.
    pub warnings: Vec<String>,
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
            project: ProjectConfig {
                root_dir: Some(PathBuf::from("/repo")),
                ..ProjectConfig::default()
            },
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

//! Code lint runner: language detection, per-file rule orchestration, and parallel target linting.

omnicoach_arch::architecture_component!(CodeLintRunner);

use crate::code_lint::ast::{self, ParsedFile};
use crate::code_lint::contract::{AnyCodeRule, RuleTarget};
use crate::code_lint::project::{
    ArchitectureError, DiskFileSource, OverlayFileSource, ProjectContext, ProjectIndex,
    ProjectLayout,
};
use crate::code_lint::rules::CODE_RULES;
use crate::code_lint::semantic::may_contain_suppression_directive;
use crate::code_lint::suppression::{SUPPRESSION_AUDITS, SuppressionTracker};
use crate::config::Config;
use crate::diagnostic::{Diagnostic, Language, RuleName};
use crate::paths::{is_rooted_path, lexical_normalize, resolve_against_cwd};
use rayon::prelude::*;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

static SUPPRESSIBLE_RULES: std::sync::LazyLock<HashSet<&'static str>> =
    std::sync::LazyLock::new(|| CODE_RULES.iter().map(|rule| rule.name().0).collect());

/// Analyzes the structure of a single file without cross-file project context.
///
/// Cross-file [`crate::code_lint::contract::ProjectCodeRule`]s are skipped cleanly and excluded
/// from `evaluated_rules` so `unused-suppression` never fires falsely when linting an isolated
/// buffer without a [`ProjectContext`].
#[must_use]
pub fn lint_file(path: &Path, content: &str, config: &Config) -> Vec<Diagnostic> {
    lint_file_in_project(path, content, config, None)
}

/// Analyzes `path` (`content`) with an optional cross-file [`ProjectContext`].
#[must_use]
pub fn lint_file_in_project(
    path: &Path,
    content: &str,
    config: &Config,
    project: Option<&ProjectContext<'_>>,
) -> Vec<Diagnostic> {
    lint_file_with_index(path, content, config, None, project)
}

/// Analyzes an in-memory edit to `target_path` within `project_root`, constructing an
/// `OverlayFileSource`-backed [`ProjectContext`] when any enabled rule requires cross-file
/// project context.
///
/// # Errors
///
/// Returns the [`ArchitectureError`] of an invalid project architecture declaration when an
/// enabled rule needed it, matching [`run_code_lint`].
pub fn lint_virtual_file(
    project_root: &Path,
    target_path: &Path,
    virtual_content: &str,
    config: &Config,
) -> Result<Vec<Diagnostic>, ArchitectureError> {
    let working_dir = std::env::current_dir().ok();
    let normalized_root = resolve_against_cwd(project_root, working_dir.as_deref());
    let raw_target = if is_rooted_path(target_path) {
        target_path.to_path_buf()
    } else if let Ok(stripped) = target_path.strip_prefix(project_root) {
        normalized_root.join(stripped)
    } else {
        normalized_root.join(target_path)
    };
    let resolved_target = lexical_normalize(&raw_target);
    let display_path = target_path
        .strip_prefix(project_root)
        .or_else(|_| resolved_target.strip_prefix(&normalized_root))
        .unwrap_or(target_path);
    let Some(lang) = Language::from_path(&resolved_target) else {
        return Ok(Vec::new());
    };
    let mut effective_config = config.clone();
    if effective_config.project.root_dir.is_none() {
        effective_config.project.root_dir = Some(normalized_root);
    }
    let is_test = effective_config.is_test_path(&resolved_target);
    let may_have_inline_tests = lang == Language::Rust;
    let has_project_rules = CODE_RULES.iter().any(|&rule| {
        rule.requires_project_context()
            && is_rule_applicable(
                rule,
                &resolved_target,
                lang,
                is_test,
                may_have_inline_tests,
                &effective_config,
            )
    });
    if !has_project_rules {
        let mut diagnostics = lint_file(&resolved_target, virtual_content, &effective_config);
        rewrite_diagnostic_paths(&mut diagnostics, display_path);
        return Ok(diagnostics);
    }
    let overlay = OverlayFileSource::new(
        DiskFileSource,
        HashMap::from([(resolved_target.clone(), virtual_content.to_owned())]),
    );
    let index =
        ProjectIndex::discover_with_config(&resolved_target, &overlay, &effective_config.project)?;
    let context = ProjectContext::new(&index);
    let mut diagnostics = lint_file_with_index(
        &resolved_target,
        virtual_content,
        &effective_config,
        Some(&index),
        Some(&context),
    );
    if let Some(error) = index.architecture_error() {
        return Err(error.clone());
    }
    rewrite_diagnostic_paths(&mut diagnostics, display_path);
    Ok(diagnostics)
}

/// Analyzes an in-memory edit like [`lint_virtual_file`], evaluating only the code rules named in
/// `rules`, so a caller that needs findings of a few rules skips building project context for
/// the others.
///
/// Suppression audits judge directives against the rules that ran, so when `rules` names an
/// audit, every rule runs and the result matches [`lint_virtual_file`].
///
/// # Errors
///
/// Returns the [`ArchitectureError`] of an invalid project architecture declaration when an
/// evaluated rule needed it.
pub fn lint_virtual_file_for_rules(
    project_root: &Path,
    target_path: &Path,
    virtual_content: &str,
    config: &Config,
    rules: &[RuleName],
) -> Result<Vec<Diagnostic>, ArchitectureError> {
    if SUPPRESSION_AUDITS
        .iter()
        .any(|audit| rules.contains(&audit.name))
    {
        return lint_virtual_file(project_root, target_path, virtual_content, config);
    }
    let mut restricted_config = config.clone();
    restricted_config.disabled_rules.extend(
        CODE_RULES
            .iter()
            .map(|rule| rule.name())
            .chain(SUPPRESSION_AUDITS.iter().map(|audit| audit.name))
            .filter(|name| !rules.contains(name)),
    );
    lint_virtual_file(
        project_root,
        target_path,
        virtual_content,
        &restricted_config,
    )
}

/// Configuration options for the codebase linting pipeline.
#[derive(Debug, Clone, Default)]
pub struct LintOptions {
    /// File or directory paths to inspect.
    pub paths: Vec<PathBuf>,
    /// Run linter only on files/lines changed in VCS.
    pub diff: bool,
    /// Run linter comparing against a custom revision/commit (implies diff).
    pub diff_rev: Option<String>,
}

impl LintOptions {
    /// Creates a new `LintOptions` with default values.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
}

/// A target file that could not be read (for example, because it is not valid UTF-8).
#[derive(Debug)]
pub struct UnreadableFile {
    /// The path of the file.
    pub path: PathBuf,
    /// Why reading it failed.
    pub error: io::Error,
}

/// The outcome of [`run_code_lint`].
#[derive(Debug, Default)]
pub struct LintReport {
    /// Diagnostics from every file that could be read.
    pub diagnostics: Vec<Diagnostic>,
    /// Files that could not be read, sorted by path; the run still lints every other file.
    pub unreadable_files: Vec<UnreadableFile>,
}

/// Executes codebase linting over the specified targets using parallel analysis.
///
/// # Errors
///
/// Returns an error if:
/// - A specified input path does not exist on disk.
/// - VCS diff detection fails in `--diff` mode.
/// - Architectural declarations conflict or fail validation when `Topic::ARCHITECTURE` rules are active.
///
/// A source file that cannot be read is not an error: it is listed in
/// [`LintReport::unreadable_files`].
pub fn run_code_lint(options: &LintOptions, config: &Config) -> anyhow::Result<LintReport> {
    let targets = collect_targets(options)?;
    let has_project_rules = CODE_RULES.iter().any(|rule| {
        rule.requires_project_context() && !config.disabled_rules.contains(&rule.name())
    });
    let disk = DiskFileSource;
    let mut project_indices: Vec<ProjectIndex<'_>> = Vec::new();
    let mut target_project_idx: Vec<Option<usize>> = Vec::with_capacity(targets.len());
    if has_project_rules {
        let configured_roots = config.project.configured_source_roots();
        let mut directory_to_project_index: HashMap<PathBuf, usize> = HashMap::new();
        for target in &targets {
            let parent_dir = target
                .path
                .parent()
                .filter(|parent| !parent.as_os_str().is_empty())
                .unwrap_or_else(|| Path::new("."))
                .to_path_buf();
            let index_pos = if let Some(&cached_pos) = directory_to_project_index.get(&parent_dir) {
                cached_pos
            } else {
                let base_layout = ProjectLayout::discover(&target.path, &disk, &configured_roots);
                let resolved_pos = if let Some(existing_pos) = project_indices
                    .iter()
                    .position(|index| index.layout().project_root == base_layout.project_root)
                {
                    project_indices[existing_pos].merge_discovered_layout(&base_layout);
                    existing_pos
                } else {
                    let new_pos = project_indices.len();
                    project_indices.push(ProjectIndex::from_layout_and_config(
                        base_layout,
                        &disk,
                        &config.project,
                    )?);
                    new_pos
                };
                directory_to_project_index.insert(parent_dir, resolved_pos);
                resolved_pos
            };
            target_project_idx.push(Some(index_pos));
        }
    } else {
        target_project_idx.resize(targets.len(), None);
    }
    let project_contexts: Vec<ProjectContext<'_>> =
        project_indices.iter().map(ProjectContext::new).collect();

    let results: Vec<Result<Vec<Diagnostic>, UnreadableFile>> = targets
        .into_par_iter()
        .zip(target_project_idx)
        .map(|(target, proj_idx)| {
            lint_single_file(
                &target.path,
                config,
                proj_idx.and_then(|idx| project_indices.get(idx)),
                proj_idx.and_then(|idx| project_contexts.get(idx)),
                target.changed_lines.as_ref(),
            )
        })
        .collect();

    for index in &project_indices {
        if let Some(error) = index.architecture_error() {
            anyhow::bail!("{error}");
        }
    }

    let mut report = LintReport::default();
    for result in results {
        match result {
            Ok(diagnostics) => report.diagnostics.extend(diagnostics),
            Err(unreadable) => report.unreadable_files.push(unreadable),
        }
    }
    report
        .unreadable_files
        .sort_by(|left, right| left.path.cmp(&right.path));
    Ok(report)
}

/// A target file scheduled for static analysis.
#[derive(Debug)]
struct LintTarget {
    path: PathBuf,
    changed_lines: Option<HashSet<usize>>,
}

fn collect_targets(options: &LintOptions) -> anyhow::Result<Vec<LintTarget>> {
    let enable_diff = options.diff || options.diff_rev.is_some();
    let effective_paths = if options.paths.is_empty() {
        vec![PathBuf::from(".")]
    } else {
        options.paths.clone()
    };

    if enable_diff {
        for path in &effective_paths {
            if !path.exists() {
                anyhow::bail!("Path does not exist: {}", path.display());
            }
        }

        let (vcs_type, resolved_rev, changes) =
            crate::diff::detect_vcs_diff(options.diff_rev.as_deref())?;

        eprintln!("Info: Comparing against {vcs_type:?} revision '{resolved_rev}'.");

        let target_paths: Vec<PathBuf> = effective_paths
            .iter()
            .map(|path| path.canonicalize().unwrap_or_else(|_| path.clone()))
            .collect();
        let working_dir = std::env::current_dir().ok();

        let targets = changes
            .into_iter()
            .filter(|(file_path, _)| {
                let canonical_file = file_path
                    .canonicalize()
                    .unwrap_or_else(|_| file_path.clone());
                target_paths.iter().any(|target| {
                    if target.is_file() {
                        target == &canonical_file
                    } else {
                        canonical_file.starts_with(target)
                    }
                }) && Language::from_path(file_path).is_some()
                    && file_path.is_file()
            })
            .map(|(file_path, changed_lines)| {
                let relative_path = working_dir
                    .as_deref()
                    .and_then(|dir| file_path.strip_prefix(dir).ok())
                    .map(Path::to_path_buf);
                LintTarget {
                    path: relative_path.unwrap_or(file_path),
                    changed_lines: Some(changed_lines),
                }
            })
            .collect();
        Ok(targets)
    } else {
        let working_dir = std::env::current_dir().ok();
        let mut seen_paths = HashSet::new();
        let mut targets = Vec::new();
        for path in &effective_paths {
            if path.is_file() {
                if Language::from_path(path).is_some()
                    && seen_paths.insert(resolve_against_cwd(path, working_dir.as_deref()))
                {
                    targets.push(LintTarget {
                        path: path.clone(),
                        changed_lines: None,
                    });
                }
            } else if path.is_dir() {
                for candidate in collect_directory_candidates(path) {
                    if seen_paths
                        .insert(resolve_against_cwd(&candidate.path, working_dir.as_deref()))
                    {
                        targets.push(candidate);
                    }
                }
            } else {
                anyhow::bail!("Path does not exist: {}", path.display());
            }
        }
        Ok(targets)
    }
}

fn collect_directory_candidates(dir: &Path) -> impl Iterator<Item = LintTarget> {
    use crate::code_lint::project::FileSource as _;
    DiskFileSource
        .walk_files(dir)
        .unwrap_or_default()
        .into_iter()
        .filter(|path| Language::from_path(path).is_some())
        .map(|path| LintTarget {
            path,
            changed_lines: None,
        })
}

fn lint_single_file(
    path: &Path,
    config: &Config,
    seed_index: Option<&ProjectIndex<'_>>,
    project: Option<&ProjectContext<'_>>,
    changed_lines: Option<&HashSet<usize>>,
) -> Result<Vec<Diagnostic>, UnreadableFile> {
    if !path.is_file() || Language::from_path(path).is_none() {
        return Ok(Vec::new());
    }

    let content = fs::read_to_string(path).map_err(|error| UnreadableFile {
        path: path.to_path_buf(),
        error,
    })?;

    let diagnostics = lint_file_with_index(path, &content, config, seed_index, project);

    if let Some(changed) = changed_lines {
        let filtered = diagnostics
            .into_iter()
            .filter(|diagnostic| changed.contains(&diagnostic.location.line))
            .collect();
        Ok(filtered)
    } else {
        Ok(diagnostics)
    }
}

fn rewrite_diagnostic_paths(diagnostics: &mut [Diagnostic], display_path: &Path) {
    for diagnostic in diagnostics {
        diagnostic.location.context =
            crate::diagnostic::LocationContext::File(display_path.to_path_buf());
    }
}

fn lint_file_with_index(
    path: &Path,
    content: &str,
    config: &Config,
    seed_index: Option<&ProjectIndex<'_>>,
    project: Option<&ProjectContext<'_>>,
) -> Vec<Diagnostic> {
    let Some(lang) = Language::from_path(path) else {
        return Vec::new();
    };

    let is_test = config.is_test_path(path);
    if should_skip_ast_parse(path, lang, content, is_test, project.is_some(), config) {
        return Vec::new();
    }
    let file = ParsedFile::new(content, lang);
    if let Some(index) = seed_index {
        index.seed_from_parsed(path, &file);
    }
    let mut tracker = SuppressionTracker::from_file(&file, content);

    let inline_test_ranges = if !is_test && lang == Language::Rust {
        ast::rust::collect_inline_test_ranges(&file)
    } else {
        &[][..]
    };
    let has_inline_tests = !inline_test_ranges.is_empty();
    let mut raw_diagnostics = Vec::new();
    let mut evaluated_rules = HashSet::new();

    for &rule in CODE_RULES {
        if !is_rule_applicable(rule, path, lang, is_test, has_inline_tests, config) {
            continue;
        }
        let overrides = config.rule_overrides.get(&rule.name());
        if let Some(rule_diagnostics) = rule.check_file_in_project(path, &file, project, overrides)
        {
            evaluated_rules.insert(rule.name().0);
            raw_diagnostics.extend(filter_diagnostics_by_target(
                rule_diagnostics,
                rule.target(),
                is_test,
                inline_test_ranges,
            ));
        }
    }

    let mut diagnostics = tracker.filter_diagnostics(raw_diagnostics);
    diagnostics.extend(tracker.audit(path, config, &SUPPRESSIBLE_RULES, &evaluated_rules));
    diagnostics
}

/// Determines whether AST parsing can be skipped entirely for a file.
///
/// Skips Tree-sitter parsing when neither standard code rules nor active suppression audit
/// directives can produce findings for the file given its language, test-path status, and config.
/// Before parsing, any Rust file may hold inline tests; Omni has no inline Python tests.
#[must_use]
fn should_skip_ast_parse(
    path: &Path,
    lang: Language,
    content: &str,
    is_test: bool,
    has_project: bool,
    config: &Config,
) -> bool {
    let may_have_inline_tests = lang == Language::Rust;
    let has_code_rules = CODE_RULES.iter().any(|&rule| {
        (has_project || !rule.requires_project_context())
            && is_rule_applicable(rule, path, lang, is_test, may_have_inline_tests, config)
    });

    !has_code_rules && !has_active_suppression_audit(path, lang, content, config)
}

/// Returns true if `rule` runs on `path`: it is enabled there, analyzes `lang`, and its
/// [`RuleTarget`] matches.
///
/// `has_inline_tests` says whether a non-test file holds inline tests (Rust `#[cfg(test)]`),
/// which `TestsOnly` rules check.
fn is_rule_applicable(
    rule: &dyn AnyCodeRule,
    path: &Path,
    lang: Language,
    is_test: bool,
    has_inline_tests: bool,
    config: &Config,
) -> bool {
    config.is_rule_enabled_for_path(rule.name(), path)
        && rule.supports_language(lang)
        && match rule.target() {
            RuleTarget::SourceOnly => !is_test,
            RuleTarget::TestsOnly => is_test || has_inline_tests,
            RuleTarget::All => true,
        }
}

/// Returns true if any active suppression hygiene rule is enabled and applicable to `path`,
/// and the file content may contain a suppression directive
/// (see [`may_contain_suppression_directive`]).
#[must_use]
fn has_active_suppression_audit(
    path: &Path,
    lang: Language,
    content: &str,
    config: &Config,
) -> bool {
    if !may_contain_suppression_directive(content, lang) {
        return false;
    }
    SUPPRESSION_AUDITS.iter().any(|audit| {
        config.is_rule_enabled_for_path(audit.name, path) && audit.languages.contains(&lang)
    })
}

/// Filters rule diagnostics according to `RuleTarget` and inline `#[cfg(test)]` / `#[test]` byte ranges.
fn filter_diagnostics_by_target(
    rule_diagnostics: Vec<Diagnostic>,
    target: RuleTarget,
    is_test: bool,
    inline_test_ranges: &[std::ops::Range<usize>],
) -> Vec<Diagnostic> {
    if is_test || inline_test_ranges.is_empty() {
        return rule_diagnostics;
    }
    match target {
        RuleTarget::TestsOnly => rule_diagnostics
            .into_iter()
            .filter(|diagnostic| {
                let pos = diagnostic.location.span.start;
                inline_test_ranges.iter().any(|range| range.contains(&pos))
            })
            .collect(),
        RuleTarget::SourceOnly => rule_diagnostics
            .into_iter()
            .filter(|diagnostic| {
                let pos = diagnostic.location.span.start;
                !inline_test_ranges.iter().any(|range| range.contains(&pos))
            })
            .collect(),
        RuleTarget::All => rule_diagnostics,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::code_lint::rules;
    use crate::diagnostic::RuleName;
    use crate::rule_declaration::RuleOverrides;
    use rstest::rstest;

    fn code_rule_names() -> impl Iterator<Item = RuleName> {
        CODE_RULES.iter().map(|rule| rule.name())
    }

    fn audit_names() -> impl Iterator<Item = RuleName> {
        SUPPRESSION_AUDITS.iter().map(|audit| audit.name)
    }

    fn code_rule_named(name: &str) -> &'static dyn AnyCodeRule {
        CODE_RULES
            .iter()
            .copied()
            .find(|rule| rule.name().0 == name)
            .expect("registered code rule")
    }

    fn config_disabling(rules: impl Iterator<Item = RuleName>) -> Config {
        Config {
            disabled_rules: rules.collect(),
            ..Default::default()
        }
    }

    /// Every suppression audit, and only the `enabled` code rules.
    fn config_enabling(enabled: &[&str]) -> Config {
        config_disabling(code_rule_names().filter(|name| !enabled.contains(&name.0)))
    }

    #[rstest]
    #[case::python_rule_on_python_file(
        "error-log-in-except",
        "service.py",
        Language::Python,
        (false, false),
        true
    )]
    #[case::python_rule_on_rust_file(
        "error-log-in-except",
        "service.rs",
        Language::Rust,
        (false, false),
        false
    )]
    #[case::tests_only_on_test_file(
        "sleep-in-tests",
        "test_service.py",
        Language::Python,
        (true, false),
        true
    )]
    #[case::tests_only_on_source_file(
        "sleep-in-tests",
        "service.py",
        Language::Python,
        (false, false),
        false
    )]
    #[case::tests_only_on_source_file_with_inline_tests(
        "sleep-in-tests",
        "service.rs",
        Language::Rust,
        (false, true),
        true
    )]
    #[case::source_only_on_source_file(
        "environment-variable-in-function",
        "service.rs",
        Language::Rust,
        (false, false),
        true
    )]
    #[case::source_only_on_test_file(
        "environment-variable-in-function",
        "tests/test_service.rs",
        Language::Rust,
        (true, false),
        false
    )]
    fn test_is_rule_applicable(
        #[case] rule_name: &str,
        #[case] path: &str,
        #[case] lang: Language,
        #[case] (is_test, has_inline_tests): (bool, bool),
        #[case] expected: bool,
    ) {
        let config = Config::default();
        assert_eq!(
            is_rule_applicable(
                code_rule_named(rule_name),
                Path::new(path),
                lang,
                is_test,
                has_inline_tests,
                &config
            ),
            expected
        );
    }

    #[rstest]
    #[case::with_directive(
        "# omni:ignore[error-log-in-except] -- reason\nprint('hi')",
        Config::default(),
        true
    )]
    #[case::without_directive("print('hello world')", Config::default(), false)]
    #[case::with_directive_but_suppression_disabled(
        "# omni:ignore[error-log-in-except] -- reason\nprint('hi')",
        config_disabling(audit_names()),
        false
    )]
    fn test_has_active_suppression_audit(
        #[case] content: &str,
        #[case] config: Config,
        #[case] expected: bool,
    ) {
        assert_eq!(
            has_active_suppression_audit(Path::new("main.py"), Language::Python, content, &config),
            expected
        );
    }

    #[test]
    fn test_should_skip_ast_parse() {
        let config = Config::default();
        let no_rules_config = config_disabling(code_rule_names().chain(audit_names()));
        let suppression_only_config = config_disabling(code_rule_names());
        let py_path = Path::new("script.py");
        let code_with_comment = "# omni:ignore -- missing reason";

        // Normal file with default config: standard code rules are enabled, do NOT skip
        assert!(!should_skip_ast_parse(
            py_path,
            Language::Python,
            "x = 1",
            false,
            false,
            &config
        ));

        // Config disabling every rule: should skip AST parse
        assert!(should_skip_ast_parse(
            py_path,
            Language::Python,
            "x = 1",
            false,
            false,
            &no_rules_config
        ));

        // When all general code rules are ignored, but suppression directives are present:
        // do NOT skip so suppression hygiene can be audited
        assert!(!should_skip_ast_parse(
            py_path,
            Language::Python,
            code_with_comment,
            false,
            false,
            &suppression_only_config
        ));

        // But if that same file has no suppression comments, skip AST parsing
        assert!(should_skip_ast_parse(
            py_path,
            Language::Python,
            "x = 1",
            false,
            false,
            &suppression_only_config
        ));
    }

    #[test]
    fn test_framework_enforcement_mode_require_explanation() {
        let source_documented = indoc::indoc! {r"
            # Valid explanation for type cast
            x = cast(int, y)
        "};
        let source_uncommented = "x = cast(int, y)";

        let declaration = rules::type_cast::RULE.declaration;
        let table: toml::Value =
            toml::from_str(r#"enforcement-mode = "require-explanation""#).expect("valid TOML");
        let overrides = RuleOverrides::parse(
            declaration.name.0,
            &declaration.options.declared(),
            declaration.languages,
            &table,
        )
        .expect("valid options");
        let req_doc_config = Config {
            rule_overrides: HashMap::from([(declaration.name, overrides)]),
            ..config_enabling(&["type-cast"])
        };

        let diagnostics_req_doc =
            lint_file(Path::new("main.py"), source_documented, &req_doc_config);
        let diagnostics_req_uncommented =
            lint_file(Path::new("main.py"), source_uncommented, &req_doc_config);
        assert_eq!(diagnostics_req_doc, vec![]);
        assert_eq!(diagnostics_req_uncommented.len(), 1);
    }

    #[test]
    fn test_rule_target_tests_only_filtering() {
        let source_prod = "import time\ndef run(): time.sleep(5)\n";
        let config = config_enabling(&["sleep-in-tests"]);

        let prod_diagnostics = lint_file(Path::new("src/daemon.py"), source_prod, &config);
        let test_diagnostics = lint_file(Path::new("tests/test_daemon.py"), source_prod, &config);
        assert_eq!(prod_diagnostics, vec![]);
        assert_eq!(test_diagnostics.len(), 1);
    }

    #[test]
    fn test_rule_target_tests_only_rust_conditional_test() {
        let source_rust = indoc::indoc! {r"
            pub fn run_worker() {
                std::thread::sleep(std::time::Duration::from_secs(1));
            }
            #[cfg(test)]
            mod tests {
                #[test]
                fn test_worker() {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
            }
        "};
        let config = config_enabling(&["sleep-in-tests"]);
        let diagnostics = lint_file(Path::new("src/worker.rs"), source_rust, &config);
        assert_eq!(diagnostics.len(), 1);
        assert_eq!(diagnostics[0].location.line, 8);
    }

    #[test]
    fn test_rule_target_source_only_filtering() {
        let source_py = indoc::indoc! {r#"
            import os
            def read_key():
                return os.getenv("API_KEY")
        "#};
        let config = config_enabling(&["environment-variable-in-function"]);

        let src_diagnostics = lint_file(Path::new("src/service.py"), source_py, &config);
        let test_diagnostics = lint_file(Path::new("tests/test_service.py"), source_py, &config);
        assert_eq!(src_diagnostics.len(), 1);
        assert_eq!(test_diagnostics, vec![]);
    }

    #[test]
    fn test_valid_inline_suppression_silences_violation() {
        let content = "a = 1  # omni:ignore [single-letter-name] -- math variable";
        let config = config_enabling(&["single-letter-name"]);
        let diags = lint_file(Path::new("math.py"), content, &config);
        assert!(diags.is_empty(), "Expected 0 diagnostics, got: {diags:?}");
    }

    #[rstest]
    #[case::direct("# omni:ignore [single-letter-name] -- math variable\na = 1")]
    #[case::across_decorator(
        indoc::indoc! {r"
            # omni:ignore [single-letter-name] -- math function
            @decorator
            def func(a): pass"}
    )]
    #[case::multiline_signature_parameter(
        indoc::indoc! {r"
            # omni:ignore [type-suffixed-name] -- public API signature
            def transform(
                bad_list: list[int],
            ) -> None:
                pass"}
    )]
    #[case::multiline_signature_return_on_require_explanation_rule(
        indoc::indoc! {r"
            from collections.abc import MutableSequence
            # omni:ignore [mutable-collection-return] -- callers mutate returned list in place
            def transform(
                items: tuple[int, ...],
            ) -> MutableSequence[int]:
                return list(items)"}
    )]
    #[case::preceding_omni_ignore_on_require_explanation_attribute(
        indoc::indoc! {r"
            from collections.abc import MutableSequence
            class Registry:
                # omni:ignore [mutable-collection-attribute] -- public plugin registry mutated in place
                plugins: MutableSequence[str] = []"}
    )]
    #[case::inline_omni_ignore_on_require_explanation_attribute(
        indoc::indoc! {r"
            from collections.abc import MutableSequence
            class Registry:
                plugins: MutableSequence[str] = []  # omni:ignore [mutable-collection-attribute] -- public plugin registry mutated in place"}
    )]
    #[case::preceding_omni_ignore_on_suppressed_exception(
        indoc::indoc! {r"
            from contextlib import suppress
            # omni:ignore [suppressed-exception] -- lock file may be removed concurrently
            with suppress(FileNotFoundError):
                pass"}
    )]
    // TODO: Why are we testing these rules here? Is it any ricr?
    fn test_valid_preceding_line_suppression_silences_violation(#[case] content: &str) {
        let config = config_enabling(&[
            "single-letter-name",
            "type-suffixed-name",
            "mutable-collection-return",
            "mutable-collection-attribute",
            "suppressed-exception",
        ]);
        let diags = lint_file(Path::new("math.py"), content, &config);
        assert!(diags.is_empty(), "Expected 0 diagnostics, got: {diags:?}");
    }

    #[test]
    fn test_omni_ignore_for_other_rule_does_not_excuse_require_explanation_rule() {
        let content = indoc::indoc! {r"
            from collections.abc import MutableSequence
            class Registry:
                # omni:ignore [single-letter-name] -- short coordinate name in registry
                a: MutableSequence[str] = []
        "};
        let config = config_enabling(&["single-letter-name", "mutable-collection-attribute"]);
        let diags = lint_file(Path::new("registry.py"), content, &config);

        assert_eq!(diags.len(), 1, "Expected 1 diagnostic, got: {diags:?}");
        assert_eq!(diags[0].rule_name.0, "mutable-collection-attribute");
    }

    #[test]
    fn test_multiline_header_suppression_does_not_leak_to_body_or_sibling_parameters() {
        let content = indoc::indoc! {r"
            # omni:ignore [type-suffixed-name] -- public API signature
            def first_fn(
                bad_list: list[int],
            ) -> None:
                body_list = [1]

            def second_fn(
                # omni:ignore [type-suffixed-name] -- first parameter only
                allowed_list: list[int],
                unexcused_list: list[int],
            ) -> None:
                pass
        "};
        let config = config_enabling(&["type-suffixed-name"]);
        let diagnostics = lint_file(Path::new("service.py"), content, &config);
        let lines: Vec<usize> = diagnostics
            .iter()
            .map(|diagnostic| diagnostic.location.line)
            .collect();

        assert_eq!(
            lines,
            vec![5, 10],
            "Unexpected diagnostics: {diagnostics:?}"
        );
    }

    #[test]
    fn test_rust_struct_header_suppression_does_not_leak_to_fields() {
        let content = indoc::indoc! {r"
            // omni:ignore [abbreviated-name] -- public wire struct name
            pub struct
            MyRes<
                T,
            > {
                pub ctx: Vec<T>,
            }
        "};
        let config = config_enabling(&["abbreviated-name"]);
        let diagnostics = lint_file(Path::new("packet.rs"), content, &config);
        let lines: Vec<usize> = diagnostics
            .iter()
            .map(|diagnostic| diagnostic.location.line)
            .collect();

        assert_eq!(lines, vec![6], "Unexpected diagnostics: {diagnostics:?}");
    }

    #[test]
    fn test_unused_suppression_flagged() {
        let content = "clean_name = 1  # omni:ignore [single-letter-name] -- math variable";
        let config = config_enabling(&["single-letter-name"]);
        let diags = lint_file(Path::new("clean.py"), content, &config);
        assert_eq!(diags.len(), 1);
        assert_eq!(diags[0].rule_name.0, "unused-suppression");
    }

    #[test]
    fn test_missing_reason_flagged() {
        let content = "a = 1  # omni:ignore [single-letter-name]";
        let config = Config::default();
        let diags = lint_file(Path::new("math.py"), content, &config);
        assert!(
            diags
                .iter()
                .any(|diag| diag.rule_name.0 == "missing-suppression-reason")
        );
    }

    #[test]
    fn test_empty_reason_flagged() {
        let content = "a = 1  # omni:ignore [single-letter-name] --    ";
        let config = Config::default();
        let diags = lint_file(Path::new("math.py"), content, &config);
        assert!(
            diags
                .iter()
                .any(|diag| diag.rule_name.0 == "missing-suppression-reason")
        );
    }

    #[test]
    fn test_unknown_rule_flagged() {
        let content = "a = 1  # omni:ignore [non-existent-rule] -- reason";
        let config = Config::default();
        let diags = lint_file(Path::new("math.py"), content, &config);
        assert!(
            diags
                .iter()
                .any(|diag| diag.rule_name.0 == "unknown-suppression-rule")
        );
    }

    #[test]
    fn test_blanket_suppression_flagged() {
        let content = "a = 1  # omni:ignore -- missing rule names";
        let config = Config::default();
        let diags = lint_file(Path::new("math.py"), content, &config);
        assert!(
            diags
                .iter()
                .any(|diag| diag.rule_name.0 == "blanket-suppression")
        );
    }

    #[test]
    fn test_file_level_suppression_targets_specific_rule() {
        let content = indoc::indoc! {r"
            # omni:disable-file [nested-function] -- legacy nested functions
            def outer():
                def inner():
                    a = 1
        "};
        let config = config_enabling(&["nested-function", "single-letter-name"]);
        let diags = lint_file(Path::new("src/module.py"), content, &config);

        // nested-function should be suppressed, but single-letter-name should be reported!
        assert_eq!(diags.len(), 1);
        assert_eq!(diags[0].rule_name.0, "single-letter-name");
    }

    #[test]
    fn test_file_level_unused_suppression_flagged() {
        let content = indoc::indoc! {r"
            # omni:disable-file [error-log-in-except] -- unused file disable
            def clean():
                pass
        "};
        let config = config_enabling(&["error-log-in-except"]);
        let diags = lint_file(Path::new("src/module.py"), content, &config);

        assert_eq!(diags.len(), 1);
        assert_eq!(diags[0].rule_name.0, "unused-suppression");
    }

    #[test]
    fn test_suppressing_supp_in_config() {
        let content =
            "clean_name = 1  # omni:ignore [single-letter-name] -- intentional dormant suppression";
        let mut config = config_enabling(&["single-letter-name"]);
        config.disabled_rules.insert(RuleName("unused-suppression"));
        let diags = lint_file(Path::new("src/template.py"), content, &config);

        assert!(diags.is_empty(), "Expected 0 diagnostics, got: {diags:?}");
    }

    #[test]
    fn test_string_literal_does_not_trigger_suppression() {
        let content = r##"sample_text = "# omni:ignore [single-letter-name] -- not a comment""##;
        let config = config_enabling(&["single-letter-name"]);
        let diags = lint_file(Path::new("src/test_case.py"), content, &config);

        // Does not trigger unused-suppression since it's a string literal, not a comment
        assert!(diags.is_empty(), "Expected 0 diagnostics, got: {diags:?}");
    }

    #[test]
    fn test_comment_prefix_word_boundary() {
        // Comments containing 'omni:ignored' should not be treated as omni:ignore directives
        let content = "a = 1  # omni:ignored by other tool";
        let config = config_enabling(&["single-letter-name"]);
        let diags = lint_file(Path::new("src/test.py"), content, &config);

        // Should flag single-letter-name violation, and NOT flag blanket-suppression
        assert_eq!(diags.len(), 1);
        assert_eq!(diags[0].rule_name.0, "single-letter-name");
    }

    #[rstest]
    #[case::command_rule("a = 1  # omni:ignore [edit-of-described-commit] -- invalid code rule")]
    #[case::suppression_audit("a = 1  # omni:ignore [unused-suppression] -- unsuppressible audit")]
    fn test_unsuppressible_rule_in_code_flagged_as_unknown(#[case] content: &str) {
        let config = Config::default();
        let diags = lint_file(Path::new("src/test.py"), content, &config);

        assert!(
            diags
                .iter()
                .any(|diag| diag.rule_name.0 == "unknown-suppression-rule"),
            "Expected unknown-suppression-rule for non-suppressible rule in code directive, got: {diags:?}"
        );
    }

    #[rstest]
    #[case::disabled_in_config(
        "src/clean.py",
        "clean_name = 1  # omni:ignore [single-letter-name] -- disabled in config",
        config_enabling(&[])
    )]
    #[case::wrong_language(
        "src/clean.rs",
        "pub fn run() {} // omni:ignore [error-log-in-except] -- python-only rule",
        Config::default()
    )]
    #[case::non_matching_target(
        "tests/test_clean.py",
        "def test_ok(): assert True  # omni:ignore [nested-function] -- source-only rule",
        Config::default()
    )]
    #[case::project_rule_without_project_context(
        "src/service.py",
        "class MemoryStore: pass  # omni:ignore [uninherited-protocol] -- cross-file rule skipped in isolated buffer",
        config_enabling(&["uninherited-protocol"])
    )]
    fn test_unused_suppression_skips_unevaluated_rules(
        #[case] path: &str,
        #[case] content: &str,
        #[case] config: Config,
    ) {
        let diags = lint_file(Path::new(path), content, &config);
        assert!(
            diags.is_empty(),
            "Expected unevaluated rule suppression not to be flagged as unused, got: {diags:?}"
        );
    }

    fn write_protocol_project(root: &Path) -> PathBuf {
        let pkg = root.join("pkg");
        fs::create_dir_all(&pkg).expect("create pkg");
        fs::write(root.join("pyproject.toml"), "[project]\nname = 'demo'\n")
            .expect("write pyproject");
        fs::write(
            pkg.join("interfaces.py"),
            indoc::indoc! {r"
                from typing import Protocol

                class Store(Protocol):
                    def load(self, key: str) -> str: ...
                    def save(self, key: str, value: str) -> None: ...
            "},
        )
        .expect("write interfaces");
        let service_path = pkg.join("service.py");
        fs::write(
            &service_path,
            indoc::indoc! {r"
                from .interfaces import Store

                class MemoryStore:
                    def load(self, key: str) -> str:
                        return key
                    def save(self, key: str, value: str) -> None:
                        pass
            "},
        )
        .expect("write service");
        service_path
    }

    #[test]
    fn test_run_code_lint_evaluates_project_rule_on_disk() {
        let temp = tempfile::tempdir().expect("tempdir");
        let service_path = write_protocol_project(temp.path());
        let config = config_enabling(&["uninherited-protocol"]);
        let report = run_code_lint(
            &LintOptions {
                paths: vec![service_path],
                ..LintOptions::default()
            },
            &config,
        )
        .expect("run_code_lint");

        assert_eq!(report.diagnostics.len(), 1);
        assert_eq!(report.diagnostics[0].rule_name.0, "uninherited-protocol");
        assert_eq!(report.diagnostics[0].location.line, 3);
    }

    #[test]
    fn test_lint_virtual_file_evaluates_project_rule_over_disk_project() {
        let temp = tempfile::tempdir().expect("tempdir");
        let service_path = write_protocol_project(temp.path());
        fs::write(&service_path, "# disk version is empty\n").expect("overwrite service");
        let config = config_enabling(&["uninherited-protocol"]);
        let virtual_content = indoc::indoc! {r"
            from .interfaces import Store

            class MemoryStore:
                def load(self, key: str) -> str:
                    return key
                def save(self, key: str, value: str) -> None:
                    pass
        "};

        let diagnostics = lint_virtual_file(temp.path(), &service_path, virtual_content, &config)
            .expect("project without architecture declarations lints");

        assert_eq!(diagnostics.len(), 1);
        assert_eq!(diagnostics[0].rule_name.0, "uninherited-protocol");
        assert_eq!(diagnostics[0].location.line, 3);
    }

    #[rstest]
    #[case::changed_class_line(3, 1)]
    #[case::unchanged_body_line(5, 0)]
    fn test_lint_single_file_filters_project_rule_by_changed_lines(
        #[case] changed_line: usize,
        #[case] expected_count: usize,
    ) {
        let temp = tempfile::tempdir().expect("tempdir");
        let service_path = write_protocol_project(temp.path());
        let config = config_enabling(&["uninherited-protocol"]);
        let disk = DiskFileSource;
        let layout = ProjectLayout::discover(&service_path, &disk, &[]);
        let index = ProjectIndex::new(layout, &disk);
        let context = ProjectContext::new(&index);

        let diagnostics = lint_single_file(
            &service_path,
            &config,
            Some(&index),
            Some(&context),
            Some(&HashSet::from([changed_line])),
        )
        .expect("lint single file");

        assert_eq!(diagnostics.len(), expected_count);
    }

    #[test]
    fn test_run_code_lint_supports_multiple_project_roots_and_later_class_shadowing() {
        let temp = tempfile::tempdir().expect("tempdir");
        let proj_a = temp.path().join("proj_a");
        let proj_b = temp.path().join("proj_b");
        let _ = write_protocol_project(&proj_a);
        let service_b = write_protocol_project(&proj_b);
        fs::write(
            &service_b,
            indoc::indoc! {r"
                from .interfaces import Store

                class MemoryStore:
                    def load(self, key: str) -> str:
                        return key
                    def save(self, key: str, value: str) -> None:
                        pass

                class Store:
                    pass
            "},
        )
        .expect("write service_b with later Store class");

        let config = config_enabling(&["uninherited-protocol"]);
        let report = run_code_lint(
            &LintOptions {
                paths: vec![proj_a, proj_b],
                ..LintOptions::default()
            },
            &config,
        )
        .expect("run_code_lint across two projects");

        assert_eq!(report.diagnostics.len(), 2);
    }

    #[test]
    fn test_run_code_lint_surfaces_conflicting_architecture_declarations_error() {
        let temp = tempfile::tempdir().expect("tempdir");
        let src = temp.path().join("src");
        fs::create_dir_all(&src).expect("create src");
        fs::write(
            temp.path().join("Cargo.toml"),
            indoc::indoc! {r#"
                [package]
                name = "demo"
                version = "0.1.0"
            "#},
        )
        .expect("write Cargo.toml");
        fs::write(
            temp.path().join(".omnicoach.toml"),
            indoc::indoc! {r#"
                [[architecture.components]]
                name = "Core"
                roots = ["core"]
            "#},
        )
        .expect("write .omnicoach.toml");
        fs::write(src.join("lib.rs"), "mod architecture;\n").expect("write lib.rs");
        let architecture_file = src.join("architecture.rs");
        fs::write(
            &architecture_file,
            indoc::indoc! {r"
                define_architecture! {
                    Core => [],
                }
            "},
        )
        .expect("write architecture.rs");

        let config = config_enabling(&["undeclared-component-dependency"]);
        let error = run_code_lint(
            &LintOptions {
                paths: vec![architecture_file],
                ..LintOptions::default()
            },
            &config,
        )
        .expect_err("conflicting TOML and macro architecture declarations must error");
        assert!(
            error
                .to_string()
                .contains("conflicting architecture declarations"),
            "unexpected error message: {error}"
        );
    }
    #[test]
    fn test_run_code_lint_isolates_nested_subproject_root_and_loads_nested_toml() {
        let temp = tempfile::tempdir().expect("tempdir");
        let outer = temp.path();
        fs::write(outer.join(".omnicoach.toml"), "").expect("write outer marker");
        let outer_pkg = outer.join("pkg");
        fs::create_dir_all(&outer_pkg).expect("mkdir outer pkg");
        fs::write(outer_pkg.join("__init__.py"), "").expect("write outer init");
        fs::write(
            outer_pkg.join("interfaces.py"),
            indoc::indoc! {r"
                from typing import Protocol

                class OuterStore(Protocol):
                    def fetch_outer(self, key: str) -> str: ...
                    def save_outer(self, key: str, value: str) -> None: ...
            "},
        )
        .expect("write outer interfaces");
        fs::write(
            outer_pkg.join("service.py"),
            indoc::indoc! {r"
                from pkg.interfaces import OuterStore

                class OuterImpl:
                    def fetch_outer(self, key: str) -> str:
                        return key
                    def save_outer(self, key: str, value: str) -> None:
                        return None
            "},
        )
        .expect("write outer service");

        let nested = outer.join("services").join("nested");
        let nested_pkg = nested.join("custom_src").join("pkg");
        fs::create_dir_all(&nested_pkg).expect("create nested pkg");
        fs::write(
            nested.join(".omnicoach.toml"),
            "[context]\nsource-roots = [\"custom_src\"]\n",
        )
        .expect("write nested marker");
        fs::write(nested_pkg.join("__init__.py"), "").expect("write nested init");
        fs::write(
            nested_pkg.join("interfaces.py"),
            indoc::indoc! {r"
                from typing import Protocol

                class NestedStore(Protocol):
                    def load_nested(self, key: str) -> str: ...
                    def write_nested(self, key: str, value: str) -> None: ...
            "},
        )
        .expect("write nested interfaces");
        fs::write(
            nested_pkg.join("service.py"),
            indoc::indoc! {r"
                from pkg.interfaces import NestedStore, OuterStore

                class NestedImpl:
                    def load_nested(self, key: str) -> str:
                        return key
                    def write_nested(self, key: str, value: str) -> None:
                        return None

                class ShouldNotMatchOuter:
                    def fetch_outer(self, key: str) -> str:
                        return key
                    def save_outer(self, key: str, value: str) -> None:
                        return None
            "},
        )
        .expect("write nested service");

        let mut config = config_enabling(&["uninherited-protocol"]);
        config.project.root_dir = Some(outer.to_path_buf());
        let report = run_code_lint(
            &LintOptions {
                paths: vec![outer.to_path_buf()],
                ..LintOptions::default()
            },
            &config,
        )
        .expect("run_code_lint with nested subproject");
        let mut summaries: Vec<&str> = report
            .diagnostics
            .iter()
            .map(|diagnostic| diagnostic.message.summary.as_str())
            .collect();
        summaries.sort_unstable();

        assert_eq!(
            summaries,
            [
                "Class `NestedImpl` implements every method of `Protocol` `NestedStore` without inheriting from it.",
                "Class `OuterImpl` implements every method of `Protocol` `OuterStore` without inheriting from it.",
            ]
        );
    }

    #[test]
    fn test_lint_virtual_file_honors_per_file_ignores_for_absolute_target_path() {
        let temp = tempfile::tempdir().expect("tempdir");
        let service_path = write_protocol_project(temp.path());
        let virtual_content = fs::read_to_string(&service_path).expect("read service.py");
        let unignored_config = config_enabling(&["uninherited-protocol"]);
        let mut ignored_config = unignored_config.clone();
        ignored_config.per_file_ignores = vec![(
            crate::code_lint::project::compile_glob("pkg/**")
                .expect("valid glob")
                .compile_matcher(),
            HashSet::from([RuleName("uninherited-protocol")]),
        )];

        let unignored = lint_virtual_file(
            temp.path(),
            &service_path,
            &virtual_content,
            &unignored_config,
        )
        .expect("unignored control lints");
        let ignored = lint_virtual_file(
            temp.path(),
            &service_path,
            &virtual_content,
            &ignored_config,
        )
        .expect("ignored target lints");

        assert_eq!(unignored.len(), 1);
        assert_eq!(ignored, Vec::new());
    }

    #[test]
    fn test_run_code_lint_merges_python_source_roots_of_targets_in_one_project() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path();
        fs::write(root.join(".omnicoach.toml"), "").expect("write root marker");
        let alpha_pkg = root.join("alpha").join("src").join("alpha_pkg");
        fs::create_dir_all(&alpha_pkg).expect("create alpha/src/alpha_pkg");
        fs::write(alpha_pkg.join("__init__.py"), "").expect("write __init__.py");
        let alpha_py = alpha_pkg.join("values.py");
        fs::write(&alpha_py, "VALUE = 1\n").expect("write values.py");
        let service_pkg = root.join("service").join("src").join("service_pkg");
        fs::create_dir_all(&service_pkg).expect("create service/src/service_pkg");
        fs::write(service_pkg.join("__init__.py"), "").expect("write __init__.py");
        fs::write(
            service_pkg.join("store.py"),
            indoc::indoc! {r"
                from typing import Protocol

                class Store(Protocol):
                    def load(self, key: str) -> str: ...
                    def save(self, key: str, value: str) -> None: ...
            "},
        )
        .expect("write store.py");
        let service_py = service_pkg.join("memory.py");
        fs::write(
            &service_py,
            indoc::indoc! {r"
                from service_pkg.store import Store

                class MemoryStore:
                    def load(self, key: str) -> str:
                        return key
                    def save(self, key: str, value: str) -> None:
                        pass
            "},
        )
        .expect("write memory.py");

        let config = config_enabling(&["uninherited-protocol"]);
        let report = run_code_lint(
            &LintOptions {
                paths: vec![alpha_py, service_py],
                ..LintOptions::default()
            },
            &config,
        )
        .expect("run_code_lint across two source roots of one project");

        assert_eq!(report.diagnostics.len(), 1);
    }

    fn write_temp_project(files: &[(&str, &str)]) -> tempfile::TempDir {
        let temp = tempfile::tempdir().expect("tempdir");
        for &(relative_path, content) in files {
            let full_path = temp.path().join(relative_path);
            if let Some(parent) = full_path.parent() {
                fs::create_dir_all(parent).expect("create parent dirs");
            }
            fs::write(&full_path, content).expect("write fixture file");
        }
        temp
    }

    #[test]
    fn test_run_code_lint_formats_unimported_aliased_and_type_checking_protocol_names() {
        let temp = write_temp_project(&[
            ("pyproject.toml", "[project]\nname = \"demo\"\n"),
            ("pkg/__init__.py", ""),
            (
                "pkg/interfaces.py",
                indoc::indoc! {r"
                    from typing import Protocol

                    class Store(Protocol):
                        def load(self, key: str) -> str: ...
                        def save(self, key: str, value: str) -> None: ...

                    class Codec(Protocol):
                        def encode(self, item: str) -> bytes: ...
                        def decode(self, payload: bytes) -> str: ...

                    class Clock(Protocol):
                        def now(self) -> int: ...
                        def tick(self) -> None: ...
                "},
            ),
            (
                "pkg/service.py",
                indoc::indoc! {r"
                    from typing import TYPE_CHECKING
                    from pkg.interfaces import Codec as BinaryCodec

                    if TYPE_CHECKING:
                        from pkg.interfaces import Clock

                    class MemoryStore:
                        def load(self, key: str) -> str:
                            return key
                        def save(self, key: str, value: str) -> None:
                            pass

                    class JsonCodec:
                        def encode(self, item: str) -> bytes:
                            return item.encode()
                        def decode(self, payload: bytes) -> str:
                            return payload.decode()

                    class StepClock:
                        def now(self) -> int:
                            return 0
                        def tick(self) -> None:
                            pass
                "},
            ),
        ]);

        let config = config_enabling(&["uninherited-protocol"]);
        let report = run_code_lint(
            &LintOptions {
                paths: vec![temp.path().join("pkg/service.py")],
                ..LintOptions::default()
            },
            &config,
        )
        .expect("run_code_lint");
        let summaries: Vec<&str> = report
            .diagnostics
            .iter()
            .map(|diagnostic| diagnostic.message.summary.as_str())
            .collect();

        assert_eq!(
            summaries,
            vec![
                "Class `MemoryStore` implements every method of `Protocol` `pkg.interfaces.Store` without inheriting from it.",
                "Class `JsonCodec` implements every method of `Protocol` `BinaryCodec` without inheriting from it.",
                "Class `StepClock` implements every method of `Protocol` `Clock` without inheriting from it.",
            ]
        );
    }

    #[test]
    fn test_run_code_lint_resolves_src_layout_test_helper_bases_single_file_and_whole_repo() {
        let temp = write_temp_project(&[
            ("pyproject.toml", "[project]\nname = \"demo\"\n"),
            ("src/pkg/__init__.py", ""),
            (
                "src/pkg/interfaces.py",
                indoc::indoc! {r"
                    from typing import Protocol

                    class Store(Protocol):
                        def load(self, key: str) -> str: ...
                        def save(self, key: str, value: str) -> None: ...
                "},
            ),
            ("tests/__init__.py", ""),
            (
                "tests/helpers.py",
                indoc::indoc! {r"
                    from pkg.interfaces import Store

                    class BaseStubStore(Store):
                        def load(self, key: str) -> str:
                            return key
                        def save(self, key: str, value: str) -> None:
                            pass
                "},
            ),
            (
                "tests/test_store.py",
                indoc::indoc! {r"
                    from tests.helpers import BaseStubStore

                    class MemoryStubStore(BaseStubStore):
                        def load(self, key: str) -> str:
                            return key
                        def save(self, key: str, value: str) -> None:
                            pass
                "},
            ),
        ]);

        let config = config_enabling(&["uninherited-protocol"]);
        let single_file = run_code_lint(
            &LintOptions {
                paths: vec![temp.path().join("tests/test_store.py")],
                ..LintOptions::default()
            },
            &config,
        )
        .expect("single-file run_code_lint");
        let whole_repo = run_code_lint(
            &LintOptions {
                paths: vec![temp.path().to_path_buf()],
                ..LintOptions::default()
            },
            &config,
        )
        .expect("whole-repo run_code_lint");

        assert_eq!(single_file.diagnostics, Vec::new());
        assert_eq!(whole_repo.diagnostics, Vec::new());
    }

    #[test]
    fn test_run_code_lint_prunes_local_protocol_extended_by_workspace_subprotocol() {
        let temp = write_temp_project(&[
            ("pyproject.toml", "[project]\nname = \"demo\"\n"),
            ("pkg/__init__.py", ""),
            (
                "pkg/base.py",
                indoc::indoc! {r"
                    from typing import Protocol

                    class Reader(Protocol):
                        def read(self, key: str) -> str: ...
                        def exists(self, key: str) -> bool: ...

                    class FileBuffer:
                        def read(self, key: str) -> str:
                            return key
                        def exists(self, key: str) -> bool:
                            return True
                        def write(self, key: str, value: str) -> None:
                            pass
                "},
            ),
            (
                "pkg/extended.py",
                indoc::indoc! {r"
                    from typing import Protocol
                    from .base import Reader

                    class ReadWriter(Reader, Protocol):
                        def write(self, key: str, value: str) -> None: ...
                "},
            ),
        ]);

        let config = config_enabling(&["uninherited-protocol"]);
        let report = run_code_lint(
            &LintOptions {
                paths: vec![temp.path().join("pkg/base.py")],
                ..LintOptions::default()
            },
            &config,
        )
        .expect("run_code_lint");
        let summaries: Vec<&str> = report
            .diagnostics
            .iter()
            .map(|diagnostic| diagnostic.message.summary.as_str())
            .collect();

        assert_eq!(
            summaries,
            vec![
                "Class `FileBuffer` implements every method of `Protocol` `pkg.extended.ReadWriter` without inheriting from it."
            ]
        );
    }

    #[test]
    fn test_run_code_lint_applies_root_architecture_config_to_sub_package() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path();
        let app = root.join("packages").join("app");
        let app_src = app.join("src").join("app");
        fs::create_dir_all(app_src.join("core")).expect("create app/core");
        fs::create_dir_all(app_src.join("api")).expect("create app/api");
        fs::write(app.join("pyproject.toml"), "[project]\nname = \"app\"\n")
            .expect("write sub-package pyproject.toml");
        fs::write(app_src.join("__init__.py"), "").expect("write app/__init__.py");
        fs::write(app_src.join("core/__init__.py"), "").expect("write core/__init__.py");
        fs::write(app_src.join("api/__init__.py"), "").expect("write api/__init__.py");
        fs::write(
            app_src.join("api/handler.py"),
            "def handle() -> None: ...\n",
        )
        .expect("write handler.py");
        let engine_py = app_src.join("core/engine.py");
        fs::write(&engine_py, "from app.api.handler import handle\n").expect("write engine.py");
        let mut config = config_enabling(&["undeclared-component-dependency"]);
        config.project.root_dir = Some(root.to_path_buf());
        config.project.architecture = Some(
            toml::from_str(indoc::indoc! {r#"
                source-roots = ["packages/app/src"]

                [[components]]
                name = "Core"
                roots = ["app.core"]

                [[components]]
                name = "Api"
                roots = ["app.api"]
                depends-on = ["Core"]
            "#})
            .expect("valid architecture config"),
        );

        let report = run_code_lint(
            &LintOptions {
                paths: vec![engine_py],
                ..LintOptions::default()
            },
            &config,
        )
        .expect("run_code_lint on a sub-package under the configuration root");

        assert_eq!(
            report
                .diagnostics
                .iter()
                .map(|diagnostic| diagnostic.rule_name.0)
                .collect::<Vec<_>>(),
            ["undeclared-component-dependency"]
        );
    }

    #[test]
    fn test_architecture_rule_messages_format_multiple_owners_and_export_placeholder() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path();
        let pkg = root.join("pkg");
        fs::create_dir_all(pkg.join("auth")).expect("mkdir pkg/auth");
        fs::write(pkg.join("__init__.py"), "").expect("write __init__.py");
        fs::write(pkg.join("http_a.py"), "").expect("write http_a.py");
        fs::write(pkg.join("http_b.py"), "").expect("write http_b.py");
        fs::write(pkg.join("auth/__init__.py"), "def verify_token(): pass\n")
            .expect("write auth/__init__.py");
        fs::write(pkg.join("auth/jwt.py"), "def decode_raw(): pass\n").expect("write jwt.py");
        let api_path = pkg.join("api.py");
        let api_source = indoc::indoc! {"
            import httpx
            from pkg.auth import *
            from pkg.auth.jwt import decode_raw
        "};

        let mut config =
            config_enabling(&["unowned-external-dependency", "private-component-import"]);
        config.project.root_dir = Some(root.to_path_buf());
        config.project.architecture = Some(
            toml::from_str(indoc::indoc! {r#"
                [[components]]
                name = "HttpA"
                roots = ["pkg.http_a"]
                owns-external = ["httpx"]

                [[components]]
                name = "HttpB"
                roots = ["pkg.http_b"]
                owns-external = ["httpx"]

                [[components]]
                name = "Auth"
                roots = ["pkg.auth"]
                public-exports = ["verify_token"]

                [[components]]
                name = "Api"
                roots = ["pkg.api"]
                depends-on = ["HttpA", "HttpB", "Auth"]
            "#})
            .expect("valid architecture config"),
        );

        let diagnostics = lint_virtual_file(root, &api_path, api_source, &config)
            .expect("lint_virtual_file should succeed");

        assert_eq!(diagnostics.len(), 3);
        assert_eq!(
            diagnostics[0].message.summary,
            "Module `pkg.api` imports external package `httpx` outside its owner `pkg.http_a`, `pkg.http_b`."
        );
        assert_eq!(
            diagnostics[1].message.suggestion,
            "Import `<exported_item>` from the `pkg.auth` facade; only add `<exported_item>` to `public-exports` of `Auth` if it belongs to the public contract of `Auth`."
        );
        assert_eq!(
            diagnostics[2].message.suggestion,
            "Import `decode_raw` from the `pkg.auth` facade; only add `decode_raw` to `public-exports` of `Auth` if it belongs to the public contract of `Auth`."
        );
    }

    #[test]
    fn test_run_code_lint_loads_external_project_toml_source_roots_and_architecture() {
        let caller_temp = tempfile::tempdir().expect("caller tempdir");
        let external_temp = tempfile::tempdir().expect("external tempdir");
        let external_root = external_temp.path();
        let pkg = external_root.join("custom_py/pkg");
        let scripts = external_root.join("scripts");
        fs::create_dir_all(&pkg).expect("mkdir custom_py/pkg");
        fs::create_dir_all(&scripts).expect("mkdir scripts");
        fs::write(
            external_root.join(".omnicoach.toml"),
            indoc::indoc! {r#"
                [context]
                source-roots = ["custom_py"]

                [architecture]
                require-component-coverage = true

                [[architecture.components]]
                name = "Core"
                roots = ["pkg.core"]

                [[architecture.components]]
                name = "Api"
                roots = ["pkg.api"]
                depends-on = ["Core"]
            "#},
        )
        .expect("write .omnicoach.toml");
        fs::write(pkg.join("__init__.py"), "").expect("write __init__.py");
        fs::write(pkg.join("core.py"), "from pkg import api\n").expect("write core.py");
        fs::write(pkg.join("api.py"), "def serve():\n    return 1\n").expect("write api.py");
        fs::write(pkg.join("orphan.py"), "def stray():\n    return 3\n").expect("write orphan.py");
        fs::write(scripts.join("helper.py"), "def run():\n    return 2\n")
            .expect("write helper.py");

        let mut config = config_enabling(&[
            "undeclared-component-dependency",
            "unmapped-architecture-module",
        ]);
        config.project.root_dir = Some(caller_temp.path().to_path_buf());
        let options = LintOptions {
            paths: vec![external_root.to_path_buf()],
            ..LintOptions::default()
        };

        let report = run_code_lint(&options, &config).expect("run_code_lint should succeed");
        let mut summaries: Vec<&str> = report
            .diagnostics
            .iter()
            .map(|diagnostic| diagnostic.message.summary.as_str())
            .collect();
        summaries.sort_unstable();

        assert_eq!(
            summaries,
            [
                "Item `stray` in `pkg.orphan` belongs to no declared architecture component.",
                "Module in component `Core` references `from pkg import api` in `Api`, which `Core` does not depend on.",
            ]
        );
    }

    #[test]
    fn test_run_code_lint_deduplicates_overlapping_file_and_directory_targets() {
        let temp = tempfile::tempdir().expect("tempdir");
        let src_dir = temp.path().join("src");
        fs::create_dir_all(&src_dir).expect("mkdir src");
        let file_path = src_dir.join("sample.py");
        fs::write(&file_path, "k = 1\n").expect("write sample.py");
        let config = config_enabling(&["single-letter-name"]);

        let report = run_code_lint(
            &LintOptions {
                paths: vec![file_path, src_dir],
                ..LintOptions::default()
            },
            &config,
        )
        .expect("run_code_lint");

        assert_eq!(report.diagnostics.len(), 1);
    }
}

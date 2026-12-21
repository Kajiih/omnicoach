//! Code lint runner: language detection, per-file rule orchestration, and parallel target linting.

omnicoach_arch::architecture_component!(CodeLintRunner);

use crate::code_lint::ast::{self, ParsedFile};
use crate::code_lint::contract::{AnyCodeRule, RuleTarget};
use crate::code_lint::project::{
    ArchitectureError, ArchitectureSourceFile, ArchitectureTargets, DiskFileSource, FileSource,
    OverlayFileSource, ProjectConfig, ProjectContext, ProjectDiscovery, ProjectIndex,
    ProjectTomlError, discover_architecture_targets,
};
use crate::code_lint::rules::{ARCHITECTURE_RULES, CODE_RULES};
use crate::code_lint::semantic::may_contain_suppression_directive;
use crate::code_lint::suppression::{
    FILE_LEVEL_ARCHITECTURE_SUPPRESSION, FilteredDiagnostics, MISSING_SUPPRESSION_REASON,
    RuleAuditScope, SUPPRESSION_AUDITS, SuppressionTracker, UNUSED_SUPPRESSION,
};
use crate::config::{Config, ResolvedProjectConfig};
use crate::diagnostic::{Diagnostic, Language, RuleName, SourceSpan};
use crate::paths::{
    canonicalize_existing_prefix, is_rooted_path, lexical_normalize, resolve_canonical_against_cwd,
};
use rayon::prelude::*;
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io;
use std::ops::Range;
use std::path::{Path, PathBuf};

static SUPPRESSIBLE_RULES: std::sync::LazyLock<HashSet<&'static str>> =
    std::sync::LazyLock::new(|| {
        CODE_RULES
            .iter()
            .map(|rule| rule.name().0)
            .chain(ARCHITECTURE_RULES.iter().map(|rule| rule.name().0))
            .collect()
    });

static ARCHITECTURE_RULE_NAMES: std::sync::LazyLock<HashSet<&'static str>> =
    std::sync::LazyLock::new(|| {
        ARCHITECTURE_RULES
            .iter()
            .map(|rule| rule.name().0)
            .collect()
    });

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

/// Lane-scoped rule filter for [`evaluate_virtual_file`] baseline spillover checks.
///
/// An empty slice skips that lane entirely without guessing ownership of shared suppression audits.
#[derive(Debug, Clone, Copy)]
pub(crate) struct VirtualRuleFilter<'a> {
    /// Code-lane rules and suppression audits to evaluate.
    pub(crate) code: &'a [RuleName],
    /// Architecture-lane checks and suppression audits to evaluate.
    pub(crate) architecture: &'a [RuleName],
}

/// Separate code-lint and architecture-contract results produced by [`evaluate_virtual_file`].
#[derive(Debug)]
pub(crate) struct VirtualFileReport {
    /// Diagnostics from selectable `CODE_RULES` and code-lane suppression audits.
    pub(crate) code: Vec<Diagnostic>,
    /// Diagnostics from always-on `ARCHITECTURE_RULES` and architecture-lane suppression audits,
    /// kept isolated so an invalid architecture declaration never suppresses code warnings.
    pub(crate) architecture: Result<Vec<Diagnostic>, ArchitectureError>,
}

impl Default for VirtualFileReport {
    fn default() -> Self {
        Self {
            code: Vec::new(),
            architecture: Ok(Vec::new()),
        }
    }
}

/// Removes code-lane `missing-suppression-reason` diagnostics already represented in
/// `kept_architecture` at the same span so a single unexplained directive is reported once.
pub(crate) fn filter_code_against_kept_architecture(
    code: &mut Vec<Diagnostic>,
    kept_architecture: &[Diagnostic],
) {
    let suppressed_spans: HashSet<SourceSpan> = kept_architecture
        .iter()
        .filter(|diagnostic| diagnostic.rule_name == MISSING_SUPPRESSION_REASON.name)
        .map(|diagnostic| diagnostic.location.span)
        .collect();
    if suppressed_spans.is_empty() {
        return;
    }
    code.retain(|diagnostic| {
        !(diagnostic.rule_name == MISSING_SUPPRESSION_REASON.name
            && suppressed_spans.contains(&diagnostic.location.span))
    });
}

/// Analyzes an in-memory edit to `target_path` within `project_root` in a single parse and
/// suppression pass, keeping the code and architecture lanes separate so callers performing
/// baseline spillover filtering compare matching lanes. Code-lane `missing-suppression-reason`
/// diagnostics are dropped only on architecture-only `omni:disable-file` spans where the
/// architecture lane emitted `file-level-architecture-suppression` (when `rule_filter` omits
/// `file-level-architecture-suppression`, those entries stay in `code`); shared site-level
/// `missing-suppression-reason` deduplication is left to [`filter_code_against_kept_architecture`].
///
/// `rule_filter` is an optimization hint rather than a strict output filter: when a lane names
/// `unused-suppression`, all enabled rules for the language in that lane run so directive match
/// counts are accurate, and requesting any of `missing-suppression-reason`, `unused-suppression`,
/// or `file-level-architecture-suppression` in the architecture lane runs the full
/// architecture-lane audit and may emit the others.
///
/// # Errors
///
/// Returns [`ProjectTomlError`] if an external `.omnicoach.toml` discovered for the target cannot
/// be read or fails TOML/architecture-schema parsing.
pub(crate) fn evaluate_virtual_file(
    project_root: &Path,
    target_path: &Path,
    virtual_content: &str,
    config: &Config,
    rule_filter: Option<VirtualRuleFilter<'_>>,
) -> Result<VirtualFileReport, ProjectTomlError> {
    let working_dir = std::env::current_dir().ok();
    let resolved = resolve_virtual_target(project_root, target_path, working_dir.as_deref());
    let resolved_target = resolved.canonical_target;
    let display_path = target_path
        .strip_prefix(project_root)
        .or_else(|_| resolved_target.strip_prefix(&resolved.canonical_root))
        .unwrap_or(target_path);
    let Some(lang) = Language::from_path(&resolved_target) else {
        return Ok(VirtualFileReport::default());
    };
    let effective_config =
        canonical_virtual_config(config, resolved.canonical_root, working_dir.as_deref());

    let code_filter = rule_filter.map(|filter| filter.code);
    let architecture_filter = rule_filter.map(|filter| filter.architecture);
    let may_need_code = code_filter.is_none_or(|rules| !rules.is_empty());
    let may_need_architecture = architecture_filter.is_none_or(|rules| !rules.is_empty());
    let code_is_test = effective_config.is_test_path(&resolved_target);
    let code_config = if may_need_code {
        restrict_code_config(effective_config, &resolved_target, code_filter)
    } else {
        effective_config
    };
    let has_code_project_rules = may_need_code
        && has_applicable_code_project_rules(&resolved_target, lang, code_is_test, &code_config);

    let overlay = (may_need_architecture || has_code_project_rules).then(|| {
        OverlayFileSource::new(
            DiskFileSource,
            HashMap::from([(resolved_target.clone(), virtual_content.to_owned())]),
        )
    });
    let indices = match overlay.as_ref() {
        Some(source) => VirtualIndices::open(
            &resolved_target,
            source,
            &code_config.project,
            has_code_project_rules,
            may_need_architecture,
        )?,
        None => VirtualIndices::Empty,
    };
    let needs_architecture = may_need_architecture
        && indices
            .architecture()
            .is_some_and(|index| index.may_apply_architecture_to_file(&resolved_target, lang));
    let needs_code = may_need_code
        && !should_skip_ast_parse(
            &resolved_target,
            lang,
            virtual_content,
            code_is_test,
            indices.code().is_some(),
            &code_config,
        );
    if !needs_code && !needs_architecture {
        return Ok(VirtualFileReport::default());
    }

    let file = ParsedFile::new(virtual_content, lang);
    indices.seed_from_parsed(&resolved_target, &file);
    let code_context = indices.code().map(ProjectContext::new);
    let mut tracker = SuppressionTracker::from_file(&file, virtual_content);
    let inline_test_ranges = if !code_is_test || needs_architecture {
        rust_inline_test_ranges(lang, &file)
    } else {
        &[]
    };

    let code = if needs_code {
        evaluate_code_lane(
            &resolved_target,
            &file,
            &code_config,
            code_is_test,
            inline_test_ranges,
            code_context.as_ref(),
            &mut tracker,
        )
    } else {
        Vec::new()
    };

    let architecture = if needs_architecture && let Some(project_index) = indices.architecture() {
        evaluate_virtual_architecture(
            &resolved_target,
            &file,
            project_index,
            inline_test_ranges,
            &mut tracker,
            architecture_filter,
        )
    } else {
        Ok(Vec::new())
    };
    Ok(finalize_virtual_report(
        display_path,
        code,
        architecture,
        &tracker,
    ))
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

/// The outcome of [`run_architecture_check`], with all lists deterministically sorted.
#[derive(Debug, Default)]
pub struct ArchitectureReport {
    /// Number of distinct architecture specifications discovered (deduplicated by origin).
    pub project_count: usize,
    /// Total declared top-level components across those specifications.
    pub component_count: usize,
    /// Discovered project roots without an architecture declaration (excluding container roots
    /// owning no source files when not passed as explicit file arguments).
    pub unconfigured_roots: Vec<PathBuf>,
    /// Unsuppressed architecture and suppression-audit diagnostics across all configured projects.
    pub diagnostics: Vec<Diagnostic>,
    /// Number of architecture diagnostics suppressed by site-level (`omni:ignore`) directives.
    pub suppressed_count: usize,
    /// Production source files in configured projects that could not be read.
    pub unreadable_files: Vec<UnreadableFile>,
}

/// Executes codebase linting over the specified targets using parallel analysis.
///
/// # Errors
///
/// Returns an error if:
/// - A specified input path does not exist on disk.
/// - VCS diff detection fails in `--diff` mode.
/// - An external `.omnicoach.toml` cannot be read or fails validation.
///
/// A source file that cannot be read is not an error: it is listed in
/// [`LintReport::unreadable_files`].
pub fn run_code_lint(options: &LintOptions, config: &Config) -> anyhow::Result<LintReport> {
    let working_dir = std::env::current_dir().ok();
    let config = canonicalize_config_root(config, working_dir.as_deref());
    let targets = collect_targets(options, working_dir.as_deref())?;
    let has_project_rules = CODE_RULES.iter().any(|rule| {
        rule.requires_project_context() && !config.disabled_rules.contains(&rule.name())
    });
    let mut discovery = ProjectDiscovery::new(&DiskFileSource);
    let mut target_project_idx: Vec<Option<usize>> = Vec::with_capacity(targets.len());
    if has_project_rules {
        let code_project = config.project.as_code_project_config();
        for target in &targets {
            let index_pos = discovery.insert_or_merge(&target.path, &code_project)?;
            target_project_idx.push(Some(index_pos));
        }
    } else {
        target_project_idx.resize(targets.len(), None);
    }
    let project_indices = discovery.into_indices();
    let project_contexts: Vec<ProjectContext<'_>> =
        project_indices.iter().map(ProjectContext::new).collect();

    let results: Vec<Result<Vec<Diagnostic>, UnreadableFile>> = targets
        .into_par_iter()
        .zip(target_project_idx)
        .map(|(target, proj_idx)| {
            lint_single_file(
                &target,
                &config,
                proj_idx.and_then(|idx| project_indices.get(idx)),
                proj_idx.and_then(|idx| project_contexts.get(idx)),
            )
        })
        .collect();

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

/// Executes whole-project architectural conformance checks over every project enclosing or nested
/// beneath `paths` (defaulting to `.` when empty).
///
/// Even when given a single file or subdirectory, every production source file in the enclosing
/// project (and in sibling sub-packages sharing a discovered root `.omnicoach.toml`) is checked.
///
/// # Errors
///
/// Returns an error if a specified path does not exist, directory traversal fails, an external
/// `.omnicoach.toml` cannot be read or parsed, or a discovered project's architecture declaration
/// conflicts or fails validation/I/O.
pub fn run_architecture_check(
    paths: &[PathBuf],
    project_config: &ProjectConfig,
) -> anyhow::Result<ArchitectureReport> {
    let working_dir = std::env::current_dir().ok();
    let ArchitectureTargets {
        indices,
        files,
        project_count,
        component_count,
        unconfigured_roots,
    } = discover_architecture_targets(paths, project_config)?;
    let project_contexts: Vec<ProjectContext<'_>> =
        indices.iter().map(ProjectContext::new).collect();
    let results: Vec<Result<FilteredDiagnostics, UnreadableFile>> = files
        .into_par_iter()
        .map(|target| {
            evaluate_architecture_file(
                &target,
                working_dir.as_deref(),
                &indices[target.index_position],
                &project_contexts[target.index_position],
            )
        })
        .collect();

    let mut report = ArchitectureReport {
        project_count,
        component_count,
        unconfigured_roots,
        ..ArchitectureReport::default()
    };
    for result in results {
        match result {
            Ok(outcome) => {
                report.diagnostics.extend(outcome.diagnostics);
                report.suppressed_count += outcome.suppressed_count;
            }
            Err(unreadable) => report.unreadable_files.push(unreadable),
        }
    }
    report.diagnostics.sort_unstable();
    report
        .unreadable_files
        .sort_by(|left, right| left.path.cmp(&right.path));
    Ok(report)
}

fn canonical_virtual_config(config: &Config, fallback_root: PathBuf, cwd: Option<&Path>) -> Config {
    let mut updated = config.clone();
    let resolved_root = updated.project.root_dir().map_or(fallback_root, |root| {
        resolve_canonical_against_cwd(root, cwd)
    });
    updated.project.set_root_dir(resolved_root);
    updated
}

fn canonicalize_config_root<'a>(config: &'a Config, cwd: Option<&Path>) -> Cow<'a, Config> {
    let Some(root) = config.project.root_dir() else {
        return Cow::Borrowed(config);
    };
    let canonical = resolve_canonical_against_cwd(root, cwd);
    if canonical == root {
        return Cow::Borrowed(config);
    }
    let mut updated = config.clone();
    updated.project.set_root_dir(canonical);
    Cow::Owned(updated)
}

struct ResolvedVirtualTarget {
    canonical_root: PathBuf,
    canonical_target: PathBuf,
}

fn resolve_virtual_target(
    project_root: &Path,
    target_path: &Path,
    working_dir: Option<&Path>,
) -> ResolvedVirtualTarget {
    let canonical_root = resolve_canonical_against_cwd(project_root, working_dir);
    let canonical_target = if is_rooted_path(target_path) {
        canonicalize_existing_prefix(target_path)
    } else if let Ok(stripped) = target_path.strip_prefix(project_root) {
        canonicalize_existing_prefix(&canonical_root.join(stripped))
    } else {
        canonicalize_existing_prefix(&canonical_root.join(target_path))
    };
    ResolvedVirtualTarget {
        canonical_root,
        canonical_target,
    }
}

fn has_applicable_code_project_rules(
    resolved_target: &Path,
    lang: Language,
    code_is_test: bool,
    code_config: &Config,
) -> bool {
    let may_have_inline_tests = lang == Language::Rust;
    CODE_RULES.iter().any(|&rule| {
        rule.requires_project_context()
            && is_rule_applicable(
                rule,
                resolved_target,
                lang,
                code_is_test,
                may_have_inline_tests,
                code_config,
            )
    })
}

enum VirtualIndices<'s> {
    Empty,
    Shared(Box<ProjectIndex<'s>>),
    Separate {
        code: Option<Box<ProjectIndex<'s>>>,
        architecture: Option<Box<ProjectIndex<'s>>>,
    },
}

impl<'s> VirtualIndices<'s> {
    fn open(
        resolved_target: &Path,
        source: &'s dyn FileSource,
        code_project: &ResolvedProjectConfig,
        needs_code: bool,
        needs_architecture: bool,
    ) -> Result<Self, ProjectTomlError> {
        match code_project {
            ResolvedProjectConfig::Repository(repo) => {
                let index = ProjectIndex::discover_with_config(resolved_target, source, repo)?;
                Ok(Self::Shared(Box::new(index)))
            }
            ResolvedProjectConfig::Global { .. } => {
                let code_config = code_project.as_code_project_config();
                let code = needs_code
                    .then(|| {
                        ProjectIndex::discover_with_config(resolved_target, source, &code_config)
                            .map(Box::new)
                    })
                    .transpose()?;
                let architecture = needs_architecture
                    .then(|| {
                        ProjectIndex::discover_with_config(
                            resolved_target,
                            source,
                            &ProjectConfig::default(),
                        )
                        .map(Box::new)
                    })
                    .transpose()?;
                Ok(Self::Separate { code, architecture })
            }
        }
    }

    fn code(&self) -> Option<&ProjectIndex<'s>> {
        match self {
            Self::Empty => None,
            Self::Shared(index) => Some(index),
            Self::Separate { code, .. } => code.as_deref(),
        }
    }

    fn architecture(&self) -> Option<&ProjectIndex<'s>> {
        match self {
            Self::Empty => None,
            Self::Shared(index) => Some(index),
            Self::Separate { architecture, .. } => architecture.as_deref(),
        }
    }

    fn seed_from_parsed(&self, path: &Path, file: &ParsedFile) {
        match self {
            Self::Empty => {}
            Self::Shared(index) => index.seed_from_parsed(path, file),
            Self::Separate { code, architecture } => {
                if let Some(index) = code {
                    index.seed_from_parsed(path, file);
                }
                if let Some(index) = architecture {
                    index.seed_from_parsed(path, file);
                }
            }
        }
    }
}

fn evaluate_virtual_architecture(
    target_path: &Path,
    file: &ParsedFile,
    project_index: &ProjectIndex<'_>,
    inline_test_ranges: &[Range<usize>],
    tracker: &mut SuppressionTracker,
    rule_filter: Option<&[RuleName]>,
) -> Result<Vec<Diagnostic>, ArchitectureError> {
    project_index.has_architecture_spec().map(|has_spec| {
        if has_spec {
            let project_context = ProjectContext::new(project_index);
            evaluate_architecture_lane(
                target_path,
                file,
                &project_context,
                inline_test_ranges,
                tracker,
                rule_filter,
            )
            .diagnostics
        } else {
            Vec::new()
        }
    })
}

fn finalize_virtual_report(
    display_path: &Path,
    mut code: Vec<Diagnostic>,
    mut architecture: Result<Vec<Diagnostic>, ArchitectureError>,
    tracker: &SuppressionTracker,
) -> VirtualFileReport {
    if !code.is_empty()
        && let Ok(ref architecture_diagnostics) = architecture
    {
        let disallowed_file_spans: HashSet<SourceSpan> = architecture_diagnostics
            .iter()
            .filter(|diagnostic| diagnostic.rule_name == FILE_LEVEL_ARCHITECTURE_SUPPRESSION.name)
            .map(|diagnostic| diagnostic.location.span)
            .collect();
        if !disallowed_file_spans.is_empty() {
            let only_disallowed =
                tracker.unexplained_only_disallowed_file_spans(&ARCHITECTURE_RULE_NAMES);
            code.retain(|diagnostic| {
                !(diagnostic.rule_name == MISSING_SUPPRESSION_REASON.name
                    && disallowed_file_spans.contains(&diagnostic.location.span)
                    && only_disallowed.contains(&diagnostic.location.span))
            });
        }
    }
    rewrite_diagnostic_paths(&mut code, display_path);
    if let Ok(ref mut diagnostics) = architecture {
        rewrite_diagnostic_paths(diagnostics, display_path);
    }
    VirtualFileReport { code, architecture }
}

fn evaluate_architecture_file(
    target: &ArchitectureSourceFile,
    working_dir: Option<&Path>,
    index: &ProjectIndex<'_>,
    context: &ProjectContext<'_>,
) -> Result<FilteredDiagnostics, UnreadableFile> {
    let file_path = &target.path;
    let display_path = working_dir
        .and_then(|dir| file_path.strip_prefix(dir).ok())
        .unwrap_or(file_path);
    let source_text = fs::read_to_string(file_path).map_err(|error| UnreadableFile {
        path: display_path.to_path_buf(),
        error,
    })?;
    let file = ParsedFile::new(&source_text, target.language);
    index.seed_from_parsed(file_path, &file);
    let inline_test_ranges = rust_inline_test_ranges(target.language, &file);
    let mut tracker = SuppressionTracker::from_file(&file, &source_text);
    let mut outcome = evaluate_architecture_lane(
        file_path,
        &file,
        context,
        inline_test_ranges,
        &mut tracker,
        None,
    );
    rewrite_diagnostic_paths(&mut outcome.diagnostics, display_path);
    Ok(outcome)
}

fn evaluate_architecture_lane(
    path: &Path,
    file: &ParsedFile,
    context: &ProjectContext<'_>,
    inline_test_ranges: &[Range<usize>],
    tracker: &mut SuppressionTracker,
    only_rules: Option<&[RuleName]>,
) -> FilteredDiagnostics {
    let lang = file.lang();
    let wants_unused = only_rules.is_none_or(|rules| rules.contains(&UNUSED_SUPPRESSION.name));
    let wants_audit = wants_unused
        || only_rules.is_some_and(|rules| {
            rules.contains(&MISSING_SUPPRESSION_REASON.name)
                || rules.contains(&FILE_LEVEL_ARCHITECTURE_SUPPRESSION.name)
        });
    let mut raw_diagnostics = Vec::new();
    let mut evaluated_rules = HashSet::new();
    for rule in ARCHITECTURE_RULES {
        if !rule.supports_language(lang) {
            continue;
        }
        if !wants_unused && only_rules.is_some_and(|rules| !rules.contains(&rule.name())) {
            continue;
        }
        evaluated_rules.insert(rule.name().0);
        raw_diagnostics.extend(filter_diagnostics_by_target(
            rule.check_file(path, file, context),
            RuleTarget::SourceOnly,
            false,
            inline_test_ranges,
        ));
    }
    let audit = if wants_audit {
        RuleAuditScope::Enforce {
            audited_rules: &ARCHITECTURE_RULE_NAMES,
            evaluated_rules: &evaluated_rules,
        }
    } else {
        RuleAuditScope::Skip
    };
    tracker.filter_and_audit_architecture_rules(path, raw_diagnostics, audit)
}

fn restrict_code_config(
    mut effective_config: Config,
    resolved_target: &Path,
    only_rules: Option<&[RuleName]>,
) -> Config {
    let Some(rules) = only_rules else {
        return effective_config;
    };
    effective_config.disabled_rules.extend(
        SUPPRESSION_AUDITS
            .iter()
            .map(|audit| audit.name)
            .filter(|name| !rules.contains(name)),
    );
    let needs_all_code_rules = rules.contains(&UNUSED_SUPPRESSION.name)
        && effective_config.is_rule_enabled_for_path(UNUSED_SUPPRESSION.name, resolved_target);
    if !needs_all_code_rules {
        effective_config.disabled_rules.extend(
            CODE_RULES
                .iter()
                .map(|rule| rule.name())
                .filter(|name| !rules.contains(name)),
        );
    }
    effective_config
}

/// A target file scheduled for static analysis.
#[derive(Debug)]
struct LintTarget {
    /// Canonical filesystem path used for deduplication, glob matching, and project indexing.
    path: PathBuf,
    /// Caller-facing path reported in diagnostics and unreadable-file errors.
    display_path: PathBuf,
    changed_lines: Option<HashSet<usize>>,
}

fn collect_targets(
    options: &LintOptions,
    working_dir: Option<&Path>,
) -> anyhow::Result<Vec<LintTarget>> {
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
            .map(|path| resolve_canonical_against_cwd(path, working_dir))
            .collect();

        let targets = changes
            .into_iter()
            .filter_map(|(file_path, changed_lines)| {
                if Language::from_path(&file_path).is_none() || !file_path.is_file() {
                    return None;
                }
                let canonical_file = resolve_canonical_against_cwd(&file_path, working_dir);
                let matches = target_paths.iter().any(|target| {
                    if target.is_file() {
                        target == &canonical_file
                    } else {
                        canonical_file.starts_with(target)
                    }
                });
                if !matches {
                    return None;
                }
                let display_path = working_dir
                    .and_then(|dir| canonical_file.strip_prefix(dir).ok())
                    .map_or(file_path, Path::to_path_buf);
                Some(LintTarget {
                    path: canonical_file,
                    display_path,
                    changed_lines: Some(changed_lines),
                })
            })
            .collect();
        Ok(targets)
    } else {
        let mut seen_paths = HashSet::new();
        let mut targets = Vec::new();
        for path in &effective_paths {
            if path.is_file() {
                if Language::from_path(path).is_some() {
                    let canonical = resolve_canonical_against_cwd(path, working_dir);
                    if seen_paths.insert(canonical.clone()) {
                        targets.push(LintTarget {
                            path: canonical,
                            display_path: path.clone(),
                            changed_lines: None,
                        });
                    }
                }
            } else if path.is_dir() {
                let canonical_dir = resolve_canonical_against_cwd(path, working_dir);
                for display_path in collect_directory_candidates(path) {
                    let canonical = if fs::symlink_metadata(&display_path)
                        .is_ok_and(|metadata| metadata.file_type().is_symlink())
                    {
                        resolve_canonical_against_cwd(&display_path, working_dir)
                    } else {
                        display_path.strip_prefix(path).map_or_else(
                            |_| resolve_canonical_against_cwd(&display_path, working_dir),
                            |relative| lexical_normalize(&canonical_dir.join(relative)),
                        )
                    };
                    if seen_paths.insert(canonical.clone()) {
                        targets.push(LintTarget {
                            path: canonical,
                            display_path,
                            changed_lines: None,
                        });
                    }
                }
            } else {
                anyhow::bail!("Path does not exist: {}", path.display());
            }
        }
        Ok(targets)
    }
}

fn collect_directory_candidates(dir: &Path) -> impl Iterator<Item = PathBuf> {
    DiskFileSource
        .walk_files(dir)
        .unwrap_or_default()
        .into_iter()
        .filter(|path| Language::from_path(path).is_some())
}

fn lint_single_file(
    target: &LintTarget,
    config: &Config,
    seed_index: Option<&ProjectIndex<'_>>,
    project: Option<&ProjectContext<'_>>,
) -> Result<Vec<Diagnostic>, UnreadableFile> {
    if !target.path.is_file() || Language::from_path(&target.path).is_none() {
        return Ok(Vec::new());
    }

    let content = fs::read_to_string(&target.path).map_err(|error| UnreadableFile {
        path: target.display_path.clone(),
        error,
    })?;

    let mut diagnostics = lint_file_with_index(&target.path, &content, config, seed_index, project);
    rewrite_diagnostic_paths(&mut diagnostics, &target.display_path);

    if let Some(changed) = target.changed_lines.as_ref() {
        diagnostics.retain(|diagnostic| changed.contains(&diagnostic.location.line));
    }
    Ok(diagnostics)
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

    let inline_test_ranges = if is_test {
        &[]
    } else {
        rust_inline_test_ranges(lang, &file)
    };
    evaluate_code_lane(
        path,
        &file,
        config,
        is_test,
        inline_test_ranges,
        project,
        &mut tracker,
    )
}

fn rust_inline_test_ranges(lang: Language, file: &ParsedFile) -> &[Range<usize>] {
    if lang == Language::Rust {
        ast::rust::collect_inline_test_ranges(file)
    } else {
        &[]
    }
}

fn evaluate_code_lane(
    path: &Path,
    file: &ParsedFile,
    config: &Config,
    is_test: bool,
    inline_test_ranges: &[Range<usize>],
    project: Option<&ProjectContext<'_>>,
    tracker: &mut SuppressionTracker,
) -> Vec<Diagnostic> {
    let lang = file.lang();
    let has_inline_tests = !inline_test_ranges.is_empty();
    let mut raw_diagnostics = Vec::new();
    let mut evaluated_rules = HashSet::new();
    for &rule in CODE_RULES {
        if !is_rule_applicable(rule, path, lang, is_test, has_inline_tests, config) {
            continue;
        }
        let overrides = config.rule_overrides.get(&rule.name());
        if let Some(rule_diagnostics) = rule.check_file_in_project(path, file, project, overrides) {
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
    inline_test_ranges: &[Range<usize>],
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
    use crate::code_lint::project::{ProjectConfigScope, ProjectLayout};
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
    fn test_evaluate_virtual_file_evaluates_project_rule_over_disk_project() {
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

        let report =
            evaluate_virtual_file(temp.path(), &service_path, virtual_content, &config, None)
                .expect("project without architecture declarations lints");
        let diagnostics = report.code;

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

        let target = LintTarget {
            path: service_path.clone(),
            display_path: service_path,
            changed_lines: Some(HashSet::from([changed_line])),
        };
        let diagnostics = lint_single_file(&target, &config, Some(&index), Some(&context))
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

        let error = run_architecture_check(&[architecture_file], &ProjectConfig::default())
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
        config.project.set_root_dir(outer.to_path_buf());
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
    fn test_evaluate_virtual_file_honors_per_file_ignores_for_absolute_target_path() {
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

        let unignored = evaluate_virtual_file(
            temp.path(),
            &service_path,
            &virtual_content,
            &unignored_config,
            None,
        )
        .expect("unignored control lints")
        .code;
        let ignored = evaluate_virtual_file(
            temp.path(),
            &service_path,
            &virtual_content,
            &ignored_config,
            None,
        )
        .expect("ignored target lints")
        .code;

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
        let architecture = toml::from_str(indoc::indoc! {r#"
            source-roots = ["packages/app/src"]

            [[components]]
            name = "Core"
            roots = ["app.core"]

            [[components]]
            name = "Api"
            roots = ["app.api"]
            depends-on = ["Core"]
        "#})
        .expect("valid architecture config");

        let repository_config = ProjectConfig {
            root_dir: Some(root.to_path_buf()),
            architecture: Some(architecture),
            ..ProjectConfig::default()
        };
        let report = run_architecture_check(&[engine_py], &repository_config)
            .expect("run_architecture_check on a sub-package under the configuration root");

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
        config.project = ResolvedProjectConfig::Repository(ProjectConfig {
            root_dir: Some(root.to_path_buf()),
            architecture: Some(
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
            ),
            ..ProjectConfig::default()
        });

        let diagnostics = evaluate_virtual_file(root, &api_path, api_source, &config, None)
            .expect("evaluate_virtual_file should succeed")
            .architecture
            .expect("architecture spec should resolve");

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

        let project_config = ProjectConfig {
            root_dir: Some(caller_temp.path().to_path_buf()),
            ..ProjectConfig::default()
        };

        let report = run_architecture_check(&[external_root.to_path_buf()], &project_config)
            .expect("run_architecture_check should succeed");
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

    #[cfg(unix)]
    fn create_symlinked_repo_pair() -> (tempfile::TempDir, PathBuf, PathBuf) {
        use std::os::unix::fs::symlink;

        let temp = tempfile::tempdir().expect("tempdir");
        let real_repo = temp.path().join("real");
        let link_repo = temp.path().join("link");
        fs::create_dir_all(&real_repo).expect("mkdir real");
        symlink(&real_repo, &link_repo).expect("symlink repo");
        (temp, real_repo, link_repo)
    }

    #[cfg(unix)]
    #[test]
    fn test_run_code_lint_applies_ignores_deduplicates_and_keeps_display_path_across_symlinks() {
        use crate::code_lint::project::compile_glob;
        use crate::diagnostic::LocationContext;
        use std::os::unix::fs::symlink;

        let (_temp, real_repo, link_repo) = create_symlinked_repo_pair();
        fs::create_dir_all(real_repo.join("ignored")).expect("mkdir ignored");
        fs::create_dir_all(real_repo.join("checked")).expect("mkdir checked");
        let ignored_real = real_repo.join("ignored/skip.py");
        let checked_link = link_repo.join("checked/keep.py");
        let unreadable_link = link_repo.join("checked/bad.py");
        fs::write(&ignored_real, "k = 1\n").expect("write skip.py");
        fs::write(real_repo.join("checked/keep.py"), "k = 1\n").expect("write keep.py");
        fs::write(real_repo.join("checked/bad.py"), b"name = '\xe9'\n").expect("write bad.py");
        symlink(&ignored_real, real_repo.join("checked/alias.py")).expect("symlink file");

        let mut config = config_enabling(&["single-letter-name"]);
        config.project.set_root_dir(link_repo);
        config.per_file_ignores = vec![(
            compile_glob("ignored/**").unwrap().compile_matcher(),
            HashSet::from([RuleName("single-letter-name")]),
        )];

        let report = run_code_lint(
            &LintOptions {
                paths: vec![checked_link.clone(), unreadable_link.clone(), real_repo],
                ..LintOptions::default()
            },
            &config,
        )
        .expect("run_code_lint");

        assert_eq!(report.diagnostics.len(), 1, "{:?}", report.diagnostics);
        assert_eq!(
            report.diagnostics[0].location.context,
            LocationContext::File(checked_link)
        );
        assert_eq!(report.unreadable_files.len(), 1);
        assert_eq!(report.unreadable_files[0].path, unreadable_link);
    }

    #[cfg(unix)]
    #[test]
    fn test_run_architecture_check_unifies_symlink_alias_config_and_targets() {
        let (_temp, real_repo, link_repo) = create_symlinked_repo_pair();
        fs::create_dir_all(real_repo.join("packages/a/src/pkg_a")).expect("mkdir pkg_a");
        fs::create_dir_all(real_repo.join("packages/b/src/pkg_b")).expect("mkdir pkg_b");
        fs::write(
            real_repo.join("packages/a/pyproject.toml"),
            "[project]\nname = \"a\"\n",
        )
        .expect("write a");
        fs::write(
            real_repo.join("packages/a/src/pkg_a/__init__.py"),
            "value = 1\n",
        )
        .expect("write pkg_a");
        fs::write(
            real_repo.join("packages/b/pyproject.toml"),
            "[project]\nname = \"b\"\n",
        )
        .expect("write b");
        fs::write(
            real_repo.join("packages/b/src/pkg_b/__init__.py"),
            "from pkg_a import value\n",
        )
        .expect("write pkg_b");

        let mut repository_config = ProjectConfig::from_toml_str(indoc::indoc! {r#"
            [context]
            source-roots = ["packages/a/src", "packages/b/src"]

            [[architecture.components]]
            name = "PkgA"
            roots = ["pkg_a"]

            [[architecture.components]]
            name = "PkgB"
            roots = ["pkg_b"]
        "#})
        .expect("parse arch config");
        repository_config.root_dir = Some(link_repo.clone());
        repository_config.scope = ProjectConfigScope::Explicit;

        let report = run_architecture_check(&[real_repo, link_repo], &repository_config)
            .expect("run_architecture_check");
        assert_eq!(report.project_count, 1);
        assert_eq!(report.component_count, 2);
        assert!(
            matches!(
                report.diagnostics.as_slice(),
                [diagnostic] if diagnostic.rule_name == RuleName("undeclared-component-dependency")
            ),
            "{:?}",
            report.diagnostics
        );
    }

    #[cfg(unix)]
    #[test]
    fn test_run_architecture_check_deduplicates_unconfigured_roots_across_symlinks() {
        let (_temp, real_dir, link_dir) = create_symlinked_repo_pair();
        let canonical_real = fs::canonicalize(&real_dir).expect("canonicalize real_dir");
        let unconfigured = real_dir.join("unconfigured");
        let unconfigured_link = link_dir.join("unconfigured");
        fs::create_dir_all(unconfigured.join("src")).expect("mkdir unconfigured/src");
        fs::write(
            unconfigured.join("pyproject.toml"),
            "[project]\nname = \"plain\"\n",
        )
        .expect("write pyproject");
        fs::write(unconfigured.join("src/plain.py"), "value = 1\n").expect("write plain.py");

        let report = run_architecture_check(
            &[unconfigured, unconfigured_link],
            &ProjectConfig::default(),
        )
        .expect("run_architecture_check");
        assert_eq!(report.project_count, 0);
        assert_eq!(
            report.unconfigured_roots,
            vec![canonical_real.join("unconfigured")]
        );
    }

    #[cfg(unix)]
    #[test]
    fn test_evaluate_virtual_file_canonicalizes_nonexistent_symlink_target() {
        use crate::code_lint::project::compile_glob;
        use crate::diagnostic::LocationContext;

        let (_temp, real_repo, link_repo) = create_symlinked_repo_pair();

        let mut config = config_enabling(&["single-letter-name"]);
        config.project.set_root_dir(link_repo.clone());
        config.per_file_ignores = vec![(
            compile_glob("ignored/**").unwrap().compile_matcher(),
            HashSet::from([RuleName("single-letter-name")]),
        )];

        let ignored = evaluate_virtual_file(
            &real_repo,
            &link_repo.join("ignored/new_dir/skip.py"),
            "k = 1\n",
            &config,
            None,
        )
        .expect("evaluate ignored virtual file");
        let checked = evaluate_virtual_file(
            &real_repo,
            &link_repo.join("src/new_dir/keep.py"),
            "k = 1\n",
            &config,
            None,
        )
        .expect("evaluate checked virtual file");

        assert!(ignored.code.is_empty(), "{:?}", ignored.code);
        assert_eq!(checked.code.len(), 1, "{:?}", checked.code);
        assert_eq!(
            checked.code[0].location.context,
            LocationContext::File(PathBuf::from("src/new_dir/keep.py"))
        );
    }
}

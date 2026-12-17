//! Test utilities and helpers for snapshot testing.

omnicoach_arch::architecture_component!(TestUtils);

use crate::code_lint::ast::{
    LiteralValue, ParsedFile, collect_comment_nodes, collect_literal_occurrences,
};
use crate::code_lint::contract::{ArchitectureRule, CodeRule, ProjectCodeRule};
use crate::code_lint::policy::is_self_explanatory_literal;
use crate::code_lint::project::{
    CONFIG_FILE_NAME, MemoryFileSource, ProjectConfig, ProjectContext, ProjectIndex, ProjectLayout,
};
use crate::command_lint::contract::{CommandContext, CommandEnv, CommandRule, SandboxMode};
use crate::command_lint::vcs::JjClient;
use crate::diagnostic::{Diagnostic, Language};
use crate::rule_declaration::{
    Declaration, DeclaredCheck, DeclaredExamples, DeclaredOptions, EnforcementMode,
    LanguageDefaults, OptionsDeclaration, RuleOptions, RuleOverrides,
};
use std::collections::HashSet;
use std::fmt::Write;
use std::path::Path;

/// Uniform test-execution adapter implemented by [`CodeRule`], [`ProjectCodeRule`], and
/// [`ArchitectureRule`].
pub trait TestableCodeRule {
    /// Selection- and option-free check metadata (`name`, `template`, `languages`, `doc`).
    fn declared_check(&self) -> DeclaredCheck;

    /// Type-erased rule options, or `None` for non-configurable checks such as
    /// [`ArchitectureRule`].
    fn declared_options(&self) -> Option<DeclaredOptions>;

    /// True when the rule inspects multi-file [`ProjectContext`].
    fn is_project_rule(&self) -> bool;

    /// Runs the rule in `ban` mode (ignoring explanation comments) on `parsed` within `project`.
    fn run_in_ban_mode(
        &self,
        path: &Path,
        parsed: &ParsedFile,
        project: Option<&ProjectContext<'_>>,
        overrides: Option<&RuleOverrides>,
    ) -> Vec<Diagnostic>;
}

impl<Options: OptionsDeclaration> TestableCodeRule for CodeRule<Options> {
    fn declared_check(&self) -> DeclaredCheck {
        self.declaration.declared().as_check()
    }

    fn declared_options(&self) -> Option<DeclaredOptions> {
        Some(self.declaration.options.declared())
    }

    fn is_project_rule(&self) -> bool {
        false
    }

    fn run_in_ban_mode(
        &self,
        path: &Path,
        parsed: &ParsedFile,
        _project: Option<&ProjectContext<'_>>,
        overrides: Option<&RuleOverrides>,
    ) -> Vec<Diagnostic> {
        let banned = Self {
            declaration: Declaration {
                options: RuleOptions {
                    enforcement_mode: self
                        .declaration
                        .options
                        .enforcement_mode
                        .map(|_| LanguageDefaults::new(EnforcementMode::Ban, &[])),
                    ..self.declaration.options
                },
                ..self.declaration
            },
            ..*self
        };
        banned.check_file(path, parsed, overrides)
    }
}

impl<Options, Examples> TestableCodeRule for ProjectCodeRule<Options, Examples>
where
    Options: OptionsDeclaration,
    Examples: Copy + Into<DeclaredExamples>,
{
    fn declared_check(&self) -> DeclaredCheck {
        self.declaration.declared().as_check()
    }

    fn declared_options(&self) -> Option<DeclaredOptions> {
        Some(self.declaration.options.declared())
    }

    fn is_project_rule(&self) -> bool {
        true
    }

    fn run_in_ban_mode(
        &self,
        path: &Path,
        parsed: &ParsedFile,
        project: Option<&ProjectContext<'_>>,
        overrides: Option<&RuleOverrides>,
    ) -> Vec<Diagnostic> {
        let project = project.expect("ProjectCodeRule test execution requires a ProjectContext");
        let banned = Self {
            declaration: Declaration {
                options: RuleOptions {
                    enforcement_mode: self
                        .declaration
                        .options
                        .enforcement_mode
                        .map(|_| LanguageDefaults::new(EnforcementMode::Ban, &[])),
                    ..self.declaration.options
                },
                ..self.declaration
            },
            ..*self
        };
        banned.check_file(path, parsed, project, overrides)
    }
}

impl TestableCodeRule for ArchitectureRule {
    fn declared_check(&self) -> DeclaredCheck {
        self.declaration.declared()
    }

    fn declared_options(&self) -> Option<DeclaredOptions> {
        None
    }

    fn is_project_rule(&self) -> bool {
        true
    }

    fn run_in_ban_mode(
        &self,
        path: &Path,
        parsed: &ParsedFile,
        project: Option<&ProjectContext<'_>>,
        overrides: Option<&RuleOverrides>,
    ) -> Vec<Diagnostic> {
        assert!(
            overrides.is_none(),
            "ArchitectureRule `{}` does not accept per-rule overrides",
            self.name()
        );
        let project = project.expect("ArchitectureRule test execution requires a ProjectContext");
        self.check_file(path, parsed, project)
    }
}

/// Input specification for a `pass` entry in [`rule_test!`].
#[derive(Debug, Clone, Copy)]
pub enum PassCaseInput<'a> {
    /// A single standalone snippet.
    Single(&'a str),
    /// A multi-file virtual project `[(relative_path, content), ...]`; all matching files must pass.
    Project(&'a [(&'a str, &'a str)]),
}

/// Expected properties of the single diagnostic emitted by a [`rule_test!`] or
/// [`command_rule_test!`] `fail` case.
#[derive(Debug, Clone, Copy)]
pub struct FailExpectation<'a> {
    /// Expected flagged source slice (defaults to the trimmed snippet or command when `None`).
    pub span: Option<&'a str>,
    /// Required non-empty substring of `diagnostic.message.summary`, if specified.
    pub summary: Option<&'a str>,
    /// Required non-empty substring of `diagnostic.message.suggestion`, if specified.
    pub suggestion: Option<&'a str>,
}

impl FailExpectation<'_> {
    /// Empty expectation that checks only the default trimmed source span.
    pub const EMPTY: Self = Self {
        span: None,
        summary: None,
        suggestion: None,
    };
}

/// Input specification for a `fail` entry in [`rule_test!`].
#[derive(Debug, Clone, Copy)]
pub enum FailCaseInput<'a> {
    /// A single standalone snippet expected to produce one diagnostic.
    Single {
        /// Source text of the snippet.
        code: &'a str,
        /// Expected flagged span and optional summary/suggestion substrings.
        expectation: FailExpectation<'a>,
    },
    /// A multi-file virtual project expected to produce one diagnostic on `target_path` and zero
    /// diagnostics on every sibling file.
    Project {
        /// Virtual project files `[(relative_path, content), ...]`.
        files: &'a [(&'a str, &'a str)],
        /// Relative path of the file expected to report the diagnostic.
        target_path: &'a str,
        /// Expected flagged span on `target_path` and optional summary/suggestion substrings.
        expectation: FailExpectation<'a>,
    },
}

/// Executes a [`TestableCodeRule`] in `ban` mode on a single snippet `source` (`filename`).
///
/// # Panics
/// Panics if `filename` does not have a recognized file extension (`.py` or `.rs`) or if `source`
/// has a syntax error.
#[must_use]
#[track_caller]
pub fn run_code_rule<R: TestableCodeRule>(
    rule: &R,
    source: &str,
    filename: &str,
    overrides: Option<&RuleOverrides>,
) -> Vec<Diagnostic> {
    let declared = rule.declared_check();
    let relative_path = Path::new(filename);
    let lang = Language::from_path(relative_path).unwrap_or_else(|| {
        panic!("run_code_rule: unsupported extension in test file '{filename}'")
    });
    let parsed = ParsedFile::new(source, lang);
    assert!(
        !parsed.has_syntax_error(),
        "run_code_rule [{}] ({lang:?}): test snippet has a syntax error:\n{source}",
        declared.name.0,
    );
    if !rule.is_project_rule() {
        return rule.run_in_ban_mode(relative_path, &parsed, None, overrides);
    }
    let root = Path::new(MemoryFileSource::VIRTUAL_ROOT);
    let memory = MemoryFileSource::from_relative_files(root, &[(filename, source)]);
    let full_path = root.join(filename);
    let layout = ProjectLayout::discover(root, &memory, &[]);
    let index = ProjectIndex::new(layout, &memory);
    index.seed_from_parsed(&full_path, &parsed);
    let context = ProjectContext::new(&index);
    rule.run_in_ban_mode(&full_path, &parsed, Some(&context), overrides)
}

/// Builds a [`RuleOverrides`] setting `banned` to `entries` on `rule`, or `None` when `entries`
/// is empty.
///
/// # Panics
/// Panics if `entries` is non-empty and `rule` does not declare a `banned` list option.
#[must_use]
#[track_caller]
pub fn banned_list_overrides<R: TestableCodeRule>(
    rule: &R,
    entries: &[&str],
) -> Option<RuleOverrides> {
    if entries.is_empty() {
        return None;
    }
    let declared = rule.declared_check();
    let options = rule
        .declared_options()
        .unwrap_or_else(|| panic!("rule `{}` declares no options", declared.name));
    let items: Vec<toml::Value> = entries
        .iter()
        .map(|entry| toml::Value::String((*entry).to_owned()))
        .collect();
    let mut table = toml::Table::new();
    table.insert("banned".to_owned(), toml::Value::Array(items));
    Some(
        RuleOverrides::parse(
            declared.name.0,
            &options,
            declared.languages,
            &toml::Value::Table(table),
        )
        .expect("banned_list_overrides must be valid for rule"),
    )
}

/// Formats a list of diagnostics to a clean, human-readable simplified snapshot string.
#[must_use]
pub fn format_diagnostics_for_test(diagnostics: &[Diagnostic]) -> String {
    let mut sorted_diags = diagnostics.to_vec();
    sorted_diags.sort_unstable();

    let mut output = String::new();
    for diagnostic in &sorted_diags {
        let _ = writeln!(
            output,
            "[{}] Line {}, Col {}: {}",
            diagnostic.rule_name,
            diagnostic.location.line,
            diagnostic.location.column,
            diagnostic.message.summary
        );
    }
    output
}

const UNKNOWN_REVISION_PREFIX: &str = "unknown revision";

/// In-memory [`JjClient`] fake for [`command_rule_test!`].
#[derive(Debug, Default)]
pub struct FakeJjClient {
    commits: std::collections::HashMap<String, Vec<crate::command_lint::vcs::CommitSummary>>,
}

impl FakeJjClient {
    /// Creates a [`FakeJjClient`] populated with `entries`, grouping repeated keys in order.
    #[must_use]
    pub fn from_entries(entries: &[(&str, crate::command_lint::vcs::CommitSummary)]) -> Self {
        let mut commits: std::collections::HashMap<
            String,
            Vec<crate::command_lint::vcs::CommitSummary>,
        > = std::collections::HashMap::new();
        for (revision, summary) in entries {
            commits
                .entry((*revision).to_owned())
                .or_default()
                .push(summary.clone());
        }
        Self { commits }
    }

    fn resolve_top_level_union(
        &self,
        revset: &str,
    ) -> Result<Vec<crate::command_lint::vcs::CommitSummary>, String> {
        let mut branches = Vec::new();
        let mut depth = 0usize;
        let mut branch_start = 0usize;
        for (index, byte) in revset.bytes().enumerate() {
            match byte {
                b'(' => depth += 1,
                b')' => depth = depth.saturating_sub(1),
                b'|' if depth == 0 => {
                    branches.push(&revset[branch_start..index]);
                    branch_start = index + 1;
                }
                _ => {}
            }
        }
        if branches.is_empty() {
            return Err(format!("{UNKNOWN_REVISION_PREFIX}: {revset}"));
        }
        branches.push(&revset[branch_start..]);

        let mut combined = Vec::new();
        let mut seen_branches = HashSet::new();
        for raw_branch in branches {
            let trimmed = Self::strip_outer_parens(raw_branch.trim());
            if !seen_branches.insert(trimmed) {
                continue;
            }
            let items = self
                .commits
                .get(trimmed)
                .ok_or_else(|| format!("{UNKNOWN_REVISION_PREFIX}: {revset}"))?;
            combined.extend(items.iter().cloned());
        }
        Ok(combined)
    }

    fn strip_outer_parens(text: &str) -> &str {
        let mut current = text.trim();
        while let Some(inner) = current
            .strip_prefix('(')
            .and_then(|rest| rest.strip_suffix(')'))
        {
            let mut depth = 0usize;
            let mut balanced = true;
            for byte in inner.bytes() {
                match byte {
                    b'(' => depth += 1,
                    b')' => {
                        if depth == 0 {
                            balanced = false;
                            break;
                        }
                        depth -= 1;
                    }
                    _ => {}
                }
            }
            if !balanced || depth != 0 {
                break;
            }
            current = inner.trim();
        }
        current
    }
}

impl JjClient for FakeJjClient {
    fn query_revisions(
        &self,
        _repo_dir: &Path,
        revset: &str,
    ) -> Result<Vec<crate::command_lint::vcs::CommitSummary>, String> {
        let normalized = Self::strip_outer_parens(revset);
        if let Some(items) = self
            .commits
            .get(revset)
            .or_else(|| self.commits.get(normalized))
        {
            return Ok(items.clone());
        }
        self.resolve_top_level_union(normalized)
    }
}

/// Executes `rule` on `command_line` in `context`, asserting that `command_line` is valid shell
/// syntax.
///
/// # Panics
/// Panics if `command_line` has a shell syntax error.
#[must_use]
#[track_caller]
pub fn run_command_rule(
    rule: &CommandRule,
    command_line: &str,
    context: &CommandContext,
    client: &dyn JjClient,
) -> Vec<Diagnostic> {
    let parsed = crate::command_lint::command::ParsedCommand::new(command_line);
    assert!(
        !parsed.has_syntax_error(),
        "run_command_rule [{}]: test command has a shell syntax error:\n{command_line}",
        rule.declaration.name.0,
    );
    let env = CommandEnv::new(client, context);
    rule.check_command(&parsed, &env)
}

/// Asserts that a single-file `pass` test case produces zero diagnostics.
///
/// # Panics
/// Panics if the rule emits any diagnostics on `code`.
#[track_caller]
pub fn assert_rule_pass<R: TestableCodeRule>(
    rule: &R,
    lang: Language,
    case_name: &str,
    code: &str,
    overrides: Option<&RuleOverrides>,
) {
    assert_rule_pass_input(
        rule,
        lang,
        case_name,
        PassCaseInput::Single(code),
        overrides,
    );
}

/// Asserts that a single-file or multi-file `pass` test case produces zero diagnostics.
///
/// # Panics
/// Panics if the rule emits any diagnostics, if a multi-file case is used on a single-file rule,
/// or if any `.py`/`.rs` file in the case has a syntax error.
#[track_caller]
pub fn assert_rule_pass_input<R: TestableCodeRule>(
    rule: &R,
    lang: Language,
    case_name: &str,
    input: PassCaseInput<'_>,
    overrides: Option<&RuleOverrides>,
) {
    let declared = rule.declared_check();
    let rule_name = declared.name.0;
    match input {
        PassCaseInput::Single(code) => {
            let filename = dummy_filename(lang);
            let diags = run_code_rule(rule, code, filename, overrides);
            assert!(
                diags.is_empty(),
                indoc::indoc! {"
                    rule_test! [{}] ({:?}) PASS case '{}' failed:
                    Expected 0 diagnostics, got {}:
                    {}
                    Source:
                    {}"},
                rule_name,
                lang,
                case_name,
                diags.len(),
                format_diagnostics_for_test(&diags),
                code,
            );
        }
        PassCaseInput::Project(files) => {
            assert!(
                rule.is_project_rule(),
                "rule_test! [{rule_name}] ({lang:?}) PASS case '{case_name}': multi-file `{{ ... }}` cases are only valid on `ProjectCodeRule`s"
            );
            let parsed_files = validate_and_parse_project_files(rule_name, lang, case_name, files);
            let root = Path::new(MemoryFileSource::VIRTUAL_ROOT);
            let memory = MemoryFileSource::from_relative_files(root, files);
            let index = build_virtual_project_index(root, &memory, rule_name, lang, case_name);
            for (relative_path, parsed) in &parsed_files {
                index.seed_from_parsed(&root.join(relative_path), parsed);
            }
            let context = ProjectContext::new(&index);
            let mut checked_any = false;
            for (relative_path, parsed) in &parsed_files {
                if Language::from_path(Path::new(relative_path)) != Some(lang) {
                    continue;
                }
                checked_any = true;
                let full_path = root.join(relative_path);
                let diags = rule.run_in_ban_mode(&full_path, parsed, Some(&context), overrides);
                assert!(
                    diags.is_empty(),
                    indoc::indoc! {"
                        rule_test! [{}] ({:?}) PASS case '{}' failed on '{}':
                        Expected 0 diagnostics, got {}:
                        {}"},
                    rule_name,
                    lang,
                    case_name,
                    relative_path,
                    diags.len(),
                    format_diagnostics_for_test(&diags),
                );
            }
            if let Some(error) = index.architecture_error() {
                panic!(
                    "rule_test! [{rule_name}] ({lang:?}) PASS case '{case_name}': invalid project architecture: {error}"
                );
            }
            assert!(
                checked_any,
                "rule_test! [{rule_name}] ({lang:?}) PASS case '{case_name}': multi-file project contains no {lang:?} source files"
            );
        }
    }
}

/// How the repeated-occurrence check of a `fail` case builds the second copy of the code.
#[derive(Clone, Copy, Debug)]
pub enum RepeatCheck {
    /// The second copy is the code unchanged.
    SameCode,
    /// The second copy's literals that are not self-explanatory get new values, so each copy
    /// forms its own groups in rules that group equal literals across the file
    /// (`repeated-literal`).
    DistinctLiterals,
    /// Skip repeating the file when duplicating its content produces an invalid project
    /// declaration (such as repeating a `define_architecture!` block in `src/architecture.rs`).
    /// Rules using this variant must include a dedicated multi-occurrence unit test instead.
    Skip,
}

/// Asserts that a single-file `fail` test case produces exactly one matching diagnostic.
///
/// # Panics
/// Panics if diagnostic count, `rule_name`, normalized AST span slice, or repeated-occurrence
/// spans do not match.
#[track_caller]
pub fn assert_rule_fail<R: TestableCodeRule>(
    rule: &R,
    lang: Language,
    case_name: &str,
    code: &str,
    expected_snippet: Option<&str>,
    repeat: RepeatCheck,
    overrides: Option<&RuleOverrides>,
) {
    assert_rule_fail_input(
        rule,
        lang,
        case_name,
        FailCaseInput::Single {
            code,
            expectation: FailExpectation {
                span: expected_snippet,
                ..FailExpectation::EMPTY
            },
        },
        repeat,
        overrides,
    );
}

/// Asserts that a single-file or multi-file `fail` test case produces exactly one matching
/// diagnostic on the target file (and zero diagnostics on sibling files) whose span and message
/// fields satisfy the case's [`FailExpectation`], plus both occurrences when the target file's
/// contents are repeated twice.
///
/// # Panics
/// Panics if diagnostic count, `rule_name`, target file, normalized AST span slice,
/// summary/suggestion substrings, comment hygiene, or repeated-occurrence spans do not match.
#[track_caller]
pub fn assert_rule_fail_input<R: TestableCodeRule>(
    rule: &R,
    lang: Language,
    case_name: &str,
    input: FailCaseInput<'_>,
    repeat: RepeatCheck,
    overrides: Option<&RuleOverrides>,
) {
    let declared = rule.declared_check();
    let rule_name = declared.name.0;
    let expectation = match input {
        FailCaseInput::Single { expectation, .. } | FailCaseInput::Project { expectation, .. } => {
            expectation
        }
    };
    validate_fail_expectation(
        &format!("rule_test! [{rule_name}] ({lang:?}) FAIL case '{case_name}'"),
        expectation,
    );
    match input {
        FailCaseInput::Single { code, expectation } => {
            let filename = dummy_filename(lang);
            let diags = run_code_rule(rule, code, filename, overrides);
            let span =
                verify_single_diagnostic(rule_name, lang, case_name, code, expectation, &diags);
            assert_no_comment_in_explanation_position(rule_name, lang, case_name, code, span.start);
            assert_every_occurrence_reported(rule, lang, case_name, code, span, repeat, overrides);
        }
        FailCaseInput::Project {
            files,
            target_path,
            expectation,
        } => {
            assert_project_fail_input(
                rule,
                lang,
                case_name,
                files,
                target_path,
                expectation,
                repeat,
                overrides,
            );
        }
    }
}

const DOCUMENTED_EXAMPLE_CASE: &str = "documented example";
const DOCUMENTED_FIX_CASE: &str = "documented fix";
const DOCUMENTED_SANDBOXED_CONTROL_CASE: &str = "documented example (sandboxed control)";
const DOCUMENTED_NO_SCRATCH_CONTROL_CASE: &str = "documented example (without scratch_dir)";

/// Asserts each of the rule's documented examples (`Example` or `ProjectExample`) exactly like a
/// `rule_test!` case.
///
/// # Panics
/// Panics as [`assert_rule_fail_input`] and [`assert_rule_pass_input`] do.
#[track_caller]
pub fn assert_documented_examples<R: TestableCodeRule>(
    rule: &R,
    repeat: RepeatCheck,
    overrides: Option<&RuleOverrides>,
) {
    let declared = rule.declared_check();
    match declared.doc.examples {
        DeclaredExamples::Code(examples) => {
            for example in examples {
                assert_rule_fail(
                    rule,
                    example.language,
                    DOCUMENTED_EXAMPLE_CASE,
                    example.flagged,
                    Some(example.flagged_span),
                    repeat,
                    overrides,
                );
                assert_rule_pass(
                    rule,
                    example.language,
                    DOCUMENTED_FIX_CASE,
                    example.fixed,
                    overrides,
                );
            }
        }
        DeclaredExamples::Project(examples) => {
            for example in examples {
                let mut flagged_files: Vec<(&str, &str)> = example.context.to_vec();
                flagged_files.push((example.path, example.flagged));
                assert_rule_fail_input(
                    rule,
                    example.language,
                    DOCUMENTED_EXAMPLE_CASE,
                    FailCaseInput::Project {
                        files: &flagged_files,
                        target_path: example.path,
                        expectation: FailExpectation {
                            span: Some(example.flagged_span),
                            ..FailExpectation::EMPTY
                        },
                    },
                    repeat,
                    overrides,
                );

                let mut fixed_files: Vec<(&str, &str)> = example.context.to_vec();
                fixed_files.push((example.path, example.fixed));
                assert_rule_pass_input(
                    rule,
                    example.language,
                    DOCUMENTED_FIX_CASE,
                    PassCaseInput::Project(&fixed_files),
                    overrides,
                );
            }
        }
        DeclaredExamples::Command(_) => {
            panic!(
                "rule_test! [{}]: code rule cannot declare CommandExample",
                declared.name.0
            );
        }
    }
}

/// Validates that the languages tested in `rule_test!` exactly match the rule's declared languages.
///
/// # Panics
/// Panics if a supported language is missing or an unsupported language is included.
#[track_caller]
pub fn assert_language_completeness<R: TestableCodeRule>(rule: &R, tested_languages: &[Language]) {
    let declared = rule.declared_check();
    let rule_name = declared.name.0;
    let supported = declared.languages;

    for lang in tested_languages {
        assert!(
            supported.contains(lang),
            "rule_test! [{rule_name}]: {lang:?} is not in the rule's languages."
        );
    }

    for lang in supported {
        assert!(
            tested_languages.contains(lang),
            "rule_test! [{rule_name}]: Rule supports {lang:?}, but it is missing from rule_test!."
        );
    }
}

/// Asserts that a command rule `pass` test case produces zero diagnostics (both standalone and
/// when repeated on two lines).
///
/// # Panics
/// Panics if `rule` emits any diagnostics on `command_line` or `"{command_line}\n{command_line}"`.
#[track_caller]
pub fn assert_command_rule_pass(
    rule: &CommandRule,
    case_name: &str,
    command_line: &str,
    context: &CommandContext,
    client: &dyn JjClient,
) {
    let rule_name = rule.declaration.name.0;
    let diagnostics = run_command_rule(rule, command_line, context, client);
    assert!(
        diagnostics.is_empty(),
        indoc::indoc! {"
            command_rule_test! [{}] PASS case '{}' failed:
            Expected 0 diagnostics, got {}:
            {}
            Command:
            {}"},
        rule_name,
        case_name,
        diagnostics.len(),
        format_diagnostics_for_test(&diagnostics),
        command_line,
    );

    let repeated = format!("{command_line}\n{command_line}");
    let repeated_diagnostics = run_command_rule(rule, &repeated, context, client);
    assert!(
        repeated_diagnostics.is_empty(),
        indoc::indoc! {"
            command_rule_test! [{}] PASS case '{}' failed when repeated:
            Expected 0 diagnostics, got {}:
            {}
            Command:
            {}"},
        rule_name,
        case_name,
        repeated_diagnostics.len(),
        format_diagnostics_for_test(&repeated_diagnostics),
        repeated,
    );
}

/// Asserts that a command rule `fail` test case produces exactly one matching diagnostic whose
/// span and message fields satisfy `expectation`, and reports both copies when `command_line` is
/// repeated on two lines.
///
/// # Panics
/// Panics if diagnostic count, `rule_name`, span slice, summary/suggestion substrings, or
/// repeated-occurrence spans do not match.
#[track_caller]
pub fn assert_command_rule_fail(
    rule: &CommandRule,
    case_name: &str,
    command_line: &str,
    expectation: FailExpectation<'_>,
    context: &CommandContext,
    client: &dyn JjClient,
) {
    let rule_name = rule.declaration.name.0;
    let case_label = format!("command_rule_test! [{rule_name}] FAIL case '{case_name}'");
    validate_fail_expectation(&case_label, expectation);
    let diagnostics = run_command_rule(rule, command_line, context, client);
    let expected_slice = expectation.span.unwrap_or(command_line).trim();

    let [diagnostic] = diagnostics.as_slice() else {
        panic!(
            indoc::indoc! {"
                command_rule_test! [{}] FAIL case '{}' diagnostic count mismatch:
                Expected exactly 1 diagnostic, got {}:
                {}
                Command:
                {}"},
            rule_name,
            case_name,
            diagnostics.len(),
            format_diagnostics_for_test(&diagnostics),
            command_line,
        );
    };

    assert_eq!(
        diagnostic.rule_name.0, rule_name,
        "command_rule_test! [{rule_name}] FAIL case '{case_name}': diagnostic rule_name '{}' does not match rule name.",
        diagnostic.rule_name.0,
    );

    let actual_slice = &command_line[diagnostic.location.span.start..diagnostic.location.span.end];
    assert_eq!(
        actual_slice, expected_slice,
        indoc::indoc! {r#"
            command_rule_test! [{}] FAIL case '{}' flagged span mismatch:
            Expected flagged slice:
            {}
            Actual flagged slice:
            {}
            (Tip: if the flagged command is a sub-span of the test line, add `=> "..."` to specify the inner slice.)"#},
        rule_name, case_name, expected_slice, actual_slice,
    );
    assert_message_matches(&case_label, diagnostic, expectation);

    let repeated = format!("{command_line}\n{command_line}");
    let second_offset = command_line.len() + 1;
    let expected_spans = [
        diagnostic.location.span.start..diagnostic.location.span.end,
        (second_offset + diagnostic.location.span.start)
            ..(second_offset + diagnostic.location.span.end),
    ];
    let actual_spans: Vec<_> = run_command_rule(rule, &repeated, context, client)
        .into_iter()
        .map(|item| item.location.span.start..item.location.span.end)
        .collect();
    assert_eq!(
        actual_spans, expected_spans,
        "command_rule_test! [{rule_name}] FAIL case '{case_name}': repeating the command twice must report both occurrences",
    );
}

/// Asserts each of the command rule's documented [`crate::rule_declaration::CommandExample`]s
/// against `client` in `context`.
///
/// When `context.sandbox_mode()` is [`SandboxMode::Bypassed`], each flagged example is also checked
/// against a sandboxed clone of `context` and must pass so the rule's `sandbox_mode()` guard stays
/// exercised. When `context.scratch_dir()` is `Some(_)`, each flagged example is likewise checked
/// with `scratch_dir` cleared and must pass.
///
/// # Panics
/// Panics as [`assert_command_rule_fail`] and [`assert_command_rule_pass`] do.
#[track_caller]
pub fn assert_command_documented_examples(
    rule: &CommandRule,
    context: &CommandContext,
    client: &dyn JjClient,
) {
    for example in rule.declaration.doc.examples {
        assert_command_rule_fail(
            rule,
            DOCUMENTED_EXAMPLE_CASE,
            example.flagged,
            FailExpectation {
                span: Some(example.flagged_span),
                ..FailExpectation::EMPTY
            },
            context,
            client,
        );
        assert_command_rule_pass(rule, DOCUMENTED_FIX_CASE, example.fixed, context, client);
        if context.sandbox_mode() == SandboxMode::Bypassed {
            let sandboxed_context = context.clone().with_sandbox_mode(SandboxMode::Sandboxed);
            assert_command_rule_pass(
                rule,
                DOCUMENTED_SANDBOXED_CONTROL_CASE,
                example.flagged,
                &sandboxed_context,
                client,
            );
        }
        if context.scratch_dir().is_some() {
            let without_scratch = context.clone().with_scratch_dir("");
            assert_command_rule_pass(
                rule,
                DOCUMENTED_NO_SCRATCH_CONTROL_CASE,
                example.flagged,
                &without_scratch,
                client,
            );
        }
    }
}

#[track_caller]
#[expect(
    clippy::too_many_arguments,
    reason = "internal harness helper forwarding test context"
)]
fn assert_project_fail_input<R: TestableCodeRule>(
    rule: &R,
    lang: Language,
    case_name: &str,
    files: &[(&str, &str)],
    target_path: &str,
    expectation: FailExpectation<'_>,
    repeat: RepeatCheck,
    overrides: Option<&RuleOverrides>,
) {
    let declared = rule.declared_check();
    let rule_name = declared.name.0;
    assert!(
        rule.is_project_rule(),
        "rule_test! [{rule_name}] ({lang:?}) FAIL case '{case_name}': multi-file `{{ ... }}` cases are only valid on `ProjectCodeRule`s"
    );
    assert_eq!(
        Language::from_path(Path::new(target_path)),
        Some(lang),
        "rule_test! [{rule_name}] ({lang:?}) FAIL case '{case_name}': target_path '{target_path}' does not match {lang:?}"
    );
    let parsed_files = validate_and_parse_project_files(rule_name, lang, case_name, files);
    let target_code = files
        .iter()
        .find_map(|&(path, content)| (path == target_path).then_some(content))
        .unwrap_or_else(|| {
            panic!(
                "rule_test! [{rule_name}] ({lang:?}) FAIL case '{case_name}': target_path '{target_path}' is missing from project files"
            )
        });
    let root = Path::new(MemoryFileSource::VIRTUAL_ROOT);
    let memory = MemoryFileSource::from_relative_files(root, files);
    let index = build_virtual_project_index(root, &memory, rule_name, lang, case_name);
    for (relative_path, parsed) in &parsed_files {
        index.seed_from_parsed(&root.join(relative_path), parsed);
    }
    let context = ProjectContext::new(&index);
    let mut target_diags = None;
    for (relative_path, parsed) in &parsed_files {
        if Language::from_path(Path::new(relative_path)) != Some(lang) {
            continue;
        }
        let full_path = root.join(relative_path);
        let diags = rule.run_in_ban_mode(&full_path, parsed, Some(&context), overrides);
        if *relative_path == target_path {
            let expected_context = crate::diagnostic::LocationContext::File(full_path);
            for diagnostic in &diags {
                assert_eq!(
                    diagnostic.location.context, expected_context,
                    "rule_test! [{rule_name}] ({lang:?}) FAIL case '{case_name}': diagnostic reported on '{}' while checking '{target_path}'",
                    diagnostic.location.context
                );
            }
            target_diags = Some(diags);
        } else {
            assert!(
                diags.is_empty(),
                indoc::indoc! {"
                    rule_test! [{}] ({:?}) FAIL case '{}' emitted unexpected diagnostics on non-target context file '{}':
                    {}"},
                rule_name,
                lang,
                case_name,
                relative_path,
                format_diagnostics_for_test(&diags),
            );
        }
    }
    if let Some(error) = index.architecture_error() {
        panic!(
            "rule_test! [{rule_name}] ({lang:?}) FAIL case '{case_name}': invalid project architecture: {error}"
        );
    }
    let diags = target_diags.expect("target_path verified present");
    let span =
        verify_single_diagnostic(rule_name, lang, case_name, target_code, expectation, &diags);
    assert_no_comment_in_explanation_position(rule_name, lang, case_name, target_code, span.start);
    assert_every_occurrence_reported_in_project(
        rule,
        lang,
        case_name,
        files,
        &parsed_files,
        target_path,
        target_code,
        span,
        repeat,
        overrides,
    );
}

#[track_caller]
fn validate_and_parse_project_files<'a>(
    rule_name: &str,
    lang: Language,
    case_name: &str,
    files: &[(&'a str, &'a str)],
) -> Vec<(&'a str, ParsedFile)> {
    assert!(
        !files.is_empty(),
        "rule_test! [{rule_name}] ({lang:?}) case '{case_name}': project file map cannot be empty"
    );
    let mut seen = HashSet::with_capacity(files.len());
    let mut parsed_files = Vec::new();
    for &(relative_path, content) in files {
        assert!(
            seen.insert(relative_path),
            "rule_test! [{rule_name}] ({lang:?}) case '{case_name}': duplicate path '{relative_path}' in project map"
        );
        let path = Path::new(relative_path);
        if let Some(file_lang) = Language::from_path(path) {
            let parsed = ParsedFile::new(content, file_lang);
            assert!(
                !parsed.has_syntax_error(),
                "rule_test! [{rule_name}] ({lang:?}) case '{case_name}': file '{relative_path}' has a syntax error:\n{content}",
            );
            parsed_files.push((relative_path, parsed));
        } else if path.extension().is_some_and(|extension| extension == "pyi") {
            let parsed = ParsedFile::new(content, Language::Python);
            assert!(
                !parsed.has_syntax_error(),
                "rule_test! [{rule_name}] ({lang:?}) case '{case_name}': stub file '{relative_path}' has a syntax error:\n{content}",
            );
            parsed_files.push((relative_path, parsed));
        } else if relative_path == CONFIG_FILE_NAME
            && let Err(error) = ProjectConfig::from_toml_str(content)
        {
            panic!(
                "rule_test! [{rule_name}] ({lang:?}) case '{case_name}': invalid {relative_path}: {error}\n{content}"
            );
        }
    }
    parsed_files
}

#[track_caller]
fn verify_single_diagnostic(
    rule_name: &str,
    lang: Language,
    case_name: &str,
    code: &str,
    expectation: FailExpectation<'_>,
    diags: &[Diagnostic],
) -> std::ops::Range<usize> {
    let expected_slice = expectation.span.unwrap_or(code).trim();
    let [diagnostic] = diags else {
        panic!(
            indoc::indoc! {"
                rule_test! [{}] ({:?}) FAIL case '{}' diagnostic count mismatch:
                Expected exactly 1 diagnostic, got {}:
                {}
                Source:
                {}"},
            rule_name,
            lang,
            case_name,
            diags.len(),
            format_diagnostics_for_test(diags),
            code,
        );
    };

    assert_eq!(
        diagnostic.rule_name.0, rule_name,
        "rule_test! [{rule_name}] ({lang:?}) FAIL case '{case_name}': diagnostic rule_name '{}' does not match rule name.",
        diagnostic.rule_name.0
    );

    let raw_slice = &code[diagnostic.location.span.start..diagnostic.location.span.end];
    let actual_slice = normalize_span_indentation(code, diagnostic.location.span.start, raw_slice);
    assert_eq!(
        actual_slice, expected_slice,
        indoc::indoc! {r##"
            rule_test! [{}] ({:?}) FAIL case '{}' flagged span mismatch:
            Expected flagged slice:
            {}
            Actual flagged slice:
            {}
            (Tip: if the flagged AST node is a sub-expression of the test code, add `=> r#"..."#` to specify the inner slice.)"##},
        rule_name, lang, case_name, expected_slice, actual_slice,
    );
    let case_label = format!("rule_test! [{rule_name}] ({lang:?}) FAIL case '{case_name}'");
    assert_message_matches(&case_label, diagnostic, expectation);

    diagnostic.location.span.start..diagnostic.location.span.end
}

/// Repeats `code` twice in one file and asserts the rule flags the same span in both copies,
/// so a rule that stops after its first match cannot pass.
#[track_caller]
fn assert_every_occurrence_reported<R: TestableCodeRule>(
    rule: &R,
    lang: Language,
    case_name: &str,
    code: &str,
    span: std::ops::Range<usize>,
    repeat: RepeatCheck,
    overrides: Option<&RuleOverrides>,
) {
    let declared = rule.declared_check();
    let rule_name = declared.name.0;
    let Some(second_copy) = build_second_copy(rule_name, lang, case_name, code, repeat) else {
        return;
    };
    let repeated = format!("{code}\n{second_copy}");
    let offset = code.len() + 1;
    let diags = run_code_rule(rule, &repeated, dummy_filename(lang), overrides);
    assert_repeated_spans(rule_name, lang, case_name, &repeated, &diags, span, offset);
}

#[track_caller]
#[expect(
    clippy::too_many_arguments,
    reason = "internal harness helper forwarding test context"
)]
fn assert_every_occurrence_reported_in_project<R: TestableCodeRule>(
    rule: &R,
    lang: Language,
    case_name: &str,
    files: &[(&str, &str)],
    parsed_files: &[(&str, ParsedFile)],
    target_path: &str,
    target_code: &str,
    span: std::ops::Range<usize>,
    repeat: RepeatCheck,
    overrides: Option<&RuleOverrides>,
) {
    let declared = rule.declared_check();
    let rule_name = declared.name.0;
    let Some(second_copy) = build_second_copy(rule_name, lang, case_name, target_code, repeat)
    else {
        return;
    };
    let repeated = format!("{target_code}\n{second_copy}");
    let offset = target_code.len() + 1;

    let repeated_entries: Vec<(&str, &str)> = files
        .iter()
        .map(|&(path, content)| {
            if path == target_path {
                (path, repeated.as_str())
            } else {
                (path, content)
            }
        })
        .collect();
    let root = Path::new(MemoryFileSource::VIRTUAL_ROOT);
    let memory = MemoryFileSource::from_relative_files(root, &repeated_entries);
    let index = build_virtual_project_index(root, &memory, rule_name, lang, case_name);
    for (relative_path, parsed) in parsed_files {
        if *relative_path != target_path {
            index.seed_from_parsed(&root.join(relative_path), parsed);
        }
    }
    let full_target = root.join(target_path);
    let parsed_target = ParsedFile::new(&repeated, lang);
    assert!(
        !parsed_target.has_syntax_error(),
        "rule_test! [{rule_name}] ({lang:?}) FAIL case '{case_name}': repeated target '{target_path}' has a syntax error:\n{repeated}",
    );
    index.seed_from_parsed(&full_target, &parsed_target);
    if let Some(error) = index.architecture_error() {
        panic!(
            "rule_test! [{rule_name}] ({lang:?}) FAIL case '{case_name}' has an invalid architecture configuration on repeat check: {error}"
        );
    }
    let context = ProjectContext::new(&index);
    let diags = rule.run_in_ban_mode(&full_target, &parsed_target, Some(&context), overrides);
    assert_repeated_spans(rule_name, lang, case_name, &repeated, &diags, span, offset);
}

#[track_caller]
fn build_virtual_project_index<'a>(
    root: &Path,
    memory: &'a MemoryFileSource,
    rule_name: &str,
    lang: Language,
    case_name: &str,
) -> ProjectIndex<'a> {
    ProjectIndex::discover_with_config(root, memory, &ProjectConfig::default()).unwrap_or_else(
        |error| {
            panic!(
                "rule_test! [{rule_name}] ({lang:?}) case '{case_name}': invalid {CONFIG_FILE_NAME}: {error}",
            )
        },
    )
}

#[track_caller]
fn build_second_copy(
    rule_name: &str,
    lang: Language,
    case_name: &str,
    code: &str,
    repeat: RepeatCheck,
) -> Option<String> {
    match repeat {
        RepeatCheck::SameCode => Some(code.to_owned()),
        RepeatCheck::DistinctLiterals => Some(with_distinct_literals(code, lang).unwrap_or_else(
            |reason| {
                panic!(
                    indoc::indoc! {"
                        rule_test! [{}] ({:?}) FAIL case '{}': cannot give the second copy distinct literals ({}); rename a literal in this case.
                        Source:
                        {}"},
                    rule_name, lang, case_name, reason, code
                )
            },
        )),
        RepeatCheck::Skip => None,
    }
}

#[track_caller]
fn assert_repeated_spans(
    rule_name: &str,
    lang: Language,
    case_name: &str,
    repeated_source: &str,
    diags: &[Diagnostic],
    span: std::ops::Range<usize>,
    offset: usize,
) {
    let mut actual: Vec<_> = diags
        .iter()
        .map(|diagnostic| diagnostic.location.span.start..diagnostic.location.span.end)
        .collect();
    actual.sort_unstable_by_key(|range| (range.start, range.end));
    let expected = vec![span.clone(), span.start + offset..span.end + offset];
    assert_eq!(
        actual,
        expected,
        indoc::indoc! {"
            rule_test! [{}] ({:?}) FAIL case '{}' did not report every occurrence when the code is repeated twice in one file:
            {}
            Source:
            {}"},
        rule_name,
        lang,
        case_name,
        format_diagnostics_for_test(diags),
        repeated_source,
    );
}

/// Returns `code` with every literal that is not self-explanatory rewritten in place, with the
/// same byte length, to a value absent from `code`; `Err` when equal literals would no longer be
/// equal, distinct ones no longer distinct, or a rewrite no longer parses (binary and octal
/// digits, equal values spelled differently such as `0xFF` and `255`).
///
/// A string toggles the case of its first unescaped ASCII letter, or changes its first digit;
/// a number changes its first digit after the sign and base prefix (see [`changed_digit`]).
fn with_distinct_literals(code: &str, lang: Language) -> Result<String, String> {
    let original = ParsedFile::new(code, lang);
    let original_occurrences = collect_literal_occurrences(&original);
    let mut rewritten = code.to_owned();
    for occurrence in original_occurrences
        .iter()
        .filter(|occurrence| !is_self_explanatory_literal(&occurrence.value))
    {
        let text = occurrence.node.text();
        let offset = character_to_change(&text, &occurrence.value)
            .ok_or_else(|| format!("no ASCII letter or digit to change in `{text}`"))?;
        let position = occurrence.node.span().start + offset;
        let current = char::from(code.as_bytes()[position]);
        let replacement = match occurrence.value {
            LiteralValue::Str(_) | LiteralValue::Bytes(_) if current.is_ascii_lowercase() => {
                current.to_ascii_uppercase()
            }
            LiteralValue::Str(_) | LiteralValue::Bytes(_) if current.is_ascii_uppercase() => {
                current.to_ascii_lowercase()
            }
            _ => changed_digit(current),
        };
        rewritten.replace_range(position..=position, &replacement.to_string());
    }

    let new_file = ParsedFile::new(&rewritten, lang);
    let old_values: Vec<&LiteralValue> = original_occurrences
        .iter()
        .map(|occurrence| &occurrence.value)
        .collect();
    let new_values: Vec<LiteralValue> = collect_literal_occurrences(&new_file)
        .into_iter()
        .map(|occurrence| occurrence.value)
        .collect();
    if new_file.has_syntax_error() || new_values.len() != old_values.len() {
        return Err("a rewritten literal no longer parses as a literal".to_owned());
    }
    for (index, (old, new)) in old_values.iter().zip(&new_values).enumerate() {
        if !is_self_explanatory_literal(old) && old_values.contains(&new) {
            return Err(format!("the new value {new:?} already appears in the case"));
        }
        for (other_old, other_new) in old_values.iter().zip(&new_values).skip(index + 1) {
            if (old == other_old) != (new == other_new) {
                return Err(format!(
                    "{old:?} and {other_old:?} no longer compare as before"
                ));
            }
        }
    }
    Ok(rewritten)
}

/// Returns the byte offset, within a literal's source `text`, of the character to change: the
/// first unescaped ASCII letter or digit after a string's opening quote, or the first digit of
/// a number after its sign and base prefix.
fn character_to_change(text: &str, value: &LiteralValue) -> Option<usize> {
    match value {
        LiteralValue::Str(_) | LiteralValue::Bytes(_) => {
            let content_start = text.find(['"', '\''])?;
            let mut is_escaped = false;
            text[content_start..]
                .char_indices()
                .find_map(|(index, character)| {
                    let is_candidate = !is_escaped && character.is_ascii_alphanumeric();
                    is_escaped = !is_escaped && character == '\\';
                    is_candidate.then_some(content_start + index)
                })
        }
        LiteralValue::Int(_) | LiteralValue::Float(_) => {
            let unsigned_start = text.find(|character: char| character.is_ascii_digit())?;
            let prefix = text
                .get(unsigned_start..unsigned_start + 2)
                .unwrap_or_default();
            let is_hex = prefix.eq_ignore_ascii_case("0x");
            let has_base_prefix = is_hex
                || ["0o", "0b"]
                    .iter()
                    .any(|base| prefix.eq_ignore_ascii_case(base));
            let digits_start = unsigned_start + if has_base_prefix { 2 } else { 0 };
            let in_digits = text[digits_start..].find(|character: char| {
                if is_hex {
                    character.is_ascii_hexdigit()
                } else {
                    character.is_ascii_digit()
                }
            })?;
            Some(digits_start + in_digits)
        }
    }
}

/// Returns a different digit: a decimal digit moves into `3..=9` so the number never becomes
/// self-explanatory (`0`/`1`/`2` and `9` become `3`, others increment), and a hex letter swaps
/// within its pair (`a`/`b`, `c`/`d`, `e`/`f`).
fn changed_digit(digit: char) -> char {
    match digit {
        '0'..='2' | '9' => '3',
        '3'..='8' | 'a' | 'c' | 'e' | 'A' | 'C' | 'E' => char::from(digit as u8 + 1),
        'b' | 'd' | 'f' | 'B' | 'D' | 'F' => char::from(digit as u8 - 1),
        _ => unreachable!("`{digit}` is not a hex digit"),
    }
}

/// Asserts that no comment in a `fail` case sits where `require-explanation` looks for one:
/// above the snippet's first line of code, on the flagged line, or on the line above it.
///
/// Every case runs in `ban` mode, where comments never change the verdict, so such a comment
/// cannot test the rule: it only restates framework behaviour (`semantic::comments` tests it)
/// and makes the case look like it checks something it does not. Comments inside the flagged
/// construct, which test the rule's parsing, stay allowed. Known gap: a comment on another line
/// of a multi-line statement header, which `require-explanation` also reads, is not rejected.
#[track_caller]
fn assert_no_comment_in_explanation_position(
    rule_name: &str,
    lang: Language,
    case_name: &str,
    code: &str,
    flagged_start: usize,
) {
    let line_of = |offset: usize| code[..offset].matches('\n').count();
    let flagged_line = line_of(flagged_start);
    let parsed = ParsedFile::new(code, lang);
    let comments = collect_comment_nodes(&parsed);
    let mut without_comments = code.as_bytes().to_vec();
    for comment in &comments {
        let span = comment.span();
        without_comments[span.start..span.end].fill(b' ');
    }
    let first_code_line = line_of(
        without_comments
            .iter()
            .position(|byte| !byte.is_ascii_whitespace())
            .unwrap_or(0),
    );
    for comment in comments {
        let comment_line = line_of(comment.span().start);
        assert!(
            comment_line >= first_code_line
                && comment_line != flagged_line
                && comment_line + 1 != flagged_line,
            indoc::indoc! {r#"
                rule_test! [{}] ({:?}) FAIL case '{}': comment `{}` sits where `require-explanation` reads explanations; cases run in `ban` mode, so it cannot affect the verdict. Test explanation handling in `semantic::comments`, not in a rule (see `rule_test!` "Writing cases").
                Source:
                {}"#},
            rule_name,
            lang,
            case_name,
            comment.text(),
            code,
        );
    }
}

/// Strips the enclosing line's leading indentation from lines `2..N` of a multiline AST slice
/// so expected snippets written with `indoc!` match regardless of surrounding block nesting.
fn normalize_span_indentation(code: &str, span_start: usize, raw_slice: &str) -> String {
    let line_start = code[..span_start].rfind('\n').map_or(0, |pos| pos + 1);
    let base_indent = code[line_start..span_start]
        .bytes()
        .take_while(|byte| *byte == b' ')
        .count();
    if base_indent == 0 || !raw_slice.contains('\n') {
        return raw_slice.to_string();
    }
    let mut lines = raw_slice.split('\n');
    let mut normalized = String::with_capacity(raw_slice.len());
    if let Some(first) = lines.next() {
        normalized.push_str(first);
    }
    for line in lines {
        normalized.push('\n');
        let strip = line
            .bytes()
            .take(base_indent)
            .take_while(|byte| *byte == b' ')
            .count();
        normalized.push_str(&line[strip..]);
    }
    normalized
}

#[track_caller]
fn validate_fail_expectation(case_label: &str, expectation: FailExpectation<'_>) {
    if let Some(expected_summary) = expectation.summary {
        assert!(
            !expected_summary.trim().is_empty(),
            "{case_label}: expected summary substring must not be empty",
        );
    }
    if let Some(expected_suggestion) = expectation.suggestion {
        assert!(
            !expected_suggestion.trim().is_empty(),
            "{case_label}: expected suggestion substring must not be empty",
        );
    }
}

#[track_caller]
fn assert_message_matches(
    case_label: &str,
    diagnostic: &Diagnostic,
    expectation: FailExpectation<'_>,
) {
    if let Some(raw_summary) = expectation.summary {
        let expected_summary = raw_summary.trim_end_matches(['\r', '\n']);
        assert!(
            diagnostic.message.summary.contains(expected_summary),
            indoc::indoc! {"
                {} summary substring mismatch:
                Expected summary to contain:
                {}
                Actual summary:
                {}"},
            case_label,
            expected_summary,
            diagnostic.message.summary,
        );
    }
    if let Some(raw_suggestion) = expectation.suggestion {
        let expected_suggestion = raw_suggestion.trim_end_matches(['\r', '\n']);
        assert!(
            diagnostic.message.suggestion.contains(expected_suggestion),
            indoc::indoc! {"
                {} suggestion substring mismatch:
                Expected suggestion to contain:
                {}
                Actual suggestion:
                {}"},
            case_label,
            expected_suggestion,
            diagnostic.message.suggestion,
        );
    }
}

fn dummy_filename(lang: Language) -> &'static str {
    match lang {
        Language::Python => "test.py",
        Language::Rust => "test.rs",
    }
}

/// Shared [`FailExpectation`] constructor for [`rule_test!`] and [`command_rule_test!`].
///
/// Uses an exact 3-field struct-literal arm before the general `..EMPTY` arm so supplying all
/// three fields avoids `clippy::needless_update` while duplicate fields remain a compile error
/// (`E0062`).
macro_rules! fail_expectation {
    () => {
        $crate::test_utils::FailExpectation::EMPTY
    };
    ($snippet:literal) => {
        $crate::test_utils::FailExpectation {
            span: Some(indoc::indoc! { $snippet }),
            ..$crate::test_utils::FailExpectation::EMPTY
        }
    };
    ({ $f1:ident : $v1:literal, $f2:ident : $v2:literal, $f3:ident : $v3:literal $(,)? }) => {
        $crate::test_utils::FailExpectation {
            $f1: Some(indoc::indoc! { $v1 }),
            $f2: Some(indoc::indoc! { $v2 }),
            $f3: Some(indoc::indoc! { $v3 }),
        }
    };
    ({ $( $field:ident : $val:literal ),+ $(,)? }) => {
        $crate::test_utils::FailExpectation {
            $( $field: Some(indoc::indoc! { $val }), )+
            ..$crate::test_utils::FailExpectation::EMPTY
        }
    };
}
pub(crate) use fail_expectation;

/// Declarative macro generating the complete `#[cfg(test)] mod tests` suite for a [`CodeRule`]
/// or [`ProjectCodeRule`].
///
/// Every rule file ends with one invocation; bespoke `#[test]` / `#[rstest]` functions and
/// hand-written `mod tests` blocks in rule files are rejected by `tests/registry.rs`:
/// ```rust,ignore
/// #[cfg(test)]
/// crate::test_utils::rule_test!(SLEEP_IN_TESTS, {
///     Python => {
///         pass: [injected_clock => "fake_clock.sleep(10)"],
///         fail: [
///             time_sleep => "time.sleep(1)",
///             inside_a_test => "
///                 def test_retry():
///                     time.sleep(1)
///             " => "time.sleep(1)",
///         ],
///     },
///     Rust => { /* one block per declared language */ },
/// });
/// ```
///
/// # What it generates
///
/// - A `pass` / `fail` `#[rstest]` case per entry, named after it.
/// - `language_completeness`: every language in the rule's declaration has a block.
/// - `documented_examples`: the doc's [`crate::rule_declaration::Example`]s or
///   [`crate::rule_declaration::ProjectExample`]s, checked by [`assert_documented_examples`].
///
/// # How a `fail` case is checked
///
/// - It must produce exactly one diagnostic. Multi-node cases are not supported; known cases
///   that would need them are nested flagged constructs (a `def` inside a nested `def` in
///   `nested-function`) and rules reporting every occurrence inside one node. Per-scope
///   aggregation fits when each case sits in its own scope (`repeated-index-access`).
/// - Without `=> ...`, the whole snippet must be the flagged node. With `=> r#"..."#`, the finding
///   must span exactly that inner slice (because `rule_test!` compares the flagged slice text
///   rather than its byte offset, a case asserting *which* of two occurrences is flagged must
///   spell the two occurrences differently, such as `'fast mode'` vs. `"fast mode"` or `404u16`
///   vs. `404`). With `=> { span: "...", summary: "...", suggestion: "..." }` (or `("path", { ... })`
///   for multi-file project cases), `span` defaults to the trimmed snippet when omitted, and
///   `summary` / `suggestion` assert non-empty substring containment on the emitted diagnostic.
///   Leading indentation of lines `2..N` is normalized,
///   so the slice can be written as a clean `indoc!` string.
/// - The code is also run repeated twice in one file and must report both occurrences, so
///   a rule that stops after its first match (`find` instead of `find_all`, early `return`,
///   stray `break`) fails.
/// - Rules grouping equal literals across the file pass `repeat: DistinctLiterals`
///   ([`RepeatCheck`]): the second copy's literals get new values, so each copy forms its own
///   groups and the check stays as strict. Write `rule_test!(RULE, repeat: DistinctLiterals, { ... })`.
///   The case panics when no such rewrite exists (equal values spelled differently such as
///   `0xFF` and `255`, binary or octal digits); unit-test those values on the `ast` helper.
/// - Rules with an empty default `banned` [`crate::rule_declaration::ListOption`] pass
///   `banned: &["..."]` so cases and documented examples run with an active deny list:
///   `rule_test!(RULE, banned: &["..."], { ... })`.
///
/// # Writing cases
///
/// - At minimum: the core antipattern (`fail`) and the canonical fix from the template's
///   suggestion (`pass`).
/// - One behaviour per case (one banned pattern, one exemption, one construct), named after
///   it, so a failing case name pinpoints the regression.
/// - An exemption `pass` case must be flagged if the exemption were removed.
/// - An accepted false negative is a `pass` case named `known_gap_*` with a `ROADMAP.md`
///   entry, so fixing it forces the case to be updated.
/// - Test the rule, never the framework. Every case runs in `ban` mode (via [`run_code_rule`]),
///   so an explanation comment never excuses a `pass` case and never matters in a `fail`
///   case. No case may depend on behaviour the rule does not implement: enforcement modes,
///   explanation comments (`require-explanation`, including which comments count, such as
///   Rust doc comments not counting), `omni:ignore` suppressions, option parsing or
///   per-language resolution. Such a case is vacuous: it passes whatever the framework does,
///   so it guards nothing while claiming to. Those behaviours are tested once, next to their
///   code (`code_lint::contract`, `semantic::comments`, `code_lint::suppression`,
///   `rule_declaration`). A `fail` case with a comment above its code, on the flagged line or
///   on the line above it is rejected (`assert_no_comment_in_explanation_position`); a comment
///   elsewhere inside the construct is fine if it is necessary to test the rule's parsing.
///   Do not snapshot template prose: `tests/registry.rs` checks templates, and snapshots are
///   reserved for CLI output (`tests/cli.rs`).
/// - When a case cannot be expressed (e.g. a module-level construct broken by the
///   repeated-occurrence check), unit-test the `ast` / `semantic` helper that computes the
///   fact. Change the harness only for a whole class of rules, with a guardrail so the
///   change cannot hide regressions.
macro_rules! rule_test {
    (@pass_input { $( $rel_path:literal => $file_code:literal ),+ $(,)? }) => {
        $crate::test_utils::PassCaseInput::Project(&[
            $( ($rel_path, indoc::indoc! { $file_code }) ),+
        ])
    };
    (@pass_input $code:literal) => {
        $crate::test_utils::PassCaseInput::Single(indoc::indoc! { $code })
    };
    (@fail_input { $( $rel_path:literal => $file_code:literal ),+ $(,)? }, ( $target_path:literal, $expectation:tt $(,)? )) => {
        $crate::test_utils::FailCaseInput::Project {
            files: &[ $( ($rel_path, indoc::indoc! { $file_code }) ),+ ],
            target_path: $target_path,
            expectation: $crate::test_utils::fail_expectation!($expectation),
        }
    };
    (@fail_input $code:literal $( , $expectation:tt )?) => {
        $crate::test_utils::FailCaseInput::Single {
            code: indoc::indoc! { $code },
            expectation: $crate::test_utils::fail_expectation!($( $expectation )?),
        }
    };
    ($rule:expr, repeat: $repeat:ident, { $($body:tt)* }) => {
        $crate::test_utils::rule_test!(tests: $rule, repeat: $repeat, banned: &[], { $($body)* });
    };
    ($rule:expr, banned: &[ $( $banned_entry:expr ),+ $(,)? ], { $($body:tt)* }) => {
        $crate::test_utils::rule_test!(
            tests: $rule,
            repeat: SameCode,
            banned: &[ $( $banned_entry ),+ ],
            { $($body)* }
        );
    };
    ($rule:expr, { $($body:tt)* }) => {
        $crate::test_utils::rule_test!(tests: $rule, repeat: SameCode, banned: &[], { $($body)* });
    };
    ($mod_name:ident : $rule:expr, { $($body:tt)* }) => {
        $crate::test_utils::rule_test!(
            $mod_name: $rule,
            repeat: SameCode,
            banned: &[],
            { $($body)* }
        );
    };
    (
        $mod_name:ident : $rule:expr,
        repeat: $repeat:ident,
        banned: &[ $( $banned_entry:expr ),* $(,)? ],
        {
            $(
                $lang:ident => {
                    pass: [
                        $( $pass_name:ident => $pass_spec:tt ),+ $(,)?
                    ],
                    fail: [
                        $( $fail_name:ident => $fail_spec:tt $( => $fail_target:tt )? ),+ $(,)?
                    ] $(,)?
                }
            ),+ $(,)?
        }
    ) => {
        mod $mod_name {
            use super::*;

            fn test_overrides() -> Option<$crate::rule_declaration::RuleOverrides> {
                $crate::test_utils::banned_list_overrides(&$rule, &[ $( $banned_entry ),* ])
            }

            #[test]
            fn language_completeness() {
                $crate::test_utils::assert_language_completeness(
                    &$rule,
                    &[$( $crate::diagnostic::Language::$lang ),+],
                );
            }

            #[test]
            fn documented_examples() {
                let overrides = test_overrides();
                $crate::test_utils::assert_documented_examples(
                    &$rule,
                    $crate::test_utils::RepeatCheck::$repeat,
                    overrides.as_ref(),
                );
            }

            #[rstest::rstest]
            $(
                $(
                    #[case::$pass_name(
                        $crate::diagnostic::Language::$lang,
                        stringify!($pass_name),
                        $crate::test_utils::rule_test!(@pass_input $pass_spec),
                    )]
                )+
            )+
            fn pass(
                #[case] lang: $crate::diagnostic::Language,
                #[case] case_name: &str,
                #[case] input: $crate::test_utils::PassCaseInput<'_>,
            ) {
                let overrides = test_overrides();
                $crate::test_utils::assert_rule_pass_input(
                    &$rule,
                    lang,
                    case_name,
                    input,
                    overrides.as_ref(),
                );
            }

            #[rstest::rstest]
            $(
                $(
                    #[case::$fail_name(
                        $crate::diagnostic::Language::$lang,
                        stringify!($fail_name),
                        $crate::test_utils::rule_test!(@fail_input $fail_spec $(, $fail_target )?),
                    )]
                )+
            )+
            fn fail(
                #[case] lang: $crate::diagnostic::Language,
                #[case] case_name: &str,
                #[case] input: $crate::test_utils::FailCaseInput<'_>,
            ) {
                let overrides = test_overrides();
                $crate::test_utils::assert_rule_fail_input(
                    &$rule,
                    lang,
                    case_name,
                    input,
                    $crate::test_utils::RepeatCheck::$repeat,
                    overrides.as_ref(),
                );
            }
        }
    };
}
pub(crate) use rule_test;

/// Declarative test-suite generator for [`CommandRule`]s.
///
/// Supports optional header fields in any order before `{ pass: [...], fail: [...] }`:
/// - `jj: [ "rev" => CommitSummary { ... }, ... ]` for repository-aware command rules;
/// - `sandbox: Bypassed` (or `sandbox: Sandboxed`, defaulting to `Sandboxed`) for rules gated on
///   execution sandbox mode (when `Bypassed`, also asserts every documented `flagged` example
///   passes under `SandboxMode::Sandboxed`);
/// - `scratch_dir: "/session/scratch"` for rules scoped to the active session scratch directory
///   (also asserts every documented `flagged` example passes when `scratch_dir` is unset).
///
/// Each `fail` case accepts an optional expectation after `=>`:
/// - omitted: asserts the flagged span equals the trimmed command line;
/// - `=> "snippet"`: asserts the flagged span equals `snippet` (trimmed);
/// - `=> { span: "...", summary: "...", suggestion: "..." }`: asserts exact trimmed `span`
///   (optional, defaults to the trimmed command line) and non-empty substring containment on
///   `diagnostic.message.summary` / `diagnostic.message.suggestion`.
macro_rules! command_rule_test {
    (
        @parse $rule:ident,
        jj: (),
        sandbox: $sandbox:tt,
        scratch_dir: $scratch_dir:tt,
        jj: [ $( $rev:expr => $commit_info:expr ),* $(,)? ],
        $($rest:tt)*
    ) => {
        $crate::test_utils::command_rule_test!(
            @parse $rule,
            jj: [ $( $rev => $commit_info ),* ],
            sandbox: $sandbox,
            scratch_dir: $scratch_dir,
            $($rest)*
        );
    };
    (
        @parse $rule:ident,
        jj: $jj:tt,
        sandbox: (),
        scratch_dir: $scratch_dir:tt,
        sandbox: $mode:ident,
        $($rest:tt)*
    ) => {
        $crate::test_utils::command_rule_test!(
            @parse $rule,
            jj: $jj,
            sandbox: $mode,
            scratch_dir: $scratch_dir,
            $($rest)*
        );
    };
    (
        @parse $rule:ident,
        jj: $jj:tt,
        sandbox: $sandbox:tt,
        scratch_dir: (),
        scratch_dir: $path:literal,
        $($rest:tt)*
    ) => {
        $crate::test_utils::command_rule_test!(
            @parse $rule,
            jj: $jj,
            sandbox: $sandbox,
            scratch_dir: $path,
            $($rest)*
        );
    };
    (@make_fake_jj_client ()) => {
        $crate::test_utils::FakeJjClient::from_entries(&[])
    };
    (@make_fake_jj_client [ $( $rev:expr => $commit_info:expr ),* ]) => {
        $crate::test_utils::FakeJjClient::from_entries(&[
            $( ($rev, $commit_info) ),*
        ])
    };
    (@sandbox_mode ()) => {
        $crate::command_lint::contract::SandboxMode::Sandboxed
    };
    (@sandbox_mode $mode:ident) => {
        $crate::command_lint::contract::SandboxMode::$mode
    };
    (@apply_scratch_dir $context:expr, ()) => {
        $context
    };
    (@apply_scratch_dir $context:expr, $path:literal) => {
        $context.with_scratch_dir($path)
    };
    (
        @parse $rule:ident,
        jj: $jj:tt,
        sandbox: $sandbox:tt,
        scratch_dir: $scratch_dir:tt,
        {
            pass: [ $( $pass_name:ident => $pass_cmd:literal ),+ $(,)? ],
            fail: [ $( $fail_name:ident => $fail_cmd:literal $( => $fail_expect:tt )? ),+ $(,)? ] $(,)?
        } $(,)?
    ) => {
        mod tests {
            use super::*;

            fn fake_jj_client() -> $crate::test_utils::FakeJjClient {
                $crate::test_utils::command_rule_test!(@make_fake_jj_client $jj)
            }

            fn command_context() -> $crate::command_lint::contract::CommandContext {
                let context = $crate::command_lint::contract::CommandContext::new(".")
                    .with_sandbox_mode($crate::test_utils::command_rule_test!(@sandbox_mode $sandbox));
                $crate::test_utils::command_rule_test!(@apply_scratch_dir context, $scratch_dir)
            }

            #[test]
            fn documented_examples() {
                let client = fake_jj_client();
                let context = command_context();
                $crate::test_utils::assert_command_documented_examples(&$rule, &context, &client);
            }

            #[rstest::rstest]
            $(
                #[case::$pass_name(
                    stringify!($pass_name),
                    indoc::indoc! { $pass_cmd },
                )]
            )+
            fn pass(#[case] case_name: &str, #[case] command_line: &str) {
                let client = fake_jj_client();
                let context = command_context();
                $crate::test_utils::assert_command_rule_pass(
                    &$rule,
                    case_name,
                    command_line,
                    &context,
                    &client,
                );
            }

            #[rstest::rstest]
            $(
                #[case::$fail_name(
                    stringify!($fail_name),
                    indoc::indoc! { $fail_cmd },
                    $crate::test_utils::fail_expectation!($( $fail_expect )?),
                )]
            )+
            fn fail(
                #[case] case_name: &str,
                #[case] command_line: &str,
                #[case] expectation: $crate::test_utils::FailExpectation<'_>,
            ) {
                let client = fake_jj_client();
                let context = command_context();
                $crate::test_utils::assert_command_rule_fail(
                    &$rule,
                    case_name,
                    command_line,
                    expectation,
                    &context,
                    &client,
                );
            }
        }
    };
    ($rule:ident, $($rest:tt)+) => {
        $crate::test_utils::command_rule_test!(
            @parse $rule,
            jj: (),
            sandbox: (),
            scratch_dir: (),
            $($rest)+
        );
    };
}
pub(crate) use command_rule_test;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::code_lint::contract::RuleTarget;
    use crate::diagnostic::{RuleName, ViolationTemplate, violation_template};
    use crate::rule_declaration::{
        Classification, CommandExample, Consensus, Example, ImpactedQuality, ProjectExample,
        RuleDoc, Topic,
    };

    const CODE_TEST_TEMPLATE: ViolationTemplate = violation_template! {
        summary: "Identifier `{name}` is disallowed.",
        rationale: "Test rationale for code rule harness.",
        suggestion: "Rename `{name}` to a clean identifier.",
    };

    const PROJECT_TEST_TEMPLATE: ViolationTemplate = violation_template! {
        summary: "Class `{class}` shadows imported class `{name}`.",
        rationale: "Shadowing an imported class obscures its origin.",
        suggestion: "Rename `{class}`.",
    };

    const COMMAND_TEST_TEMPLATE: ViolationTemplate = violation_template! {
        summary: "Dummy `{command}` flagged.",
        rationale: "Test rationale.",
        suggestion: "Replace `{command}` with a clean alternative.",
    };

    fn check_dummy_command(
        rule: &CommandRule,
        parsed: &crate::command_lint::command::ParsedCommand,
        _env: &CommandEnv<'_>,
    ) -> Vec<Diagnostic> {
        parsed
            .commands()
            .iter()
            .filter(|cmd| cmd.program_name() == "dummy")
            .map(|cmd| {
                rule.declaration.render_diagnostic(
                    &[("command", &cmd.program.text)],
                    parsed.to_source_location(cmd.span),
                )
            })
            .collect()
    }

    const DUMMY_COMMAND_RULE: CommandRule = CommandRule::new_for_test(
        Declaration {
            name: RuleName("dummy-command-rule"),
            template: &COMMAND_TEST_TEMPLATE,
            languages: &[],
            options: RuleOptions::none(),
            classification: Classification {
                topics: &[Topic::COMMAND_LINE],
                consensus: Consensus::Opinionated,
                impacted_quality: ImpactedQuality::Reliability,
            },
            doc: RuleDoc {
                summary: "Flags dummy commands.",
                what_it_does: "Flags dummy commands.",
                why_is_this_bad: "Dummy commands are for harness tests.",
                when_to_allow: None,
                known_problems: None,
                references: &[],
                examples: &[CommandExample {
                    flagged: "dummy arg",
                    flagged_span: "dummy arg",
                    fixed: "clean arg",
                }],
            },
        },
        check_dummy_command,
    );

    fn check_shadowed_imported_class(
        rule: &ProjectCodeRule,
        path: &Path,
        file: &ParsedFile,
        project: &ProjectContext<'_>,
        (): (),
    ) -> Vec<Diagnostic> {
        let Some(summary) = project.python(path).summary() else {
            return Vec::new();
        };
        summary
            .imports
            .keys()
            .filter(|imported_name| {
                summary
                    .classes
                    .iter()
                    .any(|class_summary| &class_summary.name == *imported_name)
            })
            .flat_map(|imported_name| {
                let pattern = format!("class {imported_name}");
                let source = file.source_text();
                source
                    .match_indices(&pattern)
                    .map(|(start, _)| {
                        let name_start = start + 6;
                        let span = crate::diagnostic::SourceSpan::new(
                            name_start,
                            name_start + imported_name.len(),
                        );
                        rule.diagnostic_at_span(
                            path,
                            file,
                            span,
                            &[("class", imported_name), ("name", imported_name)],
                        )
                    })
                    .collect::<Vec<_>>()
            })
            .collect()
    }

    fn check_dummy_code_rule(
        rule: &CodeRule,
        path: &Path,
        file: &ParsedFile,
        (): (),
    ) -> Vec<Diagnostic> {
        let needle = "forbidden";
        file.source_text()
            .match_indices(needle)
            .map(|(start, _)| {
                let span = crate::diagnostic::SourceSpan::new(start, start + needle.len());
                rule.declaration.render_diagnostic_for_lang(
                    file.lang(),
                    &[("name", needle)],
                    file.to_source_location(path, span),
                )
            })
            .collect()
    }

    const DUMMY_CODE_RULE: CodeRule = CodeRule {
        declaration: Declaration {
            name: RuleName("dummy-code-rule"),
            template: &CODE_TEST_TEMPLATE,
            languages: &[Language::Python],
            options: RuleOptions::code_rule(()),
            classification: Classification {
                topics: &[Topic::STATIC_TYPING],
                consensus: Consensus::Opinionated,
                impacted_quality: ImpactedQuality::Maintainability,
            },
            doc: RuleDoc {
                summary: "Flags forbidden identifiers.",
                what_it_does: "Flags forbidden identifiers.",
                why_is_this_bad: "Forbidden identifiers are for harness tests.",
                when_to_allow: None,
                known_problems: None,
                references: &[],
                examples: &[Example {
                    language: Language::Python,
                    flagged: "forbidden = 1",
                    flagged_span: "forbidden",
                    fixed: "allowed = 1",
                }],
            },
        },
        target: RuleTarget::All,
        check: check_dummy_code_rule,
    };

    crate::test_utils::rule_test!(
        single_rule_harness: DUMMY_CODE_RULE,
        {
            Python => {
                pass: [
                    allowed_identifier => "allowed = 1",
                ],
                fail: [
                    forbidden_full_snippet => "forbidden",
                    forbidden_span_only => "forbidden = 1" => "forbidden",
                    forbidden_with_all_three_fields => "forbidden = 1" => {
                        span: "forbidden",
                        summary: "Identifier `forbidden` is disallowed.",
                        suggestion: "Rename `forbidden` to a clean identifier.",
                    },
                ],
            },
        }
    );

    const DUMMY_PROJECT_RULE: ProjectCodeRule = ProjectCodeRule {
        declaration: Declaration {
            name: RuleName("dummy-project-rule"),
            template: &PROJECT_TEST_TEMPLATE,
            languages: &[Language::Python],
            options: RuleOptions::code_rule(()),
            classification: Classification {
                topics: &[Topic::STATIC_TYPING],
                consensus: Consensus::Opinionated,
                impacted_quality: ImpactedQuality::Maintainability,
            },
            doc: RuleDoc {
                summary: "Flags classes shadowing an imported name.",
                what_it_does: "Flags classes shadowing an imported name.",
                why_is_this_bad: "Shadowing is confusing.",
                when_to_allow: None,
                known_problems: None,
                references: &[],
                examples: &[ProjectExample {
                    language: Language::Python,
                    context: &[("pkg/base.py", "class Base: pass\n")],
                    path: "pkg/service.py",
                    flagged: indoc::indoc! {"
                        from pkg.base import Base

                        class Base: pass
                    "},
                    flagged_span: "Base",
                    fixed: indoc::indoc! {"
                        from pkg.base import Base

                        class Service(Base): pass
                    "},
                }],
            },
        },
        target: RuleTarget::All,
        check: check_shadowed_imported_class,
    };

    crate::test_utils::rule_test!(
        project_rule_harness: DUMMY_PROJECT_RULE,
        {
            Python => {
                pass: [
                    distinct_class_name => {
                        "pkg/base.py" => "class Base: pass",
                        "pkg/service.py" => "
                            from pkg.base import Base

                            class Child(Base):
                                pass
                        ",
                    },
                ],
                fail: [
                    shadows_imported_class => {
                        "pkg/base.py" => "class Base: pass",
                        "pkg/service.py" => "
                            from pkg.base import Base

                            class Base:
                                pass
                        ",
                    } => ("pkg/service.py", "Base"),
                    shadows_imported_class_with_message_expectation => {
                        "pkg/base.py" => "class Base: pass",
                        "pkg/service.py" => "
                            from pkg.base import Base

                            class Base:
                                pass
                        ",
                    } => ("pkg/service.py", {
                        span: "Base",
                        summary: "Class `Base` shadows imported class `Base`.",
                        suggestion: "Rename `Base`.",
                    }),
                ],
            },
        }
    );

    #[rstest::rstest]
    #[case::python_strings_and_numbers(
        Language::Python,
        "f('a b', \"a b\", 1_000, -42, 0x1F, 9, 0.5, 2)",
        "f('A b', \"A b\", 3_000, -52, 0x3F, 3, 3.5, 2)"
    )]
    #[case::python_hex_letter(Language::Python, "f(0xff)", "f(0xef)")]
    #[case::rust_suffix_and_escape(
        Language::Rust,
        "fn f() { g(30u64, 30, \"\\nab\", b\"b y\"); }",
        "fn f() { g(40u64, 40, \"\\nAb\", b\"B y\"); }"
    )]
    fn test_with_distinct_literals_rewrites_in_place(
        #[case] lang: Language,
        #[case] code: &str,
        #[case] expected: &str,
    ) {
        assert_eq!(with_distinct_literals(code, lang).as_deref(), Ok(expected));
    }

    #[rstest::rstest]
    #[case::new_value_already_present("f('a.b', 'A.b')", "already appears")]
    #[case::equal_values_split("f(31, 0x1F)", "no longer compare")]
    #[case::nothing_to_change("f('日本 語')", "no ASCII letter or digit")]
    #[case::binary_digit("f(0b11)", "no longer parses")]
    fn test_with_distinct_literals_rejects_ambiguous_cases(
        #[case] code: &str,
        #[case] reason: &str,
    ) {
        let error = with_distinct_literals(code, Language::Python).unwrap_err();
        assert!(error.contains(reason), "unexpected reason: {error}");
    }

    #[rstest::rstest]
    #[case::direct_key("a", &["a1", "a2"])]
    #[case::single_term_parenthesized("((a))", &["a1", "a2"])]
    #[case::top_level_union_preserves_order_and_deduplicates("((a)) | (b) | (a)", &["a1", "a2", "b1"])]
    fn test_fake_jj_client_resolves_parenthesized_and_union_revsets(
        #[case] revset: &str,
        #[case] expected_ids: &[&str],
    ) {
        let client = FakeJjClient::from_entries(&[
            (
                "a",
                crate::command_lint::vcs::CommitSummary {
                    change_id: "a1".to_owned(),
                    ..crate::command_lint::vcs::CommitSummary::default()
                },
            ),
            (
                "a",
                crate::command_lint::vcs::CommitSummary {
                    change_id: "a2".to_owned(),
                    ..crate::command_lint::vcs::CommitSummary::default()
                },
            ),
            (
                "b",
                crate::command_lint::vcs::CommitSummary {
                    change_id: "b1".to_owned(),
                    ..crate::command_lint::vcs::CommitSummary::default()
                },
            ),
        ]);

        let ids: Vec<String> = client
            .query_revisions(Path::new("."), revset)
            .expect("revset resolves")
            .into_iter()
            .map(|summary| summary.change_id)
            .collect();
        assert_eq!(ids, expected_ids);
    }

    #[test]
    fn test_fake_jj_client_errors_when_union_branch_is_missing() {
        let client = FakeJjClient::from_entries(&[(
            "a",
            crate::command_lint::vcs::CommitSummary::default(),
        )]);
        assert!(
            client
                .query_revisions(Path::new("."), "(a) | (missing)")
                .is_err()
        );
    }

    #[test]
    #[should_panic(expected = "summary substring mismatch")]
    fn test_assert_command_rule_fail_panics_on_summary_mismatch() {
        let context = CommandContext::new(".");
        let client = FakeJjClient::from_entries(&[]);
        assert_command_rule_fail(
            &DUMMY_COMMAND_RULE,
            "summary_mismatch",
            "dummy arg",
            FailExpectation {
                summary: Some("nonexistent summary text"),
                ..FailExpectation::EMPTY
            },
            &context,
            &client,
        );
    }

    #[test]
    #[should_panic(expected = "suggestion substring mismatch")]
    fn test_assert_command_rule_fail_panics_on_suggestion_mismatch() {
        let context = CommandContext::new(".");
        let client = FakeJjClient::from_entries(&[]);
        assert_command_rule_fail(
            &DUMMY_COMMAND_RULE,
            "suggestion_mismatch",
            "dummy arg",
            FailExpectation {
                suggestion: Some("wrong suggestion text"),
                ..FailExpectation::EMPTY
            },
            &context,
            &client,
        );
    }

    #[test]
    #[should_panic(expected = "flagged span mismatch")]
    fn test_assert_command_rule_fail_panics_on_span_mismatch() {
        let context = CommandContext::new(".");
        let client = FakeJjClient::from_entries(&[]);
        assert_command_rule_fail(
            &DUMMY_COMMAND_RULE,
            "span_mismatch",
            "dummy arg",
            FailExpectation {
                span: Some("dummy"),
                ..FailExpectation::EMPTY
            },
            &context,
            &client,
        );
    }

    #[test]
    #[should_panic(expected = "expected summary substring must not be empty")]
    fn test_assert_command_rule_fail_rejects_empty_summary() {
        let context = CommandContext::new(".");
        let client = FakeJjClient::from_entries(&[]);
        assert_command_rule_fail(
            &DUMMY_COMMAND_RULE,
            "empty_summary",
            "dummy arg",
            FailExpectation {
                summary: Some(""),
                ..FailExpectation::EMPTY
            },
            &context,
            &client,
        );
    }

    #[test]
    #[should_panic(expected = "expected summary substring must not be empty")]
    fn test_assert_command_rule_fail_rejects_whitespace_only_summary() {
        let context = CommandContext::new(".");
        let client = FakeJjClient::from_entries(&[]);
        assert_command_rule_fail(
            &DUMMY_COMMAND_RULE,
            "whitespace_summary",
            "dummy arg",
            FailExpectation {
                summary: Some("  \n "),
                ..FailExpectation::EMPTY
            },
            &context,
            &client,
        );
    }

    #[test]
    #[should_panic(expected = "expected suggestion substring must not be empty")]
    fn test_assert_command_rule_fail_rejects_empty_suggestion() {
        let context = CommandContext::new(".");
        let client = FakeJjClient::from_entries(&[]);
        assert_command_rule_fail(
            &DUMMY_COMMAND_RULE,
            "empty_suggestion",
            "dummy arg",
            FailExpectation {
                suggestion: Some(""),
                ..FailExpectation::EMPTY
            },
            &context,
            &client,
        );
    }

    #[test]
    fn test_assert_command_rule_fail_trims_trailing_newline_in_message_expectation() {
        let context = CommandContext::new(".");
        let client = FakeJjClient::from_entries(&[]);
        assert_command_rule_fail(
            &DUMMY_COMMAND_RULE,
            "multiline_closing_newline",
            "dummy arg",
            FailExpectation {
                summary: Some("Dummy `dummy` flagged.\n"),
                suggestion: Some("Replace `dummy` with a clean alternative.\n"),
                ..FailExpectation::EMPTY
            },
            &context,
            &client,
        );
    }

    #[test]
    fn test_fail_expectation_macro_supports_partial_and_all_three_fields() {
        let context = CommandContext::new(".");
        let client = FakeJjClient::from_entries(&[]);
        assert_command_rule_fail(
            &DUMMY_COMMAND_RULE,
            "partial_fields",
            "dummy arg",
            crate::test_utils::fail_expectation!({
                span: "dummy arg",
                suggestion: "Replace `dummy`",
            }),
            &context,
            &client,
        );
        assert_command_rule_fail(
            &DUMMY_COMMAND_RULE,
            "all_three_fields",
            "dummy arg",
            crate::test_utils::fail_expectation!({
                span: "dummy arg",
                summary: "Dummy `dummy` flagged.",
                suggestion: "Replace `dummy`",
            }),
            &context,
            &client,
        );
    }

    #[test]
    #[should_panic(
        expected = "rule_test! [dummy-project-rule] (Python) FAIL case 'project_summary_mismatch' summary substring mismatch"
    )]
    fn test_assert_rule_fail_input_project_panics_on_summary_mismatch() {
        let service_code = indoc::indoc! {r"
            from pkg.base import Base

            class Base:
                pass
        "};
        assert_rule_fail_input(
            &DUMMY_PROJECT_RULE,
            Language::Python,
            "project_summary_mismatch",
            FailCaseInput::Project {
                files: &[
                    ("pkg/base.py", "class Base: pass"),
                    ("pkg/service.py", service_code),
                ],
                target_path: "pkg/service.py",
                expectation: FailExpectation {
                    span: Some("Base"),
                    summary: Some("nonexistent summary text"),
                    ..FailExpectation::EMPTY
                },
            },
            RepeatCheck::SameCode,
            None,
        );
    }

    #[test]
    #[should_panic(
        expected = "rule_test! [dummy-code-rule] (Python) FAIL case 'single_suggestion_mismatch' suggestion substring mismatch"
    )]
    fn test_assert_rule_fail_input_single_panics_on_suggestion_mismatch() {
        assert_rule_fail_input(
            &DUMMY_CODE_RULE,
            Language::Python,
            "single_suggestion_mismatch",
            FailCaseInput::Single {
                code: "forbidden = 1\n",
                expectation: FailExpectation {
                    span: Some("forbidden"),
                    suggestion: Some("wrong suggestion text"),
                    ..FailExpectation::EMPTY
                },
            },
            RepeatCheck::SameCode,
            None,
        );
    }

    #[test]
    #[should_panic(
        expected = "rule_test! [dummy-code-rule] (Python) FAIL case 'single_empty_suggestion': expected suggestion substring must not be empty"
    )]
    fn test_assert_rule_fail_input_single_rejects_empty_suggestion() {
        assert_rule_fail_input(
            &DUMMY_CODE_RULE,
            Language::Python,
            "single_empty_suggestion",
            FailCaseInput::Single {
                code: "forbidden = 1\n",
                expectation: FailExpectation {
                    span: Some("forbidden"),
                    suggestion: Some("  "),
                    ..FailExpectation::EMPTY
                },
            },
            RepeatCheck::SameCode,
            None,
        );
    }

    #[test]
    #[should_panic(
        expected = "rule_test! [dummy-project-rule] (Python) FAIL case 'project_empty_summary': expected summary substring must not be empty"
    )]
    fn test_assert_rule_fail_input_project_rejects_empty_summary() {
        let service_code = indoc::indoc! {r"
            from pkg.base import Base

            class Base:
                pass
        "};
        assert_rule_fail_input(
            &DUMMY_PROJECT_RULE,
            Language::Python,
            "project_empty_summary",
            FailCaseInput::Project {
                files: &[
                    ("pkg/base.py", "class Base: pass"),
                    ("pkg/service.py", service_code),
                ],
                target_path: "pkg/service.py",
                expectation: FailExpectation {
                    span: Some("Base"),
                    summary: Some(""),
                    ..FailExpectation::EMPTY
                },
            },
            RepeatCheck::SameCode,
            None,
        );
    }

    #[test]
    #[should_panic(expected = "documented example (sandboxed control)")]
    fn test_assert_command_documented_examples_rejects_bypass_rule_firing_when_sandboxed() {
        let context = CommandContext::new(".").with_sandbox_mode(SandboxMode::Bypassed);
        let client = FakeJjClient::from_entries(&[]);
        assert_command_documented_examples(&DUMMY_COMMAND_RULE, &context, &client);
    }

    #[test]
    #[should_panic(expected = "documented example (without scratch_dir)")]
    fn test_assert_command_documented_examples_rejects_scratch_rule_firing_without_scratch_dir() {
        let context = CommandContext::new(".").with_scratch_dir("/session/scratch");
        let client = FakeJjClient::from_entries(&[]);
        assert_command_documented_examples(&DUMMY_COMMAND_RULE, &context, &client);
    }
}

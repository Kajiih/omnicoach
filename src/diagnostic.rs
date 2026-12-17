//! Diagnostic representation, serialization, and reporting.

omnicoach_arch::architecture_component!(Diagnostic);

use serde::{Deserialize, Serialize};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use strum::VariantArray;

/// A programming language analyzed by the code linter; [`Language::VARIANTS`] lists them all.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, VariantArray)]
pub enum Language {
    /// Python (`.py` files).
    Python,
    /// Rust (`.rs` files).
    Rust,
}

impl Language {
    /// The lowercase identifier naming the language in configuration keys
    /// (`[rules.<name>.python]`) and Markdown code fences.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Python => "python",
            Self::Rust => "rust",
        }
    }

    /// The language of `path`, from its extension, or `None` if the code linter does not
    /// analyze it.
    #[must_use]
    pub fn from_path(path: &Path) -> Option<Self> {
        match path.extension()?.to_str()? {
            "py" => Some(Self::Python),
            "rs" => Some(Self::Rust),
            _ => None,
        }
    }
}

/// The human-readable name: `Python`, `Rust`.
impl std::fmt::Display for Language {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Python => "Python",
            Self::Rust => "Rust",
        })
    }
}

/// Strongly-typed static rule identifier name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, PartialOrd, Ord)]
#[serde(transparent)]
pub struct RuleName(pub &'static str);

impl std::fmt::Display for RuleName {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// Detailed explanation and description of a rule violation.
#[derive(Debug, Serialize, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct ViolationMessage {
    /// A short summary of the violation.
    pub summary: String,
    /// The rationale or explanation of why the rule was triggered.
    pub rationale: String,
    /// A suggestion or workaround to resolve the violation.
    pub suggestion: String,
    /// How to excuse the violation with a comment, set by the framework when the rule's
    /// enforcement mode accepts one; never part of a rule's template.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub explanation_hint: Option<String>,
}

impl ViolationMessage {
    /// Constructs a `ViolationMessage` from string-like values, without an explanation hint.
    #[must_use]
    pub fn new(
        summary: impl Into<String>,
        rationale: impl Into<String>,
        suggestion: impl Into<String>,
    ) -> Self {
        Self {
            summary: summary.into(),
            rationale: rationale.into(),
            suggestion: suggestion.into(),
            explanation_hint: None,
        }
    }
}

/// A text string with an optional language-neutral fallback and language-specific overrides.
///
/// A field that overrides every language of its rule has no fallback: it would never be shown.
/// `tests/registry.rs` checks that each rule language resolves to exactly one reachable text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LanguageText {
    /// Text used when no language-specific override matches, absent when every language of
    /// the rule is overridden.
    pub base: Option<&'static str>,
    /// Language-specific overrides.
    pub overrides: &'static [(Language, &'static str)],
}

impl LanguageText {
    /// Creates a new `LanguageText` with an optional fallback and language-specific overrides.
    #[must_use]
    pub const fn new(
        base: Option<&'static str>,
        overrides: &'static [(Language, &'static str)],
    ) -> Self {
        Self { base, overrides }
    }

    /// Creates a `LanguageText` with no language overrides.
    #[must_use]
    pub const fn from_static(base: &'static str) -> Self {
        Self {
            base: Some(base),
            overrides: &[],
        }
    }

    /// Resolves the raw static text for the given language: its override, else the fallback.
    ///
    /// Empty only for a language the rule does not declare, which `tests/registry.rs` rules out.
    #[must_use]
    pub fn resolve_for_lang(&self, lang: Language) -> &'static str {
        self.overrides
            .iter()
            .find(|&&(override_lang, _)| override_lang == lang)
            .map(|&(_, text)| text)
            .or(self.base)
            .unwrap_or_default()
    }

    /// Resolves and interpolates named `{key}` placeholders for the given language.
    #[must_use]
    pub fn render_for_lang(&self, lang: Language, params: &[(&str, &str)]) -> String {
        Self::interpolate(self.resolve_for_lang(lang), params)
    }

    /// Interpolates named `{key}` placeholders on the fallback text (for language-independent
    /// rules, which always declare one).
    #[must_use]
    pub fn render(&self, params: &[(&str, &str)]) -> String {
        Self::interpolate(self.base.unwrap_or_default(), params)
    }

    /// Replaces each known `{key}` in one left-to-right pass, so substituted values are never
    /// re-scanned; unknown placeholders and unmatched braces are kept verbatim.
    fn interpolate(template: &str, params: &[(&str, &str)]) -> String {
        let mut result = String::with_capacity(template.len());
        let mut rest = template;
        while let Some(open) = rest.find('{') {
            result.push_str(&rest[..open]);
            let after_open = &rest[open + 1..];
            let substitution = after_open.find('}').and_then(|close| {
                let key = &after_open[..close];
                params
                    .iter()
                    .find(|&&(placeholder, _)| placeholder == key)
                    .map(|&(_, replacement)| (replacement, close))
            });
            if let Some((replacement, close)) = substitution {
                result.push_str(replacement);
                rest = &after_open[close + 1..];
            } else {
                result.push('{');
                rest = after_open;
            }
        }
        result.push_str(rest);
        result
    }
}

/// A declarative template for constructing [`ViolationMessage`]s.
///
/// Each rule has exactly one template, declared with `violation_template!`. Its three
/// fields are orthogonal and never repeat each other:
/// - [`summary`](Self::summary): what was observed on the flagged construct, as a fact.
/// - [`rationale`](Self::rationale): the concrete failure mode it causes.
/// - [`suggestion`](Self::suggestion): the single canonical fix, specialized per language.
///
/// Any field may override its text per language. `{placeholder}`s are filled in when
/// the rule renders a finding ([`Self::render_for_lang`]). Why the fields are split is
/// explained in `docs/dev/rule_design_guide.md` §2; their wording and the closed
/// placeholder list are fixed by `docs/dev/naming_and_message_style_guide.md` §2–3 and
/// checked by `tests/registry.rs`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ViolationTemplate {
    /// Summary template: the observed fact, e.g. ``"Test calls `{callee}()`."``.
    pub summary: LanguageText,
    /// Rationale template: the failure mode, never the matched construct or the fix.
    pub rationale: LanguageText,
    /// Suggestion template: the canonical replacement, never a restatement of the problem.
    pub suggestion: LanguageText,
}

impl ViolationTemplate {
    /// Creates a new `ViolationTemplate`.
    #[must_use]
    pub const fn new(
        summary: LanguageText,
        rationale: LanguageText,
        suggestion: LanguageText,
    ) -> Self {
        Self {
            summary,
            rationale,
            suggestion,
        }
    }

    /// Creates a template with uniform static text and no language overrides.
    #[must_use]
    pub const fn from_static(
        summary: &'static str,
        rationale: &'static str,
        suggestion: &'static str,
    ) -> Self {
        Self {
            summary: LanguageText::from_static(summary),
            rationale: LanguageText::from_static(rationale),
            suggestion: LanguageText::from_static(suggestion),
        }
    }

    /// Renders the base template into a concrete `ViolationMessage` (for command/language-independent rules).
    #[must_use]
    pub fn render(&self, params: &[(&str, &str)]) -> ViolationMessage {
        ViolationMessage {
            summary: self.summary.render(params),
            rationale: self.rationale.render(params),
            suggestion: self.suggestion.render(params),
            explanation_hint: None,
        }
    }

    /// Renders the template into a concrete `ViolationMessage` for a specific programming language.
    #[must_use]
    pub fn render_for_lang(&self, lang: Language, params: &[(&str, &str)]) -> ViolationMessage {
        ViolationMessage {
            summary: self.summary.render_for_lang(lang, params),
            rationale: self.rationale.render_for_lang(lang, params),
            suggestion: self.suggestion.render_for_lang(lang, params),
            explanation_hint: None,
        }
    }
}

/// Declaratively constructs a `const` [`ViolationTemplate`].
///
/// Fields can either be static strings or blocks with one text per language of the rule:
/// ```rust,ignore
/// violation_template! {
///     summary: "Test function `{func}` has {count} assertions...",
///     rationale: "Tests with too many assertions often verify multiple unrelated behaviors...",
///     suggestion: {
///         Python => "Use `@pytest.mark.parametrize`...",
///         Rust => "Use `#[rstest]`...",
///     },
/// }
/// ```
macro_rules! violation_template {
    // Internal arm: field overriding every language of the rule
    (@text { $($lang:ident => $text:expr),+ $(,)? }) => {
        $crate::diagnostic::LanguageText::new(
            None,
            &[$(($crate::diagnostic::Language::$lang, $text)),+],
        )
    };
    // Internal arm: static string field
    (@text $base:expr) => {
        $crate::diagnostic::LanguageText::from_static($base)
    };

    (
        summary: $summary:tt,
        rationale: $rationale:tt,
        suggestion: $suggestion:tt $(,)?
    ) => {
        $crate::diagnostic::ViolationTemplate::new(
            $crate::diagnostic::violation_template!(@text $summary),
            $crate::diagnostic::violation_template!(@text $rationale),
            $crate::diagnostic::violation_template!(@text $suggestion),
        )
    };
}

pub(crate) use violation_template;

/// Represents the file or environment context of a diagnostic.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum LocationContext {
    /// A physical file on disk.
    File(PathBuf),
    /// A virtual execution context (for example `<command>` or `<stdin>`).
    Virtual(String),
}

impl std::fmt::Display for LocationContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::File(path) => write!(f, "{}", path.display()),
            Self::Virtual(name) => write!(f, "{name}"),
        }
    }
}

impl Serialize for LocationContext {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        match self {
            Self::File(path) => serializer.serialize_str(&path.to_string_lossy()),
            Self::Virtual(name) => serializer.serialize_str(name),
        }
    }
}

/// A byte range span (start, end) inside a source file.
#[derive(
    Debug, Serialize, serde::Deserialize, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash,
)]
pub struct SourceSpan {
    /// Start byte offset (inclusive).
    pub start: usize,
    /// End byte offset (exclusive).
    pub end: usize,
}

impl SourceSpan {
    /// Creates a new `SourceSpan`.
    #[must_use]
    pub const fn new(start: usize, end: usize) -> Self {
        Self { start, end }
    }

    /// Returns true if `self` encloses `other` (`self.start <= other.start && other.end <= self.end`).
    #[must_use]
    pub const fn contains(self, other: Self) -> bool {
        self.start <= other.start && other.end <= self.end
    }

    /// Smallest span enclosing both `self` and `other`.
    #[must_use]
    pub fn hull(self, other: Self) -> Self {
        Self::new(self.start.min(other.start), self.end.max(other.end))
    }
}

/// A 1-indexed line and column coordinate inside a file.
#[derive(Debug, Serialize, serde::Deserialize, Clone, Copy, PartialEq, Eq)]
pub struct LineColumn {
    /// 1-indexed line number.
    pub line: usize,
    /// 1-indexed column number.
    pub column: usize,
}

/// Optimized index for mapping flat byte offsets to 1-indexed (line, column) positions.
pub(crate) struct LineIndex {
    inner: line_index::LineIndex,
}

impl LineIndex {
    /// Creates a new `LineIndex` for the given file content.
    #[must_use]
    pub(crate) fn new(content: &str) -> Self {
        Self {
            inner: line_index::LineIndex::new(content),
        }
    }

    /// Resolves a byte offset to a 1-indexed (line, column) coordinate, clamping out-of-bounds
    /// or mid-codepoint offsets to the nearest valid UTF-8 character boundary.
    #[must_use]
    pub(crate) fn lookup(&self, offset: usize) -> LineColumn {
        let doc_len = usize::from(self.inner.len());
        let clamped = offset.min(doc_len);
        let line_col = (0..=3)
            .filter_map(|back| clamped.checked_sub(back))
            .find_map(|pos| {
                let size = u32::try_from(pos).ok()?;
                self.inner.try_line_col(line_index::TextSize::from(size))
            })
            .unwrap_or(line_index::LineCol { line: 0, col: 0 });
        LineColumn {
            line: line_col.line as usize + 1,
            column: line_col.col as usize + 1,
        }
    }

    /// Resolves a byte offset to a 1-indexed line number.
    #[must_use]
    pub(crate) fn line(&self, offset: usize) -> usize {
        self.lookup(offset).line
    }
}

/// Represents a location span and 1-indexed coordinate inside a source file or linter context.
#[derive(Debug, Serialize, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct SourceLocation {
    /// The file path or virtual context name.
    pub context: LocationContext,
    /// The byte range span of the violation.
    pub span: SourceSpan,
    /// 1-indexed start line number.
    pub line: usize,
    /// 1-indexed start column number.
    pub column: usize,
}

impl SourceLocation {
    /// Creates a `SourceLocation` for a file path, byte span, and resolved 1-indexed coordinate.
    #[must_use]
    pub fn file_span(path: impl Into<PathBuf>, span: SourceSpan, coord: LineColumn) -> Self {
        Self {
            context: LocationContext::File(path.into()),
            span,
            line: coord.line,
            column: coord.column,
        }
    }

    /// Creates a `SourceLocation` for a virtual context, resolving `(line, column)` from `content`.
    #[must_use]
    pub fn virtual_span(name: impl Into<String>, content: &str, span: SourceSpan) -> Self {
        let coord = LineIndex::new(content).lookup(span.start);
        Self {
            context: LocationContext::Virtual(name.into()),
            span,
            line: coord.line,
            column: coord.column,
        }
    }

    /// Formats the source location into a user-friendly coordinate header (e.g. `path/to/file.rs:10:4`).
    #[must_use]
    pub fn format_header(&self) -> String {
        format!("{}:{}:{}", self.context, self.line, self.column)
    }
}

/// An alert diagnostic containing a rule violation payload and its source location.
#[derive(Debug, Serialize, Clone, PartialEq, Eq)]
pub struct Diagnostic {
    /// The rule name (e.g., "edit-of-described-commit").
    pub rule_name: RuleName,
    /// The detailed explanation and description of the rule violation.
    pub message: ViolationMessage,
    /// The source location where the violation occurred.
    pub location: SourceLocation,
}

impl Ord for Diagnostic {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.location
            .cmp(&other.location)
            .then_with(|| self.rule_name.cmp(&other.rule_name))
            .then_with(|| self.message.cmp(&other.message))
    }
}

impl PartialOrd for Diagnostic {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Diagnostic {
    /// Creates a new diagnostic.
    #[must_use]
    pub const fn new(
        rule_name: RuleName,
        message: ViolationMessage,
        location: SourceLocation,
    ) -> Self {
        Self {
            rule_name,
            message,
            location,
        }
    }
}

/// Output format of diagnostics.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum OutputFormat {
    /// Human-readable text
    Plain,
    /// Pretty-printed JSON array
    Json,
}

/// Formats and prints a list of diagnostics to stdout.
///
/// Supports JSON pretty-printing and plain text with pre-resolved line-column coordinates.
///
/// # Errors
///
/// Returns an error if JSON serialization or writing to stdout fails.
pub fn print_diagnostics(diagnostics: &[Diagnostic], format: OutputFormat) -> anyhow::Result<()> {
    write_diagnostics_to(io::stdout().lock(), diagnostics, format)
}

fn write_diagnostics_to<W: Write>(
    mut writer: W,
    diagnostics: &[Diagnostic],
    format: OutputFormat,
) -> anyhow::Result<()> {
    let rendered = if format == OutputFormat::Json {
        let mut sorted: Vec<&Diagnostic> = diagnostics.iter().collect();
        sorted.sort_unstable();
        let mut json = serde_json::to_string_pretty(&sorted)?;
        json.push('\n');
        json
    } else {
        format_plain(diagnostics)
    };
    if let Err(error) = writer
        .write_all(rendered.as_bytes())
        .and_then(|()| writer.flush())
        && error.kind() != io::ErrorKind::BrokenPipe
    {
        return Err(error.into());
    }
    Ok(())
}

/// Formats a slice of diagnostics into deterministic human-readable plain text.
#[must_use]
pub fn format_plain(diagnostics: &[Diagnostic]) -> String {
    use std::fmt::Write as _;

    let mut sorted: Vec<&Diagnostic> = diagnostics.iter().collect();
    sorted.sort_unstable();

    let mut output = String::new();
    for diagnostic in sorted {
        let location_header = diagnostic.location.format_header();
        let hint_line = diagnostic
            .message
            .explanation_hint
            .as_ref()
            .map_or_default(|hint| format!("  Or: {hint}\n"));

        let _ = indoc::writedoc!(
            output,
            "
            {}: [{}] {}
              Rationale: {}
              Suggestion: {}
            {}
            ",
            location_header,
            diagnostic.rule_name,
            diagnostic.message.summary,
            diagnostic.message.rationale,
            diagnostic.message.suggestion,
            hint_line
        );
    }
    output
}

/// Formats file paths as a human-readable list (`` `a` ``, `` `a` and `b` ``, `` `a`, `b`, and
/// `c` ``, or `` `a`, `b`, and N more files ``).
#[must_use]
pub(crate) fn format_paths(paths: &[&str]) -> String {
    match paths {
        [only] => format!("`{only}`"),
        [first, second] => format!("`{first}` and `{second}`"),
        [first, second, third] => format!("`{first}`, `{second}`, and `{third}`"),
        [first, second, rest @ ..] => {
            format!("`{first}`, `{second}`, and {} more files", rest.len())
        }
        [] => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_language_text_resolve_and_render() {
        const ADVICE: LanguageText = LanguageText::new(
            Some("Parameterize variations for {func}"),
            &[(Language::Python, "Use @pytest.mark.parametrize for {func}")],
        );

        assert_eq!(
            ADVICE.resolve_for_lang(Language::Python),
            "Use @pytest.mark.parametrize for {func}"
        );
        assert_eq!(
            ADVICE.render_for_lang(Language::Python, &[("func", "test_math")]),
            "Use @pytest.mark.parametrize for test_math"
        );
        assert_eq!(
            ADVICE.render_for_lang(Language::Rust, &[("func", "test_math")]),
            "Parameterize variations for test_math"
        );
        assert_eq!(
            ADVICE.render(&[("func", "test_math")]),
            "Parameterize variations for test_math"
        );
    }

    #[rstest::rstest]
    #[case::value_not_rescanned("{a} {b}", &[("a", "{b}"), ("b", "X")], "{b} X")]
    #[case::unknown_placeholder_kept("{a} {missing}", &[("a", "X")], "X {missing}")]
    #[case::unclosed_brace_kept("{a} {", &[("a", "X")], "X {")]
    fn test_language_text_interpolation(
        #[case] template: &'static str,
        #[case] params: &[(&str, &str)],
        #[case] expected: &str,
    ) {
        assert_eq!(LanguageText::from_static(template).render(params), expected);
    }

    #[test]
    fn test_violation_template_macro() {
        const TEMPLATE: ViolationTemplate = violation_template! {
            summary: "Function `{func}` too long",
            rationale: "Long functions are hard to read",
            suggestion: {
                Python => "Refactor `{func}` with helper functions",
                Rust => "Extract logic from `{func}` into sub-functions",
            },
        };

        assert_eq!(
            TEMPLATE.render_for_lang(Language::Python, &[("func", "process_data")]),
            ViolationMessage::new(
                "Function `process_data` too long",
                "Long functions are hard to read",
                "Refactor `process_data` with helper functions",
            )
        );

        assert_eq!(
            TEMPLATE.render_for_lang(Language::Rust, &[("func", "process_data")]),
            ViolationMessage::new(
                "Function `process_data` too long",
                "Long functions are hard to read",
                "Extract logic from `process_data` into sub-functions",
            )
        );
    }

    #[test]
    fn test_source_location_file_span() {
        let loc = SourceLocation::file_span(
            "src/main.rs",
            SourceSpan::new(16, 31),
            LineColumn { line: 2, column: 5 },
        );
        assert_eq!(loc.format_header(), "src/main.rs:2:5");
        assert_eq!(
            serde_json::to_value(&loc).ok(),
            Some(serde_json::json!({
                "context": "src/main.rs",
                "span": { "start": 16, "end": 31 },
                "line": 2,
                "column": 5,
            }))
        );
    }

    #[test]
    fn test_source_location_virtual_span() {
        let virtual_loc = SourceLocation::virtual_span(
            "<command>",
            "echo ok\njj edit main",
            SourceSpan::new(8, 20),
        );
        assert_eq!(
            virtual_loc,
            SourceLocation {
                context: LocationContext::Virtual("<command>".to_string()),
                span: SourceSpan::new(8, 20),
                line: 2,
                column: 1,
            }
        );
        assert_eq!(virtual_loc.format_header(), "<command>:2:1");
    }

    #[rstest::rstest]
    #[case::empty_out_of_bounds("", 5, LineColumn { line: 1, column: 1 })]
    #[case::past_end("a\nb", 99, LineColumn { line: 2, column: 2 })]
    #[case::mid_two_byte_utf8("a\nbé", 4, LineColumn { line: 2, column: 2 })]
    #[case::mid_four_byte_utf8_last_byte("a\nb🦀", 6, LineColumn { line: 2, column: 2 })]
    fn test_line_index_lookup_clamps_invalid_and_mid_codepoint_offsets(
        #[case] content: &str,
        #[case] offset: usize,
        #[case] expected: LineColumn,
    ) {
        assert_eq!(LineIndex::new(content).lookup(offset), expected);
    }

    #[test]
    fn test_diagnostic_canonical_ordering() {
        let message_a = ViolationMessage::new("Summary A", "Rationale A", "Suggestion A");
        let message_b = ViolationMessage::new("Summary B", "Rationale B", "Suggestion B");

        let diag1 = Diagnostic::new(
            RuleName("rule-b"),
            message_a.clone(),
            SourceLocation::file_span(
                "src/b.rs",
                SourceSpan::new(10, 20),
                LineColumn { line: 2, column: 1 },
            ),
        );
        let diag2 = Diagnostic::new(
            RuleName("rule-a"),
            message_a,
            SourceLocation::file_span(
                "src/a.rs",
                SourceSpan::new(5, 15),
                LineColumn { line: 1, column: 1 },
            ),
        );
        let diag3 = Diagnostic::new(
            RuleName("rule-a"),
            message_b,
            SourceLocation::file_span(
                "src/a.rs",
                SourceSpan::new(5, 15),
                LineColumn { line: 1, column: 1 },
            ),
        );

        let mut diagnostics = vec![diag1.clone(), diag3.clone(), diag2.clone()];
        diagnostics.sort_unstable();

        assert_eq!(diagnostics, vec![diag2, diag3, diag1]);
    }

    #[test]
    fn test_write_diagnostics_to_formats_plain_and_json_in_canonical_order() {
        let second_diagnostic = Diagnostic::new(
            RuleName("rule-b"),
            ViolationMessage::new("Summary B", "Rationale B", "Suggestion B"),
            SourceLocation::file_span(
                "src/b.rs",
                SourceSpan::new(10, 20),
                LineColumn { line: 2, column: 1 },
            ),
        );
        let first_diagnostic = Diagnostic::new(
            RuleName("rule-a"),
            ViolationMessage::new("Summary A", "Rationale A", "Suggestion A"),
            SourceLocation::file_span(
                "src/a.rs",
                SourceSpan::new(0, 5),
                LineColumn { line: 1, column: 1 },
            ),
        );
        let input = [second_diagnostic, first_diagnostic];

        let mut plain_output = Vec::new();
        write_diagnostics_to(&mut plain_output, &input, OutputFormat::Plain).unwrap();
        let mut json_output = Vec::new();
        write_diagnostics_to(&mut json_output, &input, OutputFormat::Json).unwrap();
        let rendered_json = String::from_utf8(json_output).unwrap();

        assert_eq!(
            String::from_utf8(plain_output).unwrap(),
            format_plain(&input)
        );
        assert!(rendered_json.ends_with("]\n"), "{rendered_json}");
        assert!(
            rendered_json.find("src/a.rs").unwrap() < rendered_json.find("src/b.rs").unwrap(),
            "{rendered_json}"
        );
    }

    #[rstest::rstest]
    #[case::broken_pipe_write(true, io::ErrorKind::BrokenPipe, true)]
    #[case::broken_pipe_flush(false, io::ErrorKind::BrokenPipe, true)]
    #[case::other_error_write(true, io::ErrorKind::PermissionDenied, false)]
    #[case::other_error_flush(false, io::ErrorKind::PermissionDenied, false)]
    fn test_write_diagnostics_to_broken_pipe_and_flush_handling(
        #[case] fail_on_write: bool,
        #[case] kind: io::ErrorKind,
        #[case] expect_ok: bool,
    ) {
        let diagnostic = Diagnostic::new(
            RuleName("rule-a"),
            ViolationMessage::new("Summary", "Rationale", "Suggestion"),
            SourceLocation::file_span(
                "src/a.rs",
                SourceSpan::new(0, 5),
                LineColumn { line: 1, column: 1 },
            ),
        );
        let mut writer = FallibleDiagnosticWriter {
            fail_on_write,
            kind,
            flushed: false,
        };
        let result = write_diagnostics_to(&mut writer, &[diagnostic], OutputFormat::Plain);

        assert_eq!(result.is_ok(), expect_ok);
        assert!(fail_on_write || writer.flushed);
    }

    struct FallibleDiagnosticWriter {
        fail_on_write: bool,
        kind: io::ErrorKind,
        flushed: bool,
    }

    impl Write for FallibleDiagnosticWriter {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            if self.fail_on_write {
                return Err(io::Error::new(self.kind, "simulated write failure"));
            }
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            self.flushed = true;
            Err(io::Error::new(self.kind, "simulated flush failure"))
        }
    }

    #[rstest::rstest]
    #[case::empty(&[], "")]
    #[case::single(&["src/lib.rs"], "`src/lib.rs`")]
    #[case::pair(&["a.rs", "b.rs"], "`a.rs` and `b.rs`")]
    #[case::triple(&["a.rs", "b.rs", "c.rs"], "`a.rs`, `b.rs`, and `c.rs`")]
    #[case::four(&["a.rs", "b.rs", "c.rs", "d.rs"], "`a.rs`, `b.rs`, and 2 more files")]
    #[case::five(&["a", "b", "c", "d", "e"], "`a`, `b`, and 3 more files")]
    fn test_format_paths(#[case] paths: &[&str], #[case] expected: &str) {
        assert_eq!(format_paths(paths), expected);
    }
}

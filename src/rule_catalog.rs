//! Rule catalog: renders the rule list and rule documentation as plain Markdown.

omnicoach_arch::architecture_component!(RuleCatalog);

use strum::IntoEnumIterator as _;

use crate::diagnostic::{Diagnostic, Language};
use crate::rule_declaration::{
    Consensus, DeclaredCheck, DeclaredExamples, DeclaredOptions, EnforcementMode,
    FilterListDefaults, LanguageDefaults, OptionSpec,
};
use crate::rule_selection::{
    ArchitectureCheckKind, ConfigError, ConfigOverrides, ExplainRule, RegisteredRule, RuleStatus,
    UnknownLabel, architecture_checks, find_architecture_check, find_explain_rule, find_rule,
    load_rule_status, registered_rules, registered_topics, rule_status, rules_tagged,
};
use std::path::Path;

/// Why a discovery request failed. The message is what the user sees.
#[derive(Debug, thiserror::Error)]
pub enum CatalogError {
    /// A `--tag` or `--explain` label that was not recognized.
    #[error(transparent)]
    Label(#[from] UnknownLabel),
    /// A configuration error when reading status.
    #[error(transparent)]
    Config(#[from] ConfigError),
}

/// Command-line flags for rule discovery: `--list-rules`, `--tag`, `--list-tags` and `--explain`.
#[derive(Debug, clap::Args)]
pub struct DiscoveryArgs {
    /// List every rule with its languages and summary, as Markdown
    #[arg(long, global = true)]
    pub list_rules: bool,

    /// With --list-rules, keep only the rules a `select` label selects (tag, synonym or rule)
    #[arg(long, global = true, value_name = "LABEL", requires = "list_rules")]
    pub tag: Option<String>,

    /// List the topic tree with each topic's parent, synonyms, description and scope note
    #[arg(long, global = true, conflicts_with_all = ["list_rules", "explain"])]
    pub list_tags: bool,

    /// Print one or more rules' documentation as Markdown
    #[arg(long, global = true, value_name = "RULE", num_args = 1.., conflicts_with_all = ["list_rules", "list_tags"])]
    pub explain: Vec<String>,
}

impl DiscoveryArgs {
    /// Renders the requested discovery output, or `None` when no discovery flag is given.
    #[must_use]
    pub fn render(&self, overrides: &ConfigOverrides) -> Option<Result<String, CatalogError>> {
        if !self.explain.is_empty() {
            return Some(
                self.explain
                    .iter()
                    .map(|name| explain_with_overrides(name, overrides))
                    .collect::<Result<Vec<_>, _>>()
                    .map(|sections| sections.join("\n---\n")),
            );
        }
        if self.list_tags {
            return Some(Ok(list_tags()));
        }
        self.list_rules.then(|| list_rules(self.tag.as_deref()))
    }
}

/// The footer note on how to fix findings, printed after every plain `code` report.
const FIX_NOTE: &str = "Note: Fix the underlying design issue rather than reshaping syntax just \
                        to dodge a threshold, dropping assertions, or copying suppressions onto \
                        internal helpers.";

/// The footer note on suppressing findings, printed when a reported rule is `opinionated`.
// TODO: I think we should not configure per file ignores in the global config but colocated witht the file/module.
const SUPPRESSION_NOTE: &str = indoc::indoc! {"
    Note: When an opinionated rule flags intentional code, match the resolution to its scope:
      - Internal defect (default): Refactor the code to fix the root cause described in `Rationale:`.
      - Single-site boundary exception (locked public/wire signature or stateful test): Satisfy `Or:` if shown, or suppress that site only with `omni:ignore [<rule>] -- <reason>` (do not weaken `.omnicoach.toml` repo-wide for a single site).
      - Multi-site module or domain convention (5+ sites across a domain module): Configure `[rules.<rule>]` or `per-file-ignores = { \"path.py\" = [\"<rule>\"] }` in `.omnicoach.toml` (see `omnicoach --explain <rule>...`) rather than repeating inline suppressions across a file. Report false positives or misleading guidance to `omnicoach`."};

/// The footer printed after plain `code` diagnostics: `FIX_NOTE`, `SUPPRESSION_NOTE` when
/// any reported rule is `opinionated`, and the `--explain` pointer.
#[must_use]
pub fn code_report_footer(binary: &str, diagnostics: &[Diagnostic]) -> String {
    code_report_footer_for_rules(
        binary,
        diagnostics.iter().map(|diagnostic| diagnostic.rule_name.0),
    )
}

/// The footer printed after diagnostics for a collection of rule names: `FIX_NOTE`,
/// `SUPPRESSION_NOTE` when any named rule is `opinionated`, and the `--explain` pointer.
#[must_use]
pub fn code_report_footer_for_rules<'a>(
    binary: &str,
    rule_names: impl IntoIterator<Item = &'a str>,
) -> String {
    let has_opinionated = rule_names.into_iter().any(|rule_name| {
        find_rule(rule_name)
            .is_ok_and(|rule| rule.classification.consensus == Consensus::Opinionated)
    });
    format_code_style_footer(binary, has_opinionated.then_some(SUPPRESSION_NOTE))
}

/// The footer note on hook escalation, printed after plain `command` reports when any reported
/// rule allows `Deny` → `ForceAsk` escalation.
const COMMAND_ESCALATION_NOTE: &str = "Note: In agent hooks, rules that allow confirmation can be escalated from `deny` to a user prompt (`force_ask`) by appending `# omni:ask[<rule>] -- <reason>` when their `When to allow` conditions hold.";

/// The footer printed after plain `command` diagnostics: `COMMAND_ESCALATION_NOTE` when any
/// reported rule allows hook escalation, followed by the `--explain` pointer.
#[must_use]
pub fn command_report_footer(binary: &str, diagnostics: &[Diagnostic]) -> String {
    let has_escalatable = diagnostics.iter().any(|diagnostic| {
        find_rule(diagnostic.rule_name.0).is_ok_and(RegisteredRule::allows_hook_escalation)
    });
    let explain = explain_footer(binary);
    if has_escalatable {
        format!("{COMMAND_ESCALATION_NOTE}\n{explain}")
    } else {
        explain
    }
}

/// The footer note on exemptions for architecture contract checks.
const ARCHITECTURE_SUPPRESSION_NOTE: &str = "Note: Deliberate exceptions require a reasoned inline \
                                             directive: `omni:ignore [<check>] -- <reason>` \
                                             (`omni:disable-file` is not allowed for architecture \
                                             checks). Architecture checks cannot be disabled via \
                                             `.omnicoach.toml`.";

/// The footer printed after plain `arch` diagnostics: `FIX_NOTE`, `ARCHITECTURE_SUPPRESSION_NOTE`
/// when any reported diagnostic is an inline-suppressible architecture contract rule, and the
/// `--explain` pointer.
#[must_use]
pub(crate) fn architecture_report_footer(binary: &str, diagnostics: &[Diagnostic]) -> String {
    architecture_report_footer_for_rules(
        binary,
        diagnostics.iter().map(|diagnostic| diagnostic.rule_name.0),
    )
}

/// The footer printed after architecture diagnostics for a collection of rule names: `FIX_NOTE`,
/// `ARCHITECTURE_SUPPRESSION_NOTE` when any named check is an inline-suppressible contract rule,
/// and the `--explain` pointer.
#[must_use]
pub(crate) fn architecture_report_footer_for_rules<'a>(
    binary: &str,
    rule_names: impl IntoIterator<Item = &'a str>,
) -> String {
    let has_suppressible = rule_names.into_iter().any(|rule_name| {
        find_architecture_check(rule_name)
            .is_some_and(|entry| entry.kind == ArchitectureCheckKind::Contract)
    });
    format_code_style_footer(
        binary,
        has_suppressible.then_some(ARCHITECTURE_SUPPRESSION_NOTE),
    )
}

/// One Markdown bullet per rule, sorted by name: name, languages (or input) and summary.
///
/// When `tag` is `None`, renders two `##` sections: selectable code and command rules followed by
/// always-on architecture checks (`omnicoach arch`). When `tag` is `Some`, renders flat bullets
/// strictly over selectable rules matching `tag`.
///
/// # Errors
///
/// Returns [`CatalogError::Label`] if `tag` is not a label `select` accepts.
pub fn list_rules(tag: Option<&str>) -> Result<String, CatalogError> {
    let mut rules = match tag {
        Some(label) => rules_tagged(label)?,
        None => registered_rules().iter().collect(),
    };
    rules.sort_by_key(|rule| rule.name);
    let catalog_bullets: Vec<String> = rules
        .iter()
        .map(|rule| {
            format_rule_bullet(
                rule.name.0,
                &rule.language_or_input_labels(),
                rule.doc.summary,
            )
        })
        .collect();
    if tag.is_some() {
        return Ok(catalog_bullets.join("\n") + "\n");
    }
    let mut checks: Vec<DeclaredCheck> = architecture_checks()
        .iter()
        .map(|entry| entry.check)
        .collect();
    checks.sort_by_key(|check| check.name);
    let architecture_bullets: Vec<String> = checks
        .iter()
        .map(|check| {
            let languages: Vec<&str> = check
                .languages
                .iter()
                .map(|&language| language.as_str())
                .collect();
            format_rule_bullet(check.name.0, &languages, check.doc.summary)
        })
        .collect();
    let mut lines = vec!["## Code and command rules".to_owned(), String::new()];
    lines.extend(catalog_bullets);
    lines.push(String::new());
    lines.push("## Architecture checks (`omnicoach arch`)".to_owned());
    lines.push(String::new());
    lines.extend(architecture_bullets);
    Ok(lines.join("\n") + "\n")
}

fn format_rule_bullet(name: &str, labels: &[&str], summary: &str) -> String {
    format!("- `{name}` ({}): {summary}", labels.join(", "))
}

/// The topic tree as a Markdown table: each topic's label, parent, synonyms, description and
/// scope note, with children listed under their parent.
#[must_use]
pub fn list_tags() -> String {
    let mut lines = vec![
        "| Topic | Parent | Synonyms | Description | Scope note |".to_owned(),
        "|---|---|---|---|---|".to_owned(),
    ];
    for topic in registered_topics() {
        let parent = topic.parent().map_or("—", |parent| parent.label());
        let synonyms: Vec<String> = topic
            .synonyms()
            .iter()
            .map(|synonym| format!("`{synonym}`"))
            .collect();
        lines.push(format!(
            "| `{}` | {parent} | {} | {} | {} |",
            topic.label(),
            synonyms.join(", "),
            topic.description(),
            topic.scope_note(),
        ));
    }
    lines.join("\n") + "\n"
}

/// The rule's full documentation as Markdown, including its active status in the working directory.
///
/// # Errors
///
/// Returns [`CatalogError::Label`] if no rule is named `name`.
pub fn explain(name: &str) -> Result<String, CatalogError> {
    explain_with_overrides(name, &ConfigOverrides::default())
}

/// The rule's full documentation as Markdown, evaluating its active status in the working
/// directory (or `overrides.config_path`) with `overrides` applied.
///
/// # Errors
///
/// Returns [`CatalogError::Label`] if no rule is named `name`.
pub fn explain_with_overrides(
    name: &str,
    overrides: &ConfigOverrides,
) -> Result<String, CatalogError> {
    match find_explain_rule(name)? {
        ExplainRule::Registered(rule) => Ok(render_rule(rule, &load_rule_status(rule, overrides))),
        ExplainRule::Architecture(entry) => Ok(render_architecture_check(entry.check)),
    }
}

/// The rule's full documentation as Markdown, evaluating its active status against `config_toml`.
///
/// # Errors
///
/// Returns [`CatalogError::Label`] if no rule is named `name`.
pub fn explain_with_config(name: &str, config_toml: &str) -> Result<String, CatalogError> {
    match find_explain_rule(name)? {
        ExplainRule::Registered(rule) => Ok(render_rule(rule, &rule_status(config_toml, rule))),
        ExplainRule::Architecture(entry) => Ok(render_architecture_check(entry.check)),
    }
}

/// Joins `FIX_NOTE`, an optional domain suppression note, and [`explain_footer`].
#[must_use]
fn format_code_style_footer(binary: &str, note: Option<&str>) -> String {
    let explain = explain_footer(binary);
    let mut lines = vec![FIX_NOTE];
    if let Some(note) = note {
        lines.push(note);
    }
    lines.push(&explain);
    lines.join("\n")
}

/// The line printed after plain diagnostics, pointing at `--explain`.
#[must_use]
fn explain_footer(binary: &str) -> String {
    format!(
        "For details on a rule (including when to allow and known problems), run: {binary} --explain <rule>..."
    )
}

fn render_architecture_check(check: DeclaredCheck) -> String {
    let languages = check
        .languages
        .iter()
        .map(|&language| language.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    let extra_header = [
        format!("Languages: {languages}"),
        "Scope: production source files".to_owned(),
    ];
    let mut lines = render_check_body(
        &check,
        "Status: always enabled via `omnicoach arch` (cannot be toggled via `select`/`ignore`)"
            .to_owned(),
        &extra_header,
        &[],
    );
    push_references(&mut lines, &check);
    lines.join("\n") + "\n"
}

fn render_rule(rule: &RegisteredRule, status_result: &Result<RuleStatus, ConfigError>) -> String {
    let check = rule.as_check();
    let status_line = match status_result {
        Ok(status) => format!("Status: {status}"),
        Err(error) => format!("Status: <config error: {error}>"),
    };
    let hook_escalation = hook_escalation_lines(rule);
    let mut lines = render_check_body(&check, status_line, &[], &hook_escalation);
    let configuration = configuration_lines(&rule.options);
    if !configuration.is_empty() {
        lines.extend([
            String::new(),
            "## Configuration".to_owned(),
            String::new(),
            format!(
                "Keys under `[rules.{0}]`, or `[rules.{0}.<language>]` for one language:",
                rule.name
            ),
            String::new(),
        ]);
        lines.extend(configuration);
        if let Some(toml_block) = rule.options.default_toml(rule.name, rule.languages) {
            lines.extend([
                String::new(),
                "```toml".to_owned(),
                toml_block.trim_end().to_owned(),
                "```".to_owned(),
            ]);
        }
    }
    push_references(&mut lines, &check);
    lines.extend([String::new(), "## Tags".to_owned(), String::new()]);
    lines.extend(
        rule.facet_chains()
            .into_iter()
            .map(|(facet, chains)| format!("- {facet}: {}", format_facet_chains(&chains))),
    );
    lines.join("\n") + "\n"
}

fn render_check_body(
    check: &DeclaredCheck,
    status_line: String,
    extra_header: &[String],
    hook_escalation: &[String],
) -> Vec<String> {
    let doc = check.doc;
    let template = check.template;
    let mut lines = vec![format!("# {}", check.name), String::new(), status_line];
    lines.extend(extra_header.iter().cloned());
    lines.extend([
        String::new(),
        "## What it does".to_owned(),
        String::new(),
        doc.what_it_does.to_owned(),
        String::new(),
        "## Why is this bad?".to_owned(),
        String::new(),
        doc.why_is_this_bad.trim_end().to_owned(),
        String::new(),
    ]);
    if let Some(when_to_allow) = doc.when_to_allow {
        lines.extend([
            "## When to allow".to_owned(),
            String::new(),
            when_to_allow.to_owned(),
            String::new(),
        ]);
    }
    lines.extend(hook_escalation.iter().cloned());
    if let Some(known_problems) = doc.known_problems {
        lines.extend([
            "## Known problems".to_owned(),
            String::new(),
            known_problems.to_owned(),
            String::new(),
        ]);
    }
    lines.extend(example_lines(doc.examples));
    lines.extend(["## Message".to_owned(), String::new()]);
    for (label, text) in [
        ("Summary", template.summary),
        ("Rationale", template.rationale),
        ("Suggestion", template.suggestion),
    ] {
        lines.push(text.base.map_or_else(
            || format!("- {label}:"),
            |base| format!("- {label}: {base}"),
        ));
        lines.extend(
            text.overrides
                .iter()
                .map(|(language, override_text)| format!("  - {language}: {override_text}")),
        );
    }
    lines
}

fn push_references(lines: &mut Vec<String>, check: &DeclaredCheck) {
    if !check.doc.references.is_empty() {
        lines.extend([String::new(), "## References".to_owned(), String::new()]);
        lines.extend(
            check
                .doc
                .references
                .iter()
                .map(|reference| format!("- [{}]({})", reference.title, reference.url)),
        );
    }
}

/// Formats root-to-leaf facet chains comma-separated, naming the leaf topic for implied
/// ancestors (e.g. `testing [via test-timing]`).
fn format_facet_chains(chains: &[Vec<&'static str>]) -> String {
    let mut labels = Vec::new();
    for chain in chains {
        if let Some((&leaf, ancestors)) = chain.split_last() {
            labels.push(leaf.to_owned());
            labels.extend(
                ancestors
                    .iter()
                    .rev()
                    .map(|ancestor| format!("{ancestor} [via {leaf}]")),
            );
        }
    }
    labels.join(", ")
}

fn hook_escalation_lines(rule: &RegisteredRule) -> Vec<String> {
    if !rule.allows_hook_escalation() {
        return Vec::new();
    }
    vec![
        "## Hook escalation".to_owned(),
        String::new(),
        format!(
            "In agent hooks, append `# omni:ask[{}] -- <reason>` to the command when the conditions above hold to escalate a `deny` into a user confirmation prompt (`force_ask`). Standalone `omnicoach command` still reports the violation.",
            rule.name
        ),
        String::new(),
    ]
}

fn example_lines(examples: DeclaredExamples) -> Vec<String> {
    if examples.is_empty() {
        return Vec::new();
    }
    let mut lines = vec!["## Example".to_owned(), String::new()];
    match examples {
        DeclaredExamples::Code(items) => {
            for example in items {
                lines.extend(single_example_block(
                    example.language.as_str(),
                    example.flagged,
                    example.fixed,
                ));
            }
        }
        DeclaredExamples::Command(items) => {
            for example in items {
                lines.extend(single_example_block("sh", example.flagged, example.fixed));
            }
        }
        DeclaredExamples::Project(items) => {
            const TOML_FENCE: &str = "toml";
            for example in items {
                for &(context_path, context_source) in example.context {
                    let path_obj = Path::new(context_path);
                    let context_fence = Language::from_path(path_obj).map_or_else(
                        || {
                            if path_obj
                                .extension()
                                .is_some_and(|extension| extension == TOML_FENCE)
                            {
                                TOML_FENCE
                            } else {
                                "text"
                            }
                        },
                        Language::as_str,
                    );
                    lines.extend([
                        format!("Given `{context_path}`:"),
                        String::new(),
                        format!("```{context_fence}"),
                        context_source.trim_end().to_owned(),
                        "```".to_owned(),
                        String::new(),
                    ]);
                }
                lines.extend([format!("In `{}`:", example.path), String::new()]);
                lines.extend(single_example_block(
                    example.language.as_str(),
                    example.flagged,
                    example.fixed,
                ));
            }
        }
    }
    lines
}

fn single_example_block(fence_language: &str, flagged: &str, fixed: &str) -> [String; 10] {
    let fence = format!("```{fence_language}");
    [
        fence.clone(),
        flagged.trim_end().to_owned(),
        "```".to_owned(),
        String::new(),
        "Use instead:".to_owned(),
        String::new(),
        fence,
        fixed.trim_end().to_owned(),
        "```".to_owned(),
        String::new(),
    ]
}

/// One bullet per accepted key: its type, default and meaning, as declared by the rule.
fn configuration_lines(options: &DeclaredOptions) -> Vec<String> {
    let mut lines = Vec::new();
    if let Some(default) = options.enforcement_mode {
        let modes: Vec<&str> = EnforcementMode::iter().map(Into::into).collect();
        lines.push(format!(
            "- `{}` (`{}`, default {}): {}",
            EnforcementMode::KEY,
            modes.join("` or `"),
            per_language(default, |mode| format!("`{}`", <&str>::from(mode))),
            EnforcementMode::DOC
        ));
    }
    for option in &options.options {
        match option {
            OptionSpec::Count(count) => lines.push(format!(
                "- `{}` (integer, default {}): {}",
                count.key,
                per_language(count.default, |value| value.to_string()),
                count.doc
            )),
            OptionSpec::List(list) => lines.extend([
                format!(
                    "- `{}` (list of strings, default {}): {}",
                    list.kind.replace_key(),
                    list_default(&list.default),
                    list.doc
                ),
                format!(
                    "- `{}` (list of strings): items added to the default.",
                    list.kind.extend_key()
                ),
                format!(
                    "- `{}` (list of strings): items removed from the default.",
                    list.kind.remove_key()
                ),
            ]),
        }
    }
    lines
}

/// A default and its per-language overrides, e.g. `4, rust: 6`.
fn per_language<T: Copy>(defaults: LanguageDefaults<T>, render: impl Fn(T) -> String) -> String {
    let overrides = defaults
        .overrides
        .iter()
        .map(|&(language, value)| format!(", {}: {}", language.as_str(), render(value)));
    std::iter::once(render(defaults.base))
        .chain(overrides)
        .collect()
}

/// A list default and its per-language changes, e.g. `` `a`, `b`; rust removes `b` ``.
fn list_default(defaults: &FilterListDefaults) -> String {
    let quoted = |items: &[&str]| {
        let items: Vec<String> = items.iter().map(|item| format!("`{item}`")).collect();
        items.join(", ")
    };
    let base = if defaults.base.is_empty() {
        "empty".to_owned()
    } else {
        quoted(defaults.base)
    };
    let added = defaults
        .extend
        .iter()
        .map(|&(language, items)| format!("{} adds {}", language.as_str(), quoted(items)));
    let removed = defaults
        .remove
        .iter()
        .map(|&(language, items)| format!("{} removes {}", language.as_str(), quoted(items)));
    let parts: Vec<String> = std::iter::once(base).chain(added).chain(removed).collect();
    parts.join("; ")
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;
    use crate::rule_declaration::{Reference, RuleDoc};

    /// The style problems of one doc.
    fn doc_problems<Examples>(doc: &RuleDoc<Examples>) -> Vec<String> {
        let mut problems = Vec::new();
        let summary = doc.summary;
        if summary.contains('\n')
            || !summary.ends_with('.')
            || summary.trim_end_matches('.').contains(". ")
        {
            problems.push("`summary` must be one sentence on one line, ending with `.`".into());
        }
        let texts = [
            ("summary", summary),
            ("what_it_does", doc.what_it_does),
            ("why_is_this_bad", doc.why_is_this_bad),
        ]
        .into_iter()
        .chain(doc.when_to_allow.map(|text| ("when_to_allow", text)))
        .chain(doc.known_problems.map(|text| ("known_problems", text)))
        .chain(doc.references.iter().flat_map(|reference| {
            [
                ("reference title", reference.title),
                ("reference url", reference.url),
            ]
        }));
        for (field, text) in texts {
            if text.trim().is_empty() {
                problems.push(format!("`{field}` is empty"));
            } else if text.trim() != text {
                problems.push(format!(
                    "`{field}` has leading or trailing whitespace; close the `indoc!` string on \
                     its last line"
                ));
            }
            if text.lines().any(|line| line.trim_start().starts_with('#')) {
                problems.push(format!(
                    "`{field}` has a `#` heading; the renderer owns headings"
                ));
            }
        }
        problems
    }

    #[test]
    fn documented_rules_follow_the_doc_style() {
        let all_checks = registered_rules()
            .iter()
            .map(|rule| (rule.name, rule.doc))
            .chain(
                architecture_checks()
                    .iter()
                    .map(|entry| (entry.check.name, entry.check.doc)),
            );
        let problems: Vec<String> = all_checks
            .filter(|(_, doc)| !doc.is_placeholder())
            .flat_map(|(name, doc)| {
                doc_problems(&doc)
                    .into_iter()
                    .map(move |problem| format!("{name}: {problem}"))
            })
            .collect();
        assert!(problems.is_empty(), "{}", problems.join("\n"));
    }

    const GOOD: RuleDoc = RuleDoc {
        summary: "Flags things.",
        what_it_does: "Flags things when they happen.",
        why_is_this_bad: "Things are bad.",
        when_to_allow: None,
        known_problems: None,
        references: &[Reference {
            title: "Title",
            url: "https://example.com",
        }],
        examples: &[],
    };

    #[rstest]
    #[case::good(GOOD, &[])]
    #[case::two_sentences(
        RuleDoc { summary: "Flags things. Also others.", ..GOOD },
        &["`summary` must be one sentence on one line, ending with `.`"]
    )]
    #[case::no_period(
        RuleDoc { summary: "Flags things", ..GOOD },
        &["`summary` must be one sentence on one line, ending with `.`"]
    )]
    #[case::empty_why(
        RuleDoc { why_is_this_bad: " ", ..GOOD },
        &["`why_is_this_bad` is empty"]
    )]
    #[case::heading(
        RuleDoc { why_is_this_bad: indoc::indoc! {r"
            Bad.

            ## Example"}, ..GOOD },
        &["`why_is_this_bad` has a `#` heading; the renderer owns headings"]
    )]
    #[case::empty_when_to_allow(
        RuleDoc { when_to_allow: Some(" "), ..GOOD },
        &["`when_to_allow` is empty"]
    )]
    #[case::empty_known_problems(
        RuleDoc { known_problems: Some(" "), ..GOOD },
        &["`known_problems` is empty"]
    )]
    #[case::trailing_newline(
        RuleDoc { what_it_does: "Flags things.\n", ..GOOD },
        &["`what_it_does` has leading or trailing whitespace; close the `indoc!` string on its last line"]
    )]
    fn doc_problems_name_each_problem(#[case] doc: RuleDoc, #[case] expected: &[&str]) {
        assert_eq!(doc_problems(&doc), expected);
    }

    #[test]
    fn explain_rejects_unknown_rules() {
        assert_eq!(
            explain("testing").unwrap_err().to_string(),
            "unknown rule `testing`"
        );
    }

    #[test]
    fn discovery_args_render_explains_single_and_multiple_rules() {
        let overrides = ConfigOverrides::default();
        let single_args = DiscoveryArgs {
            list_rules: false,
            tag: None,
            list_tags: false,
            explain: vec!["sleep-in-tests".into()],
        };
        let multi_args = DiscoveryArgs {
            list_rules: false,
            tag: None,
            list_tags: false,
            explain: vec!["sleep-in-tests".into(), "single-letter-name".into()],
        };
        let unknown_second_args = DiscoveryArgs {
            list_rules: false,
            tag: None,
            list_tags: false,
            explain: vec!["sleep-in-tests".into(), "no-such-rule".into()],
        };

        let single_rendered = single_args.render(&overrides).unwrap().unwrap();
        let multi_rendered = multi_args.render(&overrides).unwrap().unwrap();
        let unknown_error = unknown_second_args.render(&overrides).unwrap().unwrap_err();
        let sleep_doc = explain_with_overrides("sleep-in-tests", &overrides).unwrap();
        let single_letter_doc = explain_with_overrides("single-letter-name", &overrides).unwrap();

        assert_eq!(single_rendered, sleep_doc);
        assert_eq!(
            multi_rendered,
            indoc::formatdoc! {"
                {sleep_doc}
                ---
                {single_letter_doc}"}
        );
        assert_eq!(unknown_error.to_string(), "unknown rule `no-such-rule`");
    }

    #[test]
    fn explain_renders_when_to_allow_before_known_problems() {
        let single_letter_doc = explain("single-letter-name").unwrap();
        let multi_phase_doc = explain("multi-phase-test").unwrap();
        let sections: Vec<_> = [
            "\n## Why is this bad?\n",
            "\n## When to allow\n",
            "\n## Known problems\n",
            "\n## References\n",
            "\n- Topic: test-assertions, testing [via test-assertions]\n",
        ]
        .into_iter()
        .map(|marker| multi_phase_doc.find(marker))
        .collect();

        assert!(single_letter_doc.contains("\n## When to allow\n"));
        assert!(!single_letter_doc.contains("\n## Known problems\n"));
        assert!(sections.iter().all(Option::is_some));
        assert!(sections.is_sorted());
    }

    fn configuration_toml_block(rendered: &str) -> Option<&str> {
        let (_, after_heading) = rendered.split_once("\n## Configuration\n")?;
        let section = after_heading.split("\n## ").next().unwrap_or(after_heading);
        let (_, after_fence) = section
            .split_once("\n```toml\n")
            .expect("`## Configuration` section must contain a ```toml block");
        let (block, _) = after_fence
            .split_once("\n```\n")
            .expect("```toml block must be closed");
        Some(block)
    }

    type ResolvedLanguageOptions = (
        Language,
        EnforcementMode,
        Vec<usize>,
        Vec<std::collections::BTreeSet<String>>,
    );

    fn resolved_rule_options(
        rule: &RegisteredRule,
        overrides: Option<&crate::rule_declaration::RuleOverrides>,
    ) -> Option<Vec<ResolvedLanguageOptions>> {
        use crate::rule_declaration::OptionsDeclaration as _;

        if rule.options.keys().is_empty() {
            return None;
        }
        Some(
            rule.languages
                .iter()
                .map(|&language| {
                    let mode = rule.options.enforcement_mode(language, overrides);
                    let mut counts = Vec::new();
                    let mut lists = Vec::new();
                    for option in &rule.options.options {
                        match option {
                            OptionSpec::Count(count) => {
                                counts.push(count.resolve(language, overrides));
                            }
                            OptionSpec::List(list) => {
                                lists.push(list.resolve(language, overrides).into_iter().collect());
                            }
                        }
                    }
                    (language, mode, counts, lists)
                })
                .collect(),
        )
    }

    #[test]
    fn explain_toml_block_round_trips_to_default_options_for_every_rule() {
        use crate::rule_selection::parse_config;

        // omni:ignore[logic-in-tests] -- verifies every registered rule in the catalog
        for rule in registered_rules() {
            let rendered = explain(rule.name.0).unwrap();
            let round_tripped = configuration_toml_block(&rendered).map(|toml_block| {
                let config = parse_config(toml_block).unwrap_or_else(|error| {
                    panic!(
                        indoc::indoc! {"
                            Rule {} rendered invalid TOML block:
                            {}
                            Error: {}"},
                        rule.name, toml_block, error
                    )
                });
                let overrides = config.rule_overrides.get(&rule.name).unwrap_or_else(|| {
                    panic!(
                        "Rule {} TOML block did not populate `rule_overrides`",
                        rule.name
                    )
                });
                resolved_rule_options(rule, Some(overrides)).unwrap()
            });
            assert_eq!(
                round_tripped,
                resolved_rule_options(rule, None),
                "Rule {} `--explain` TOML block did not round-trip to its declared defaults",
                rule.name
            );
        }
        // omni:ignore[logic-in-tests] -- verifies every non-selectable architecture check omits config/tags
        for entry in architecture_checks() {
            let rendered =
                explain_with_config(entry.check.name.0, "ignore = [\"opinionated\"]").unwrap();
            assert!(!rendered.contains("## Configuration"));
            assert!(!rendered.contains("## Hook escalation"));
            assert!(!rendered.contains("## Tags"));
        }
    }

    #[rstest]
    #[case::unopinionated("sleep-in-tests", false)]
    #[case::opinionated("logic-in-tests", true)]
    #[case::opinionated_multi_phase("multi-phase-test", true)]
    fn code_report_footer_includes_note_only_for_opinionated_rules(
        #[case] rule_name: &'static str,
        #[case] expects_note: bool,
    ) {
        use crate::diagnostic::{
            LineColumn, RuleName, SourceLocation, SourceSpan, ViolationMessage,
        };

        let diagnostic = Diagnostic::new(
            RuleName(rule_name),
            ViolationMessage::new("Summary.", "Rationale.", "Suggestion."),
            SourceLocation::file_span(
                "test.py",
                SourceSpan::new(0, 1),
                LineColumn { line: 1, column: 1 },
            ),
        );
        let footer = code_report_footer("omnicoach", &[diagnostic]);
        assert!(footer.starts_with(FIX_NOTE), "{footer}");
        assert_eq!(footer.contains(SUPPRESSION_NOTE), expects_note, "{footer}");
        assert!(
            footer.ends_with(
                "For details on a rule (including when to allow and known problems), run: omnicoach --explain <rule>..."
            ),
            "{footer}"
        );
    }

    #[rstest]
    #[case::escalatable_shared_workspace("shared-workspace-rewrite", true)]
    #[case::escalatable_rm_in_scratch("rm-in-scratch", true)]
    #[case::deny_only_opinionated("unsandboxed-shell-pipeline", false)]
    #[case::deny_only_unopinionated("divergent-jj-push", false)]
    fn command_report_footer_and_explain_surface_hook_escalation_only_for_escalatable_rules(
        #[case] rule_name: &'static str,
        #[case] expects_escalation: bool,
    ) {
        use crate::diagnostic::{RuleName, SourceLocation, SourceSpan, ViolationMessage};

        let diagnostic = Diagnostic::new(
            RuleName(rule_name),
            ViolationMessage::new("Summary.", "Rationale.", "Suggestion."),
            SourceLocation::virtual_span("<command>", "cmd", SourceSpan::new(0, 3)),
        );
        let footer = command_report_footer("omnicoach", &[diagnostic]);
        let explained = explain(rule_name).unwrap();

        assert_eq!(
            footer.contains(COMMAND_ESCALATION_NOTE),
            expects_escalation,
            "{footer}"
        );
        assert_eq!(
            explained.contains("\n## Hook escalation\n"),
            expects_escalation,
            "{explained}"
        );
    }

    #[test]
    fn explain_places_hook_escalation_between_when_to_allow_and_known_problems() {
        let explained = explain("shared-workspace-rewrite").unwrap();
        let when_pos = explained
            .find("\n## When to allow\n")
            .expect("missing When to allow");
        let escalation_pos = explained
            .find("\n## Hook escalation\n")
            .expect("missing Hook escalation");
        let known_pos = explained
            .find("\n## Known problems\n")
            .expect("missing Known problems");

        assert!(when_pos < escalation_pos);
        assert!(escalation_pos < known_pos);
        assert!(
            explained.contains("# omni:ask[shared-workspace-rewrite] -- <reason>"),
            "{explained}"
        );
    }

    #[rstest]
    #[case::empty_code(DeclaredExamples::Code(&[]), "")]
    #[case::empty_command(DeclaredExamples::Command(&[]), "")]
    #[case::empty_project(DeclaredExamples::Project(&[]), "")]
    #[case::code_example(
        DeclaredExamples::Code(&[crate::rule_declaration::Example {
            language: Language::Python,
            flagged: "time.sleep(1)\n",
            flagged_span: "time.sleep(1)",
            fixed: "clock.advance(1)\n",
        }]),
        indoc::indoc! {"
            ## Example

            ```python
            time.sleep(1)
            ```

            Use instead:

            ```python
            clock.advance(1)
            ```
        "}
    )]
    #[case::command_example(
        DeclaredExamples::Command(&[crate::rule_declaration::CommandExample {
            flagged: "jj edit kpqxywon\n",
            flagged_span: "jj edit kpqxywon",
            fixed: "jj new kpqxywon\n",
        }]),
        indoc::indoc! {"
            ## Example

            ```sh
            jj edit kpqxywon
            ```

            Use instead:

            ```sh
            jj new kpqxywon
            ```
        "}
    )]
    #[case::project_example(
        DeclaredExamples::Project(&[crate::rule_declaration::ProjectExample {
            language: Language::Python,
            context: &[("pkg/interfaces.py", "class Store(Protocol): ...\n")],
            path: "pkg/service.py",
            flagged: "class MemoryStore: ...\n",
            flagged_span: "MemoryStore",
            fixed: "class MemoryStore(Store): ...\n",
        }]),
        indoc::indoc! {"
            ## Example

            Given `pkg/interfaces.py`:

            ```python
            class Store(Protocol): ...
            ```

            In `pkg/service.py`:

            ```python
            class MemoryStore: ...
            ```

            Use instead:

            ```python
            class MemoryStore(Store): ...
            ```
        "}
    )]
    fn example_lines_renders_code_and_command_fences(
        #[case] examples: DeclaredExamples,
        #[case] expected: &str,
    ) {
        assert_eq!(example_lines(examples).join("\n"), expected);
    }
}

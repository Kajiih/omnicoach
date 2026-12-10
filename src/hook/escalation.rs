//! Two-step `Deny` → `ForceAsk` escalation policy for intercepted command diagnostics.
//!
//! Command rules stay pure coaching rules in `command_lint`. For rules explicitly declaring
//! [`crate::command_lint::contract::HookEscalation::AllowForceAsk`], agent hooks deny bare
//! invocations first (with a pointer to `omnicoach --explain`), and downgrade `Deny` to
//! `ForceAsk` only when every violation on the command is escalatable and explicitly named with a
//! non-empty rationale in a top-level `# omni:ask[<rule>] -- <reason>` shell comment.

use std::collections::HashMap;

use super::event::PreToolDecision;
use crate::command_lint::command::{ParsedCommand, ShellComment};
use crate::diagnostic::{Diagnostic, RuleName};
use crate::rule_selection::{RegisteredRule, find_rule};

const ESCALATION_PREFIXES: &[&str] = &["omnicoach:ask", "omni:ask"];

/// Evaluates `diagnostics` produced for `parsed` into either `PreToolDecision::ForceAsk` (when
/// every violation belongs to an escalatable rule and is covered by a valid `# omni:ask[...]`
/// directive) or `PreToolDecision::Deny`.
pub(super) fn evaluate_command_diagnostics(
    parsed: &ParsedCommand,
    diagnostics: &[Diagnostic],
) -> PreToolDecision {
    evaluate_command_diagnostics_with(parsed, diagnostics, |rule_name| {
        find_rule(rule_name.0).is_ok_and(RegisteredRule::allows_hook_escalation)
    })
}

fn evaluate_command_diagnostics_with(
    parsed: &ParsedCommand,
    diagnostics: &[Diagnostic],
    allows_escalation: impl Fn(RuleName) -> bool,
) -> PreToolDecision {
    let all_escalatable = !diagnostics.is_empty()
        && diagnostics
            .iter()
            .all(|diagnostic| allows_escalation(diagnostic.rule_name));
    if !all_escalatable {
        return PreToolDecision::Deny {
            reason: format_command_denial(diagnostics),
        };
    }

    let directives = parse_ask_directives(parsed.comments());
    let escalated: Option<Vec<(&Diagnostic, &str)>> = diagnostics
        .iter()
        .map(|diagnostic| {
            directives
                .get(diagnostic.rule_name.0)
                .map(|&rationale| (diagnostic, rationale))
        })
        .collect();
    if let Some(escalated) = escalated {
        return PreToolDecision::ForceAsk {
            reason: format_escalated_force_ask(&escalated),
        };
    }

    PreToolDecision::Deny {
        reason: format_command_denial_with_explain_hint(diagnostics),
    }
}

/// Extracts valid `rule_name -> rationale` entries from top-level `# omni:ask[<rules>] -- <reason>`
/// shell comments. Malformed directives (blankets, empty brackets, missing/empty reasons) are
/// ignored so evaluation fails closed.
fn parse_ask_directives(comments: &[ShellComment]) -> HashMap<&str, &str> {
    let mut directives = HashMap::new();
    for comment in comments {
        let Some(parsed_directive) = parse_single_ask_comment(&comment.text) else {
            continue;
        };
        for rule in parsed_directive.rules {
            directives.entry(rule).or_insert(parsed_directive.reason);
        }
    }
    directives
}

struct ParsedAskDirective<'a> {
    rules: Vec<&'a str>,
    reason: &'a str,
}

fn parse_single_ask_comment(comment_text: &str) -> Option<ParsedAskDirective<'_>> {
    let body = comment_text
        .strip_prefix('#')?
        .trim_start_matches([' ', '\t']);
    let after_prefix = ESCALATION_PREFIXES
        .iter()
        .find_map(|prefix| body.strip_prefix(prefix))?;
    let inside_brackets = after_prefix
        .trim_start_matches([' ', '\t'])
        .strip_prefix('[')?;
    let (raw_rules, after_close) = inside_brackets.split_once(']')?;
    let rules: Vec<&str> = raw_rules
        .split(',')
        .map(str::trim)
        .filter(|segment| !segment.is_empty())
        .collect();
    if rules.is_empty() {
        return None;
    }
    let reason = after_close
        .trim_start_matches([' ', '\t'])
        .strip_prefix("--")?
        .strip_prefix([' ', '\t'])?
        .trim();
    (!reason.is_empty()).then_some(ParsedAskDirective { rules, reason })
}

fn format_command_denial_with_explain_hint(diagnostics: &[Diagnostic]) -> String {
    let base = format_command_denial(diagnostics);
    let mut unique_rules: Vec<&str> = Vec::new();
    for diagnostic in diagnostics {
        if !unique_rules.contains(&diagnostic.rule_name.0) {
            unique_rules.push(diagnostic.rule_name.0);
        }
    }
    let explain_args = unique_rules.join(" ");
    indoc::formatdoc! {"
        {base}

        If this command is intentional, run `omnicoach --explain {explain_args}` to check `When to allow` and how to request user confirmation."}
}

fn format_command_denial(diagnostics: &[Diagnostic]) -> String {
    diagnostics
        .iter()
        .map(|diagnostic| {
            indoc::formatdoc! {"
                [{}] {}
                  Rationale: {}
                  Suggestion: {}",
                diagnostic.rule_name,
                diagnostic.message.summary,
                diagnostic.message.rationale,
                diagnostic.message.suggestion
            }
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

fn format_escalated_force_ask(escalated: &[(&Diagnostic, &str)]) -> String {
    escalated
        .iter()
        .map(|&(diagnostic, rationale)| {
            indoc::formatdoc! {"
                [{}] {}
                  Agent rationale: {}",
                diagnostic.rule_name,
                diagnostic.message.summary,
                rationale
            }
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diagnostic::{SourceLocation, SourceSpan, ViolationMessage};

    fn make_diagnostic(rule_name: &'static str, summary: &str) -> Diagnostic {
        Diagnostic::new(
            RuleName(rule_name),
            ViolationMessage::new(summary, "Why it matters.", "Use the safe alternative."),
            SourceLocation::virtual_span("<command>", "cmd", SourceSpan::new(0, 3)),
        )
    }

    #[test]
    fn bare_escalatable_violation_denies_with_explain_pointer_only() {
        let parsed = ParsedCommand::new("jj squash -u --into shared_rev");
        let diagnostics = vec![make_diagnostic(
            "shared-workspace-rewrite",
            "`jj squash` rewrites shared commit.",
        )];

        let decision = evaluate_command_diagnostics(&parsed, &diagnostics);

        let PreToolDecision::Deny { reason } = decision else {
            panic!("expected Deny, got {decision:?}");
        };
        assert!(reason.contains("omnicoach --explain shared-workspace-rewrite"));
        assert!(!reason.contains("omni:ask"));
    }

    #[rstest::rstest]
    #[case::short_namespace(
        "jj squash -u --into shared_rev # omni:ask[shared-workspace-rewrite] -- sibling idle; update-stale follows"
    )]
    #[case::full_namespace_with_space(
        "jj squash -u --into shared_rev # omnicoach:ask [shared-workspace-rewrite] -- sibling idle; update-stale follows"
    )]
    #[case::preceding_comment_line(
        "# omni:ask[shared-workspace-rewrite] -- sibling idle; update-stale follows\njj squash -u --into shared_rev"
    )]
    #[case::tab_whitespace_and_empty_comma_segments(
        "jj squash -u --into shared_rev # \tomni:ask[\t, shared-workspace-rewrite , ] --\tsibling idle; update-stale follows"
    )]
    #[case::non_directive_and_malformed_comments_before_valid_directive(
        indoc::indoc! {"
            # regular comment
            # omni:ask[] -- missing rule
            # omni:ask[shared-workspace-rewrite] -- sibling idle; update-stale follows
            jj squash -u --into shared_rev"}
    )]
    fn valid_ask_directive_escalates_allow_force_ask_rule_to_force_ask(#[case] cmd: &str) {
        let parsed = ParsedCommand::new(cmd);
        let diagnostics = vec![make_diagnostic(
            "shared-workspace-rewrite",
            "`jj squash` rewrites shared commit.",
        )];

        let decision = evaluate_command_diagnostics(&parsed, &diagnostics);

        assert_eq!(
            decision,
            PreToolDecision::ForceAsk {
                reason: indoc::indoc! {"
                    [shared-workspace-rewrite] `jj squash` rewrites shared commit.
                      Agent rationale: sibling idle; update-stale follows"}
                .to_owned(),
            }
        );
    }

    #[rstest::rstest]
    #[case::ignore_verb_rejected(
        "jj squash -u --into shared_rev # omni:ignore[shared-workspace-rewrite] -- reason"
    )]
    #[case::blanket_rejected("jj squash -u --into shared_rev # omni:ask -- reason")]
    #[case::empty_brackets_rejected("jj squash -u --into shared_rev # omni:ask[] -- reason")]
    #[case::unclosed_brackets_rejected(
        "jj squash -u --into shared_rev # omni:ask[shared-workspace-rewrite -- reason"
    )]
    #[case::missing_reason_rejected(
        "jj squash -u --into shared_rev # omni:ask[shared-workspace-rewrite]"
    )]
    #[case::whitespace_reason_rejected(
        "jj squash -u --into shared_rev # omni:ask[shared-workspace-rewrite] --   "
    )]
    #[case::triple_dash_rejected(
        "jj squash -u --into shared_rev # omni:ask[shared-workspace-rewrite] --- reason"
    )]
    #[case::missing_space_after_dashes_rejected(
        "jj squash -u --into shared_rev # omni:ask[shared-workspace-rewrite] --reason"
    )]
    #[case::wrong_rule_rejected("jj squash -u --into shared_rev # omni:ask[other-rule] -- reason")]
    #[case::identifier_suffix_rejected(
        "jj squash -u --into shared_rev # omni:asked[shared-workspace-rewrite] -- reason"
    )]
    #[case::quoted_hash_ignored("jj describe -m '# omni:ask[shared-workspace-rewrite] -- reason'")]
    #[case::syntax_error_fails_closed(
        "jj squash \"unterminated # omni:ask[shared-workspace-rewrite] -- reason"
    )]
    fn invalid_or_non_comment_ask_directives_fail_closed_to_deny(#[case] cmd: &str) {
        let parsed = ParsedCommand::new(cmd);
        let diagnostics = vec![make_diagnostic(
            "shared-workspace-rewrite",
            "`jj squash` rewrites shared commit.",
        )];

        let decision = evaluate_command_diagnostics(&parsed, &diagnostics);

        assert!(
            matches!(decision, PreToolDecision::Deny { .. }),
            "{decision:?}"
        );
    }

    #[test]
    fn deny_only_rule_never_escalates_and_omits_explain_hint() {
        let parsed = ParsedCommand::new("cat foo.txt # omni:ask[shell-file-read] -- urgent");
        let diagnostics = vec![make_diagnostic("shell-file-read", "Reads file via shell.")];

        let decision = evaluate_command_diagnostics(&parsed, &diagnostics);

        let PreToolDecision::Deny { reason } = decision else {
            panic!("expected Deny, got {decision:?}");
        };
        assert!(!reason.contains("--explain"));
    }

    #[test]
    fn mixed_escalatable_and_deny_only_diagnostics_stay_deny() {
        let parsed = ParsedCommand::new(
            "jj --no-pager squash -u --into shared_rev # omni:ask[shared-workspace-rewrite, global-flag-before-subcommand] -- fold",
        );
        let diagnostics = vec![
            make_diagnostic(
                "global-flag-before-subcommand",
                "Global flag before subcommand.",
            ),
            make_diagnostic("shared-workspace-rewrite", "Rewrites shared commit."),
        ];

        let decision = evaluate_command_diagnostics(&parsed, &diagnostics);

        let PreToolDecision::Deny { reason } = decision else {
            panic!("expected Deny, got {decision:?}");
        };
        assert!(!reason.contains("how to request user confirmation"));
    }

    #[test]
    fn multiple_escalatable_rules_require_every_rule_named() {
        let diagnostics = vec![
            make_diagnostic("rule-a", "Summary A."),
            make_diagnostic("rule-b", "Summary B."),
        ];
        let partial = ParsedCommand::new("cmd # omni:ask[rule-a] -- only A");
        let complete = ParsedCommand::new("cmd # omni:ask[rule-a, rule-b] -- both A and B");

        let partial_decision = evaluate_command_diagnostics_with(&partial, &diagnostics, |_| true);
        let complete_decision =
            evaluate_command_diagnostics_with(&complete, &diagnostics, |_| true);

        assert!(matches!(partial_decision, PreToolDecision::Deny { .. }));
        assert_eq!(
            complete_decision,
            PreToolDecision::ForceAsk {
                reason: indoc::indoc! {"
                    [rule-a] Summary A.
                      Agent rationale: both A and B

                    [rule-b] Summary B.
                      Agent rationale: both A and B"}
                .to_owned(),
            }
        );
    }

    #[test]
    fn separate_ask_comments_cover_distinct_rules_and_first_reason_wins_on_duplicate() {
        let parsed = ParsedCommand::new(indoc::indoc! {"
            # omni:ask[rule-a] -- first A reason
            # omni:ask[rule-a, rule-b] -- second reason
            cmd"});
        let diagnostics = vec![
            make_diagnostic("rule-a", "Summary A."),
            make_diagnostic("rule-b", "Summary B."),
        ];

        let decision = evaluate_command_diagnostics_with(&parsed, &diagnostics, |_| true);

        assert_eq!(
            decision,
            PreToolDecision::ForceAsk {
                reason: indoc::indoc! {"
                    [rule-a] Summary A.
                      Agent rationale: first A reason

                    [rule-b] Summary B.
                      Agent rationale: second reason"}
                .to_owned(),
            }
        );
    }

    #[test]
    fn repeated_escalatable_rule_deduplicates_explain_pointer_and_keeps_every_summary() {
        let diagnostics = vec![
            make_diagnostic("shared-workspace-rewrite", "First shared rewrite."),
            make_diagnostic("shared-workspace-rewrite", "Second shared rewrite."),
        ];
        let bare = ParsedCommand::new("jj abandon a && jj abandon b");
        let escalated = ParsedCommand::new(
            "jj abandon a && jj abandon b # omni:ask[shared-workspace-rewrite] -- sibling idle",
        );

        let bare_decision = evaluate_command_diagnostics(&bare, &diagnostics);
        let escalated_decision = evaluate_command_diagnostics(&escalated, &diagnostics);

        let PreToolDecision::Deny { reason } = bare_decision else {
            panic!("expected Deny, got {bare_decision:?}");
        };
        assert!(reason.contains("omnicoach --explain shared-workspace-rewrite` to check"));
        assert_eq!(
            escalated_decision,
            PreToolDecision::ForceAsk {
                reason: indoc::indoc! {"
                    [shared-workspace-rewrite] First shared rewrite.
                      Agent rationale: sibling idle

                    [shared-workspace-rewrite] Second shared rewrite.
                      Agent rationale: sibling idle"}
                .to_owned(),
            }
        );
    }

    #[test]
    fn unknown_rule_name_fails_closed_to_deny_without_explain_hint() {
        let parsed = ParsedCommand::new("cmd # omni:ask[nonexistent-rule] -- reason");
        let diagnostics = vec![make_diagnostic("nonexistent-rule", "Unknown rule.")];

        let decision = evaluate_command_diagnostics(&parsed, &diagnostics);

        let PreToolDecision::Deny { reason } = decision else {
            panic!("expected Deny, got {decision:?}");
        };
        assert!(!reason.contains("--explain"));
    }
}

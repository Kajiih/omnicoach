//! Coaching checks for shell pipelines executed outside the terminal sandbox.

use crate::command_lint::command::{ParsedCommand, ShellScope};
use crate::command_lint::contract::{CommandEnv, CommandRule, HookEscalation, SandboxMode};
use crate::diagnostic::{Diagnostic, RuleName, ViolationTemplate, violation_template};
use crate::rule_declaration::{
    Classification, CommandExample, Consensus, Declaration, ImpactedQuality, Reference, RuleDoc,
    RuleOptions, Topic,
};

const TEMPLATE: ViolationTemplate = violation_template! {
    summary: "Unsandboxed shell command uses a pipeline.",
    rationale: "Piping outside the sandbox forces approval of every downstream stage (such as `head`, `tail`, `grep`, or `sed`) and elevates output filtering out of the sandbox.",
    suggestion: "Run the unsandboxed command on its own so the harness captures its output, or redirect stdout to an absolute path in `/tmp` or a scratch directory and inspect or filter that file in a separate sandboxed command or with a file-reading tool (for example `read_file` or `Read`).",
};

/// The rule's declaration: flags shell pipelines (`|`, `|&`) executed with sandbox bypass enabled.
pub const RULE: CommandRule = CommandRule {
    declaration: Declaration {
        name: RuleName("unsandboxed-shell-pipeline"),
        template: &TEMPLATE,
        languages: &[],
        options: RuleOptions::none(),
        classification: Classification {
            topics: &[Topic::COMMAND_LINE],
            consensus: Consensus::Opinionated,
            impacted_quality: ImpactedQuality::Maintainability,
        },
        doc: RuleDoc {
            summary: "Flags shell pipelines executed outside the terminal sandbox.",
            what_it_does: indoc::indoc! {r"
                Active only when a command requests execution outside the terminal sandbox
                (`--bypass-sandbox` on `omnicoach command`, or `BypassSandbox: true` in hook
                payloads). Flags every outermost multi-stage shell pipeline (`|` or `|&`),
                including pipelines with compound stages or inside command and process
                substitutions, while avoiding duplicate diagnostics for pipelines nested inside
                an enclosing pipeline."},
            why_is_this_bad: indoc::indoc! {r"
                Prefix-based command approval engines split shell pipelines and require every
                stage to be authorized independently. Users cannot safely add general text filters
                (`grep`, `head`, `tail`, `sed`, `awk`, `wc`, `jq`) to an unsandboxed allowlist
                because prefix grants cover arbitrary file reads, so piping an unsandboxed command
                causes repeated approval prompts and unnecessarily elevates output processing
                outside the sandbox.

                Run the unsandboxed command on its own so the harness captures its output, or
                redirect stdout to an absolute path in `/tmp` or a scratch directory and inspect
                or filter that file in a separate sandboxed command or with a file-reading tool."},
            when_to_allow: Some(indoc::indoc! {r#"
                Disable this rule via `ignore = ["unsandboxed-shell-pipeline"]` in
                `~/.config/omnicoach/config.toml` (or `.omnicoach.toml` when no global config is
                present) for harnesses without pipeline-splitting prefix approval, or for streaming
                pipelines whose output cannot be buffered to disk before inspection."#}),
            known_problems: Some(indoc::indoc! {r#"
                Pipelines inside quoted command strings passed to sub-shells or remote launchers
                (`bash -lc 'a | b'`, `ssh host 'a | b'`, `eval "$CMD"`), command substitutions
                inside unquoted here-document bodies (`cat <<EOF\n$(a | b)\nEOF`), Bash extended
                test expressions (`[[ "$(a | b)" == x ]]`), parameter-expansion or arithmetic
                constructs (`${VAR:-$(a | b)}`, `$(( $(a | b) ))`, `(( $(a | b) ))`, and
                arithmetic `for` headers), and unparseable shell commands are not flagged (plain
                static `bash -c`, `sh -c`, and `eval` wrappers are covered by
                `redundant-shell-wrapper`)."#}),
            references: &[
                Reference {
                    title: "POSIX.1-2024 XCU §2.9.2 Pipelines",
                    url: "https://pubs.opengroup.org/onlinepubs/9799919799/utilities/V3_chap02.html#tag_19_09_02",
                },
                Reference {
                    title: "GNU Bash Reference Manual §3.2.3 Pipelines",
                    url: "https://www.gnu.org/software/bash/manual/html_node/Pipelines.html",
                },
            ],
            examples: &[CommandExample {
                flagged: "jj file show -r @- src/lib.rs | head -n 25",
                flagged_span: "jj file show -r @- src/lib.rs | head -n 25",
                fixed: "jj file show -r @- src/lib.rs",
            }],
        },
    },
    hook_escalation: HookEscalation::DenyOnly,
    check: check_command,
};

fn check_command(
    rule: &CommandRule,
    parsed: &ParsedCommand,
    env: &CommandEnv<'_>,
) -> Vec<Diagnostic> {
    if env.sandbox_mode() != SandboxMode::Bypassed {
        return Vec::new();
    }
    parsed
        .pipelines()
        .filter(|pipeline| !pipeline.enclosing_scopes().contains(&ShellScope::Pipeline))
        .map(|pipeline| rule.diagnostic_at(parsed, pipeline.span(), &[]))
        .collect()
}

#[cfg(test)]
crate::test_utils::command_rule_test!(
    RULE,
    sandbox: Bypassed,
    {
        pass: [
            single_command => "jj file show -r @- src/lib.rs",
            negated_single_command => "! jj status",
            timed_single_command => "time jj status",
            redirect_to_absolute_tmp => "jj file show -r @- src/lib.rs > /tmp/out.txt",
            logical_or_not_pipeline => "jj status || jj log -n 5",
            logical_and_not_pipeline => "jj status && jj log -n 5",
            quoted_pipe_in_single_quotes => "jj log -r 'a | b'",
            quoted_pipe_in_double_quotes => r#"cs -- "foo|bar""#,
            pipe_inside_quoted_bash_c => "bash -c 'jj status | head -n 5'",
            pipe_inside_unquoted_heredoc_body => r#"
                cat <<EOF
                $(jj status | head -n 1)
                EOF"#,
            pipe_inside_extended_test => r#"[[ "$(jj status | head -n 1)" == "x" ]]"#,
        ],
        fail: [
            simple_two_stage_pipeline => "jj file show -r @- src/lib.rs | head -n 25" => {
                summary: "Unsandboxed shell command uses a pipeline.",
                suggestion: "Run the unsandboxed command on its own so the harness captures its output",
            },
            stderr_and_stdout_pipe => "blaze test //foo |& tail -n 20",
            three_stage_pipeline => "jj diff | grep foo | head -n 10",
            trailing_redirect_on_last_stage => "jj diff | grep foo 2>/dev/null",
            stderr_to_stdout_redirect_on_last_stage => "blaze test //foo | tail -n 30 2>&1",
            output_redirect_on_last_stage => "jj status | head -n 5 > /tmp/out.txt",
            prefix_env_and_input_redirect_on_first_stage => "FOO=1 < in.txt cat | head -n 5",
            redirect_only_first_stage => "< in.txt | head -n 5",
            redirect_only_last_stage => "jj status | > /tmp/out.txt",
            pipeline_after_chained_cd => "cd /ws && blaze test //foo 2>&1 | tail -n 20" => "blaze test //foo 2>&1 | tail -n 20",
            compound_brace_group_pipeline => "{ jj status; jj log -n 5; } | head -n 10",
            subshell_pipeline => "(cd /ws && blaze test //foo) | tail -n 20",
            for_loop_pipeline => r#"for x in a b; do echo "$x"; done | wc -l"#,
            if_clause_last_stage => "jj status | if grep -q foo; then echo yes; fi",
            nested_subshell_pipeline_reports_outer_only => "(jj status | grep M) | head -n 5",
            nested_brace_pipeline_reports_outer_only => "{ jj status | grep M; } | head -n 5",
            nested_command_substitution_in_pipeline_reports_outer_only => r#"echo "$(jj status | head -n 1)" | wc -l"#,
            nested_redirect_command_substitution_in_pipeline_reports_outer_only => r#"jj status > "$(echo a | cat)" | head -n 5"#,
            standalone_command_substitution_pipeline => r#"echo "$(jj status | head -n 1)""# => "jj status | head -n 1",
            standalone_command_substitution_with_utf8_prefix => r#"echo "héllo $(jj status | head -n 1)""# => "jj status | head -n 1",
            standalone_redirect_command_substitution_pipeline => r#"jj status > "$(echo a | cat)""# => "echo a | cat",
            standalone_process_substitution_pipeline => "diff <(jj diff | sort) file.txt" => "jj diff | sort",
            negated_pipeline => "! jj status | grep -q foo",
            timed_pipeline => "time jj status | head -n 5",
            heredoc_first_stage_pipeline => r#"
                cat <<'EOF' | head -n 1
                hi
                EOF"#,
            heredoc_last_stage_pipeline => r#"
                jj status | cat <<'EOF'
                hi
                EOF"#,
        ],
    }
);

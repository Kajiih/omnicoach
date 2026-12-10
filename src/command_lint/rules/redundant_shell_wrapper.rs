//! Coaching checks for shell commands wrapped in `bash -c`, `sh -c`, or static `eval`.

use crate::command_lint::command::{
    FlagName, InterceptedCommand, OptionOrder, ParsedCommand, StrictCliSpec,
};
use crate::command_lint::contract::{CommandEnv, CommandRule, HookEscalation};
use crate::diagnostic::{Diagnostic, RuleName, ViolationTemplate, violation_template};
use crate::rule_declaration::{
    Classification, CommandExample, Consensus, Declaration, ImpactedQuality, Reference, RuleDoc,
    RuleOptions, Topic,
};

const SHELL_SPEC: StrictCliSpec = StrictCliSpec {
    order: OptionOrder::StopAtFirstPositional,
    short_flags: "c",
    ..StrictCliSpec::DEFAULT
};

const EVAL_SPEC: StrictCliSpec = StrictCliSpec {
    order: OptionOrder::StopAtFirstPositional,
    ..StrictCliSpec::DEFAULT
};

const TEMPLATE: ViolationTemplate = violation_template! {
    summary: "Shell command `{program}` wraps static shell commands.",
    rationale: "Wrapping static commands in an extra shell evaluation layer breaks prefix-based command approval, hides inner commands from static checks, and adds unnecessary quoting layers.",
    suggestion: "Run the inner commands directly in the shell without `{program}` (use a subshell `( ... )` or brace group `{ ...; }` when you need isolated `cd`, shell state, or shared redirections).",
};

/// The rule's declaration: flags plain static `bash -c`, `sh -c`, and `eval` wrappers.
pub const RULE: CommandRule = CommandRule {
    declaration: Declaration {
        name: RuleName("redundant-shell-wrapper"),
        template: &TEMPLATE,
        languages: &[],
        options: RuleOptions::none(),
        classification: Classification {
            topics: &[Topic::COMMAND_LINE],
            consensus: Consensus::Opinionated,
            impacted_quality: ImpactedQuality::Maintainability,
        },
        doc: RuleDoc {
            summary: "Flags redundant `bash -c`, `sh -c`, and static `eval` shell wrappers.",
            what_it_does: indoc::indoc! {r#"
                Checks simple shell commands invoking `bash` or `sh` (by executable base name) with
                plain `-c` and a single non-blank static command string, as well as the shell
                built-in `eval` with static arguments (at least one non-blank).

                Mode-changing shell flags (`-n`, `-l`, `-i`, `-e`, `-u`, `-o`, `-O`, `--posix`,
                `--norc`, `+e`), extra positional operands (`$0`/`$1`), dynamic shell expansions
                (`bash -c "$CMD"`, `eval "$(ssh-agent -s)"`), leading `VAR=val` environment
                assignments, other shells (`zsh`, `dash`, `fish`, `ksh`), and launcher-wrapped
                subshells (`xargs`, `find -exec`, `timeout`, `env`, `sudo`, `ssh`) are not flagged."#},
            why_is_this_bad: indoc::indoc! {r"
                When commands already run inside a `bash` runner, wrapping static commands in
                `bash -c`, `sh -c`, or `eval` prevents prefix-based command allowlists from
                matching the real command, hides the inner commands from static checks such as
                `shell-file-read`, `inline-interpreter-script`, and `unsandboxed-shell-pipeline`,
                and introduces nested quoting layers.

                Run the inner commands directly in the shell without the wrapper. Use a subshell
                `( ... )` when you need isolated `cd` or shell state, or a brace group `{ ...; }`
                for shared redirections."},
            when_to_allow: Some(indoc::indoc! {r#"
                Disable this rule via `ignore = ["redundant-shell-wrapper"]` in
                `~/.config/omnicoach/config.toml` (or `.omnicoach.toml` when no global config is
                present) when explicitly testing the host's `/bin/sh` symlink, or in a harness that
                does not already execute commands in `bash` or use prefix-based approval. To request
                POSIX mode explicitly without disabling this rule, prefer `bash --posix -c` or
                `dash -c`."#}),
            known_problems: Some(indoc::indoc! {r#"
                Mixed static-and-dynamic command strings (`bash -c "cd $DIR && ls"`), builtin or
                command-prefix invocations (`command bash -c`, `builtin eval`), and stdin or piped
                shell scripts (`bash <<'EOF'`, `sh <<< '...'`, `cmd | sh`) are not flagged."#}),
            references: &[
                Reference {
                    title: "POSIX.1-2024 XCU: sh",
                    url: "https://pubs.opengroup.org/onlinepubs/9799919799/utilities/sh.html",
                },
                Reference {
                    title: "POSIX.1-2024 XCU: eval",
                    url: "https://pubs.opengroup.org/onlinepubs/9799919799/utilities/V3_chap02.html#eval",
                },
                Reference {
                    title: "GNU Bash Reference Manual §6.1 Invoking Bash",
                    url: "https://www.gnu.org/software/bash/manual/html_node/Invoking-Bash.html",
                },
                Reference {
                    title: "GNU Bash Reference Manual §4.1 Bourne Shell Builtins (eval)",
                    url: "https://www.gnu.org/software/bash/manual/html_node/Bourne-Shell-Builtins.html#index-eval",
                },
            ],
            examples: &[CommandExample {
                flagged: "bash -c 'cd crates/app && cargo test'",
                flagged_span: "bash -c 'cd crates/app && cargo test'",
                fixed: "cd crates/app && cargo test",
            }],
        },
    },
    hook_escalation: HookEscalation::DenyOnly,
    check: check_command,
};

fn check_command(
    rule: &CommandRule,
    parsed: &ParsedCommand,
    _env: &CommandEnv<'_>,
) -> Vec<Diagnostic> {
    parsed
        .commands()
        .iter()
        .filter(|cmd| is_redundant_shell_wrapper(cmd))
        .map(|cmd| rule.diagnostic_at(parsed, cmd.span, &[("program", cmd.program_name())]))
        .collect()
}

fn is_redundant_shell_wrapper(cmd: &InterceptedCommand) -> bool {
    if !cmd.env_assignments.is_empty() || cmd.has_dynamic_word() {
        return false;
    }
    if matches!(cmd.program_base_name(), "bash" | "sh") {
        is_redundant_shell_c(cmd)
    } else if cmd.program_name() == "eval" {
        is_redundant_eval(cmd)
    } else {
        false
    }
}

fn is_redundant_shell_c(cmd: &InterceptedCommand) -> bool {
    SHELL_SPEC.parse(&cmd.arguments).is_some_and(|parsed| {
        parsed.has_flag(FlagName::Short('c'))
            && matches!(
                parsed.positionals(),
                [script]
                    if !script.text.trim().is_empty()
                        && (parsed.has_double_dash_before_positional(0)
                            || (script.text != "-" && !script.text.starts_with('+')))
            )
    })
}

fn is_redundant_eval(cmd: &InterceptedCommand) -> bool {
    EVAL_SPEC.parse(&cmd.arguments).is_some_and(|parsed| {
        parsed
            .positionals()
            .iter()
            .any(|arg| !arg.text.trim().is_empty())
    })
}

#[cfg(test)]
crate::test_utils::command_rule_test!(
    RULE,
    {
        pass: [
            zsh_dialect_switch => "zsh -c 'echo hi'",
            dash_dialect_switch => "dash -c 'echo hi'",
            bash_syntax_check_flag => "bash -n -c 'echo hi'",
            bash_login_clustered_flag => "bash -lc 'echo hi'",
            bash_flag_after_c => "bash -c -e 'echo hi'",
            bash_posix_long_flag => "bash --posix -c 'echo hi'",
            bash_plus_option_before_c => "bash +e -c 'echo hi'",
            bash_plus_option_after_c => "bash -c +e 'echo hi'",
            bash_positional_parameters => r#"bash -c 'type -t "$1"' -- git"#,
            bash_trailing_c_as_dollar_zero => r#"bash -c 'echo "$0"' -c"#,
            bash_script_file => "bash script.sh",
            bash_double_dash_treats_c_as_script => "bash -- -c 'echo hi'",
            bash_single_dash_before_script => "bash -c - 'echo hi'",
            bash_dangling_c => "bash -c",
            bash_dangling_c_double_dash => "bash -c --",
            bash_dangling_c_single_dash => "bash -c -",
            bash_dangling_c_plus_option => "bash -c +e",
            bash_attached_c_invalid_options => "bash -c'echo hi'",
            bash_dynamic_script_arg => r#"bash -c "$CMD""#,
            bash_dynamic_script_after_double_dash => r#"bash -c -- "$CMD""#,
            bash_mixed_dynamic_script => r#"bash -c "cd $DIR && cargo test""#,
            tilde_expanded_shell_program => "~/bin/bash -c 'echo hi'",
            bash_leading_env_assignment => r#"FOO=1 bash -c 'echo "$FOO" && ls'"#,
            eval_leading_env_assignment => r#"FOO=1 eval 'echo "$FOO"'"#,
            bash_empty_script => "bash -c ''",
            bash_whitespace_script => "bash -c '   '",
            eval_bare => "eval",
            eval_double_dash_only => "eval --",
            eval_empty_string => "eval ''",
            eval_whitespace_args => "eval '' '  '",
            eval_dynamic_command_substitution => r#"eval "$(ssh-agent -s)""#,
            eval_dynamic_after_double_dash => r#"eval -- "$(brew shellenv)""#,
            eval_mixed_dynamic_string => r#"eval "ssh -G $case""#,
            eval_dynamic_second_positional => r#"eval echo "$FOO""#,
            eval_unknown_option => "eval -x 'echo hi'",
            eval_qualified_path => "/usr/bin/eval 'jj status'",
            nix_eval_subcommand => "nix eval .#foo",
            bash_stdin_heredoc => r#"
                bash <<'EOF'
                jj status
                EOF"#,
            piped_installer_sh => "curl -LsSf https://example.com/install.sh | sh",
            xargs_launcher_sh => "xargs -I {} sh -c 'echo {}'",
            env_launcher_bash => r#"env -i HOME="$HOME" /bin/bash -c 'echo hi'"#,
        ],
        fail: [
            bash_plain_c => "bash -c 'cd crates/app && cargo test'" => {
                summary: "Shell command `bash` wraps static shell commands.",
                suggestion: "Run the inner commands directly in the shell without `bash`",
            },
            bash_qualified_path => r#"/bin/bash -c "which chezmoi || true""# => {
                summary: "Shell command `/bin/bash` wraps static shell commands.",
            },
            sh_plain_c => "sh -c 'jj status'" => {
                summary: "Shell command `sh` wraps static shell commands.",
            },
            sh_qualified_path => "/usr/bin/sh -c 'ls'",
            bash_c_with_double_dash => "bash -c -- 'jj status'",
            bash_c_double_dash_plus_operand => "bash -c -- +cmd",
            bash_c_escaped_dollar_in_double_quotes => r#"bash -c "echo \$HOME && ls""#,
            bash_repeated_c_cluster => "bash -cc 'jj status'",
            bash_c_with_static_redirect => "bash -c 'cmd1; cmd2' > /tmp/out.txt",
            bash_c_with_dynamic_output_redirect => r#"bash -c 'jj status' > "$OUT""#,
            timed_bash_c => "time bash -c 'source ~/.bashrc'" => "bash -c 'source ~/.bashrc'",
            chained_sh_c => "echo ok && sh -c 'jj status'" => "sh -c 'jj status'",
            command_substitution_bash_c => "echo $(bash -c 'pwd')" => "bash -c 'pwd'",
            piped_bash_c => "bash -c 'jj status' | head -n 5" => "bash -c 'jj status'",
            eval_single_quoted => "eval 'jj status'" => {
                summary: "Shell command `eval` wraps static shell commands.",
                suggestion: "Run the inner commands directly in the shell without `eval`",
            },
            eval_double_quoted_static => r#"eval "echo hi && ls""#,
            eval_multiple_static_words => "eval echo hi",
            eval_trailing_flag_after_positional => "eval jj log -n 5",
            eval_with_double_dash => "eval -- 'jj status'",
            eval_double_dash_flag_like_operand => "eval -- -n",
            eval_blank_then_non_blank_word => "eval '' 'jj status'",
        ],
    }
);

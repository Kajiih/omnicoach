//! Validation checks for global CLI flags placed before a subcommand.

use crate::command_lint::command::{
    ParsedCommand, PreSubcommandSpec, SubcommandCliSchema, extract_leading_global_flags,
};
use crate::command_lint::contract::{CommandEnv, CommandRule, HookEscalation};
use crate::command_lint::vcs::JJ_SUBCOMMAND_CLI_SCHEMA;
use crate::diagnostic::{Diagnostic, RuleName, ViolationTemplate, violation_template};
use crate::rule_declaration::{
    Classification, CommandExample, Consensus, Declaration, ImpactedQuality, Reference, RuleDoc,
    RuleOptions, Topic,
};

const TEMPLATE: ViolationTemplate = violation_template! {
    summary: "`{command}` places `{flag}` before subcommand `{subcommand}`.",
    rationale: "Leading flags shift the subcommand out of the first argument slot and prevent prefix-based command rules from matching the subcommand.",
    suggestion: "Move global flags after the subcommand: `{replacement}`.",
};

/// The rule's declaration: flags `clap`-based subcommand CLIs (`jj`, `cargo`, `uv`) when global
/// flags appear before the subcommand instead of after it.
pub const RULE: CommandRule = CommandRule {
    declaration: Declaration {
        name: RuleName("global-flag-before-subcommand"),
        template: &TEMPLATE,
        languages: &[],
        options: RuleOptions::none(),
        classification: Classification {
            topics: &[Topic::COMMAND_LINE],
            consensus: Consensus::Opinionated,
            impacted_quality: ImpactedQuality::Maintainability,
        },
        doc: RuleDoc {
            summary: "Flags global CLI flags placed before the subcommand.",
            what_it_does: indoc::indoc! {r"
                Checks shell invocations of `jj`, `cargo`, and `uv` and flags commands where one or
                more global flags appear before the subcommand token, while exempting standalone
                top-level flags such as `--help`, `--version`, `cargo --list`, and
                `cargo --explain`."},
            why_is_this_bad: indoc::indoc! {r"
                Prefix-based command allowlists and shell history filters match the binary and its
                subcommand in the first two tokens (`jj log`, `cargo test`, `uv run`). Placing a
                global flag such as `--no-pager`, `-R .`, or `--locked` before the subcommand
                shifts the subcommand out of the first argument slot, breaking prefix matching
                even though `clap`-based CLIs accept global flags after the subcommand.

                Place the subcommand immediately after the binary (or after a leading `cargo`
                `+toolchain` selector) and pass global flags after the subcommand."},
            when_to_allow: None,
            known_problems: Some(indoc::indoc! {r"
                Only `clap`-based subcommand CLIs registered in the rule's schema table (`jj`,
                `cargo`, and `uv`) are checked; non-`clap` CLIs such as `git` reject top-level
                flags when placed after the subcommand."}),
            references: &[Reference {
                title: "clap: Arg::global",
                url: "https://docs.rs/clap/latest/clap/struct.Arg.html#method.global",
            }],
            examples: &[CommandExample {
                flagged: "jj --no-pager log -n 5",
                flagged_span: "jj --no-pager log -n 5",
                fixed: "jj log --no-pager -n 5",
            }],
        },
    },
    hook_escalation: HookEscalation::DenyOnly,
    check: check_command,
};

/// Registered `clap`-based subcommand CLIs (`jj`, `cargo`, `uv`) whose global flags can be moved
/// after the subcommand. Non-`clap` subcommand CLIs such as `git` (`git -C <dir> status`,
/// `git --no-pager log`) reject top-level flags after the subcommand and must not be added here.
const SUBCOMMAND_CLI_SCHEMAS: &[SubcommandCliSchema] = &[
    JJ_SUBCOMMAND_CLI_SCHEMA,
    SubcommandCliSchema {
        program_name: "cargo",
        pre_subcommand_spec: PreSubcommandSpec {
            short_values: "CZ",
            long_values: &["color", "config"],
            abort_shorts: "hV",
            abort_longs: &["help", "version", "list", "explain"],
        },
        allows_plus_toolchain: true,
    },
    SubcommandCliSchema {
        program_name: "uv",
        pre_subcommand_spec: PreSubcommandSpec {
            long_values: &[
                "color",
                "directory",
                "project",
                "config-file",
                "cache-dir",
                "python",
                "python-preference",
                "python-fetch",
                "allow-insecure-host",
            ],
            abort_shorts: "hV",
            abort_longs: &["help", "version"],
            ..PreSubcommandSpec::DEFAULT
        },
        allows_plus_toolchain: false,
    },
];

fn check_command(
    rule: &CommandRule,
    parsed: &ParsedCommand,
    _env: &CommandEnv<'_>,
) -> Vec<Diagnostic> {
    let source = parsed.source();
    parsed
        .commands()
        .iter()
        .filter_map(|cmd| {
            let leading = extract_leading_global_flags(cmd, SUBCOMMAND_CLI_SCHEMAS)?;
            let command_slice = &source[cmd.span.start..cmd.span.end];
            let replacement = leading.reorder_subcommand_first(cmd, source);
            Some(rule.diagnostic_at(
                parsed,
                cmd.span,
                &[
                    ("command", command_slice),
                    ("flag", &leading.first_flag),
                    ("subcommand", &leading.subcommand),
                    ("replacement", &replacement),
                ],
            ))
        })
        .collect()
}

#[cfg(test)]
crate::test_utils::command_rule_test!(RULE, {
    pass: [
        jj_subcommand_first => "jj log --no-pager -n 5",
        jj_repo_after_subcommand => "jj status -R /tmp/ws --no-pager",
        cargo_subcommand_first => "cargo test --locked --lib",
        cargo_plus_toolchain_before_subcommand => "cargo +nightly test --locked",
        uv_subcommand_first => "uv run --directory /tmp/app pytest",
        git_top_level_flag_exempt => "git -C /tmp/repo status",
        git_no_pager_exempt => "git --no-pager log -n 5",
        standalone_help_flag => "jj --help",
        standalone_version_flag => "cargo --version",
        standalone_cargo_list => "cargo --list",
        standalone_cargo_explain => "cargo --explain E0308",
        standalone_cargo_explain_equals => "cargo --color=never --explain=E0308",
        standalone_cargo_short_version_cluster => "cargo -qV test",
        cargo_z_script_spaced => "cargo +nightly -Z script foo.rs",
        cargo_z_script_glued => "cargo +nightly -Zscript foo.rs",
        cargo_z_script_short_equals => "cargo +nightly -Z=script foo.rs",
        cargo_flags_only_long_value => "cargo --color never",
        uv_short_c_does_not_consume_directory_value => "uv -C /tmp/app run pytest",
        flags_without_subcommand => "jj -R /tmp/ws --no-pager",
        double_dash_terminator => "jj --no-pager -- log",
    ],
    fail: [
        jj_leading_boolean_flag => "jj --no-pager log -n 5" => {
            summary: "places `--no-pager` before subcommand `log`",
            suggestion: "`jj log --no-pager -n 5`",
        },
        jj_leading_short_option_with_value => "jj -R /tmp/ws status",
        jj_leading_glued_short_option => "jj -R. diff",
        jj_leading_glued_repo_and_config => "jj -R. --config ui.paginate=never diff",
        jj_leading_long_equals_option => "jj --repository=/tmp/ws bookmark list",
        jj_multiple_leading_flags => "jj --no-pager --ignore-working-copy -R . log -n 5",
        jj_interspersed_redirect => "jj --no-pager 2>/dev/null log -n 5",
        path_qualified_jj_binary => "/usr/bin/jj --no-pager status",
        cargo_leading_locked_flag => "cargo --locked test --lib",
        cargo_plus_toolchain_then_flag => "cargo +nightly --locked test" => {
            suggestion: "`cargo +nightly test --locked`",
        },
        cargo_leading_short_cluster => "cargo -vC /tmp/crate check",
        uv_leading_boolean_flag => "uv --offline sync",
        uv_leading_option_with_value => "uv --directory /tmp/app run pytest",
        uv_leading_short_quiet_flag => "uv -q run pytest",
        uv_leading_allow_insecure_host => "uv --allow-insecure-host example.com run pytest",
        inside_pipeline => "jj --no-pager log -n 5 | head" => "jj --no-pager log -n 5",
        inside_command_substitution => r#"echo "$(cargo --quiet check)""# => "cargo --quiet check",
    ],
});

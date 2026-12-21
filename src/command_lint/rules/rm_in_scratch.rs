//! Coaching checks for shell commands that delete files in the session scratch directory.

use std::path::{Path, PathBuf};

use crate::command_lint::command::{
    CliSpec, CommandArg, InterceptedCommand, ParsedCommand, WordExpansion,
};
use crate::command_lint::contract::{CommandEnv, CommandRule, HookEscalation};
use crate::diagnostic::{Diagnostic, RuleName, ViolationTemplate, violation_template};
use crate::paths::{path_is_within, resolve_against_cwd, try_resolve_against_cwd};
use crate::rule_declaration::{
    Classification, CommandExample, Consensus, Declaration, ImpactedQuality, Reference, RuleDoc,
    RuleOptions, Topic,
};

// In GNU/POSIX `rm`, `rmdir`, and `unlink`, no option consumes a separate space-separated value
// token; `--interactive[=WHEN]` and `--preserve-root[=all]` only accept attached `=value`.
const DELETE_SPEC: CliSpec = CliSpec {
    abort_longs: &["help", "version"],
    ..CliSpec::DEFAULT
};

const TEMPLATE: ViolationTemplate = violation_template! {
    summary: "Shell command `{program}` deletes files in the session scratch directory.",
    rationale: "Deleting disposable files in the session scratch directory pauses execution on a destructive-command approval prompt for cleanup nobody needs and discards persisted intermediate artifacts.",
    suggestion: "Leave scratch files in place, overwrite them with your file-writing tool, or pick a new filename (use `/tmp` for ephemeral build or staging directories that require cleanup).",
};

/// The rule's declaration: flags `rm`, `rmdir`, and `unlink` targeting the session scratch directory.
pub const RULE: CommandRule = CommandRule {
    declaration: Declaration {
        name: RuleName("rm-in-scratch"),
        template: &TEMPLATE,
        languages: &[],
        options: RuleOptions::none(),
        classification: Classification {
            topics: &[Topic::COMMAND_LINE],
            consensus: Consensus::Opinionated,
            impacted_quality: ImpactedQuality::Maintainability,
        },
        doc: RuleDoc {
            summary: "Flags shell commands that delete files inside the session scratch directory.",
            what_it_does: indoc::indoc! {r"
                Active only when session scratch-directory context is supplied (`--scratch-dir` on
                `omnicoach command`, or `artifactDirectoryPath/scratch` in `omnicoach hook`).

                Checks `rm`, `rmdir`, and `unlink` invocations (by executable base name) in both
                sandboxed and sandbox-bypassed modes, and flags commands with at least one static
                operand or static-directory glob resolving to the session scratch directory itself
                or any path beneath it (accounting for in-scope `cd` builtins). Sibling paths,
                in-repo `scratch/` directories, parent artifact files outside `scratch/` (such as
                `.url.json` bookmarks), and dynamic paths are not flagged."},
            why_is_this_bad: indoc::indoc! {r"
                Deleting throwaway files in the persisted session scratch directory interrupts
                autonomous execution on destructive-command approval prompts for unnecessary
                cleanup and removes persisted intermediate artifacts.

                Leave scratch files in place, overwrite them with your file-writing tool, or pick a
                new filename. Use `/tmp` for ephemeral build or staging directories that require
                cleanup."},
            when_to_allow: Some(indoc::indoc! {r#"
                When reclaiming substantial disk space from a large obsolete output already inside
                the session scratch directory (such as a forgotten workspace checkout or a
                multi-gigabyte archive) where leaving the files in place is impractical. Do not
                escalate routine cleanup of small scripts, logs, or temporary files—leave those
                persisted or overwrite them instead.

                For workflows that routinely prune scratch outputs, disable this rule via
                `ignore = ["rm-in-scratch"]` in `~/.config/omnicoach/config.toml` (or
                `.omnicoach.toml` when no global config is present)."#}),
            known_problems: Some(indoc::indoc! {r#"
                Dynamic paths (`rm -rf "$SCRATCH/foo"`, `rm ~/...`), upward-traversing globs
                (`rm <scratch>/*/../*`), non-`rm`/`rmdir`/`unlink` deletion (`find -delete`,
                `python3 -c 'os.unlink(...)'`—covered by `inline-interpreter-script`), command
                wrappers (`xargs`, `env`, `bash -lc`—plain static `bash -c`, `sh -c`, and `eval`
                wrappers are covered by `redundant-shell-wrapper`), and symlinks pointing into the
                scratch directory are not flagged."#}),
            references: &[
                Reference {
                    title: "POSIX.1-2024 XCU: rm",
                    url: "https://pubs.opengroup.org/onlinepubs/9799919799/utilities/rm.html",
                },
                Reference {
                    title: "POSIX.1-2024 XCU: rmdir",
                    url: "https://pubs.opengroup.org/onlinepubs/9799919799/utilities/rmdir.html",
                },
                Reference {
                    title: "POSIX.1-2024 XCU: unlink",
                    url: "https://pubs.opengroup.org/onlinepubs/9799919799/utilities/unlink.html",
                },
            ],
            examples: &[CommandExample {
                flagged: "rm -f /session/scratch/status.txt",
                flagged_span: "rm -f /session/scratch/status.txt",
                fixed: "# Leave /session/scratch/status.txt persisted, or overwrite it with the file tool.",
            }],
        },
    },
    hook_escalation: HookEscalation::AllowForceAsk,
    check: check_command,
};

fn check_command(
    rule: &CommandRule,
    parsed: &ParsedCommand,
    env: &CommandEnv<'_>,
) -> Vec<Diagnostic> {
    let Some(scratch_dir) = env.scratch_dir() else {
        return Vec::new();
    };
    let normalized_scratch = resolve_against_cwd(scratch_dir, Some(env.working_dir()));
    parsed
        .commands()
        .iter()
        .filter(|cmd| targets_scratch_dir(cmd, env.working_dir(), &normalized_scratch))
        .map(|cmd| rule.diagnostic_at(parsed, cmd.span, &[("program", cmd.program_name())]))
        .collect()
}

fn targets_scratch_dir(
    cmd: &InterceptedCommand,
    base_working_dir: &Path,
    normalized_scratch: &Path,
) -> bool {
    if cmd.program.is_dynamic() || !matches!(cmd.program_base_name(), "rm" | "rmdir" | "unlink") {
        return false;
    }
    let Some(parsed_cli) = DELETE_SPEC.parse(&cmd.arguments) else {
        return false;
    };
    let effective_cwd = cmd.resolve_working_dir(base_working_dir, None);
    parsed_cli
        .positionals()
        .iter()
        .any(|arg| operand_targets_scratch(arg, effective_cwd.as_deref(), normalized_scratch))
}

fn operand_targets_scratch(
    arg: &CommandArg,
    effective_cwd: Option<&Path>,
    normalized_scratch: &Path,
) -> bool {
    match arg.expansion {
        WordExpansion::Static => {
            !arg.text.is_empty()
                && try_resolve_against_cwd(Path::new(&arg.text), effective_cwd)
                    .is_some_and(|resolved| path_is_within(&resolved, normalized_scratch))
        }
        WordExpansion::GlobOnly => {
            if arg.text.split('/').any(|component| component == "..") {
                return false;
            }
            let prefix = arg.static_prefix();
            let resolved_anchor = match prefix.rfind('/') {
                Some(0) => Some(PathBuf::from("/")),
                Some(slash_index) => {
                    try_resolve_against_cwd(Path::new(&prefix[..slash_index]), effective_cwd)
                }
                None => effective_cwd.map(Path::to_path_buf),
            };
            resolved_anchor.is_some_and(|resolved| path_is_within(&resolved, normalized_scratch))
        }
        WordExpansion::Dynamic => false,
    }
}

#[cfg(test)]
crate::test_utils::command_rule_test!(
    RULE,
    scratch_dir: "/session/scratch",
    {
        pass: [
            non_delete_command => "ls /session/scratch/status.txt",
            dynamic_program_name => r#""$RM" /session/scratch/status.txt"#,
            help_flag_aborts => "rm --help /session/scratch/status.txt",
            version_flag_aborts => "rm --version /session/scratch/status.txt",
            no_operands => "rm -rf",
            empty_operand => "rm -f ''",
            workspace_file => "rm -f src/tmp.rs",
            tmp_directory_file => "rm -rf /tmp/build_stage",
            in_repo_scratch_dir => "rm -rf scratch/notes.txt",
            parent_artifact_bookmark => "rm -f /session/Dashboard.url.json",
            parent_artifact_dir => "rmdir /session",
            sibling_prefix_directory => "rm -f /session/scratch_other/status.txt",
            sibling_glob_bracket => "rm -f /session/scratch[12]",
            sibling_glob_wildcard => "rm -f /session/scratch*.bak",
            sibling_glob_directory => "rm -f /session/scratch_other/*",
            cd_parent_sibling_glob => "cd /session && rm scratch[12]",
            cd_scratch_root_glob => "cd /session/scratch && rm /foo*",
            upward_parent_escape_static => "rm -f /session/scratch/../Dashboard.url.json",
            upward_parent_escape_glob => "rm -f /session/scratch/*/../*",
            internal_parent_segment_glob => "rm -f /session/scratch/foo/../bar/*",
            dynamic_parameter_expansion => r#"rm -rf "$SCRATCH/foo""#,
            dynamic_tilde_expansion => "rm -f ~/scratch/foo",
            dynamic_brace_expansion => "rm -f /session/scratch/{a,b}",
            dynamic_glob_with_var => r#"rm -f /session/scratch/*"$EXT""#,
            unknown_cwd_relative_static => r#"cd "$DIR" && rm -f status.txt"#,
            unknown_cwd_relative_glob => r#"cd "$DIR" && rm -f *.py"#,
            subshell_cd_does_not_leak => "(cd /session/scratch && ls) && rm -f status.txt",
            launcher_wrapped_xargs => "echo /session/scratch/a | xargs rm -f",
            find_delete_outside_scope => "find /session/scratch -delete",
        ],
        fail: [
            rm_static_file => "rm -f /session/scratch/status.txt" => {
                summary: "Shell command `rm` deletes files in the session scratch directory.",
                suggestion: "Leave scratch files in place, overwrite them with your file-writing tool, or pick a new filename (use `/tmp` for ephemeral build or staging directories that require cleanup).",
            },
            rm_qualified_path => "/bin/rm -rf /session/scratch/out" => {
                summary: "Shell command `/bin/rm` deletes files in the session scratch directory.",
            },
            rmdir_scratch_subdir => "rmdir -p /session/scratch/empty" => {
                summary: "Shell command `rmdir` deletes files in the session scratch directory.",
            },
            unlink_scratch_file => "unlink /session/scratch/temp.json" => {
                summary: "Shell command `unlink` deletes files in the session scratch directory.",
            },
            rm_scratch_dir_itself => "rm -rf /session/scratch",
            rm_trailing_flag_permuted => "rm /session/scratch/status.txt -f",
            rm_interactive_flag => "rm -i /session/scratch/status.txt",
            rm_after_double_dash => "rm -- /session/scratch/-weird.txt",
            rm_mixed_operands_second_hits_scratch => "rm -f /tmp/ok.txt /session/scratch/status.txt",
            rm_multiple_scratch_operands_single_diagnostic => "rm -f /session/scratch/a.txt /session/scratch/b.txt",
            rm_normalized_into_scratch => "rm -f /session/other/../scratch/status.txt",
            rm_glob_star => "rm -rf /session/scratch/*",
            rm_glob_dotfile_prefix => "rm -f /session/scratch/.commit_msg_*.tmp",
            rm_glob_nested_wildcard => "rm -f /session/scratch/foo/*/bar",
            rm_glob_question_mark => "rm -f /session/scratch/part_?.log",
            rm_glob_char_class => "rm -f /session/scratch/run_[0-9].json",
            rm_quoted_wildcard_literal => "rm -f '/session/scratch/*.tmp'",
            cd_into_scratch_relative_static => "cd /session/scratch && rm status.txt" => "rm status.txt",
            cd_into_scratch_relative_glob => "cd /session/scratch && rm *.py" => "rm *.py",
            cd_into_scratch_subdir_glob => "cd /session/scratch && rm sub/*.py" => "rm sub/*.py",
            cd_into_parent_relative_glob => "cd /session && rm scratch/*" => "rm scratch/*",
            unknown_cwd_absolute_static => r#"cd "$DIR" && rm -f /session/scratch/status.txt"# => "rm -f /session/scratch/status.txt",
            unknown_cwd_absolute_glob => r#"cd "$DIR" && rm -f /session/scratch/*"# => "rm -f /session/scratch/*",
            rm_leading_env_assignment => "LC_ALL=C rm -f /session/scratch/status.txt",
            rm_inside_command_substitution => "echo $(rm -f /session/scratch/status.txt)" => "rm -f /session/scratch/status.txt",
        ],
    }
);

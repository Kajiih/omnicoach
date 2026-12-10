//! Coaching checks for shell commands that edit statically named files in place.

use crate::command_lint::command::{
    CommandArg, FlagName, InterceptedCommand, ParsedCommand, StrictCliSpec,
};
use crate::command_lint::contract::{CommandEnv, CommandRule, HookEscalation};
use crate::diagnostic::{
    Diagnostic, RuleName, ViolationTemplate, format_paths, violation_template,
};
use crate::rule_declaration::{
    Classification, CommandExample, Consensus, Declaration, ImpactedQuality, Reference, RuleDoc,
    RuleOptions, Topic,
};

const LONG_IN_PLACE: &str = "in-place";
const LONG_EXPRESSION: &str = "expression";
const LONG_FILE: &str = "file";

const SED_EDIT_SPEC: StrictCliSpec = StrictCliSpec {
    short_flags: "Ernsuzb",
    short_values: "ef",
    short_optional_values: "i",
    long_flags: &[
        "quiet",
        "silent",
        "regexp-extended",
        "separate",
        "unbuffered",
        "null-data",
        "zero-terminated",
        "binary",
        "follow-symlinks",
        "posix",
        "sandbox",
    ],
    long_values: &[LONG_EXPRESSION, LONG_FILE],
    long_optional_values: &[LONG_IN_PLACE],
    ..StrictCliSpec::DEFAULT
};

const TEMPLATE: ViolationTemplate = violation_template! {
    summary: "Shell command `{program}` edits {paths} in place.",
    rationale: "In-place shell edits bypass diff review, edit approval, and code checks on file changes, and silently succeed on unmatched patterns or truncate files when printing is suppressed.",
    suggestion: "Edit {paths} with your file-editing tool (for example `edit_file`, `Edit`, `replace`, or `apply_patch`), then run any remaining commands in a separate call.",
};

/// The rule's declaration: flags static in-place stream-editor invocations (`sed -i` / `gsed --in-place`).
pub const RULE: CommandRule = CommandRule {
    declaration: Declaration {
        name: RuleName("shell-file-edit"),
        template: &TEMPLATE,
        languages: &[],
        options: RuleOptions::none(),
        classification: Classification {
            topics: &[Topic::TOOL_CHOICE],
            consensus: Consensus::Opinionated,
            impacted_quality: ImpactedQuality::Maintainability,
        },
        doc: RuleDoc {
            summary: "Flags shell commands that edit statically named files in place.",
            what_it_does: indoc::indoc! {r"
                Checks shell invocations of `sed` and `gsed` with in-place editing enabled (`-i` or
                `--in-place`, including macOS/BSD `sed -i ''` and multi-file edits) targeting one or
                more statically named files outside `/dev`, `/proc`, and `/sys`. Writing or
                appending fixed content via shell redirection (`>`, `>>`) is covered by
                `shell-file-write`, and non-in-place line-range reads (`sed -n`) are covered by
                `shell-file-read`."},
            why_is_this_bad: indoc::indoc! {r"
                Editing files in place through a shell command bypasses interactive diffs, file-edit
                approval policies, and hook linters on file changes. In-place `sed` edits also exit
                `0` silently when a pattern matches nothing, risk multi-line delimiter and escaping
                mistakes, and truncate target files when `-n` suppresses printing without explicit
                `p` commands.

                Edit the target files directly with the harness's file-editing tool, then run any
                remaining shell commands in a separate call."},
            when_to_allow: None,
            known_problems: Some(indoc::indoc! {r"
                Non-`sed` in-place editors (`perl -i`, `gawk -i inplace`, `ruby -i`, `ed`, and `ex`)
                and FreeBSD `-I` backup-extension edits are not flagged. Separate non-empty BSD
                `-i <suffix>` forms are parsed under GNU `-i[SUFFIX]` rules, which may include the
                script or suffix token in reported target paths.

                Commands using globs, dynamic expansions, tilde paths (`~/...`), `find -exec` or
                `xargs` without static file operands on `sed`, command wrappers (`command`, `env`,
                `timeout`), `-l`/`--line-length`, and temp-file pipelines (`> tmp && mv`)
                stay unflagged (plain static `bash -c`, `sh -c`, and `eval` wrappers are covered by
                `redundant-shell-wrapper`)."}),
            references: &[
                Reference {
                    title: "GNU sed Manual §2.2: Command-Line Options",
                    url: "https://www.gnu.org/software/sed/manual/html_node/Command_002dLine-Options.html",
                },
                Reference {
                    title: "FreeBSD 15.1 sed(1) Manual Page",
                    url: "https://man.freebsd.org/cgi/man.cgi?query=sed&sektion=1",
                },
            ],
            examples: &[CommandExample {
                flagged: "sed -i 's/old_name/new_name/g' src/lib.rs && cargo test",
                flagged_span: "sed -i 's/old_name/new_name/g' src/lib.rs",
                fixed: indoc::indoc! {"
                    # Edit src/lib.rs with the harness file-editing tool, then run:
                    cargo test"},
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
        .filter_map(|cmd| {
            let target_paths = match_in_place_edit(cmd);
            if target_paths.is_empty() {
                return None;
            }
            let paths = format_paths(&target_paths);
            Some(rule.diagnostic_at(
                parsed,
                cmd.span,
                &[("program", cmd.program_name()), ("paths", &paths)],
            ))
        })
        .collect()
}

fn match_in_place_edit(cmd: &InterceptedCommand) -> Vec<&str> {
    if cmd.has_dynamic_word() {
        return Vec::new();
    }
    let allows_bsd_empty_suffix = match cmd.program_base_name() {
        "sed" => true,
        "gsed" => false,
        _ => return Vec::new(),
    };

    let Some(parsed) = SED_EDIT_SPEC.parse(&cmd.arguments) else {
        return Vec::new();
    };
    if !parsed.has_any_flag(&[FlagName::Short('i'), FlagName::Long(LONG_IN_PLACE)]) {
        return Vec::new();
    }

    let positionals: Vec<&CommandArg> = parsed
        .positionals()
        .iter()
        .enumerate()
        .filter(|(ordinal, arg)| {
            !(allows_bsd_empty_suffix
                && arg.text.is_empty()
                && parsed
                    .positional_arg_index(*ordinal)
                    .and_then(|arg_index| arg_index.checked_sub(1))
                    .is_some_and(|previous_index| {
                        parsed.ends_with_bare_flag_at(FlagName::Short('i'), previous_index)
                    }))
        })
        .map(|(_, arg)| *arg)
        .collect();

    let has_explicit_script = parsed.has_any_flag(&[
        FlagName::Short('e'),
        FlagName::Short('f'),
        FlagName::Long(LONG_EXPRESSION),
        FlagName::Long(LONG_FILE),
    ]);
    let targets = if has_explicit_script {
        positionals.as_slice()
    } else {
        let [script, files @ ..] = positionals.as_slice() else {
            return Vec::new();
        };
        if script.text.is_empty() {
            return Vec::new();
        }
        files
    };

    if targets
        .iter()
        .any(|target| target.text == "-" || !target.is_static_file_path())
    {
        return Vec::new();
    }

    targets.iter().map(|target| target.text.as_str()).collect()
}

#[cfg(test)]
crate::test_utils::command_rule_test!(RULE, {
    pass: [
        stream_filter_without_in_place => "sed 's/a/b/' src/lib.rs",
        quiet_read_range_without_in_place => "sed -n '1,10p' src/lib.rs",
        empty_script_before_in_place => "sed '' -i src/lib.rs",
        empty_script_after_bsd_suffix => "sed -i '' '' src/lib.rs",
        empty_script_after_double_dash => "sed -i -- '' src/lib.rs",
        empty_script_after_attached_suffix => "sed -i.bak '' 's/a/b/' src/lib.rs",
        gnu_sed_space_separated_empty_suffix => "gsed -i '' 's/a/b/' src/lib.rs",
        long_in_place_space_separated_empty_suffix => "sed --in-place '' 's/a/b/' src/lib.rs",
        expression_flag_consumes_letter_i => "sed -ei 's/a/b/' src/lib.rs",
        empty_arg_after_unrelated_short_flag => "sed -i -E '' 's/a/b/' src/lib.rs",
        empty_target_after_expression_flag => "sed -i -e 's/a/b/' '' src/lib.rs",
        bsd_suffix_leaves_zero_target_files => "sed -i '' src/lib.rs",
        zero_target_files_with_inline_script => "sed -i 's/a/b/'",
        zero_target_files_with_expression_flag => "sed -i -e 's/a/b/'",
        dynamic_separate_expression_value => r#"sed -i -e "$EXPR" src/lib.rs"#,
        dynamic_attached_in_place_suffix => r#"sed -i"$EXT" 's/a/b/' src/lib.rs"#,
        malformed_double_dash_equals_option => "sed -i --=foo 's/a/b/' src/lib.rs",
        boolean_long_flag_equals_value => "sed -i --quiet=1 's/a/b/' src/lib.rs",
        unknown_long_flag => "sed -i --debug 's/a/b/' src/lib.rs",
        bsd_uppercase_i_flag => "sed -I '.bak' 's/a/b/' src/lib.rs",
        line_length_ambiguous_flag => "sed -l 80 -i 's/a/b/' src/lib.rs",
        dynamic_env_assignment_word => "X=$(date) sed -i 's/a/b/' src/lib.rs",
        dynamic_program_path_word => r#""/bin/$DIR/../sed" -i 's/a/b/' src/lib.rs"#,
        dynamic_script_after_double_dash => r#"sed -i -- "$SCRIPT" src/lib.rs"#,
        dynamic_target_expansion => r#"sed -i 's/a/b/' "$TARGET""#,
        glob_target_expansion => "sed -i 's/a/b/' *.py",
        tilde_target_expansion => "sed -i 's/a/b/' ~/.config/app.toml",
        stdin_dash_operand => "sed -i 's/a/b/' -",
        virtual_device_dev_null => "sed -i 's/a/b/' /dev/null",
        mixed_file_virtual_device_target => "sed -i 's/a/b/' src/lib.rs /dev/null",
        virtual_device_proc_target => "sed -i 's/a/b/' /proc/self/fd/1",
        virtual_device_sys_target => "sed -i 's/a/b/' /sys/class/leds/x",
        find_exec_placeholder => "find . -name '*.py' -exec sed -i 's/a/b/' {} +",
        xargs_zero_operands => "find . -print0 | xargs -0 sed -i 's/a/b/'",
        perl_out_of_scope => "perl -pi -e 's/a/b/' src/lib.rs",
        gawk_out_of_scope => "gawk -i inplace '{print}' src/lib.rs",
        ruby_out_of_scope => "ruby -pi -e 'gsub(/a/, \"b\")' src/lib.rs",
        unrelated_program => "python3 script.py",
    ],
    fail: [
        single_file_edit => "sed -i 's/old/new/g' src/lib.rs" => {
            summary: "Shell command `sed` edits `src/lib.rs` in place.",
            suggestion: "Edit `src/lib.rs` with your file-editing tool (for example `edit_file`, `Edit`, `replace`, or `apply_patch`), then run any remaining commands in a separate call.",
        },
        two_files_edit => "sed -i 's/old/new/g' src/a.rs src/b.rs" => {
            summary: "Shell command `sed` edits `src/a.rs` and `src/b.rs` in place.",
        },
        three_files_edit => "sed -i 's/old/new/g' a.rs b.rs c.rs" => {
            summary: "Shell command `sed` edits `a.rs`, `b.rs`, and `c.rs` in place.",
        },
        four_files_edit => "sed -i 's/old/new/g' a.rs b.rs c.rs d.rs" => {
            summary: "Shell command `sed` edits `a.rs`, `b.rs`, and 2 more files in place.",
        },
        chained_with_cargo_test => "sed -i 's/a/b/' src/lib.rs && cargo test" => {
            span: "sed -i 's/a/b/' src/lib.rs",
        },
        script_file_short_flag => "sed -i -f script.sed src/lib.rs" => {
            summary: "Shell command `sed` edits `src/lib.rs` in place.",
        },
        script_expression_long_flag => "sed -i --expression='s/a/b/' src/lib.rs" => {
            summary: "Shell command `sed` edits `src/lib.rs` in place.",
        },
        script_file_long_flag => "sed -i --file script.sed src/lib.rs" => {
            summary: "Shell command `sed` edits `src/lib.rs` in place.",
        },
        bsd_zero_length_suffix => "sed -i '' 's/a/b/' src/lib.rs" => {
            summary: "Shell command `sed` edits `src/lib.rs` in place.",
        },
        bsd_zero_length_suffix_before_expression => "sed -i '' -e 's/a/b/' src/lib.rs" => {
            summary: "Shell command `sed` edits `src/lib.rs` in place.",
        },
        bsd_clustered_extended_regex_in_place => "sed -Ei '' 's/a/b/' src/lib.rs" => {
            summary: "Shell command `sed` edits `src/lib.rs` in place.",
        },
        bsd_suffix_after_expression_flag => "sed -e 's/a/b/' -i '' src/lib.rs" => {
            summary: "Shell command `sed` edits `src/lib.rs` in place.",
        },
        permuted_script_before_bsd_in_place => "sed 's/a/b/' -i '' src/lib.rs" => {
            summary: "Shell command `sed` edits `src/lib.rs` in place.",
        },
        repeated_bsd_in_place_suffix => "sed -i '' -i '' 's/a/b/' src/lib.rs" => {
            summary: "Shell command `sed` edits `src/lib.rs` in place.",
        },
        attached_optional_suffix_letter => "sed -iE 's/a/b/' src/lib.rs" => {
            summary: "Shell command `sed` edits `src/lib.rs` in place.",
        },
        clustered_quiet_in_place => "sed -ni 's/a/b/p' src/lib.rs" => {
            summary: "Shell command `sed` edits `src/lib.rs` in place.",
        },
        attached_backup_heredoc_stdin_script => "
            sed -i.bak '1,2r /dev/stdin' src/lib.rs << 'EOF'
            line
            EOF
        " => {
            summary: "Shell command `sed` edits `src/lib.rs` in place.",
        },
        long_in_place_with_suffix => "sed --in-place=.bak 's/a/b/' src/lib.rs" => {
            summary: "Shell command `sed` edits `src/lib.rs` in place.",
        },
        gnu_sed_long_in_place => "/usr/bin/gsed --in-place 's/a/b/' src/lib.rs" => {
            summary: "Shell command `/usr/bin/gsed` edits `src/lib.rs` in place.",
        },
        gnu_long_flags_combination => "sed -i -r --follow-symlinks --sandbox 's/a/b/' src/lib.rs" => {
            summary: "Shell command `sed` edits `src/lib.rs` in place.",
        },
        dash_prefixed_target_after_double_dash => "sed -i 's/a/b/' -- -target.txt" => {
            summary: "Shell command `sed` edits `-target.txt` in place.",
        },
        stdout_diverted_by_pipeline_still_flagged => "sed -i 's/a/b/' src/lib.rs | cat" => {
            span: "sed -i 's/a/b/' src/lib.rs",
        },
    ],
});

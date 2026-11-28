//! Coaching checks for shell commands that write fixed file content via redirection.

use std::path::Path;

use crate::command_lint::command::{
    CommandArg, FdRedirect, FileWriteMode, FileWriteTarget, InterceptedCommand, ParsedCommand,
};
use crate::command_lint::contract::{CommandEnv, CommandRule};
use crate::diagnostic::{Diagnostic, RuleName, ViolationTemplate, violation_template};
use crate::paths::path_is_within;
use crate::rule_declaration::{
    Classification, CommandExample, Consensus, Declaration, ImpactedQuality, Reference, RuleDoc,
    RuleOptions, Topic,
};

const TEMPLATE: ViolationTemplate = violation_template! {
    summary: "Shell command `{program}` writes fixed content to `{path}`.",
    rationale: "Content written through the shell bypasses file-change review, permission prompts, and code checks on file edits.",
    suggestion: "Write to `{path}` with {replacement}, then run any remaining commands in a separate call.",
};

const OVERWRITE_REPLACEMENT: &str =
    "your file-writing tool (for example `write_file`, `Write`, or `apply_patch`)";
const APPEND_REPLACEMENT: &str = "your file-editing tool (for example `edit_file`, `Edit`, `replace`, or `apply_patch`) to append without overwriting";

const STDIN_FD: u32 = 0;
const STDOUT_FD: u32 = 1;
const VIRTUAL_DEVICE_ROOTS: &[&str] = &["/dev", "/proc", "/sys"];

/// The rule's declaration: flags shell invocations of `cat` (with a non-expanding here-document),
/// `echo`, and `printf` that write literal content to a static non-device file target.
pub const RULE: CommandRule = CommandRule {
    declaration: Declaration {
        name: RuleName("shell-file-write"),
        template: &TEMPLATE,
        languages: &[],
        options: RuleOptions::none(),
        classification: Classification {
            topics: &[Topic::TOOL_CHOICE],
            consensus: Consensus::Opinionated,
            impacted_quality: ImpactedQuality::Maintainability,
        },
        doc: RuleDoc {
            summary: "Flags shell commands that write fixed content to a file via redirection.",
            what_it_does: indoc::indoc! {r"
                Checks shell invocations of `cat`, `echo`, and `printf` and flags commands whose
                standard output ends in a statically named file outside `/dev`, `/proc`, and `/sys`
                (`>`, `>>`, `>|`, `&>`, `&>>`, or bare `>&`) when all output text is written
                literally in the command: `cat` with no flags or file operands reading a
                non-expanding here-document on stdin, `echo` with static arguments, and `printf`
                with static arguments, no option flags (such as `-v`), and no `%(...)T` time
                format specifier."},
            why_is_this_bad: indoc::indoc! {r"
                Writing files through a shell command bypasses interactive file-change diffs,
                permission review, and hook checks that inspect dedicated file edits. Multi-line
                here-documents also expose written content to delimiter-quoting mistakes and shell
                expansion hazards.

                Write or edit the target file directly with the harness's file tool, then run any
                remaining shell commands in a separate call."},
            when_to_allow: None,
            known_problems: Some(indoc::indoc! {r"
                Rare or non-simple file-writing constructs are not interpreted, including `tee`,
                here-strings (`<<<`), empty truncation (`: > file`), non-truncating read-write
                redirections (`1<> file`), command wrappers (`command`, `builtin`, `env`, `sh -c`),
                compound-command redirections (`{ ...; } > file`), descriptor chains (`2> file
                1>&2`), cross-command descriptor tables (`exec 3>file`), non-`cat` here-document
                writers, and tilde-expanded targets (`~/...`)."}),
            references: &[
                Reference {
                    title: "POSIX.1-2024 XCU §2.7: Redirection",
                    url: "https://pubs.opengroup.org/onlinepubs/9799919799/utilities/V3_chap02.html",
                },
                Reference {
                    title: "GNU Bash Manual §3.6: Redirections",
                    url: "https://www.gnu.org/software/bash/manual/html_node/Redirections.html",
                },
            ],
            examples: &[CommandExample {
                flagged: indoc::indoc! {r#"
                    cat <<'EOF' > script.py
                    print("hello")
                    EOF
                    python3 script.py"#},
                flagged_span: indoc::indoc! {r#"
                    cat <<'EOF' > script.py
                    print("hello")
                    EOF"#},
                fixed: indoc::indoc! {"
                    # Write script.py with the harness file tool, then run:
                    python3 script.py"},
            }],
        },
    },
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
            let write = match_fixed_file_write(cmd)?;
            let replacement = match write.mode {
                FileWriteMode::Overwrite => OVERWRITE_REPLACEMENT,
                FileWriteMode::Append => APPEND_REPLACEMENT,
            };
            Some(rule.diagnostic_at(
                parsed,
                cmd.span,
                &[
                    ("program", cmd.program_name()),
                    ("path", &write.target.text),
                    ("replacement", replacement),
                ],
            ))
        })
        .collect()
}

fn match_fixed_file_write(cmd: &InterceptedCommand) -> Option<FileWriteTarget<'_>> {
    if cmd.program.is_dynamic()
        || cmd.arguments.iter().any(CommandArg::is_dynamic)
        || cmd
            .env_assignments
            .iter()
            .any(|assignment| assignment.value.is_dynamic())
    {
        return None;
    }

    let Some(FdRedirect::WriteFile(write)) = cmd.fd_redirect(STDOUT_FD) else {
        return None;
    };
    if write.target.is_dynamic()
        || write.target.text.is_empty()
        || is_virtual_device(&write.target.text)
    {
        return None;
    }

    let is_fixed_producer = match cmd.program_base_name() {
        "cat" => is_cat_heredoc_fixed_write(cmd),
        "echo" => is_echo_fixed_write(cmd),
        "printf" => is_printf_fixed_write(cmd),
        _ => false,
    };
    is_fixed_producer.then_some(write)
}

fn is_virtual_device(path: &str) -> bool {
    let candidate = Path::new(path);
    VIRTUAL_DEVICE_ROOTS
        .iter()
        .any(|root| path_is_within(candidate, Path::new(root)))
}

// omni:ignore[abbreviated-name] -- `cat` is the POSIX command name being matched
fn is_cat_heredoc_fixed_write(cmd: &InterceptedCommand) -> bool {
    if !matches!(
        cmd.fd_redirect(STDIN_FD),
        Some(FdRedirect::HereDoc {
            has_expansion: false
        })
    ) {
        return false;
    }
    match cmd.arguments.as_slice() {
        [] => true,
        [arg] => matches!(arg.text.as_str(), "-" | "--"),
        [first, second] => first.text == "--" && second.text == "-",
        _ => false,
    }
}

fn is_echo_fixed_write(cmd: &InterceptedCommand) -> bool {
    !(cmd.program.text.contains('/')
        && matches!(
            cmd.arguments.as_slice(),
            [arg] if arg.text == "--help" || arg.text == "--version"
        ))
}

fn is_printf_fixed_write(cmd: &InterceptedCommand) -> bool {
    let format_arg = match cmd.arguments.as_slice() {
        [first, second, ..] if first.text == "--" => second,
        [first, ..] if first.text == "-" || !first.text.starts_with('-') => first,
        _ => return false,
    };
    !has_printf_time_specifier(&format_arg.text)
}

fn has_printf_time_specifier(format: &str) -> bool {
    let mut chars = format.chars().peekable();
    while let Some(character) = chars.next() {
        if character != '%' {
            continue;
        }
        if chars.peek() == Some(&'%') {
            chars.next();
            continue;
        }
        while chars.peek().copied().is_some_and(is_printf_modifier) {
            chars.next();
        }
        if chars.peek() == Some(&'(') {
            chars.next();
            let mut depth = 1usize;
            for inner in chars.by_ref() {
                match inner {
                    '(' => depth += 1,
                    ')' => {
                        depth -= 1;
                        if depth == 0 {
                            break;
                        }
                    }
                    _ => {}
                }
            }
            if chars.peek() == Some(&'T') {
                return true;
            }
        }
    }
    false
}

const fn is_printf_modifier(character: char) -> bool {
    character.is_ascii_digit() || matches!(character, '-' | '+' | ' ' | '#' | '\'' | '.' | '*')
}

#[cfg(test)]
crate::test_utils::command_rule_test!(RULE, {
    pass: [
        computed_python_output => "python3 gen.py > out.txt",
        jj_diff_capture => "jj diff > patch.diff",
        cat_file_copy => "cat a.txt > b.txt",
        cat_heredoc_plus_file_operand => "
            cat - a.txt <<'EOF' > out.txt
            hi
            EOF
        ",
        cat_heredoc_file_then_stdin_dash => "
            cat a.txt - <<'EOF' > out.txt
            hi
            EOF
        ",
        cat_heredoc_line_number_flag => "
            cat -n <<'EOF' > out.txt
            hi
            EOF
        ",
        cat_heredoc_double_dash_file => "
            cat -- -- <<'EOF' > out.txt
            hi
            EOF
        ",
        cat_heredoc_overridden_by_file_read => "
            cat <<'EOF' < a.txt > out.txt
            hi
            EOF
        ",
        cat_non_stdin_heredoc => "
            cat 3<<'EOF' > out.txt
            hi
            EOF
        ",
        cat_expanding_heredoc => "
            cat <<EOF > out.txt
            $HOME
            EOF
        ",
        cat_dynamic_flag => r#"
            cat "$FLAG" <<'EOF' > out.txt
            hi
            EOF
        "#,
        echo_variable_expansion => r#"echo "$VAR" > out.txt"#,
        echo_command_substitution => r#"echo "$(date)" > out.txt"#,
        echo_unquoted_glob => "echo *.py > out.txt",
        echo_brace_expansion => "echo {a,b} > out.txt",
        echo_tilde_expansion => "echo ~ > out.txt",
        echo_dynamic_target => r#"echo hi > "$OUT""#,
        echo_tilde_target => "echo hi > ~/out.txt",
        echo_glob_target => "echo hi > out.*.txt",
        echo_brace_target => "echo hi > out.{1,2}",
        echo_empty_target => r#"echo hi > """#,
        echo_dev_null => "echo hi > /dev/null",
        echo_dev_root => "echo hi > /dev",
        echo_double_slash_dev_null => "echo hi > //dev/null",
        echo_dot_dev_null => "echo hi > /./dev/null",
        echo_parent_into_dev_null => "echo hi > /tmp/../dev/null",
        echo_proc_fd => "echo hi > /proc/self/fd/2",
        echo_sys_path => "echo hi > /sys/class/leds/x",
        echo_stdout_overridden_by_stderr_dup => "echo hi > out.txt >&2",
        echo_stdout_closed => "echo hi >&-",
        echo_bare_read_write => "echo hi <> out.txt",
        echo_explicit_fd1_read_write => r#"echo "hello" 1<> out.txt"#,
        echo_process_substitution_target => "echo hi > >(cat)",
        echo_stderr_only => "echo hi 2> err.log",
        path_qualified_echo_help => "/bin/echo --help > out.txt",
        path_qualified_echo_version => "/bin/echo --version > out.txt",
        dynamic_env_assignment_prefix => "X=$(date) echo hi > out.txt",
        dynamic_program_name => r#""$CMD" hi > out.txt"#,
        printf_dash_v_assigns_variable => "printf -v var 'hi' > out.txt",
        printf_long_help_flag => "printf --help > out.txt",
        printf_unknown_short_flag => "printf -z 'hi' > out.txt",
        printf_leading_dash_equals_format => "printf --=foo > out.txt",
        printf_missing_format_operand => "printf > out.txt",
        printf_missing_format_after_double_dash => "printf -- > out.txt",
        printf_time_specifier => "printf '%(%Y)T\\n' > out.txt",
        printf_time_specifier_with_width => "printf '%10(%Y)T' > out.txt",
        printf_time_specifier_with_flag => "printf '%-(%Y)T' > out.txt",
        printf_nested_paren_time_specifier => "printf '%(%Y-%m-%d (%H:%M))T\\n' > out.txt",
        printf_dynamic_argument => r#"printf '%s\n' "$X" > out.txt"#,
        printf_brace_expansion_argument => "printf '%s\\n' {1..3} > out.txt",
        tee_not_interpreted => "
            tee out.txt <<'EOF'
            hi
            EOF
        ",
        herestring_not_interpreted => "cat <<< 'hi' > out.txt",
        colon_truncate_not_interpreted => ": > out.txt",
        sh_c_wrapper_not_interpreted => r#"bash -c "echo hi > out.txt""#,
    ],
    fail: [
        cat_heredoc_overwrite => r#"
            cat <<'EOF' > script.py
            print("hello")
            EOF
        "# => {
            summary: "Shell command `cat` writes fixed content to `script.py`.",
            suggestion: "Write to `script.py` with your file-writing tool (for example `write_file`, `Write`, or `apply_patch`), then run any remaining commands in a separate call.",
        },
        cat_heredoc_append => "
            cat <<'EOF' >> notes.md
            line
            EOF
        " => {
            summary: "Shell command `cat` writes fixed content to `notes.md`.",
            suggestion: "Write to `notes.md` with your file-editing tool (for example `edit_file`, `Edit`, `replace`, or `apply_patch`) to append without overwriting, then run any remaining commands in a separate call.",
        },
        cat_heredoc_ampersand_write => "
            cat <<'EOF' &> out.txt
            hi
            EOF
        ",
        cat_tab_stripped_heredoc => "
            cat <<- 'EOF' > out.txt
            \thi
            EOF
        ",
        cat_unquoted_delimiter_literal_body => "
            cat <<EOF > out.txt
            plain text
            EOF
        ",
        cat_stdin_dash => "
            cat - <<'EOF' > out.txt
            hi
            EOF
        ",
        cat_double_dash => "
            cat -- <<'EOF' > out.txt
            hi
            EOF
        ",
        cat_double_dash_then_stdin_dash => "
            cat -- - <<'EOF' > out.txt
            hi
            EOF
        ",
        cat_heredoc_after_read_redirect => "
            cat < a.txt <<'EOF' > out.txt
            hi
            EOF
        ",
        echo_overwrite => r#"echo "hello" > out.txt"# => {
            summary: "Shell command `echo` writes fixed content to `out.txt`.",
            suggestion: "Write to `out.txt` with your file-writing tool",
        },
        echo_append => r#"echo "line" >> out.txt"# => {
            summary: "Shell command `echo` writes fixed content to `out.txt`.",
            suggestion: "to append without overwriting",
        },
        echo_clobber => r#"echo -n "hello" >| out.txt"#,
        echo_ampersand_write => r#"echo "hello" &> out.txt"#,
        echo_ampersand_append => r#"echo "hello" &>> out.txt"# => {
            suggestion: "to append without overwriting",
        },
        echo_bare_ampersand_write => r#"echo "hello" >& out.txt"#,
        echo_non_device_dev_prefix => r#"echo "hello" > /dev_notes.txt"#,
        echo_dev_parent_escape => "echo hi > /dev/../etc/hosts",
        echo_write_then_dup_err => r#"echo "hello" > out.txt 2>&1"#,
        echo_dup_err_overridden_by_write => r#"echo "hello" >&2 > out.txt"#,
        echo_builtin_help_literal => "echo --help > out.txt",
        path_qualified_echo_help_plus_arg => "/bin/echo --help extra > out.txt",
        echo_static_env_assignment => "FOO=bar echo hi > out.txt",
        printf_overwrite => "printf 'hello\\n' > out.txt",
        printf_append => "printf 'line\\n' >> out.txt" => {
            suggestion: "to append without overwriting",
        },
        printf_double_dash_leading_hyphen => "printf -- '-n\\n' > out.txt",
        printf_single_dash_literal => "printf - > out.txt",
        printf_positional_dash_v_after_format => "printf '%s\\n' -v foo > out.txt",
        printf_escaped_percent_time => "printf '%%(%Y)T\\n' > out.txt",
        printf_non_time_parenthesized_spec => "printf '%(%Y)s\\n' > out.txt",
        printf_nested_paren_non_time_spec => "printf '%((%H:%M))s\\n' > out.txt",
        printf_unclosed_paren_spec => "printf '%(unclosed\\n' > out.txt",
        printf_nested_unclosed_paren_spec => "printf '%((unclosed)T\\n' > out.txt",
        chained_mkdir_and_heredoc_and_run => r#"
            mkdir -p d && cat <<'EOF' > d/f.py
            print(1)
            EOF
            python3 d/f.py
        "# => {
            span: r#"
                cat <<'EOF' > d/f.py
                print(1)
                EOF
            "#,
            summary: "Shell command `cat` writes fixed content to `d/f.py`.",
        },
    ],
});

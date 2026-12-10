//! Coaching checks for Python and Node.js commands that run inline scripts.

use crate::command_lint::command::{
    CliSpec, CommandArg, FdRedirect, FlagName, InterceptedCommand, LastOptionValue, OptionOrder,
    ParsedCommand, STDIN_FD,
};
use crate::command_lint::contract::{CommandEnv, CommandRule, HookEscalation};
use crate::diagnostic::{Diagnostic, RuleName, ViolationTemplate, violation_template};
use crate::rule_declaration::{
    Classification, CommandExample, Consensus, Declaration, ImpactedQuality, Reference, RuleDoc,
    RuleOptions, Topic,
};

const LONG_EVAL: &str = "eval";
const LONG_PRINT: &str = "print";

const PYTHON_SPEC: CliSpec = CliSpec {
    order: OptionOrder::StopAtFirstPositional,
    short_values: "WX",
    short_terminating_values: "cm",
    long_values: &["check-hash-based-pycs", "jit"],
    abort_shorts: "hV?",
    abort_longs: &[
        "help",
        "help-env",
        "help-xoptions",
        "help-all",
        "version",
        "info",
    ],
    ..CliSpec::DEFAULT
};

const NODE_SPEC: CliSpec = CliSpec {
    order: OptionOrder::StopAtFirstPositional,
    short_values: "erC",
    long_values: &[
        LONG_EVAL,
        "require",
        "import",
        "conditions",
        "input-type",
        "loader",
        "experimental-loader",
        "env-file",
        "env-file-if-exists",
    ],
    abort_shorts: "vhc",
    abort_longs: &[
        "version",
        "help",
        "check",
        "v8-options",
        "completion-bash",
        "test",
        "run",
        "bench",
        "prof-process",
        "build-sea",
        "experimental-sea-config",
        "build-snapshot",
        "build-snapshot-config",
    ],
    ..CliSpec::DEFAULT
};

const TEMPLATE: ViolationTemplate = violation_template! {
    summary: "Shell command `{program}` runs an inline script.",
    rationale: "Inline interpreter scripts invite shell quoting mistakes, bypass file-tool diffs and code checks, and cannot be reused or prefix-approved like a standalone script file.",
    suggestion: "Write the script to a standalone file with your file-writing tool (for example `write_file` or `Write`) and run it with `{program}`, or use your dedicated file tool when only reading or editing a file.",
};

/// The rule's declaration: flags Python/PyPy and Node.js commands executing inline scripts.
pub const RULE: CommandRule = CommandRule {
    declaration: Declaration {
        name: RuleName("inline-interpreter-script"),
        template: &TEMPLATE,
        languages: &[],
        options: RuleOptions::none(),
        classification: Classification {
            topics: &[Topic::TOOL_CHOICE],
            consensus: Consensus::Opinionated,
            impacted_quality: ImpactedQuality::Maintainability,
        },
        doc: RuleDoc {
            summary: "Flags shell commands that execute inline Python or Node.js scripts.",
            what_it_does: indoc::indoc! {r"
                Checks shell invocations of Python (`python`, `python2`, `python3`, `pythonX.Y`,
                `pypy`, `pypy3`, `pypyX.Y`) and Node.js (`node`, `nodejs`) and flags non-empty
                inline script execution: Python `-c`, Node `-e`/`--eval`/`-p`/`--print`, and stdin
                here-documents (`<<`, `<<-`) or here-strings (`<<<`) when no script file or `-m`
                module is specified. Direct shell file operations are left to `shell-file-write`,
                `shell-file-read`, and `shell-file-edit`."},
            why_is_this_bad: indoc::indoc! {r"
                Embedding Python or Node.js code directly inside a shell command mixes shell
                quoting with interpreter syntax, bypasses file-tool diff review and code linters,
                prevents reusing or editing the script across runs, and defeats prefix-based
                command approval.

                Write the script to a standalone file with the harness's file-writing tool and run
                it with the interpreter, or use the harness's dedicated file tool directly when
                only reading or editing a file."},
            when_to_allow: None,
            known_problems: Some(indoc::indoc! {r"
                Other interpreters (`perl`, `ruby`, `php`, `lua`, `Rscript`, `nu -c`),
                piped stdin (`cmd | python3`), and command wrappers (`command`, `env`, `timeout`,
                `uv run`) are not flagged (plain static `bash -c`, `sh -c`, and `eval` wrappers are
                covered by `redundant-shell-wrapper`).

                Node.js underscore long-option aliases (`--input_type`), uncommon space-separated
                V8 or Node value flags outside the built-in option list, trailing abort flags after
                an un-separated `-p <expr>` (`node -p '1+1' -v`), and mixed `-e`/`-p` override
                orderings are not modeled."}),
            references: &[
                Reference {
                    title: "CPython 3 Documentation: Command line and environment",
                    url: "https://docs.python.org/3/using/cmdline.html",
                },
                Reference {
                    title: "Node.js Documentation: Command-line API",
                    url: "https://nodejs.org/api/cli.html",
                },
            ],
            examples: &[CommandExample {
                flagged: indoc::indoc! {r#"
                    python3 - <<'EOF'
                    import json
                    print(json.dumps({"ok": True}))
                    EOF"#},
                flagged_span: indoc::indoc! {r#"
                    python3 - <<'EOF'
                    import json
                    print(json.dumps({"ok": True}))
                    EOF"#},
                fixed: indoc::indoc! {"
                    # Write dump_status.py with the harness file tool, then run:
                    python3 dump_status.py"},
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
        .filter(|cmd| extract_inline_script(cmd).is_some_and(|script| !script.trim().is_empty()))
        .map(|cmd| rule.diagnostic_at(parsed, cmd.span, &[("program", cmd.program_name())]))
        .collect()
}

fn extract_inline_script(cmd: &InterceptedCommand) -> Option<&str> {
    if cmd.program.is_dynamic() {
        return None;
    }
    let base_name = cmd.program_base_name();
    if is_python_program(base_name) {
        extract_python_inline_script(cmd)
    } else if is_node_program(base_name) {
        extract_node_inline_script(cmd)
    } else {
        None
    }
}

fn extract_python_inline_script(cmd: &InterceptedCommand) -> Option<&str> {
    let parsed = PYTHON_SPEC.parse(&cmd.arguments)?;
    if parsed.has_flag(FlagName::Short('m')) {
        return None;
    }
    match parsed.last_option_value(&[FlagName::Short('c')]) {
        LastOptionValue::Value { text, .. } => Some(text),
        LastOptionValue::MissingValue => None,
        LastOptionValue::Absent => {
            let reads_stdin = parsed
                .positionals()
                .first()
                .is_none_or(|arg| is_static_dash(arg));
            extract_stdin_inline_script(cmd, reads_stdin)
        }
    }
}

fn extract_node_inline_script(cmd: &InterceptedCommand) -> Option<&str> {
    let parsed = NODE_SPEC.parse(&cmd.arguments)?;
    match parsed.last_option_value(&[FlagName::Short('e'), FlagName::Long(LONG_EVAL)]) {
        LastOptionValue::Value { text, .. } => return Some(text),
        LastOptionValue::MissingValue => return None,
        LastOptionValue::Absent => {}
    }
    let positionals = parsed.positionals();
    let reads_stdin = positionals
        .first()
        .is_none_or(|arg| is_node_stdin_operand(arg));
    if parsed.has_any_flag(&[FlagName::Short('p'), FlagName::Long(LONG_PRINT)])
        && !parsed.has_double_dash_before_positional(0)
        && !reads_stdin
        && let Some(first) = positionals.first()
    {
        return Some(&first.text);
    }
    extract_stdin_inline_script(cmd, reads_stdin)
}

fn is_python_program(base_name: &str) -> bool {
    let Some(suffix) = base_name
        .strip_prefix("python")
        .or_else(|| base_name.strip_prefix("pypy"))
    else {
        return false;
    };
    if suffix.is_empty() {
        return true;
    }
    match suffix.split_once('.') {
        Some((major, minor)) => is_ascii_digits(major) && is_ascii_digits(minor),
        None => is_ascii_digits(suffix),
    }
}

fn is_ascii_digits(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit())
}

fn is_node_program(base_name: &str) -> bool {
    matches!(base_name, "node" | "nodejs")
}

fn extract_stdin_inline_script(cmd: &InterceptedCommand, reads_stdin: bool) -> Option<&str> {
    if !reads_stdin {
        return None;
    }
    match cmd.fd_redirect(STDIN_FD) {
        Some(FdRedirect::HereDoc { body, .. }) => Some(body),
        Some(FdRedirect::HereString(arg)) => Some(&arg.text),
        _ => None,
    }
}

fn is_static_dash(arg: &CommandArg) -> bool {
    !arg.is_dynamic() && arg.text == "-"
}

fn is_node_stdin_operand(arg: &CommandArg) -> bool {
    !arg.is_dynamic() && matches!(arg.text.as_str(), "-" | "")
}

#[cfg(test)]
crate::test_utils::command_rule_test!(
    RULE,
    {
        pass: [
            python_script_file => "python3 script.py",
            python_empty_positional_with_heredoc => r#"
                python3 '' <<'EOF'
                print(1)
                EOF"#,
            python_script_file_with_heredoc_data => r#"
                python3 script.py <<'EOF'
                {"input": "data"}
                EOF"#,
            python_script_file_with_c_arg => "python3 script.py -c 'print(1)'",
            python_module_execution => "python3 -m pytest -q",
            python_module_with_heredoc_data => r#"
                python3 -m json.tool <<'EOF'
                {"a": 1}
                EOF"#,
            python_module_with_trailing_c_flag => "python3 -m http.server -c 'print(1)'",
            python_empty_c_payload => "python3 -c ''",
            python_whitespace_only_c_payload => "python3 -c '   '",
            python_empty_c_with_heredoc_data => r#"
                python3 -c '' <<'EOF'
                line1
                line2
                EOF"#,
            python_version_flag_before_c => "python3 -V -c 'print(1)'",
            python_help_flag_before_c => "python3 --help -c 'print(1)'",
            pypy_info_flag_before_heredoc => r#"
                pypy3 --info <<'EOF'
                print(1)
                EOF"#,
            python_dangling_c_at_eof => "python3 -c",
            python_dangling_c_with_heredoc => r#"
                python3 -c <<'EOF'
                print(1)
                EOF"#,
            python_dangling_c_before_double_dash => "python3 -c -- 'print(1)'",
            python_double_dash_treats_c_as_script_file => "python3 -- -c 'print(1)'",
            python_empty_heredoc => r#"
                python3 - <<'EOF'
                EOF"#,
            python_whitespace_only_heredoc => r#"
                python3 - <<'EOF'
                   
                EOF"#,
            python_empty_herestring => "python3 - <<< ''",
            python_whitespace_only_herestring => "python3 - <<< '   '",
            python_heredoc_overridden_by_file_redirect => r#"
                python3 <<'EOF' 0<script.py
                print(1)
                EOF"#,
            python_heredoc_on_fd3 => r#"
                python3 3<<'EOF'
                print(1)
                EOF"#,
            python_file_redirect_stdin => "python3 < script.py",
            python_piped_stdin => "cat generated.py | python3",
            python_bare_repl => "python3",
            python_dynamic_program_with_matching_basename => r#""$VENV/bin/python3" -c 'print(1)'"#,
            python_dynamic_positional_before_heredoc => r#"
                python3 "$SCRIPT" <<'EOF'
                print(1)
                EOF"#,
            python_dynamic_flag_before_c => r#"python3 -"$FLAG" -c 'print(1)'"#,
            python_malformed_trailing_dot => "python3. -c 'print(1)'",
            python_malformed_leading_dot => "python.12 -c 'print(1)'",
            python_malformed_patch_version => "python3.12.1 -c 'print(1)'",
            python_config_binary => "python-config -c 'print(1)'",
            python3_config_binary => "python3-config -c 'print(1)'",
            node_script_file => "node script.mjs",
            node_script_file_with_heredoc_data => r#"
                node script.mjs <<'EOF'
                console.log(1);
                EOF"#,
            node_script_file_with_e_arg => "node app.js -e 'console.log(1)'",
            node_script_file_with_p_arg => "node app.js -p",
            node_print_double_dash_script_file => "node -p -- 'console.log(1)'",
            node_eval_aborted_by_trailing_version => "node -e 'console.log(1)' -v",
            node_eval_aborted_by_check_flag => "node -c -e 'console.log(1)'",
            node_test_runner_with_heredoc_data => r#"
                node --test <<'EOF'
                input data
                EOF"#,
            node_run_script_with_heredoc_data => r#"
                node --run=test <<'EOF'
                input data
                EOF"#,
            node_build_sea_with_heredoc_data => r#"
                node --build-sea=sea-config.json <<'EOF'
                input data
                EOF"#,
            node_experimental_sea_config_with_heredoc_data => r#"
                node --experimental-sea-config=sea-config.json <<'EOF'
                input data
                EOF"#,
            node_dangling_eval => "node -e",
            node_dangling_eval_with_heredoc => r#"
                node -e <<'EOF'
                console.log(1);
                EOF"#,
            node_eval_empty_string_with_heredoc => r#"
                node -e '' <<'EOF'
                console.log(1);
                EOF"#,
            node_print_whitespace_expression_with_heredoc => r#"
                node -p '   ' <<'EOF'
                console.log(1);
                EOF"#,
            node_print_equals_ignored_without_stdin => "node --print='1 + 1'",
            node_double_dash_treats_e_as_script => "node -- -e 'console.log(1)'",
            node_repeated_eval_last_is_empty => "node -e 'console.log(1)' -e ''",
            perl_out_of_scope => "perl -e 'print 1'",
            nushell_out_of_scope => "nu -c 'ls | first 5'",
        ],
        fail: [
            python_single_line_c => "python3 -c 'import sys; print(sys.version)'" => {
                summary: "Shell command `python3` runs an inline script.",
                suggestion: "Write the script to a standalone file with your file-writing tool",
            },
            python_multiline_c => r#"
                python3 -c '
                import json
                print(json.dumps({"ok": True}))
                '"#,
            python_dynamic_c_payload => r#"python3 -c "$CODE""#,
            python_unversioned_binary => "python -c 'print(1)'",
            pypy_unversioned_binary => "pypy -c 'print(1)'",
            python_versioned_binary => "python3.13 -c 'print(1)'",
            python_qualified_path => "/usr/bin/python3 -c 'print(1)'" => {
                summary: "Shell command `/usr/bin/python3` runs an inline script.",
            },
            pypy_with_jit_option_and_c => "pypy3 --jit off -c 'print(1)'",
            python_clustered_flag_and_attached_c => "python3 -Bc'print(1)'",
            python_warning_and_x_flags_before_c => "python3 -W ignore -X utf8 --check-hash-based-pycs always -c 'print(1)'",
            python_c_with_trailing_version_and_dynamic_arg => r#"python3 -c 'import sys; print(sys.argv)' -V "$FILE""#,
            python_c_with_dynamic_env_and_double_quote => r#"PYTHONPATH="$PWD/src" python3 -c "print(open('$FILE').read())""#,
            python_heredoc_with_dash => r#"
                python3 - <<'EOF'
                print("hello")
                EOF"#,
            python_heredoc_bare => r#"
                python3 <<'EOF'
                print("hello")
                EOF"#,
            python_heredoc_expanding => r#"
                python3 - <<EOF
                print("$HOME")
                EOF"#,
            python_double_dash_then_dash_heredoc => r#"
                python3 -- - <<'EOF'
                print("hello")
                EOF"#,
            python_heredoc_after_file_redirect => r#"
                python3 < script.py <<'EOF'
                print("hello")
                EOF"#,
            python_herestring_bare => "python3 <<< 'print(1)'",
            python_herestring_with_dash => "python3 - <<< 'print(1)'",
            python_piped_inline_c => "curl -s https://example.com | python3 -c 'import sys; print(sys.stdin.read())'" => "python3 -c 'import sys; print(sys.stdin.read())'",
            node_single_line_e => r#"node -e 'require("puppeteer-core"); console.log("ok")'"#,
            node_multiline_e => r#"
                node -e '
                const fs = require("fs");
                console.log(fs.readdirSync("."));
                '"#,
            node_eval_separate_value => "node --eval 'console.log(1)'",
            nodejs_eval_equals => "nodejs --eval='console.log(1)'",
            node_repeated_eval_last_is_non_empty => "node -e '' -e 'console.log(1)'",
            node_eval_with_double_dash_version => "node -e 'console.log(1)' -- -v",
            node_eval_after_require_preload => "node -r ./preload.js -e 'console.log(1)'",
            node_print_flag => "node -p '1 + 1'",
            node_print_long_separate => "node --print '1 + 1'",
            node_print_equals_falls_through_to_heredoc => r#"
                node --print=1+1 <<'EOF'
                console.log(1);
                EOF"#,
            node_print_equals_executes_positional => "node --print=ignored '1 + 1'",
            node_print_empty_string_heredoc => r#"
                node -p '' <<'EOF'
                console.log(1);
                EOF"#,
            node_bare_empty_string_heredoc => r#"
                node '' <<'EOF'
                console.log(1);
                EOF"#,
            node_print_modifier_with_eval => "node -p -e '1 + 1'",
            node_clustered_pe => "node -pe '1 + 1'",
            node_print_long_modifier_with_eval_equals => "node --print --eval='1 + 1'",
            node_heredoc_with_dash => r#"
                node - <<'EOF'
                console.log("hello");
                EOF"#,
            node_heredoc_with_dash_and_trailing_version => r#"
                node - -v <<'EOF'
                console.log("hello");
                EOF"#,
            node_double_dash_then_dash_heredoc => r#"
                node -- - <<'EOF'
                console.log("hello");
                EOF"#,
            node_print_heredoc => r#"
                node -p <<'EOF'
                1 + 1
                EOF"#,
            node_print_dash_heredoc => r#"
                node -p - <<'EOF'
                console.log("hello");
                EOF"#,
        ],
    }
);

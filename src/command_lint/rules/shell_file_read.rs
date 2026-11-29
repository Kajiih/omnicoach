//! Coaching checks for shell commands that read statically named files directly to standard output.

use crate::command_lint::command::{
    CommandArg, ExecutionUnit, FdRedirect, InterceptedCommand, ParsedCommand, STDIN_FD, STDOUT_FD,
};
use crate::command_lint::contract::{CommandEnv, CommandRule};
use crate::diagnostic::{Diagnostic, RuleName, SourceSpan, ViolationTemplate, violation_template};
use crate::rule_declaration::{
    Classification, CommandExample, Consensus, Declaration, ImpactedQuality, Reference, RuleDoc,
    RuleOptions, Topic,
};

const TEMPLATE: ViolationTemplate = violation_template! {
    summary: "Shell command `{program}` reads {paths}.",
    rationale: "Reading files through the shell triggers terminal permission prompts, lacks bounded line-numbered previews, and bypasses harness file-read tracking.",
    suggestion: "Read {paths} with your file-reading tool (for example `read_file` or `Read`), using its line-range parameters for partial reads.",
};

const LONG_QUIET: &str = "--quiet";
const LONG_SILENT: &str = "--silent";

/// The rule's declaration for direct shell file reads (`cat`, `head`, `tail`, and line-range `sed -n`).
pub const RULE: CommandRule = CommandRule {
    declaration: Declaration {
        name: RuleName("shell-file-read"),
        template: &TEMPLATE,
        languages: &[],
        options: RuleOptions::none(),
        classification: Classification {
            topics: &[Topic::TOOL_CHOICE],
            consensus: Consensus::Opinionated,
            impacted_quality: ImpactedQuality::Maintainability,
        },
        doc: RuleDoc {
            summary: "Flags shell commands that read statically named files directly to standard output.",
            what_it_does: indoc::indoc! {r"
                Checks shell invocations of `cat`, `head`, `tail`, and line-range `sed -n` whose
                standard output is shown directly rather than redirected, captured, or piped into a
                search or transformation command. Flags standalone reads of statically named files
                outside `/dev`, `/proc`, and `/sys` (via file operands or `< file` input
                redirection) as well as pure read-slice pipelines such as `cat -n file | sed -n
                '20,60p'` or `cat file | head -n 80`."},
            why_is_this_bad: indoc::indoc! {r"
                Reading files through a shell command triggers terminal approval prompts, dumps
                unbounded or unnumbered text to stdout, and bypasses harness read-before-edit
                tracking. Dedicated file-reading tools enforce bounded line windows, include line
                numbers automatically, and render structured previews without shell permissions.

                Read the target file directly with the harness's file-reading tool, passing
                line-range parameters for partial reads and issuing parallel calls for multiple
                files."},
            when_to_allow: Some(indoc::indoc! {r#"
                Disable this rule in `.omnicoach.toml` (`ignore = ["shell-file-read"]`) when
                running in a coding agent harness that has no dedicated text file-read tool, such
                as Codex CLI."#}),
            known_problems: Some(indoc::indoc! {r"
                Byte-bounded reads (`head -c`, `tail -c`), live-follow commands (`tail -f`/`-F`),
                visibility/transformation flags (`cat -A`/`-v`/`-e`/`-t`/`-s`, `tail -r`, `head -n
                -N`), multi-file `sed`, regex or editing `sed` scripts, external `sed -f` script
                files, `awk`/`nl`/`bat`, command wrappers (`command`, `env`, `timeout`, `sh -c`),
                mixed compound pipelines (`cat file | { head -n 5; }`), and tilde-expanded paths
                (`~/...`) are not flagged.

                Cross-command descriptor redirections (`exec > out.txt; cat file`) are not tracked,
                so subsequent reads are still flagged."}),
            references: &[
                Reference {
                    title: "POSIX.1-2024 XCU: cat",
                    url: "https://pubs.opengroup.org/onlinepubs/9799919799/utilities/cat.html",
                },
                Reference {
                    title: "POSIX.1-2024 XCU: head",
                    url: "https://pubs.opengroup.org/onlinepubs/9799919799/utilities/head.html",
                },
                Reference {
                    title: "POSIX.1-2024 XCU: tail",
                    url: "https://pubs.opengroup.org/onlinepubs/9799919799/utilities/tail.html",
                },
                Reference {
                    title: "POSIX.1-2024 XCU: sed",
                    url: "https://pubs.opengroup.org/onlinepubs/9799919799/utilities/sed.html",
                },
                Reference {
                    title: "GNU Coreutils Manual: Output of entire files / parts of files",
                    url: "https://www.gnu.org/software/coreutils/manual/html_node/cat-invocation.html",
                },
                Reference {
                    title: "GNU sed Manual: Command-Line Options",
                    url: "https://www.gnu.org/software/sed/manual/html_node/Command_002dLine-Options.html",
                },
            ],
            examples: &[CommandExample {
                flagged: "cat -n src/main.rs | sed -n '20,60p'",
                flagged_span: "cat -n src/main.rs | sed -n '20,60p'",
                fixed: "# Read lines 20-60 of src/main.rs with the harness file-reading tool.",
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
        .execution_units()
        .into_iter()
        .filter_map(|unit| {
            let matched = match_execution_unit(&unit)?;
            let paths = format_paths(&matched.targets);
            Some(rule.diagnostic_at(
                parsed,
                matched.span,
                &[("program", matched.program), ("paths", &paths)],
            ))
        })
        .collect()
}

struct MatchedRead<'a> {
    span: SourceSpan,
    program: &'a str,
    targets: Vec<&'a str>,
}

fn match_execution_unit<'a>(unit: &ExecutionUnit<'a>) -> Option<MatchedRead<'a>> {
    match unit {
        ExecutionUnit::Standalone(cmd) => {
            if cmd.is_stdout_diverted() {
                return None;
            }
            let targets = match_file_read(cmd);
            if targets.is_empty() {
                return None;
            }
            Some(MatchedRead {
                span: cmd.span,
                program: cmd.program_name(),
                targets,
            })
        }
        ExecutionUnit::SimplePipeline(pipeline) => {
            if pipeline.is_stdout_diverted() {
                return None;
            }
            let first = pipeline.first();
            let targets = match_file_read(first);
            if targets.is_empty() || !pipeline.rest().all(is_stdin_read_slice) {
                return None;
            }
            Some(MatchedRead {
                span: pipeline.span(),
                program: first.program_name(),
                targets,
            })
        }
    }
}

fn match_file_read(cmd: &InterceptedCommand) -> Vec<&str> {
    let Some(operands) = parse_read_utility_operands(cmd) else {
        return Vec::new();
    };
    let targets = match operands {
        ReadOperands::Stdin => match cmd.fd_redirect(STDIN_FD) {
            Some(FdRedirect::ReadFile(target)) => vec![target],
            _ => return Vec::new(),
        },
        ReadOperands::Files(files) => files,
    };
    if targets.iter().any(|target| {
        target.is_dynamic() || target.text.is_empty() || target.is_virtual_device_path()
    }) {
        return Vec::new();
    }
    targets
        .into_iter()
        .map(|target| target.text.as_str())
        .collect()
}

fn is_stdin_read_slice(cmd: &InterceptedCommand) -> bool {
    cmd.fd_redirect(STDIN_FD).is_none()
        && matches!(parse_read_utility_operands(cmd), Some(ReadOperands::Stdin))
}

enum ReadOperands<'a> {
    Stdin,
    Files(Vec<&'a CommandArg>),
}

fn parse_read_utility_operands(cmd: &InterceptedCommand) -> Option<ReadOperands<'_>> {
    if cmd.program.is_dynamic()
        || cmd.arguments.iter().any(CommandArg::is_dynamic)
        || cmd
            .env_assignments
            .iter()
            .any(|assignment| assignment.value.is_dynamic())
        || cmd.fd_redirect(STDOUT_FD).is_some()
    {
        return None;
    }

    match cmd.program_base_name() {
        "cat" => parse_cat_operands(&cmd.arguments),
        "head" => parse_head_operands(&cmd.arguments),
        "tail" => parse_tail_operands(&cmd.arguments),
        "sed" => parse_sed_operands(&cmd.arguments),
        _ => None,
    }
}

// omni:ignore[abbreviated-name] -- `cat` is the POSIX command name being matched
fn parse_cat_operands(arguments: &[CommandArg]) -> Option<ReadOperands<'_>> {
    let mut operands = Vec::new();
    let mut after_double_dash = false;
    for arg in arguments {
        if after_double_dash {
            operands.push(arg);
            continue;
        }
        if arg.text == "--" {
            after_double_dash = true;
            continue;
        }
        if arg.text.starts_with("--") {
            if !matches!(arg.text.as_str(), "--number" | "--number-nonblank") {
                return None;
            }
            continue;
        }
        if let Some(cluster) = arg.text.strip_prefix('-')
            && !cluster.is_empty()
        {
            if !cluster.chars().all(|flag| matches!(flag, 'n' | 'b' | 'u')) {
                return None;
            }
            continue;
        }
        operands.push(arg);
    }
    classify_operands(operands)
}

fn parse_head_operands(arguments: &[CommandArg]) -> Option<ReadOperands<'_>> {
    parse_line_slice_operands(arguments, is_head_line_count, classify_head_first_arg)
}

fn parse_tail_operands(arguments: &[CommandArg]) -> Option<ReadOperands<'_>> {
    parse_line_slice_operands(arguments, is_tail_line_count, classify_tail_first_arg)
}

enum FirstArgAction {
    AcceptObsolete,
    RejectObsolete,
    ParseNormally,
}

fn parse_line_slice_operands(
    arguments: &[CommandArg],
    is_valid_line_count: fn(&str) -> bool,
    classify_first_arg: fn(&[CommandArg]) -> FirstArgAction,
) -> Option<ReadOperands<'_>> {
    let remaining = match classify_first_arg(arguments) {
        FirstArgAction::AcceptObsolete => &arguments[1..],
        FirstArgAction::RejectObsolete => return None,
        FirstArgAction::ParseNormally => arguments,
    };
    let mut operands = Vec::new();
    let mut after_double_dash = false;
    let mut iter = remaining.iter();

    while let Some(arg) = iter.next() {
        if after_double_dash {
            operands.push(arg);
            continue;
        }
        if arg.text == "--" {
            after_double_dash = true;
            continue;
        }
        if arg.text.starts_with("--") {
            match arg.text.as_str() {
                LONG_QUIET | LONG_SILENT | "--verbose" => continue,
                "--lines" => {
                    let value = iter.next()?;
                    if !is_valid_line_count(&value.text) {
                        return None;
                    }
                    continue;
                }
                other => {
                    let value = other.strip_prefix("--lines=")?;
                    if !is_valid_line_count(value) {
                        return None;
                    }
                    continue;
                }
            }
        }
        if let Some(cluster) = arg.text.strip_prefix('-')
            && !cluster.is_empty()
        {
            parse_line_slice_short_cluster(cluster, &mut iter, is_valid_line_count)?;
            continue;
        }
        operands.push(arg);
    }
    classify_operands(operands)
}

fn classify_head_first_arg(arguments: &[CommandArg]) -> FirstArgAction {
    let Some(first) = arguments.first() else {
        return FirstArgAction::ParseNormally;
    };
    if first
        .text
        .strip_prefix('-')
        .is_some_and(is_positive_ascii_uint)
    {
        FirstArgAction::AcceptObsolete
    } else {
        FirstArgAction::ParseNormally
    }
}

fn classify_tail_first_arg(arguments: &[CommandArg]) -> FirstArgAction {
    let has_obsolete_form = match arguments {
        [_] => true,
        [_, second] => second.text == "--" || second.text == "-" || !second.text.starts_with('-'),
        [_, sep, _] => sep.text == "--",
        _ => false,
    };
    if !has_obsolete_form {
        return FirstArgAction::ParseNormally;
    }
    let first = &arguments[0].text;
    if let Some(rest) = first.strip_prefix('+') {
        return if is_ascii_uint(rest) {
            FirstArgAction::AcceptObsolete
        } else {
            FirstArgAction::RejectObsolete
        };
    }
    if first.strip_prefix('-').is_some_and(is_positive_ascii_uint) {
        FirstArgAction::AcceptObsolete
    } else {
        FirstArgAction::ParseNormally
    }
}

fn parse_line_slice_short_cluster(
    cluster: &str,
    iter: &mut std::slice::Iter<'_, CommandArg>,
    is_valid_line_count: fn(&str) -> bool,
) -> Option<()> {
    for (offset, flag) in cluster.char_indices() {
        match flag {
            'q' | 'v' => {}
            'n' => {
                let rest = &cluster[offset + flag.len_utf8()..];
                let value = if rest.is_empty() {
                    iter.next()?.text.as_str()
                } else {
                    rest
                };
                return is_valid_line_count(value).then_some(());
            }
            _ => return None,
        }
    }
    Some(())
}

fn parse_sed_operands(arguments: &[CommandArg]) -> Option<ReadOperands<'_>> {
    let mut quiet = false;
    let mut expressions = Vec::new();
    let mut positionals = Vec::new();
    let mut after_double_dash = false;
    let mut iter = arguments.iter();

    while let Some(arg) = iter.next() {
        if after_double_dash {
            positionals.push(arg);
            continue;
        }
        if arg.text == "--" {
            after_double_dash = true;
            continue;
        }
        if arg.text.starts_with("--") {
            match arg.text.as_str() {
                LONG_QUIET | LONG_SILENT => {
                    quiet = true;
                    continue;
                }
                "--expression" => {
                    expressions.push(iter.next()?.text.as_str());
                    continue;
                }
                other => {
                    expressions.push(other.strip_prefix("--expression=")?);
                    continue;
                }
            }
        }
        if let Some(cluster) = arg.text.strip_prefix('-')
            && !cluster.is_empty()
        {
            parse_sed_short_cluster(cluster, &mut iter, &mut quiet, &mut expressions)?;
            continue;
        }
        positionals.push(arg);
    }

    if !quiet {
        return None;
    }
    let (scripts, file_operands) = if expressions.is_empty() {
        let [script, files @ ..] = positionals.as_slice() else {
            return None;
        };
        (vec![script.text.as_str()], files.to_vec())
    } else {
        (expressions, positionals)
    };
    if file_operands.len() > 1 || !is_pure_line_range_sed_scripts(&scripts) {
        return None;
    }
    classify_operands(file_operands)
}

fn parse_sed_short_cluster<'a>(
    cluster: &'a str,
    iter: &mut std::slice::Iter<'a, CommandArg>,
    quiet: &mut bool,
    expressions: &mut Vec<&'a str>,
) -> Option<()> {
    for (offset, flag) in cluster.char_indices() {
        match flag {
            'n' => *quiet = true,
            'e' => {
                let rest = &cluster[offset + flag.len_utf8()..];
                let script = if rest.is_empty() {
                    iter.next()?.text.as_str()
                } else {
                    rest
                };
                expressions.push(script);
                return Some(());
            }
            _ => return None,
        }
    }
    Some(())
}

fn is_pure_line_range_sed_scripts(scripts: &[&str]) -> bool {
    let mut saw_print = false;
    for script in scripts {
        for raw_statement in script.split([';', '\n']) {
            let statement = trim_ascii_blanks(raw_statement);
            if statement.is_empty() {
                continue;
            }
            if let Some(before_print) = statement.strip_suffix('p') {
                let address = trim_ascii_blanks(before_print);
                if !is_sed_print_address(address) {
                    return false;
                }
                saw_print = true;
            } else if let Some(before_quit) = statement.strip_suffix('q') {
                let address = trim_ascii_blanks(before_quit);
                if !is_positive_ascii_uint(address) {
                    return false;
                }
            } else {
                return false;
            }
        }
    }
    saw_print
}

fn is_sed_print_address(address: &str) -> bool {
    match address.split_once(',') {
        Some((start, end)) => {
            is_sed_line_address(trim_ascii_blanks(start))
                && is_sed_range_end(trim_ascii_blanks(end))
        }
        None => is_sed_line_address(address),
    }
}

fn is_sed_range_end(text: &str) -> bool {
    is_sed_line_address(text) || text.strip_prefix('+').is_some_and(is_ascii_uint)
}

fn is_sed_line_address(text: &str) -> bool {
    text == "$" || is_positive_ascii_uint(text)
}

fn classify_operands(operands: Vec<&CommandArg>) -> Option<ReadOperands<'_>> {
    match operands.as_slice() {
        [] => Some(ReadOperands::Stdin),
        [only] if only.text == "-" => Some(ReadOperands::Stdin),
        _ if operands.iter().any(|operand| operand.text == "-") => None,
        _ => Some(ReadOperands::Files(operands)),
    }
}

fn is_head_line_count(raw: &str) -> bool {
    let digits = raw.strip_prefix('+').unwrap_or(raw);
    is_positive_ascii_uint(digits)
}

fn is_tail_line_count(raw: &str) -> bool {
    raw.strip_prefix('+').map_or_else(
        || {
            let digits = raw.strip_prefix('-').unwrap_or(raw);
            is_positive_ascii_uint(digits)
        },
        is_ascii_uint,
    )
}

fn is_positive_ascii_uint(text: &str) -> bool {
    is_ascii_uint(text) && text.bytes().any(|byte| byte != b'0')
}

fn is_ascii_uint(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit())
}

fn trim_ascii_blanks(text: &str) -> &str {
    text.trim_matches([' ', '\t'])
}

fn format_paths(targets: &[&str]) -> String {
    match targets {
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
crate::test_utils::command_rule_test!(RULE, {
    pass: [
        cat_heredoc_write => "
            cat <<'EOF' > out.txt
            hello
            EOF
        ",
        cat_file_copy_redirect => "cat a.txt > b.txt",
        cat_append_redirect => "cat a.txt >> b.txt",
        cat_stdout_to_dev_null => "cat a.txt > /dev/null",
        cat_stdout_dup_stderr => "cat a.txt >&2",
        cat_stdout_closed => "cat a.txt >&-",
        cat_piped_to_grep => "cat src/main.rs | grep fn",
        cat_piped_to_wc => "cat src/main.rs | wc -l",
        cat_piped_to_jq => "cat data.json | jq '.items'",
        cat_piped_to_awk => "cat a.txt | awk '{print $1}'",
        cat_piped_to_head_then_grep => "cat a.txt | head -n 50 | grep foo",
        cat_piped_to_cat_show_all => "cat a.txt | cat -A",
        cat_piped_to_slice_redirected_to_file => "cat a.txt | head -n 50 > slice.txt",
        cat_piped_to_compound_stage => "cat a.txt | { head -n 50; }",
        compound_stage_piped_to_head => "{ cat a.txt; } | head -n 50",
        brace_group_redirected_to_file => "{ cat a.txt; cat b.txt; } > combined.txt",
        subshell_redirected_to_file => "(cat a.txt) > out.txt",
        command_substitution_capture => r#"jj describe -m "$(cat msg.txt)""#,
        command_substitution_pipeline => r#"echo "$(cat a.txt | head -n 5)""#,
        backtick_substitution_capture => "echo `cat msg.txt`",
        process_substitution_input => "diff <(head -n 20 a.rs) <(head -n 20 b.rs)",
        coproc_read => "coproc cat a.txt",
        function_definition_body => "show_cfg() { cat config.toml; }",
        git_diff_piped_to_head => "git diff | head -n 50",
        cargo_test_piped_to_tail => "cargo test | tail -n 30",
        ls_piped_to_sed => "ls | sed -n '1,5p'",
        cat_bare_no_operand => "cat",
        cat_stdin_dash_without_redirect => "cat -",
        cat_mixed_stdin_dash_with_file => "cat - a.txt",
        cat_double_stdin_dash_with_redirect => "cat - - < a.txt",
        cat_herestring_input => "cat <<< 'hi'",
        cat_process_substitution_stdin => "cat < <(echo hi)",
        cat_show_all_flag => "cat -A query.tsv",
        cat_show_all_after_operand => "cat query.tsv -A",
        cat_show_nonprinting_flag => "cat -v file.txt",
        cat_squeeze_blank_flag => "cat -s file.txt",
        cat_boolean_long_with_value => "cat --number=1 file.txt",
        cat_help_flag => "cat --help",
        cat_unknown_flag => "cat -Z file.txt",
        cat_virtual_device_dev_null => "cat /dev/null",
        cat_virtual_device_proc => "cat /proc/1234/stack",
        cat_virtual_device_sys => "cat /sys/class/leds/x",
        cat_virtual_device_normalized => "cat /tmp/../proc/self/status",
        cat_dynamic_var_target => r#"cat "$FILE""#,
        cat_glob_target => "cat logs/*.log",
        cat_brace_target => "cat file.{1,2}",
        cat_tilde_target => "cat ~/.config/hooks.json",
        cat_empty_target => r#"cat """#,
        cat_stdin_redirect_dynamic_target => r#"cat < "$FILE""#,
        cat_stdin_redirect_empty_target => r#"cat < """#,
        cat_stdin_redirect_virtual_device => "cat < /dev/null",
        cat_dynamic_env_assignment => "X=$(date) cat a.txt",
        cat_dynamic_program => r#""$DIR/cat" a.txt"#,
        head_bytes_flag => "head -c 20000 survey.out",
        head_bytes_long_flag => "head --bytes=64 video.mp4",
        head_bytes_after_operand => "head survey.out -c 100",
        head_negative_line_count => "head -n -5 file.txt",
        head_zero_line_count => "head -n 0 file.txt",
        head_obsolete_zero_count => "head -0 file.txt",
        head_size_suffix_count => "head -n 1K file.txt",
        head_obsolete_bytes_suffix => "head -20c file.txt",
        head_obsolete_not_first_arg => "head -q -10 file.txt",
        head_double_plus_count => "head -n ++10 file.txt",
        head_missing_lines_value => "head -n",
        head_missing_long_lines_value => "head --lines",
        head_zero_terminated => "head -z -n 5 file.txt",
        head_boolean_long_with_value => "head --quiet=1 file.txt",
        head_help_flag => "head --help",
        tail_follow_short_flag => "tail -f task.log",
        tail_follow_retry_flag => "tail -F task.log",
        tail_follow_long_flag => "tail --follow=name task.log",
        tail_follow_after_operand => "tail task.log -f",
        tail_sleep_interval_flag => "tail -s 1 task.log",
        tail_bytes_flag => "tail -c 3000 progress.log",
        tail_bytes_long_flag => "tail --bytes=500 progress.log",
        tail_reverse_flag => "tail -r file.txt",
        tail_zero_lines => "tail -n 0 file.txt",
        tail_negative_zero_lines => "tail -n -0 file.txt",
        tail_obsolete_zero_lines => "tail -0 file.txt",
        tail_obsolete_follow_suffix => "tail +1f file.txt",
        tail_obsolete_bytes_suffix => "tail +1c file.txt",
        tail_obsolete_not_first_arg => "tail -q -10 file.txt",
        tail_double_minus_count => "tail -n --10 file.txt",
        tail_double_plus_count => "tail -n ++10 file.txt",
        tail_zero_terminated => "tail -z -n 5 file.txt",
        tail_help_flag => "tail --help",
        sed_in_place_edit => "sed -i 's/foo/bar/g' file.rs",
        sed_in_place_after_quiet => "sed -n '1,5p' -i file.rs",
        sed_in_place_combined_short => "sed -ni '1,5p' file.rs",
        sed_without_quiet_flag => "sed '1,10p' file.rs",
        sed_quit_only_under_quiet => "sed -n '10q' file.rs",
        sed_quit_with_exit_code => "sed -n '1,5p;6q 1' file.rs",
        sed_bare_quit_without_address => "sed -n '1,5p;q' file.rs",
        sed_regex_print => "sed -n '/def foo/p' file.py",
        sed_regex_range_print => "sed -n '/start/,/end/p' file.py",
        sed_substitution_print => "sed -n 's/foo/bar/p' file.py",
        sed_line_number_command => "sed -n '/foo/=' file.py",
        sed_zero_line_address => "sed -n '0,10p' file.py",
        sed_leading_plus_start_address => "sed -n '+1,10p' file.py",
        sed_double_plus_range_offset => "sed -n '1,++5p' file.py",
        sed_step_range_syntax => "sed -n '1,~5p' file.py",
        sed_negated_print => "sed -n '1,10!p' file.py",
        sed_script_file_flag => "sed -n -f script.sed file.py",
        sed_extended_regex_flag => "sed -nE '1,10p' file.py",
        sed_separate_flag => "sed -ns '1,10p' a.py b.py",
        sed_multi_file_cumulative => "sed -n '1,10p' a.py b.py",
        sed_boolean_long_with_value => "sed --quiet=1 '1,10p' file.py",
        sed_missing_script_operand => "sed -n",
        sed_missing_expression_value => "sed -n -e",
        sed_empty_script => "sed -n '' file.py",
        sed_trailing_garbage_after_p => "sed -n '1,10p foo' file.py",
        pipeline_stage_one_overrides_stdin => "cat a.txt | head -n 5 < b.txt",
        pipeline_stage_one_has_file_operand => "cat a.txt | head -n 5 b.txt",
        pipeline_stage_one_uses_bytes => "cat a.txt | head -c 500",
        pipeline_stage_one_uses_dynamic_arg => r#"cat a.txt | head -n "$N""#,
        pipeline_stage_zero_stdout_dup_stderr => "cat a.txt 1>&2 | head -n 5",
        pipeline_last_stage_stdout_dup_stderr => "cat a.txt | head -n 5 1>&2",
        pipeline_last_stage_stdout_closed => "cat a.txt | head -n 5 >&-",
        pipeline_last_stage_herestring_stdin => "cat a.txt | head -n 5 <<< hi",
        pipeline_last_stage_stdin_closed => "cat a.txt | head -n 5 0<&-",
        function_body_pipeline => "f() { cat a.txt | head -n 5; }",
        brace_group_pipeline_redirected => "{ cat a.txt | head -n 5; } > out.txt",
        for_loop_command_substitution_pipeline => r#"for x in $(cat a.txt | head -n 5); do echo "$x"; done"#,
        env_assignment_command_substitution_pipeline => "X=$(cat a.txt | head -n 5) echo ok",
        tail_obsolete_follow_suffix_double_dash => "tail +1f -- task.log",
        tail_obsolete_bytes_suffix_double_dash => "tail +1c -- task.log",
        tail_obsolete_minus_multi_file => "tail -10 a.txt b.txt",
        sed_expression_before_quiet_cluster => "sed -en '1,5p' file.rs",
        sed_unaddressed_print => "sed -n 'p' file.rs",
        sed_mixed_print_substitution_expressions => "sed -n -e '1,5p' -e 's/a/b/' file.rs",
        cat_mixed_file_virtual_device => "cat a.txt /dev/null",
        cat_double_dash_stdin_dash => "cat -- -",
        pipeline_cat_into_tail_obsolete_minus_flag => "cat a.txt | tail -10 -v",
        pipeline_cat_into_tail_obsolete_plus_flag => "cat a.txt | tail +10 -v",
        tail_obsolete_plus_help_flag => "tail +10 --help",
        tail_obsolete_minus_verbose_flag => "tail -10 -v",
        sh_c_wrapper_not_interpreted => r#"bash -c "cat a.txt""#,
    ],
    fail: [
        cat_single_file => "cat src/main.rs" => {
            summary: "Shell command `cat` reads `src/main.rs`.",
            suggestion: "Read `src/main.rs` with your file-reading tool (for example `read_file` or `Read`), using its line-range parameters for partial reads.",
        },
        cat_line_numbers_short => "cat -n src/main.rs",
        cat_number_nonblank_short => "cat -b src/main.rs",
        cat_line_numbers_clustered => "cat -nu src/main.rs",
        cat_number_long => "cat --number src/main.rs",
        cat_number_nonblank_long => "cat --number-nonblank src/main.rs",
        cat_two_files => "cat Cargo.toml crates/tagonomy/Cargo.toml" => {
            summary: "Shell command `cat` reads `Cargo.toml` and `crates/tagonomy/Cargo.toml`.",
            suggestion: "Read `Cargo.toml` and `crates/tagonomy/Cargo.toml` with your file-reading tool (for example `read_file` or `Read`), using its line-range parameters for partial reads.",
        },
        cat_three_files => "cat a.rs b.rs c.rs" => {
            summary: "Shell command `cat` reads `a.rs`, `b.rs`, and `c.rs`.",
        },
        cat_four_files_summarized => "cat a.rs b.rs c.rs d.rs" => {
            summary: "Shell command `cat` reads `a.rs`, `b.rs`, and 2 more files.",
        },
        cat_stdin_redirect => "cat < src/main.rs" => {
            summary: "Shell command `cat` reads `src/main.rs`.",
        },
        cat_stdin_dash_with_redirect => "cat - < src/main.rs",
        cat_double_dash_leading_hyphen_file => "cat -- -weird.txt" => {
            summary: "Shell command `cat` reads `-weird.txt`.",
        },
        cat_stderr_redirected_still_reads_stdout => "cat src/main.rs 2>/dev/null",
        cat_stderr_merged_to_stdout => "cat src/main.rs 2>&1",
        cat_in_unredirected_brace_group => "{ cat src/main.rs; } 2>/dev/null" => {
            span: "cat src/main.rs",
        },
        cat_non_device_dev_prefix => "cat /dev_notes.txt",
        cat_dev_parent_escape => "cat /dev/../etc/hosts",
        cat_static_env_assignment => "LC_ALL=C cat src/main.rs",
        cat_after_heredoc_overridden_by_read => "
            cat <<'EOF' < src/main.rs
            ignored
            EOF
        " => {
            summary: "Shell command `cat` reads `src/main.rs`.",
        },
        head_default_lines => "head src/main.rs" => {
            summary: "Shell command `head` reads `src/main.rs`.",
        },
        head_short_lines => "head -n 80 src/main.rs",
        head_attached_lines => "head -n80 src/main.rs",
        head_plus_lines => "head -n +80 src/main.rs",
        head_clustered_quiet_lines => "head -qn 40 src/main.rs",
        head_clustered_attached_lines => "head -qn40 src/main.rs",
        head_long_quiet_and_verbose => "head --quiet --verbose -n 10 src/main.rs",
        head_long_silent => "head --silent -n 10 src/main.rs",
        head_long_lines_separate => "head --lines 50 src/main.rs",
        head_long_lines_equals => "head --lines=50 src/main.rs",
        head_obsolete_first_arg => "head -60 a.rs b.rs" => {
            summary: "Shell command `head` reads `a.rs` and `b.rs`.",
        },
        head_stdin_redirect => "head -n 20 < src/main.rs",
        head_double_dash_file => "head -n 20 -- -weird.rs" => {
            summary: "Shell command `head` reads `-weird.rs`.",
        },
        tail_default_lines => "tail task.log" => {
            summary: "Shell command `tail` reads `task.log`.",
        },
        tail_short_lines => "tail -n 30 task.log",
        tail_negative_lines => "tail -n -30 task.log",
        tail_from_plus_line => "tail -n +80 doc.md",
        tail_from_plus_zero => "tail -n +0 doc.md",
        tail_clustered_verbose_plus => "tail -vn+5 doc.md",
        tail_long_lines_equals => "tail --lines=+10 doc.md",
        tail_obsolete_minus => "tail -50 extract.out",
        tail_obsolete_plus => "tail +80 doc.md",
        tail_obsolete_plus_zero => "tail +0 doc.md",
        tail_obsolete_plus_with_stdin_redirect => "tail +80 < doc.md" => {
            summary: "Shell command `tail` reads `doc.md`.",
        },
        tail_double_dash_file => "tail -n 10 -- -weird.log" => {
            summary: "Shell command `tail` reads `-weird.log`.",
        },
        tail_plus_after_flag_is_literal_filename => "tail -q +10 f.txt" => {
            summary: "Shell command `tail` reads `+10` and `f.txt`.",
        },
        tail_plus_with_multiple_files_is_literal_filename => "tail +10 a.txt b.txt" => {
            summary: "Shell command `tail` reads `+10`, `a.txt`, and `b.txt`.",
        },
        tail_multiple_logs => "tail -n 5 worker_0.log worker_1.log",
        sed_line_range => "sed -n '1,80p' src/main.rs" => {
            summary: "Shell command `sed` reads `src/main.rs`.",
        },
        sed_single_line => "sed -n '42p' src/main.rs",
        sed_to_end_of_file => "sed -n '50,$p' src/main.rs",
        sed_plus_offset_range => "sed -n '10,+20p' src/main.rs",
        sed_plus_zero_offset => "sed -n '10,+0p' src/main.rs",
        sed_range_with_early_quit => "sed -n '1,80p;81q' src/main.rs",
        sed_multiple_ranges_with_spaces => "sed -n '1, 10 p; 20,30p;' src/main.rs",
        sed_spaces_around_comma => "sed -n '1 , 10 p' src/main.rs",
        sed_clustered_quiet_expression => "sed -ne '1,20p' src/main.rs",
        sed_clustered_attached_expression => "sed -ne1,20p src/main.rs",
        sed_long_quiet_and_expression => "sed --silent --expression=1,20p src/main.rs",
        sed_long_quiet_separate_expression => "sed --quiet --expression '1,20p' src/main.rs",
        sed_newline_separated_statements => "sed -n '1,5p\n6q' src/main.rs",
        sed_multiple_expressions_print_and_quit => "sed -n -e '1,20p' -e '21q' src/main.rs",
        sed_double_dash_before_script => "sed -n -- '1,20p' src/main.rs",
        sed_double_dash_before_file => "sed -n -e '1,20p' -- -weird.rs" => {
            summary: "Shell command `sed` reads `-weird.rs`.",
        },
        sed_stdin_redirect => "sed -n '1,20p' < src/main.rs",
        sed_permuted_quiet_flag => "sed '1,20p' -n src/main.rs",
        pipeline_cat_n_into_sed => "cat -n argus.proto | sed -n '195,225p'" => {
            span: "cat -n argus.proto | sed -n '195,225p'",
            summary: "Shell command `cat` reads `argus.proto`.",
        },
        pipeline_cat_into_head => "cat report.md | head -n 30" => {
            span: "cat report.md | head -n 30",
            summary: "Shell command `cat` reads `report.md`.",
        },
        pipeline_cat_into_tail => "cat task.log | tail -n 50" => {
            span: "cat task.log | tail -n 50",
        },
        pipeline_head_into_tail => "head -n 250 io.py | tail -n 20" => {
            span: "head -n 250 io.py | tail -n 20",
            summary: "Shell command `head` reads `io.py`.",
        },
        pipeline_three_stage_slice => "cat launch.py | tail -n +60 | head -n 60" => {
            span: "cat launch.py | tail -n +60 | head -n 60",
            summary: "Shell command `cat` reads `launch.py`.",
        },
        pipeline_cat_into_cat_dash => "cat a.txt | cat -n -" => {
            span: "cat a.txt | cat -n -",
        },
        pipeline_stderr_pipe_into_head => "cat a.txt |& head -n 20" => {
            span: "cat a.txt |& head -n 20",
        },
        chained_cd_and_read => "cd src && sed -n '1,40p' lib.rs" => {
            span: "sed -n '1,40p' lib.rs",
            summary: "Shell command `sed` reads `lib.rs`.",
        },
        chained_sleep_and_tail_log => "sleep 10 && tail -n 20 task.log" => {
            span: "tail -n 20 task.log",
            summary: "Shell command `tail` reads `task.log`.",
        },
        pipeline_stdin_redirect_into_head => "cat < a.txt | head -n 5" => {
            span: "cat < a.txt | head -n 5",
            summary: "Shell command `cat` reads `a.txt`.",
        },
        pipeline_stage_zero_stderr_to_stdout => "cat a.txt 2>&1 | head -n 5" => {
            span: "cat a.txt 2>&1 | head -n 5",
        },
        pipeline_stage_zero_ignored_heredoc => "
            cat a.txt <<'EOF' | head -n 5
            hi
            EOF
        ",
        tail_obsolete_plus_double_dash => "tail +10 -- doc.md" => {
            summary: "Shell command `tail` reads `doc.md`.",
        },
        tail_obsolete_minus_double_dash => "tail -10 -- doc.md" => {
            summary: "Shell command `tail` reads `doc.md`.",
        },
        cat_absolute_program_path => "/bin/cat src/main.rs" => {
            summary: "Shell command `/bin/cat` reads `src/main.rs`.",
        },
        cat_double_dash_literal_double_dash_file => "cat -- --" => {
            summary: "Shell command `cat` reads `--`.",
        },
        head_plus_first_arg_is_literal_filename => "head +10 src/main.rs" => {
            summary: "Shell command `head` reads `+10` and `src/main.rs`.",
        },
        cat_background_job => "cat a.txt &" => {
            span: "cat a.txt",
        },
        cat_in_if_condition => "if cat a.txt; then echo ok; fi" => {
            span: "cat a.txt",
        },
        sed_dollar_plus_offset_range => "sed -n '$,+5p' src/main.rs",
        sed_empty_semicolon_statements => "sed -n ';;1,5p;;' src/main.rs",
        tail_obsolete_plus_with_verbose_flag_is_literal_filename => "tail +10 -v" => {
            summary: "Shell command `tail` reads `+10`.",
        },
        tail_obsolete_plus_double_dash_hyphen_file => "tail +10 -- -v" => {
            summary: "Shell command `tail` reads `-v`.",
        },
        tail_obsolete_plus_double_dash_stdin_redirect => "tail +10 -- < doc.md" => {
            summary: "Shell command `tail` reads `doc.md`.",
        },
        pipeline_cat_into_tail_obsolete_plus_dash => "cat a.txt | tail +10 -" => {
            span: "cat a.txt | tail +10 -",
            summary: "Shell command `cat` reads `a.txt`.",
        },
    ],
});

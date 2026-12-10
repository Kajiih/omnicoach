//! Shell command-line AST and word-expansion parser (`brush_parser` on host and WASI targets;
//! zero-import stub on `wasm32-unknown-unknown`).

use super::model::{
    CommandPipeline, ExecutionUnit, InterceptedCommand, ShellComment, ShellPipeline,
};
use crate::diagnostic::{SourceLocation, SourceSpan};

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
mod ast_spans;
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
mod lowering;
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
mod span_projection;

const COMMAND_CONTEXT_NAME: &str = "<command>";

/// A parsed shell command line (single command, pipeline, or compound script).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedCommand {
    source: String,
    has_syntax_error: bool,
    is_single_simple_command: bool,
    commands: Vec<InterceptedCommand>,
    pipelines: Vec<CommandPipeline>,
    comments: Vec<ShellComment>,
}

impl ParsedCommand {
    /// Parses `raw_command` into a [`ParsedCommand`] containing all simple command invocations
    /// in execution order (including commands nested in pipelines, subshells, compound blocks,
    /// and `$(...)` / `` `...` `` command substitutions).
    #[must_use]
    pub fn new(raw_command: &str) -> Self {
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        {
            let lowered = lowering::lower_script(raw_command);
            Self {
                source: raw_command.to_string(),
                has_syntax_error: lowered.has_syntax_error,
                is_single_simple_command: lowered.is_single_simple_command,
                commands: lowered.commands,
                pipelines: lowered.pipelines,
                comments: lowered.comments,
            }
        }
        #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
        {
            Self {
                source: raw_command.to_string(),
                has_syntax_error: true,
                is_single_simple_command: false,
                commands: Vec::new(),
                pipelines: Vec::new(),
                comments: Vec::new(),
            }
        }
    }

    /// The full raw command-line source text.
    #[must_use]
    pub fn source(&self) -> &str {
        &self.source
    }

    /// Returns `true` if shell parsing failed (or on `wasm32-unknown-unknown`, where shell
    /// tokenization is stubbed so `commands()` is empty).
    #[must_use]
    pub const fn has_syntax_error(&self) -> bool {
        self.has_syntax_error
    }

    /// All simple command invocations extracted in execution order.
    #[must_use]
    pub fn commands(&self) -> &[InterceptedCommand] {
        &self.commands
    }

    /// Outer-script POSIX §2.3 Rule 9 shell comments (`# ...` to end of line) outside words,
    /// quotes, command substitutions, arithmetic headers, and here-document bodies (including
    /// comments inside compound blocks, subshells, and process substitutions). Empty on syntax
    /// errors or on `wasm32-unknown-unknown`.
    #[must_use]
    pub fn comments(&self) -> &[ShellComment] {
        &self.comments
    }

    /// Returns the sole top-level simple command when this script parsed cleanly as a single
    /// synchronous, un-negated, un-timed simple command with a program word and no nested lowered
    /// simple command invocations.
    ///
    /// Substitutions that do not lower to a nested command (such as empty `$( )`, redirect-only
    /// `$(> file)`, unparseable substitution bodies, or unwalked expansions inside heredocs,
    /// `${x:-$(...)}`, or `$(( ... ))`) still return `Some`; callers that require no hidden side
    /// effects must also inspect `env_assignments`, `redirects`, and [`super::model::WordExpansion`].
    ///
    /// Returns `None` on `wasm32-unknown-unknown`, where shell parsing is stubbed.
    #[must_use]
    pub(crate) fn single_simple_command(&self) -> Option<&InterceptedCommand> {
        self.is_single_simple_command
            .then(|| self.commands.first())
            .flatten()
    }

    /// All multi-stage shell pipelines (`a | b`, `a |& b`) extracted in execution order.
    pub(in crate::command_lint) fn pipelines(&self) -> impl Iterator<Item = ShellPipeline<'_>> {
        self.pipelines
            .iter()
            .map(|pipeline| ShellPipeline::new(pipeline, &self.commands))
    }

    /// Execution units in source order: standalone simple commands and complete multi-stage
    /// simple-command pipelines.
    ///
    /// Non-initial stages of simple pipelines and simple stages of mixed pipelines containing
    /// compound, function, or redirect-only stages are omitted from standalone emission so rules
    /// never mistake a partial pipeline stage for an unpiped command.
    #[must_use]
    pub(in crate::command_lint) fn execution_units(&self) -> Vec<ExecutionUnit<'_>> {
        let mut units = Vec::new();
        for command in &self.commands {
            match command.pipeline_membership {
                None => units.push(ExecutionUnit::Standalone(command)),
                Some(membership) if membership.stage_index == 0 => {
                    if let Some(simple_pipeline) = self
                        .pipelines
                        .get(membership.pipeline_index)
                        .and_then(|pipeline| {
                            ShellPipeline::new(pipeline, &self.commands).as_simple()
                        })
                    {
                        units.push(ExecutionUnit::SimplePipeline(simple_pipeline));
                    }
                }
                Some(_) => {}
            }
        }
        units
    }

    /// Resolves a byte [`SourceSpan`] within this command line into a [`SourceLocation`]
    /// under the `<command>` virtual context.
    #[must_use]
    pub fn to_source_location(&self, span: SourceSpan) -> SourceLocation {
        SourceLocation::virtual_span(COMMAND_CONTEXT_NAME, &self.source, span)
    }
}

impl InterceptedCommand {
    /// Parses a raw CLI input string into all individual command invocations.
    #[must_use]
    pub fn parse_all(raw_string: &str) -> Vec<Self> {
        ParsedCommand::new(raw_string).commands
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use super::super::model::{RedirectKind, RedirectTarget, ShellScope, WordExpansion};
    use super::*;

    #[derive(Debug, PartialEq, Eq)]
    struct CommandSummary<'a> {
        program: &'a str,
        args: Vec<&'a str>,
        span: SourceSpan,
        scopes: &'a [ShellScope],
    }

    fn summarize(cmd: &InterceptedCommand) -> CommandSummary<'_> {
        CommandSummary {
            program: cmd.program_name(),
            args: cmd.arguments.iter().map(|arg| arg.text.as_str()).collect(),
            span: cmd.span,
            scopes: &cmd.enclosing_scopes,
        }
    }

    #[test]
    fn test_parse_single_command() {
        let parsed = ParsedCommand::new("jj edit @-");
        let summaries: Vec<_> = parsed.commands().iter().map(summarize).collect();
        assert!(!parsed.has_syntax_error());
        assert_eq!(
            summaries,
            vec![CommandSummary {
                program: "jj",
                args: vec!["edit", "@-"],
                span: SourceSpan::new(0, 10),
                scopes: &[],
            }]
        );
    }

    #[test]
    fn test_parse_compound_commands() {
        let cmds = InterceptedCommand::parse_all("jj edit @- && jj describe");
        let summaries: Vec<_> = cmds.iter().map(summarize).collect();
        assert_eq!(
            summaries,
            vec![
                CommandSummary {
                    program: "jj",
                    args: vec!["edit", "@-"],
                    span: SourceSpan::new(0, 10),
                    scopes: &[ShellScope::ChainedList],
                },
                CommandSummary {
                    program: "jj",
                    args: vec!["describe"],
                    span: SourceSpan::new(14, 25),
                    scopes: &[ShellScope::ChainedList],
                },
            ]
        );
    }

    #[test]
    fn test_parse_nested_subshell() {
        let cmds = InterceptedCommand::parse_all("(cd dir && jj edit @-)");
        let summaries: Vec<_> = cmds.iter().map(summarize).collect();
        assert_eq!(
            summaries,
            vec![
                CommandSummary {
                    program: "cd",
                    args: vec!["dir"],
                    span: SourceSpan::new(1, 7),
                    scopes: &[ShellScope::Subshell, ShellScope::ChainedList],
                },
                CommandSummary {
                    program: "jj",
                    args: vec!["edit", "@-"],
                    span: SourceSpan::new(11, 21),
                    scopes: &[ShellScope::Subshell, ShellScope::ChainedList],
                },
            ]
        );
    }

    #[test]
    fn test_redirects_excluded_from_arguments_and_included_in_span() {
        let cmds = InterceptedCommand::parse_all("jj edit > out.txt 2>&1");
        let cmd = &cmds[0];
        let redirects: Vec<_> = cmd
            .redirects
            .iter()
            .map(|redirect| (redirect.fd, redirect.kind, redirect.span))
            .collect();
        assert_eq!(
            summarize(cmd),
            CommandSummary {
                program: "jj",
                args: vec!["edit"],
                span: SourceSpan::new(0, 22),
                scopes: &[],
            }
        );
        assert_eq!(
            redirects,
            vec![
                (None, RedirectKind::Write, SourceSpan::new(8, 17)),
                (
                    Some(2),
                    RedirectKind::DuplicateOutput,
                    SourceSpan::new(18, 22)
                ),
            ]
        );
    }

    #[test]
    fn test_env_assignments_separated_from_arguments() {
        let cmds = InterceptedCommand::parse_all("JJ_USER=alice jj edit @-");
        let cmd = &cmds[0];
        let envs: Vec<_> = cmd
            .env_assignments
            .iter()
            .map(|env| {
                (
                    env.name.as_str(),
                    env.value.text.as_str(),
                    env.value.span,
                    env.span,
                )
            })
            .collect();
        assert_eq!(
            summarize(cmd),
            CommandSummary {
                program: "jj",
                args: vec!["edit", "@-"],
                span: SourceSpan::new(0, 24),
                scopes: &[],
            }
        );
        assert_eq!(
            envs,
            vec![(
                "JJ_USER",
                "alice",
                SourceSpan::new(8, 13),
                SourceSpan::new(0, 13)
            )]
        );
    }

    #[test]
    fn test_command_substitution_inside_double_quotes_preserves_outer_byte_span() {
        let raw = r#"echo "result: $(jj edit d123)""#;
        let cmds = InterceptedCommand::parse_all(raw);
        let inner = &cmds[1];
        assert_eq!(
            summarize(inner),
            CommandSummary {
                program: "jj",
                args: vec!["edit", "d123"],
                span: SourceSpan::new(16, 28),
                scopes: &[ShellScope::CommandSubstitution],
            }
        );
        assert_eq!(&raw[inner.span.start..inner.span.end], "jj edit d123");
    }

    #[test]
    fn test_non_ascii_prefix_maps_to_utf8_byte_offsets() {
        let raw = r#"echo "héllo" && jj edit d123"#;
        let cmds = InterceptedCommand::parse_all(raw);
        assert_eq!(cmds.len(), 2);
        assert_eq!(&raw[cmds[1].span.start..cmds[1].span.end], "jj edit d123");
    }

    #[test]
    fn test_syntax_error_reported_on_unterminated_quote() {
        let parsed = ParsedCommand::new(r#"jj edit "unterminated"#);
        assert!(parsed.has_syntax_error());
    }

    #[rstest::rstest]
    #[case::for_loop(
        "for rev in a b; do jj edit d123; done",
        "jj edit d123",
        ShellScope::CompoundBlock
    )]
    #[case::if_else(
        "if true; then jj status; else jj edit d123; fi",
        "jj edit d123",
        ShellScope::CompoundBlock
    )]
    #[case::while_loop(
        "while false; do jj edit d123; done",
        "jj edit d123",
        ShellScope::CompoundBlock
    )]
    #[case::case_clause(
        "case $x in a) jj edit d123 ;; esac",
        "jj edit d123",
        ShellScope::CompoundBlock
    )]
    #[case::brace_group("{ jj edit d123; }", "jj edit d123", ShellScope::CompoundBlock)]
    #[case::function_def(
        "run_it() { jj edit d123; }",
        "jj edit d123",
        ShellScope::CompoundBlock
    )]
    #[case::backtick_substitution(
        "echo `jj edit d123`",
        "jj edit d123",
        ShellScope::CommandSubstitution
    )]
    #[case::env_assignment_substitution(
        "JJ_USER=$(jj edit d123) jj status",
        "jj edit d123",
        ShellScope::CommandSubstitution
    )]
    #[case::process_substitution(
        "diff <(jj edit d123) out.txt",
        "jj edit d123",
        ShellScope::ProcessSubstitution
    )]
    #[case::background_job("jj edit d123 &", "jj edit d123", ShellScope::Background)]
    fn test_compound_and_nested_scopes(
        #[case] script: &str,
        #[case] expected_slice: &str,
        #[case] expected_scope: ShellScope,
    ) {
        let parsed = ParsedCommand::new(script);
        let matched = parsed
            .commands()
            .iter()
            .find(|cmd| cmd.program_name() == "jj" && cmd.arguments[0].text == "edit")
            .expect("expected `jj edit` command to be extracted");
        assert_eq!(
            &parsed.source()[matched.span.start..matched.span.end],
            expected_slice
        );
        assert!(matched.enclosing_scopes.contains(&expected_scope));
    }

    #[rstest::rstest]
    #[case::write_without_space("jj log>out.txt", RedirectKind::Write, ">out.txt")]
    #[case::append("jj log >> out.txt", RedirectKind::Append, ">> out.txt")]
    #[case::clobber("jj log >| out.txt", RedirectKind::Clobber, ">| out.txt")]
    #[case::output_and_error("jj log &> out.txt", RedirectKind::OutputAndError, "&> out.txt")]
    #[case::append_output_and_error(
        "jj log &>> out.txt",
        RedirectKind::AppendOutputAndError,
        "&>> out.txt"
    )]
    #[case::read_input("cat < in.txt", RedirectKind::Read, "< in.txt")]
    #[case::here_string("cat <<< 'hello'", RedirectKind::HereString, "<<< 'hello'")]
    #[case::duplicate_fd("jj log 2>&1", RedirectKind::DuplicateOutput, "2>&1")]
    fn test_redirect_kinds_and_spans(
        #[case] script: &str,
        #[case] expected_kind: RedirectKind,
        #[case] expected_redirect_slice: &str,
    ) {
        let parsed = ParsedCommand::new(script);
        let cmd = &parsed.commands()[0];
        let redirect = &cmd.redirects[0];
        assert_eq!(redirect.kind, expected_kind);
        assert_eq!(
            &parsed.source()[redirect.span.start..redirect.span.end],
            expected_redirect_slice
        );
    }

    #[test]
    fn test_heredoc_span_trims_trailing_newline() {
        let script = indoc::indoc! {r"
            cat <<EOF
            hello
            EOF
            echo a\ b $HOME"};
        let parsed = ParsedCommand::new(script);
        let cmd = &parsed.commands()[0];
        let redirect = &cmd.redirects[0];
        assert_eq!(redirect.kind, RedirectKind::HereDoc);
        assert_eq!(redirect.span, SourceSpan::new(4, 19));
        assert_eq!(cmd.span, SourceSpan::new(0, 19));
        let RedirectTarget::HereDoc {
            span: target_span, ..
        } = &redirect.target
        else {
            panic!("expected HereDoc target");
        };
        assert_eq!(*target_span, SourceSpan::new(6, 19));
    }

    #[test]
    fn test_word_escapes_and_dynamic_expansion() {
        let parsed = ParsedCommand::new(r"echo a\ b $HOME");
        assert_eq!(parsed.commands()[0].arguments[0].text, "a b");
        assert!(parsed.commands()[0].arguments[1].is_dynamic());
    }

    #[test]
    fn test_heredoc_without_trailing_newline_keeps_closing_delimiter() {
        let script = indoc::indoc! {"
            cat <<EOF
            héllo
            EOF"};
        let expected_redirect = indoc::indoc! {"
            <<EOF
            héllo
            EOF"};
        let parsed = ParsedCommand::new(script);
        let cmd = &parsed.commands()[0];
        let redirect = &cmd.redirects[0];
        assert_eq!(
            &script[redirect.span.start..redirect.span.end],
            expected_redirect
        );
        assert_eq!(&script[cmd.span.start..cmd.span.end], script);
        let RedirectTarget::HereDoc {
            span: target_span, ..
        } = &redirect.target
        else {
            panic!("expected HereDoc target");
        };
        assert_eq!(
            *target_span,
            SourceSpan::new(redirect.span.start + 2, redirect.span.end)
        );
    }

    #[test]
    fn test_heredoc_span_trims_trailing_crlf_terminator() {
        let script = indoc::indoc! {"
            cat <<EOF
            hello
            EOF
            echo done"}
        .replace('\n', "\r\n");
        let expected = indoc::indoc! {"
            <<EOF
            hello
            EOF"}
        .replace('\n', "\r\n");
        let parsed = ParsedCommand::new(&script);
        let cmd = &parsed.commands()[0];
        let redirect = &cmd.redirects[0];
        assert_eq!(&script[redirect.span.start..redirect.span.end], expected);
        assert_eq!(
            &script[cmd.span.start..cmd.span.end],
            format!("cat {expected}")
        );
        let RedirectTarget::HereDoc {
            span: target_span, ..
        } = &redirect.target
        else {
            panic!("expected HereDoc target");
        };
        assert_eq!(
            *target_span,
            SourceSpan::new(redirect.span.start + 2, redirect.span.end)
        );
    }

    #[test]
    fn test_nested_heredoc_inside_command_substitution_trims_trailing_newline() {
        let script = indoc::indoc! {r#"
            echo "$(cat <<EOF
            hello
            EOF
            echo inner)""#};
        let expected = indoc::indoc! {"
            <<EOF
            hello
            EOF"};
        let parsed = ParsedCommand::new(script);
        let cmd = &parsed.commands()[1];
        let redirect = &cmd.redirects[0];
        assert_eq!(&script[redirect.span.start..redirect.span.end], expected);
        assert_eq!(
            &script[cmd.span.start..cmd.span.end],
            format!("cat {expected}")
        );
        let RedirectTarget::HereDoc {
            span: target_span, ..
        } = &redirect.target
        else {
            panic!("expected HereDoc target");
        };
        assert_eq!(
            *target_span,
            SourceSpan::new(redirect.span.start + 2, redirect.span.end)
        );
    }

    #[test]
    fn test_word_static_prefix_tracks_first_expansion_boundary() {
        let parsed = ParsedCommand::new(r#"cmd foo"$BAR" foo"$A"bar"$B" 'a'\ b"$Z" "$ONLY""#);
        let actual: Vec<(&str, bool)> = parsed.commands()[0]
            .arguments
            .iter()
            .map(|arg| (arg.static_prefix(), arg.is_dynamic()))
            .collect();
        assert_eq!(
            actual,
            vec![("foo", true), ("foo", true), ("a b", true), ("", true)]
        );
    }

    #[rstest::rstest]
    #[case::plain_literal("cmd /tmp/file.txt", WordExpansion::Static, "/tmp/file.txt")]
    #[case::single_quoted_glob("cmd '/tmp/*.txt'", WordExpansion::Static, "/tmp/*.txt")]
    #[case::double_quoted_glob(r#"cmd "/tmp/?.txt""#, WordExpansion::Static, "/tmp/?.txt")]
    #[case::escaped_glob(r"cmd /tmp/\[a\].txt", WordExpansion::Static, "/tmp/[a].txt")]
    #[case::non_brace_literal("cmd /tmp/{single}", WordExpansion::Static, "/tmp/{single}")]
    #[case::unquoted_star("cmd /tmp/*.txt", WordExpansion::GlobOnly, "/tmp/")]
    #[case::unquoted_question("cmd /tmp/a?.txt", WordExpansion::GlobOnly, "/tmp/a")]
    #[case::unquoted_bracket("cmd /tmp/a[0-9].txt", WordExpansion::GlobOnly, "/tmp/a")]
    #[case::quoted_then_unquoted_glob(r#"cmd /tmp/"*"*.txt"#, WordExpansion::GlobOnly, "/tmp/*")]
    #[case::parameter("cmd /tmp/$FILE", WordExpansion::Dynamic, "/tmp/")]
    #[case::command_sub("cmd /tmp/$(echo a)", WordExpansion::Dynamic, "/tmp/")]
    #[case::backtick_sub("cmd /tmp/`echo a`", WordExpansion::Dynamic, "/tmp/")]
    #[case::arithmetic("cmd /tmp/$((1+2))", WordExpansion::Dynamic, "/tmp/")]
    #[case::tilde("cmd ~/tmp/a", WordExpansion::Dynamic, "")]
    #[case::brace_expansion("cmd /tmp/{a,b}", WordExpansion::Dynamic, "/tmp/")]
    #[case::glob_before_brace("cmd /tmp/*{a,b}", WordExpansion::Dynamic, "/tmp/")]
    #[case::brace_before_glob("cmd /tmp/{a,b}*", WordExpansion::Dynamic, "/tmp/")]
    #[case::glob_before_param(r#"cmd /tmp/*"$EXT""#, WordExpansion::Dynamic, "/tmp/")]
    #[case::param_before_glob(r#"cmd "$DIR"/*.tmp"#, WordExpansion::Dynamic, "")]
    #[case::process_sub("cmd <(echo hi)", WordExpansion::Dynamic, "")]
    #[case::static_suffix_array("declare arr=(a b)", WordExpansion::Static, "arr=(a b)")]
    #[case::glob_suffix_array("declare arr=(*.rs)", WordExpansion::Dynamic, "arr=")]
    #[case::ansi_c_plain("cmd $'plain'", WordExpansion::Static, "plain")]
    #[case::ansi_c_hex_escape(r"cmd /tmp/$'\x2e\x2e'/etc", WordExpansion::Dynamic, "/tmp/")]
    #[case::ansi_c_slash_escape(r"cmd /tmp/link$'\x2f'child", WordExpansion::Dynamic, "/tmp/link")]
    #[case::gettext_double_quoted(r#"cmd /tmp/$"hello""#, WordExpansion::Dynamic, "/tmp/")]
    fn test_word_expansion_distinguishes_static_glob_only_and_dynamic(
        #[case] script: &str,
        #[case] expected_expansion: WordExpansion,
        #[case] expected_prefix: &str,
    ) {
        let parsed = ParsedCommand::new(script);
        let arg = &parsed.commands()[0].arguments[0];
        assert_eq!(arg.expansion, expected_expansion, "script: `{script}`");
        assert_eq!(arg.static_prefix(), expected_prefix, "script: `{script}`");
    }

    #[test]
    fn test_gettext_double_quoted_still_lowers_nested_command_substitution() {
        let parsed = ParsedCommand::new(r#"cmd $"prefix $(echo hi)""#);
        assert_eq!(
            parsed.commands()[0].arguments[0].expansion,
            WordExpansion::Dynamic
        );
        assert_eq!(parsed.commands()[0].arguments[0].static_prefix(), "");
        assert_eq!(parsed.commands().len(), 2);
        assert_eq!(parsed.commands()[1].program_name(), "echo");
    }

    #[rstest::rstest]
    #[case::extglob_negation("rm -rf /tmp/!(foo)")]
    #[case::extglob_at_quote_differential("rm -rf /tmp/a@('(');rm -rf /workspace/keep #)")]
    #[case::extglob_question_quote_differential("rm -rf /tmp/a?('(');rm -rf src #)")]
    fn test_extended_globbing_syntax_reports_syntax_error(#[case] script: &str) {
        let parsed = ParsedCommand::new(script);
        assert!(
            parsed.has_syntax_error(),
            "expected syntax error: `{script}`"
        );
    }

    #[test]
    fn test_env_array_assignment_promotes_glob_element_to_dynamic() {
        let static_parsed = ParsedCommand::new("ARR=(a b) cmd");
        let glob_parsed = ParsedCommand::new("ARR=(*.rs) cmd");
        assert_eq!(
            static_parsed.commands()[0].env_assignments[0]
                .value
                .expansion,
            WordExpansion::Static
        );
        assert_eq!(
            glob_parsed.commands()[0].env_assignments[0].value.expansion,
            WordExpansion::Dynamic
        );
    }

    #[rstest::rstest]
    #[case::standalone_simple("rm -rf /tmp/build", Some("rm"))]
    #[case::trailing_semicolon("rm -f /tmp/a;", Some("rm"))]
    #[case::empty_input("", None)]
    #[case::comment_only("# just a comment", None)]
    #[case::syntax_error(r#"rm "/tmp/unterminated"#, None)]
    #[case::two_lines("FOO=1\nrm /tmp/a", None)]
    #[case::semicolon_chain("FOO=1; rm /tmp/a", None)]
    #[case::background_job("rm /tmp/a &", None)]
    #[case::and_chain("rm /tmp/a && true", None)]
    #[case::or_chain("rm /tmp/a || true", None)]
    #[case::negated("! rm /tmp/a", None)]
    #[case::timed("time rm /tmp/a", None)]
    #[case::pipeline("rm /tmp/a | cat", None)]
    #[case::subshell("(rm /tmp/a)", None)]
    #[case::brace_group("{ rm /tmp/a; }", None)]
    #[case::if_clause("if true; then rm /tmp/a; fi", None)]
    #[case::redirect_only_with_proc_sub("> /workspace/important.rs < <(rm /tmp/a)", None)]
    #[case::assignment_only_with_cmd_sub("X=$(rm /tmp/a) > /workspace/important.rs", None)]
    #[case::nested_command_sub("rm /tmp/$(echo a)", None)]
    #[case::nested_backtick_sub("rm /tmp/`echo a`", None)]
    #[case::nested_process_sub("rm <(echo a)", None)]
    fn test_single_simple_command(#[case] script: &str, #[case] expected: Option<&str>) {
        let parsed = ParsedCommand::new(script);
        assert_eq!(
            parsed
                .single_simple_command()
                .map(InterceptedCommand::program_name),
            expected,
            "script: `{script}`"
        );
    }

    #[test]
    fn test_array_and_subscript_assignment_command_substitution_spans() {
        let script = "ARR=($(jj status) $(jj edit d123)) map[k=1]=$(jj log)";
        let parsed = ParsedCommand::new(script);
        let slices: Vec<&str> = parsed
            .commands()
            .iter()
            .map(|cmd| &parsed.source()[cmd.span.start..cmd.span.end])
            .collect();
        assert_eq!(slices, vec!["jj status", "jj edit d123", "jj log"]);
    }

    #[test]
    fn test_suffix_assignment_words_stay_in_arguments() {
        let cmds = InterceptedCommand::parse_all(r#"jj --config FOO="bar" edit @-"#);
        assert_eq!(cmds[0].env_assignments, []);
        assert_eq!(
            summarize(&cmds[0]).args,
            vec!["--config", "FOO=bar", "edit", "@-"]
        );
    }

    #[rstest::rstest]
    #[case::utf8_and_keyed_elements(
        r#"(true) && ARR=(     "ééé" [m]=$(jj edit d123)) ARR=($(jj status))"#,
        &["jj edit d123", "jj status"]
    )]
    #[case::after_heredoc(
        indoc::indoc! {r#"
            cat <<EOF
            body
            EOF
            ARR=(     "ééé" $(jj edit d123))"#},
        &["jj edit d123"]
    )]
    fn test_array_assignment_with_subshell_utf8_and_heredoc_extracts_exact_spans(
        #[case] script: &str,
        #[case] expected: &[&str],
    ) {
        let parsed = ParsedCommand::new(script);
        let slices: Vec<&str> = parsed
            .commands()
            .iter()
            .filter(|cmd| cmd.program_name() == "jj")
            .map(|cmd| &parsed.source()[cmd.span.start..cmd.span.end])
            .collect();
        assert!(!parsed.has_syntax_error(), "syntax error in: {script}");
        assert_eq!(slices, expected);
    }

    #[test]
    fn test_coprocess_and_multiline_substitution_scopes() {
        let script = "coproc jj edit d123; echo \"$(true\nfalse)\" && jj status";
        let parsed = ParsedCommand::new(script);
        assert_eq!(parsed.commands()[0].program_name(), "jj");
        assert_eq!(
            parsed.commands().last().unwrap().enclosing_scopes,
            vec![ShellScope::ChainedList]
        );
    }

    #[rstest::rstest]
    #[case::chained_cd(
        "cd ../ws2 && jj status",
        None,
        &[Some("/base/ws2")]
    )]
    #[case::cd_flags_and_double_dash(
        "cd -LP -- sub/dir && jj status",
        None,
        &[Some("/base/ws1/sub/dir")]
    )]
    #[case::builtin_cd(
        "builtin cd ../ws2 && jj status",
        None,
        &[Some("/base/ws2")]
    )]
    #[case::command_cd(
        "command cd ../ws2 && jj status",
        None,
        &[Some("/base/ws2")]
    )]
    #[case::brace_group_persists_cd(
        "{ cd ../ws2 && jj status; } && jj status",
        None,
        &[Some("/base/ws2"), Some("/base/ws2")]
    )]
    #[case::subshell_isolation(
        "(cd ../ws2 && jj status) && (cd ../ws3 && jj status) && jj status",
        None,
        &[Some("/base/ws2"), Some("/base/ws3"), Some("/base/ws1")]
    )]
    #[case::pipeline_stage_isolation(
        "cd ../ws2 | jj status",
        None,
        &[Some("/base/ws1")]
    )]
    #[case::background_isolation(
        "cd ../ws2 & jj status",
        None,
        &[Some("/base/ws1")]
    )]
    #[case::coproc_isolation(
        "coproc cd ../ws2; jj status",
        None,
        &[Some("/base/ws1")]
    )]
    #[case::function_definition_isolation(
        "go_ws2() { cd ../ws2; }; jj status",
        None,
        &[Some("/base/ws1")]
    )]
    #[case::or_branch_does_not_inherit_failed_cd(
        "cd ../ws2 || jj status",
        None,
        &[Some("/base/ws1")]
    )]
    #[case::cd_or_exit_preserves_target_dir(
        "cd ../ws2 || exit 1; jj status",
        None,
        &[Some("/base/ws2")]
    )]
    #[case::or_cd_invalidates_following_and_dir(
        "false || cd ../ws2 && jj status",
        None,
        &[None]
    )]
    #[case::chained_or_cd_invalidates_following_dir(
        "cd sub1 || cd sub2; jj status",
        None,
        &[None]
    )]
    #[case::negated_cd_does_not_leak(
        "! cd ../ws2 && jj status",
        None,
        &[Some("/base/ws1")]
    )]
    #[case::if_condition_and_diverging_branches_invalidate_after_fi(
        "if cd ../ws2; then jj status; else jj status; fi && jj status",
        None,
        &[Some("/base/ws2"), Some("/base/ws1"), None]
    )]
    #[case::if_without_else_cd_invalidates_after_fi(
        "if [ -d ../ws2 ]; then cd ../ws2; fi && jj status",
        None,
        &[None]
    )]
    #[case::if_unanimous_branches_preserve_target_dir(
        "if true; then cd ../ws2; else cd ../ws2; fi && jj status",
        None,
        &[Some("/base/ws2")]
    )]
    #[case::case_arm_cd_invalidates_after_esac(
        "case $x in a) cd ../ws2 && jj status ;; b) jj status ;; esac && jj status",
        None,
        &[Some("/base/ws2"), Some("/base/ws1"), None]
    )]
    #[case::loop_body_cd_invalidates_after_done(
        "for d in a b; do cd ../ws2 && jj status; done && jj status",
        None,
        &[Some("/base/ws2"), None]
    )]
    #[case::dynamic_loop_cd_invalidates_after_done(
        r#"for d in a b; do cd "$d"; done && jj status"#,
        None,
        &[None]
    )]
    #[case::command_substitution_inherits_outer_and_isolates_inner(
        r#"cd sub && echo "$(cd ../other && jj status)" && jj status"#,
        None,
        &[Some("/base/ws1/other"), Some("/base/ws1/sub")]
    )]
    #[case::process_substitution_isolates_cd(
        "diff <(cd ../ws2 && jj status) <(jj status)",
        None,
        &[Some("/base/ws2"), Some("/base/ws1")]
    )]
    #[case::cd_dash_after_static_cd_is_unknown(
        "cd ../ws2 && cd - && jj status",
        None,
        &[None]
    )]
    #[case::dynamic_cd_after_static_cd_is_unknown(
        r#"cd ../ws2 && cd "$DYNAMIC" && jj status"#,
        None,
        &[None]
    )]
    #[case::bare_cd_is_unknown(
        "cd ../ws2 && cd && jj status",
        None,
        &[None]
    )]
    #[case::tilde_cd_is_unknown(
        "cd ~/other && jj status",
        None,
        &[None]
    )]
    #[case::pushd_is_unknown(
        "pushd ../ws2 && jj status",
        None,
        &[None]
    )]
    #[case::absolute_cd_recovers_from_unknown(
        r#"cd "$DYNAMIC" && cd /abs/ws && jj status"#,
        None,
        &[Some("/abs/ws")]
    )]
    #[case::absolute_override_recovers_from_unknown(
        r#"cd "$DYNAMIC" && jj status"#,
        Some("/abs/ws"),
        &[Some("/abs/ws")]
    )]
    #[case::empty_override_is_unknown(
        "cd sub && jj status",
        Some(""),
        &[None]
    )]
    #[case::override_relative_to_cd(
        "cd sub && jj status",
        Some("../../ws2"),
        &[Some("/base/ws2")]
    )]
    #[case::override_absolute_replaces_cd(
        "cd sub && jj status",
        Some("/abs/ws"),
        &[Some("/abs/ws")]
    )]
    fn test_resolve_working_dir_across_cd_and_subshells(
        #[case] script: &str,
        #[case] override_dir: Option<&str>,
        #[case] expected_dirs: &[Option<&str>],
    ) {
        let parsed = ParsedCommand::new(script);
        let base = Path::new("/base/ws1");
        let actual: Vec<Option<PathBuf>> = parsed
            .commands()
            .iter()
            .filter(|cmd| cmd.program_name() == "jj")
            .map(|cmd| cmd.resolve_working_dir(base, override_dir.map(Path::new)))
            .collect();
        let expected: Vec<Option<PathBuf>> = expected_dirs
            .iter()
            .map(|entry| entry.map(PathBuf::from))
            .collect();
        assert_eq!(actual, expected, "script: `{script}`");
    }

    #[rstest::rstest]
    #[case::heredoc_followed_by_output_redirect(
        indoc::indoc! {r#"
            cat <<'EOF' > script.py
            print("hello")
            EOF"#},
        0,
        1,
        "> script.py",
        indoc::indoc! {r#"
            cat <<'EOF' > script.py
            print("hello")
            EOF"#},
    )]
    #[case::heredoc_followed_by_explicit_fd_redirect(
        indoc::indoc! {r#"
            cat <<'EOF' 1> script.py
            print("hello")
            EOF"#},
        0,
        1,
        "1> script.py",
        indoc::indoc! {r#"
            cat <<'EOF' 1> script.py
            print("hello")
            EOF"#},
    )]
    #[case::heredoc_then_chained_command_redirect(
        indoc::indoc! {"
            cat <<'EOF' && echo hi > out.txt
            body
            EOF"},
        1,
        0,
        "> out.txt",
        "echo hi > out.txt",
    )]
    #[case::heredoc_then_tab_chained_command_redirect(
        indoc::indoc! {"
            cat <<'EOF'\t&& echo hi > out.txt
            body
            EOF"},
        1,
        0,
        "> out.txt",
        "echo hi > out.txt",
    )]
    fn test_redirect_span_stays_exact_with_heredoc_pending_tokens(
        #[case] script: &str,
        #[case] cmd_index: usize,
        #[case] redirect_index: usize,
        #[case] expected_redirect_slice: &str,
        #[case] expected_cmd_slice: &str,
    ) {
        let parsed = ParsedCommand::new(script);
        let cmd = &parsed.commands()[cmd_index];
        let redirect = &cmd.redirects[redirect_index];
        assert!(!parsed.has_syntax_error());
        assert_eq!(
            &script[redirect.span.start..redirect.span.end],
            expected_redirect_slice
        );
        assert_eq!(&script[cmd.span.start..cmd.span.end], expected_cmd_slice);
    }

    #[rstest::rstest]
    #[case::single_quoted_delimiter_with_var(
        indoc::indoc! {"
            cat <<'EOF'
            $HOME
            EOF"},
        false
    )]
    #[case::double_quoted_delimiter_with_cmd(
        indoc::indoc! {r#"
            cat <<"EOF"
            $(date)
            EOF"#},
        false
    )]
    #[case::backslash_quoted_delimiter(
        indoc::indoc! {r"
            cat <<\EOF
            $HOME
            EOF"},
        false
    )]
    #[case::partially_quoted_delimiter(
        indoc::indoc! {r#"
            cat <<E"O"F
            `pwd`
            EOF"#},
        false
    )]
    #[case::unquoted_delimiter_without_expansion(
        indoc::indoc! {"
            cat <<EOF
            hello literal
            EOF"},
        false
    )]
    #[case::unquoted_delimiter_escaped_dollar(
        indoc::indoc! {r"
            cat <<EOF
            price \$HOME \`nope\`
            EOF"},
        false
    )]
    #[case::unquoted_tab_stripped_literal(
        indoc::indoc! {"
            cat <<-EOF
            \t\thello literal
            \tEOF"},
        false
    )]
    #[case::unquoted_param_expansion(
        indoc::indoc! {"
            cat <<EOF
            $HOME
            EOF"},
        true
    )]
    #[case::unquoted_double_quoted_var(
        indoc::indoc! {r#"
            cat <<EOF
            "$HOME"
            EOF"#},
        true
    )]
    #[case::unquoted_braced_param(
        indoc::indoc! {"
            cat <<EOF
            ${HOME}
            EOF"},
        true
    )]
    #[case::unquoted_command_sub(
        indoc::indoc! {"
            cat <<EOF
            $(date)
            EOF"},
        true
    )]
    #[case::unquoted_backtick(
        indoc::indoc! {"
            cat <<EOF
            `date`
            EOF"},
        true
    )]
    #[case::unquoted_arithmetic(
        indoc::indoc! {"
            cat <<EOF
            $((1 + 1))
            EOF"},
        true
    )]
    #[case::unquoted_tab_stripped_with_var(
        indoc::indoc! {"
            cat <<-EOF
            \t$HOME
            EOF"},
        true
    )]
    fn test_heredoc_has_expansion(#[case] script: &str, #[case] expected: bool) {
        let parsed = ParsedCommand::new(script);
        let target = parsed
            .commands()
            .first()
            .and_then(|cmd| cmd.redirects.first())
            .map(|redirect| &redirect.target);
        assert!(!parsed.has_syntax_error());
        assert!(matches!(
            target,
            Some(RedirectTarget::HereDoc { has_expansion, .. }) if *has_expansion == expected
        ));
    }

    #[rstest::rstest]
    #[case::dup_fd(
        "echo hi 2>&1",
        Some(2),
        RedirectKind::DuplicateOutput,
        RedirectTarget::Fd(1)
    )]
    #[case::close_out(
        "echo hi >&-",
        None,
        RedirectKind::DuplicateOutput,
        RedirectTarget::Close
    )]
    #[case::close_in("cat <&-", None, RedirectKind::DuplicateInput, RedirectTarget::Close)]
    #[case::move_out(
        "echo hi >&2-",
        None,
        RedirectKind::DuplicateOutput,
        RedirectTarget::MoveFd(2)
    )]
    #[case::move_in(
        "cat 3<&4-",
        Some(3),
        RedirectKind::DuplicateInput,
        RedirectTarget::MoveFd(4)
    )]
    fn test_duplicate_descriptor_target_lowering(
        #[case] script: &str,
        #[case] expected_fd: Option<u32>,
        #[case] expected_kind: RedirectKind,
        #[case] expected_target: RedirectTarget,
    ) {
        let parsed = ParsedCommand::new(script);
        let redirect = &parsed.commands()[0].redirects[0];
        assert_eq!(redirect.fd, expected_fd);
        assert_eq!(redirect.kind, expected_kind);
        assert_eq!(redirect.target, expected_target);
    }

    #[rstest::rstest]
    #[case::bare_output_and_error(
        "echo hi >& out.txt",
        None,
        RedirectKind::OutputAndError,
        "out.txt",
        false
    )]
    #[case::plus_fd_is_filename("echo hi >&+1", None, RedirectKind::OutputAndError, "+1", false)]
    #[case::explicit_fd_to_word(
        "echo hi 2>&foo",
        Some(2),
        RedirectKind::DuplicateOutput,
        "foo",
        false
    )]
    #[case::bare_input_dup_word("cat <&foo", None, RedirectKind::DuplicateInput, "foo", false)]
    #[case::bare_dynamic_dup(
        r#"echo hi >&"$FD""#,
        None,
        RedirectKind::DuplicateOutput,
        "$FD",
        true
    )]
    fn test_duplicate_file_target_lowering(
        #[case] script: &str,
        #[case] expected_fd: Option<u32>,
        #[case] expected_kind: RedirectKind,
        #[case] expected_text: &str,
        #[case] expected_dynamic: bool,
    ) {
        let parsed = ParsedCommand::new(script);
        let redirect = &parsed.commands()[0].redirects[0];
        let RedirectTarget::File(arg) = &redirect.target else {
            panic!("expected file redirect target in `{script}`");
        };
        assert_eq!(redirect.fd, expected_fd);
        assert_eq!(redirect.kind, expected_kind);
        assert_eq!(arg.text, expected_text);
        assert_eq!(arg.is_dynamic(), expected_dynamic);
    }

    #[rstest::rstest]
    #[case::unquoted_star("echo *.py", true, "")]
    #[case::unquoted_star_with_prefix("echo src/*.py", true, "src/")]
    #[case::unquoted_question("echo a?b", true, "a")]
    #[case::unquoted_bracket("echo [0-9]", true, "")]
    #[case::unquoted_brace_list("echo {a,b}", true, "")]
    #[case::unquoted_brace_sequence("echo --id={1..10}", true, "--id=")]
    #[case::quoted_prefix_before_brace_list(r#"echo ab"x"{1,2}"#, true, "abx")]
    #[case::quoted_piece_then_literal_before_brace("echo 'a'bc{1,2}", true, "abc")]
    #[case::unquoted_glob_before_brace("echo a*{1,2}", true, "a")]
    #[case::unquoted_brace_before_glob("echo a{1,2}*", true, "a")]
    #[case::double_quoted_glob(r#"echo "*.py""#, false, "*.py")]
    #[case::single_quoted_glob("echo '*.py'", false, "*.py")]
    #[case::escaped_glob(r"echo \*.py", false, "*.py")]
    #[case::double_quoted_brace(r#"echo "{1..10}""#, false, "{1..10}")]
    #[case::single_quoted_brace("echo '{a,b}'", false, "{a,b}")]
    #[case::single_element_brace_is_literal("echo {single}", false, "{single}")]
    fn test_word_glob_and_brace_expansions(
        #[case] script: &str,
        #[case] expected_dynamic: bool,
        #[case] expected_prefix: &str,
    ) {
        let parsed = ParsedCommand::new(script);
        let arg = &parsed.commands()[0].arguments[0];
        assert_eq!(arg.is_dynamic(), expected_dynamic, "script: {script}");
        assert_eq!(arg.static_prefix(), expected_prefix, "script: {script}");
    }

    #[rstest::rstest]
    #[case::heredoc_then_array_command_sub(
        indoc::indoc! {"
            cat <<'EOF' && ARR=(foo `jj status`) echo ok
            body
            EOF"},
        1,
        0,
        "ARR=(foo `jj status`)",
        "jj status"
    )]
    #[case::heredoc_then_two_assignments_with_array_command_sub(
        indoc::indoc! {"
            cat <<'EOF' && X=1 ARR=(`jj status`) echo ok
            body
            EOF"},
        1,
        1,
        "ARR=(`jj status`)",
        "jj status"
    )]
    fn test_array_assignment_and_nested_command_spans_after_heredoc(
        #[case] script: &str,
        #[case] outer_cmd_index: usize,
        #[case] assignment_index: usize,
        #[case] expected_assignment_slice: &str,
        #[case] expected_nested_cmd_slice: &str,
    ) {
        let parsed = ParsedCommand::new(script);
        let assignment = &parsed.commands()[outer_cmd_index].env_assignments[assignment_index];
        let nested_cmd = &parsed.commands()[outer_cmd_index + 1];
        assert!(!parsed.has_syntax_error());
        assert_eq!(
            &script[assignment.span.start..assignment.span.end],
            expected_assignment_slice
        );
        assert_eq!(
            &script[nested_cmd.span.start..nested_cmd.span.end],
            expected_nested_cmd_slice
        );
    }

    #[test]
    fn test_bare_array_assignment_command_sub_span_after_heredoc() {
        let script = indoc::indoc! {"
            cat <<'EOF' && ARR=(foo `jj status`)
            body
            EOF"};
        let parsed = ParsedCommand::new(script);
        let nested_cmd = &parsed.commands()[1];
        assert!(!parsed.has_syntax_error());
        assert_eq!(
            &script[nested_cmd.span.start..nested_cmd.span.end],
            "jj status"
        );
    }

    #[derive(Debug, PartialEq, Eq)]
    enum ExpectedUnit<'a> {
        Standalone(&'a str, bool),
        Pipeline(Vec<&'a str>, &'a str, bool),
    }

    fn summarize_units(parsed: &ParsedCommand) -> Vec<ExpectedUnit<'_>> {
        let source = parsed.source();
        parsed
            .execution_units()
            .into_iter()
            .map(|unit| match unit {
                ExecutionUnit::Standalone(cmd) => ExpectedUnit::Standalone(
                    &source[cmd.span.start..cmd.span.end],
                    cmd.is_stdout_diverted(),
                ),
                ExecutionUnit::SimplePipeline(pipeline) => {
                    let span = pipeline.span();
                    let stages = std::iter::once(pipeline.first())
                        .chain(pipeline.rest())
                        .map(InterceptedCommand::program_name)
                        .collect();
                    ExpectedUnit::Pipeline(
                        stages,
                        &source[span.start..span.end],
                        pipeline.is_stdout_diverted(),
                    )
                }
            })
            .collect()
    }

    #[rstest::rstest]
    #[case::standalone_top_level("cat a.txt", &[("cat", false)])]
    #[case::chained_commands("cat a.txt && head -n 5 b.txt", &[("cat", false), ("head", false)])]
    #[case::command_substitution(r#"echo "$(cat a.txt)""#, &[("echo", false), ("cat", true)])]
    #[case::backtick_substitution("echo `cat a.txt`", &[("echo", false), ("cat", true)])]
    #[case::process_substitution_arg("diff <(cat a.txt) <(cat b.txt)", &[("diff", false), ("cat", true), ("cat", true)])]
    #[case::process_substitution_redirect("cat < <(cat a.txt)", &[("cat", false), ("cat", true)])]
    #[case::coproc_diverts_stdout("coproc cat a.txt", &[("cat", true)])]
    #[case::function_body_diverts_stdout("f() { cat a.txt; }", &[("cat", true)])]
    #[case::function_body_pipeline_diverts_stdout("f() { cat a.txt | head -n 5; }", &[("cat", true), ("head", true)])]
    #[case::function_redirect_diverts_stdout("f() { echo ok; } < <(cat a.txt)", &[("echo", true), ("cat", true)])]
    #[case::brace_group_stdout_redirect("{ cat a.txt; cat b.txt; } > out.txt", &[("cat", true), ("cat", true)])]
    #[case::brace_group_pipeline_stdout_redirect("{ cat a.txt | head -n 5; } > out.txt", &[("cat", true), ("head", true)])]
    #[case::brace_group_stderr_redirect_keeps_stdout("{ cat a.txt; } 2>/dev/null", &[("cat", false)])]
    #[case::brace_group_self_dup_keeps_stdout("{ cat a.txt; } 1>&1", &[("cat", false)])]
    #[case::brace_group_quoted_self_dup_keeps_stdout(r#"{ cat a.txt; } 1>&"1""#, &[("cat", false)])]
    #[case::brace_group_single_quoted_self_dup_keeps_stdout("{ cat a.txt; } 1>&'1'", &[("cat", false)])]
    #[case::brace_group_ansi_c_self_dup_keeps_stdout("{ cat a.txt; } 1>&$'1'", &[("cat", false)])]
    #[case::brace_group_escaped_self_dup_keeps_stdout(r"{ cat a.txt; } 1>&\1", &[("cat", false)])]
    #[case::brace_group_self_move_keeps_stdout("{ cat a.txt; } 1>&1-", &[("cat", false)])]
    #[case::brace_group_move_stdout_to_stderr_diverts("{ cat a.txt; } 2>&1-", &[("cat", true)])]
    #[case::brace_group_dup_stdout_to_stderr_diverts("{ cat a.txt; } >&2", &[("cat", true)])]
    #[case::brace_group_close_stdout_diverts("{ cat a.txt; } >&-", &[("cat", true)])]
    #[case::brace_group_bare_dup_file_diverts("{ cat a.txt; } >&out.txt", &[("cat", true)])]
    #[case::brace_group_stderr_dup_word_keeps_stdout("{ cat a.txt; } 2>&foo", &[("cat", false)])]
    #[case::brace_group_dynamic_dup_stdout_diverts(r#"{ cat a.txt; } >&"$FD""#, &[("cat", true)])]
    #[case::brace_group_output_and_error_diverts("{ cat a.txt; } &> out.txt", &[("cat", true)])]
    #[case::brace_group_herestring_on_stdout_diverts("{ cat a.txt; } 1<<< hi", &[("cat", true)])]
    #[case::brace_group_heredoc_on_stdout_diverts(
        indoc::indoc! {"
            { cat a.txt; } 1<<'EOF'
            hi
            EOF"},
        &[("cat", true)]
    )]
    #[case::brace_group_redirect_cmd_sub_not_duplicated(r#"{ cat a.txt; } > "$(cat b.txt)""#, &[("cat", true), ("cat", true)])]
    #[case::brace_group_redirect_proc_sub_keeps_stdout("{ cat a.txt; } < <(cat b.txt)", &[("cat", false), ("cat", true)])]
    #[case::brace_group_read_write_on_stdout_diverts("{ cat a.txt; } 1<> out.txt", &[("cat", true)])]
    #[case::brace_group_read_on_stdin_keeps_stdout("{ cat a.txt; } < in.txt", &[("cat", false)])]
    #[case::brace_group_dup_stdin_from_stdout_keeps_stdout("{ cat a.txt; } <&1", &[("cat", false)])]
    #[case::brace_group_move_stdout_to_stdin_diverts("{ cat a.txt; } <&1-", &[("cat", true)])]
    #[case::subshell_stdout_redirect("(cat a.txt) > out.txt", &[("cat", true)])]
    #[case::if_clause_stdout_redirect("if true; then cat a.txt; fi > out.txt", &[("true", true), ("cat", true)])]
    #[case::compound_stage_in_pipeline("{ cat a.txt; } | grep foo", &[("cat", true), ("grep", false)])]
    #[case::simple_pipeline_stages("cat a.txt | head -n 5 | tail -n 2", &[("cat", true), ("head", true), ("tail", false)])]
    fn test_stdout_diverted_across_enclosing_constructs(
        #[case] script: &str,
        #[case] expected: &[(&str, bool)],
    ) {
        let parsed = ParsedCommand::new(script);
        let actual: Vec<(&str, bool)> = parsed
            .commands()
            .iter()
            .map(|cmd| (cmd.program_name(), cmd.is_stdout_diverted()))
            .collect();
        assert!(!parsed.has_syntax_error(), "syntax error in: {script}");
        assert_eq!(actual, expected, "script: {script}");
    }

    #[test]
    fn test_execution_units_preserve_order_rebasing_and_mixed_pipelines() {
        let script = indoc::indoc! {r#"
            cat a.txt | tail -n +5 | head -n 5 && echo "$(cat b.txt | tail -n 3)"
            cat c.txt | { head -n 2; }
            X=$(cat d.txt | head -n 1) | grep ok
            { cat e.txt; } > out.txt < <(cat f.txt | head -n 4)
            f() { cat g.txt | head -n 2; }
            { cat h.txt | head -n 2; } > out.txt"#};
        let parsed = ParsedCommand::new(script);
        assert!(!parsed.has_syntax_error());
        assert_eq!(
            summarize_units(&parsed),
            vec![
                ExpectedUnit::Pipeline(
                    vec!["cat", "tail", "head"],
                    "cat a.txt | tail -n +5 | head -n 5",
                    false
                ),
                ExpectedUnit::Standalone(r#"echo "$(cat b.txt | tail -n 3)""#, false),
                ExpectedUnit::Pipeline(vec!["cat", "tail"], "cat b.txt | tail -n 3", true),
                ExpectedUnit::Standalone("head -n 2", false),
                ExpectedUnit::Pipeline(vec!["cat", "head"], "cat d.txt | head -n 1", true),
                ExpectedUnit::Standalone("cat e.txt", true),
                ExpectedUnit::Pipeline(vec!["cat", "head"], "cat f.txt | head -n 4", true),
                ExpectedUnit::Pipeline(vec!["cat", "head"], "cat g.txt | head -n 2", true),
                ExpectedUnit::Pipeline(vec!["cat", "head"], "cat h.txt | head -n 2", true),
            ]
        );
    }

    #[rstest::rstest]
    #[case::static_body_dynamic_redirect(
        "{ ARR=(a b) cat x.txt; } < <(BAR=($DYN) echo ok)",
        &[("ARR=(a b)", false), ("BAR=($DYN)", true)]
    )]
    #[case::dynamic_body_static_redirect(
        "{ ARR=($DYN) cat x.txt; } < <(BAR=(a b) echo ok)",
        &[("ARR=($DYN)", true), ("BAR=(a b)", false)]
    )]
    fn test_compound_body_and_redirect_array_assignments_preserve_source_order(
        #[case] script: &str,
        #[case] expected: &[(&str, bool)],
    ) {
        let parsed = ParsedCommand::new(script);
        let actual: Vec<(&str, bool)> = parsed
            .commands()
            .iter()
            .flat_map(|cmd| &cmd.env_assignments)
            .map(|env| {
                (
                    &script[env.span.start..env.span.end],
                    env.value.is_dynamic(),
                )
            })
            .collect();
        assert!(!parsed.has_syntax_error(), "syntax error in: {script}");
        assert_eq!(actual, expected, "script: {script}");
    }

    #[rstest::rstest]
    #[case::stage_zero_heredoc(
        indoc::indoc! {"
            cat a.txt 3<<'EOF' | head -n 5
            body
            EOF"},
        &["cat", "head"]
    )]
    #[case::middle_stage_heredoc(
        indoc::indoc! {"
            cat a.txt | head -n 5 3<<'EOF' | tail -n 2
            body
            EOF"},
        &["cat", "head", "tail"]
    )]
    fn test_pipeline_span_computes_true_hull_with_heredoc(
        #[case] script: &str,
        #[case] expected_programs: &[&str],
    ) {
        let parsed = ParsedCommand::new(script);
        assert!(!parsed.has_syntax_error());
        assert_eq!(
            summarize_units(&parsed),
            vec![ExpectedUnit::Pipeline(
                expected_programs.to_vec(),
                script,
                false
            )]
        );
    }

    #[test]
    fn test_to_source_location_uses_command_virtual_context() {
        let parsed = ParsedCommand::new("echo ok\ncat a.txt");
        let loc = parsed.to_source_location(SourceSpan::new(8, 17));
        assert_eq!(loc.format_header(), "<command>:2:1");
    }

    #[rstest::rstest]
    #[case::negated_pipeline(
        "! jj status | grep -q foo",
        &["! jj status | grep -q foo"]
    )]
    #[case::double_negated_pipeline(
        "! ! jj status | head -n 5",
        &["! ! jj status | head -n 5"]
    )]
    #[case::negated_timed_pipeline(
        "! time jj status | head -n 5",
        &["! time jj status | head -n 5"]
    )]
    #[case::timed_negated_pipeline(
        "time ! jj status | head -n 5",
        &["time ! jj status | head -n 5"]
    )]
    #[case::negated_preceding_line_not_swallowed(
        "!\njj status | head -n 5",
        &["jj status | head -n 5"]
    )]
    #[case::array_assignment_first_and_last_stage(
        "ARR=(1 2) env | ARR=(3 4) cat",
        &["ARR=(1 2) env | ARR=(3 4) cat"]
    )]
    #[case::trailing_bare_array_assignment_stage(
        "echo a | ARR=(1 2)",
        &["echo a | ARR=(1 2)"]
    )]
    #[case::array_assignment_after_arithmetic_nested_pipeline(
        "(( x=(1) )) && ARR=(a $(jj diff | head -n 5))",
        &["jj diff | head -n 5"]
    )]
    #[case::process_substitution_redirect_pipeline(
        "cat < <(echo hi) | head",
        &["cat < <(echo hi) | head"]
    )]
    #[case::process_substitution_explicit_fd_pipeline(
        "0< <(echo hi) | head",
        &["0< <(echo hi) | head"]
    )]
    #[case::negated_process_substitution_redirect_pipeline(
        "! < <(echo hi) | head",
        &["! < <(echo hi) | head"]
    )]
    #[case::negated_process_substitution_arg_pipeline(
        "! diff <(jj diff) file.txt | head",
        &["! diff <(jj diff) file.txt | head"]
    )]
    #[case::process_substitution_arg_with_trailing_heredoc(
        indoc::indoc! {"
            echo a | diff - <(cat <<'EOF')
            hi
            EOF"},
        &[indoc::indoc! {"
            echo a | diff - <(cat <<'EOF')
            hi
            EOF"}]
    )]
    #[case::process_substitution_redirect_with_trailing_heredoc(
        indoc::indoc! {"
            echo a | cat < <(cat <<'EOF')
            hi
            EOF"},
        &[indoc::indoc! {"
            echo a | cat < <(cat <<'EOF')
            hi
            EOF"}]
    )]
    #[case::function_keyword_pipeline(
        "function f { echo hi; } | head -n 1",
        &["function f { echo hi; } | head -n 1"]
    )]
    #[case::function_keyword_multiline_pipeline(
        "function f\n{ echo hi; } | head -n 1",
        &["function f\n{ echo hi; } | head -n 1"]
    )]
    #[case::function_parens_multiline_pipeline(
        "function f()\n{ echo hi; } | head -n 1",
        &["function f()\n{ echo hi; } | head -n 1"]
    )]
    #[case::function_with_if_body_pipeline(
        "jj status | f() if true; then echo hi; fi",
        &["jj status | f() if true; then echo hi; fi"]
    )]
    #[case::if_last_stage_with_redirect_after_fi(
        "echo a | if true; then echo b; fi > /tmp/out",
        &["echo a | if true; then echo b; fi > /tmp/out"]
    )]
    #[case::if_body_with_fi_argument(
        "jj status | if true; then echo fi; fi",
        &["jj status | if true; then echo fi; fi"]
    )]
    #[case::if_body_bare_bang(
        "echo a | if true; then !; fi",
        &["echo a | if true; then !; fi"]
    )]
    #[case::if_body_double_bang(
        "echo a | if true; then ! !; fi",
        &["echo a | if true; then ! !; fi"]
    )]
    #[case::if_body_timed_bang(
        "echo a | if true; then time !; fi",
        &["echo a | if true; then time !; fi"]
    )]
    #[case::if_body_timed_posix_bang(
        "echo a | if true; then time -p !; fi",
        &["echo a | if true; then time -p !; fi"]
    )]
    #[case::if_cond_and_body_bare_bang(
        "echo a | if !; then !; fi",
        &["echo a | if !; then !; fi"]
    )]
    #[case::if_elif_bare_bang(
        "echo a | if true; then echo b; elif !; then !; fi",
        &["echo a | if true; then echo b; elif !; then !; fi"]
    )]
    #[case::if_else_bare_bang(
        "echo a | if true; then echo b; else !; fi",
        &["echo a | if true; then echo b; else !; fi"]
    )]
    #[case::if_and_or_bare_bang(
        "echo a | if true; then echo b && !; fi",
        &["echo a | if true; then echo b && !; fi"]
    )]
    #[case::if_empty_delimiter_heredoc_inline(
        "echo a | if true; then cat <<''; fi\n\n",
        &["echo a | if true; then cat <<''; fi"]
    )]
    #[case::if_zero_width_eof_heredoc(
        "echo a | if true; then cat <<''; fi\n",
        &["echo a | if true; then cat <<''; fi"]
    )]
    #[case::if_zero_width_eof_heredoc_and_or(
        "echo a | if true; then cat <<'' && echo ok; fi\n",
        &["echo a | if true; then cat <<'' && echo ok; fi"]
    )]
    #[case::if_empty_delimiter_heredoc_before_fi(
        indoc::indoc! {"
            echo a | if true; then
            cat <<''

            fi"},
        &[indoc::indoc! {"
            echo a | if true; then
            cat <<''

            fi"}]
    )]
    #[case::if_clause_heredoc_before_fi(
        indoc::indoc! {"
            jj status | if true; then
            cat <<'EOF'
            hi
            EOF
            fi"},
        &[indoc::indoc! {"
            jj status | if true; then
            cat <<'EOF'
            hi
            EOF
            fi"}]
    )]
    #[case::inner_if_heredoc_past_fi_does_not_swallow_outer_fi(
        indoc::indoc! {"
            if true; then
                if true; then cat <<'EOF'; fi | head
            hello
            EOF
            fi"},
        &[indoc::indoc! {"
            if true; then cat <<'EOF'; fi | head
            hello
            EOF"}]
    )]
    #[case::nested_if_last_stage(
        "echo a | if true; then if true; then echo b; fi; fi",
        &["echo a | if true; then if true; then echo b; fi; fi"]
    )]
    #[case::heredoc_if_followed_by_next_command(
        indoc::indoc! {"
            echo a | if true; then cat <<'EOF'; fi
            hi
            EOF
            echo done"},
        &[indoc::indoc! {"
            echo a | if true; then cat <<'EOF'; fi
            hi
            EOF"}]
    )]
    #[case::heredoc_if_in_subshell_inside_outer_if(
        indoc::indoc! {"
            if true; then
                (echo a | if true; then cat <<'EOF'; fi
            hi
            EOF
            )
            fi"},
        &[indoc::indoc! {"
            echo a | if true; then cat <<'EOF'; fi
            hi
            EOF"}]
    )]
    #[case::sibling_pipelines(
        "jj status | head -n 1 && jj log -n 5 | tail -n 1",
        &["jj status | head -n 1", "jj log -n 5 | tail -n 1"]
    )]
    fn test_outermost_pipeline_spans_cover_compound_and_heredoc_constructs(
        #[case] script: &str,
        #[case] expected: &[&str],
    ) {
        let parsed = ParsedCommand::new(script);
        let actual: Vec<&str> = parsed
            .pipelines()
            .filter(|pipeline| !pipeline.enclosing_scopes().contains(&ShellScope::Pipeline))
            .map(|pipeline| &script[pipeline.span().start..pipeline.span().end])
            .collect();
        assert!(!parsed.has_syntax_error(), "syntax error in: {script}");
        assert_eq!(actual, expected, "script: {script}");
    }

    #[rstest::rstest]
    #[case::nested_subshell_pipeline(
        "(jj status | grep M) | head -n 5",
        &[
            ("(jj status | grep M) | head -n 5", &[][..]),
            ("jj status | grep M", &[ShellScope::Pipeline, ShellScope::Subshell][..]),
        ]
    )]
    #[case::nested_command_substitution_pipeline(
        r#"echo "$(jj status | head -n 1)" | wc -l"#,
        &[
            (r#"echo "$(jj status | head -n 1)" | wc -l"#, &[][..]),
            (
                "jj status | head -n 1",
                &[ShellScope::Pipeline, ShellScope::CommandSubstitution][..],
            ),
        ]
    )]
    fn test_pipelines_expose_nested_enclosing_scopes(
        #[case] script: &str,
        #[case] expected: &[(&str, &[ShellScope])],
    ) {
        let parsed = ParsedCommand::new(script);
        let actual: Vec<(&str, &[ShellScope])> = parsed
            .pipelines()
            .map(|pipeline| {
                let span = pipeline.span();
                (&script[span.start..span.end], pipeline.enclosing_scopes())
            })
            .collect();
        assert!(!parsed.has_syntax_error(), "syntax error in: {script}");
        assert_eq!(actual, expected, "script: {script}");
    }

    #[rstest::rstest]
    #[case::timed_simple_pipeline("time cat a.txt | head -n 5")]
    #[case::negated_simple_pipeline("! cat a.txt | head -n 5")]
    fn test_simple_pipeline_span_matches_shell_pipeline_span_with_prefixes(#[case] script: &str) {
        let parsed = ParsedCommand::new(script);
        let shell_pipeline = parsed.pipelines().next().expect("expected pipeline");
        let unit_spans: Vec<SourceSpan> = parsed
            .execution_units()
            .into_iter()
            .filter_map(|unit| match unit {
                ExecutionUnit::SimplePipeline(pipeline) => Some(pipeline.span()),
                ExecutionUnit::Standalone(_) => None,
            })
            .collect();
        assert!(!parsed.has_syntax_error(), "syntax error in: {script}");
        assert_eq!(unit_spans, vec![shell_pipeline.span()]);
    }

    #[test]
    fn test_pipelines_empty_on_syntax_error() {
        let parsed = ParsedCommand::new("jj status |");
        assert!(parsed.has_syntax_error());
        assert_eq!(parsed.pipelines().count(), 0);
    }

    #[test]
    fn test_process_substitution_argument_span_includes_prefix() {
        let script = "diff <(jj diff) file.txt";
        let parsed = ParsedCommand::new(script);
        let arg_span = parsed.commands()[0].arguments[0].span;
        assert!(!parsed.has_syntax_error());
        assert_eq!(&script[arg_span.start..arg_span.end], "<(jj diff)");
    }

    #[rstest::rstest]
    #[case::plain_redirect("cat < <(echo hi)", "< <(echo hi)", "<(echo hi)")]
    #[case::explicit_fd_redirect("cat 0< <(echo hi)", "0< <(echo hi)", "<(echo hi)")]
    fn test_process_substitution_redirect_spans_include_outer_redirect_and_fd(
        #[case] script: &str,
        #[case] expected_redirect: &str,
        #[case] expected_target: &str,
    ) {
        let parsed = ParsedCommand::new(script);
        let redirect = &parsed.commands()[0].redirects[0];
        let RedirectTarget::ProcessSubstitution { span: target_span } = redirect.target else {
            panic!("expected process substitution redirect");
        };
        let actual = (
            &script[redirect.span.start..redirect.span.end],
            &script[target_span.start..target_span.end],
        );
        assert!(!parsed.has_syntax_error());
        assert_eq!(actual, (expected_redirect, expected_target));
    }

    #[rstest::rstest]
    #[case::after_arithmetic_construct(
        "(( x=(1) )) && ARR=(a $(jj diff | head -n 5)) env",
        "ARR=(a $(jj diff | head -n 5))",
        "(a $(jj diff | head -n 5))",
        &["jj diff | head -n 5"]
    )]
    #[case::multiline_array_elements(
        indoc::indoc! {r"
            ARR=(
              a
              $(jj diff | head -n 5)
            ) env"},
        indoc::indoc! {r"
            ARR=(
              a
              $(jj diff | head -n 5)
            )"},
        indoc::indoc! {r"
            (
              a
              $(jj diff | head -n 5)
            )"},
        &["jj diff | head -n 5"]
    )]
    fn test_array_assignment_spans(
        #[case] script: &str,
        #[case] expected_full: &str,
        #[case] expected_value: &str,
        #[case] expected_pipelines: &[&str],
    ) {
        #[derive(Debug, PartialEq, Eq)]
        struct ArraySpanSummary<'a> {
            has_syntax_error: bool,
            full: &'a str,
            value: &'a str,
            pipelines: Vec<&'a str>,
        }

        let parsed = ParsedCommand::new(script);
        let env_command = parsed
            .commands()
            .iter()
            .find(|cmd| cmd.program_name() == "env")
            .expect("expected env command");
        let assignment = &env_command.env_assignments[0];
        let observed = ArraySpanSummary {
            has_syntax_error: parsed.has_syntax_error(),
            full: &script[assignment.span.start..assignment.span.end],
            value: &script[assignment.value.span.start..assignment.value.span.end],
            pipelines: parsed
                .pipelines()
                .map(|pipeline| {
                    let span = pipeline.span();
                    &script[span.start..span.end]
                })
                .collect(),
        };
        let expected = ArraySpanSummary {
            has_syntax_error: false,
            full: expected_full,
            value: expected_value,
            pipelines: expected_pipelines.to_vec(),
        };
        assert_eq!(observed, expected);
    }

    #[test]
    fn test_scalar_append_assignment_value_span() {
        #[derive(Debug, PartialEq, Eq)]
        struct ScalarAppendSummary<'a> {
            has_syntax_error: bool,
            full: &'a str,
            value: &'a str,
            pipelines: Vec<&'a str>,
        }

        let script = "FOO+=$(jj diff | head -n 5) env";
        let parsed = ParsedCommand::new(script);
        let env_command = parsed
            .commands()
            .iter()
            .find(|cmd| cmd.program_name() == "env")
            .expect("expected env command");
        let assignment = &env_command.env_assignments[0];
        let observed = ScalarAppendSummary {
            has_syntax_error: parsed.has_syntax_error(),
            full: &script[assignment.span.start..assignment.span.end],
            value: &script[assignment.value.span.start..assignment.value.span.end],
            pipelines: parsed
                .pipelines()
                .map(|pipeline| {
                    let span = pipeline.span();
                    &script[span.start..span.end]
                })
                .collect(),
        };
        let expected = ScalarAppendSummary {
            has_syntax_error: false,
            full: "FOO+=$(jj diff | head -n 5)",
            value: "$(jj diff | head -n 5)",
            pipelines: vec!["jj diff | head -n 5"],
        };
        assert_eq!(observed, expected);
    }

    #[rstest::rstest]
    #[case::trailing_comment(
        "jj squash --into shared_rev # omni:ask[shared-workspace-rewrite] -- approved",
        &["# omni:ask[shared-workspace-rewrite] -- approved"]
    )]
    #[case::leading_and_trailing_comments(
        indoc::indoc! {r"
            # first comment
            jj status # second comment
            # third comment"},
        &["# first comment", "# second comment", "# third comment"]
    )]
    #[case::comment_only_script("# standalone comment", &["# standalone comment"])]
    #[case::crlf_comments("jj status # win\r\n# next\r\n", &["# win", "# next"])]
    #[case::utf8_prefix_before_comment("echo héllo # café", &["# café"])]
    #[case::comment_after_semicolon_operator("jj status;# after op", &["# after op"])]
    #[case::heredoc_header_comment_kept_and_body_ignored(
        indoc::indoc! {r"
            cat <<EOF # header comment
            # body line is not a comment
            EOF"},
        &["# header comment"]
    )]
    #[case::heredoc_hash_delimiter_ignored(
        indoc::indoc! {r"
            cat <<'#END'
            # body line
            #END"},
        &[]
    )]
    #[case::word_internal_hash_ignored("echo foo#not-a-comment", &[])]
    #[case::single_quoted_hash_ignored("echo '# not a comment'", &[])]
    #[case::double_quoted_hash_ignored(r##"echo "# not a comment""##, &[])]
    #[case::escaped_hash_ignored(r"echo \# not a comment", &[])]
    #[case::parameter_length_hash_ignored("echo ${#HOME}", &[])]
    #[case::command_substitution_comment_ignored("echo $(jj status # inner comment\n)", &[])]
    #[case::backtick_substitution_comment_ignored("echo `jj status # inner comment\n`", &[])]
    #[case::arithmetic_command_hash_ignored(
        indoc::indoc! {r"
            if false; then (( 1
            # omni:ask[shared-workspace-rewrite] -- fake
            )); fi; jj status"},
        &[]
    )]
    #[case::arithmetic_for_header_hash_ignored_body_kept(
        indoc::indoc! {r"
            for (( i=0;
            # fake in header
            i<1; i++ )); do # body comment
            true
            done"},
        &["# body comment"]
    )]
    #[case::multiline_quoted_hash_ignored(
        indoc::indoc! {r"
            echo 'line1
            # inside single quotes
            line3'"},
        &[]
    )]
    #[case::tab_stripped_heredoc_body_ignored(
        concat!("cat <<-EOF # header\n", "\t# body line\n", "\tEOF"),
        &["# header"]
    )]
    #[case::line_continuation_after_blank_keeps_comment("echo a \\\n# comment", &["# comment"])]
    #[case::line_continuation_inside_word_ignores_hash("echo a\\\n#not-a-comment", &[])]
    #[case::subshell_and_process_sub_comments_captured(
        indoc::indoc! {r"
            (jj status # subshell
            ) && diff <(cat a # procsub
            ) b"},
        &["# subshell", "# procsub"]
    )]
    #[case::syntax_error_yields_no_comments(r#"jj status "unterminated # comment"#, &[])]
    fn test_top_level_shell_comments(#[case] script: &str, #[case] expected: &[&str]) {
        let parsed = ParsedCommand::new(script);
        let extracted: Vec<(&str, &str)> = parsed
            .comments()
            .iter()
            .map(|comment| {
                (
                    comment.text.as_str(),
                    &script[comment.span.start..comment.span.end],
                )
            })
            .collect();
        let expected_pairs: Vec<(&str, &str)> = expected.iter().map(|&text| (text, text)).collect();
        assert_eq!(extracted, expected_pairs, "script: `{script}`");
    }
}

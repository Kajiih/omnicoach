//! Shell tokenization and AST lowering backed by `brush-parser`, compiled on every target except
//! browser `wasm32-unknown-unknown`.

use std::cell::Cell;
use std::path::Path;

use brush_parser::ast::{
    AndOr, AndOrList, Assignment, AssignmentName, AssignmentValue, CaseClauseCommand, Command,
    CommandPrefixOrSuffixItem, CompoundCommand, CompoundList, CompoundListItem, ForClauseCommand,
    FunctionBody, FunctionDefinition, IfClauseCommand, IoFileRedirectKind, IoFileRedirectTarget,
    IoHereDocument, IoRedirect, Pipeline, Program, RedirectList, SeparatorOperator, SimpleCommand,
    SourceLocation as _, SubshellCommand, WhileOrUntilClauseCommand, Word,
};
use brush_parser::word::{BraceExpressionOrText, WordPiece, WordPieceWithSource};
use brush_parser::{ParserOptions, Token, TokenizerOptions};

use super::super::model::{
    CommandArg, CommandPipeline, CommandRedirect, EnvAssignment, InterceptedCommand,
    PipelineMembership, RedirectKind, RedirectTarget, STDOUT_FD, ShellScope, WorkingDirState,
};
use super::super::wrappers::{CdEffect, classify_cd_effect};
use super::span_projection::{CharToByteMap, trim_trailing_newline};
use crate::diagnostic::SourceSpan;

/// Result of tokenizing and lowering a shell script.
pub(super) struct LoweredScript {
    pub(super) has_syntax_error: bool,
    pub(super) commands: Vec<InterceptedCommand>,
    pub(super) pipelines: Vec<CommandPipeline>,
}

/// Tokenizes and parses `source`, returning all extracted [`InterceptedCommand`]s and pipelines.
pub(super) fn lower_script(source: &str) -> LoweredScript {
    let mut sink = LoweredSink::new();
    let has_syntax_error = !parse_script_into(
        source,
        0,
        &mut Vec::new(),
        &WorkingDirState::initial(),
        false,
        &mut sink,
    );
    LoweredScript {
        has_syntax_error,
        commands: sink.commands,
        pipelines: sink.pipelines,
    }
}

/// Tokenizes and parses `source` into `out`, returning `true` when the script is valid shell syntax.
fn parse_script_into(
    source: &str,
    base_byte_offset: usize,
    scopes: &mut Vec<ShellScope>,
    initial_cwd: &WorkingDirState,
    stdout_diverted: bool,
    out: &mut LoweredSink,
) -> bool {
    let parser_options = ParserOptions::default();
    let tokenizer_options = TokenizerOptions::default();
    let Ok(tokens) = brush_parser::tokenize_str_with_options(source, &tokenizer_options) else {
        return false;
    };
    let Ok(program) = brush_parser::parse_tokens(&tokens, &parser_options) else {
        return false;
    };

    let context = LoweringContext::from_tokens(source, base_byte_offset, tokens, parser_options);
    let walker = ScriptWalker { context: &context };
    let mut cwd = initial_cwd.clone();
    walker.walk_program(&program, scopes, &mut cwd, stdout_diverted, out);
    true
}

/// Accumulator for lowered commands and multi-stage pipelines that preserves internal indices when
/// merging buffered sub-trees (such as nested substitutions within a simple command).
struct LoweredSink {
    commands: Vec<InterceptedCommand>,
    pipelines: Vec<CommandPipeline>,
}

impl LoweredSink {
    const fn new() -> Self {
        Self {
            commands: Vec::new(),
            pipelines: Vec::new(),
        }
    }

    fn extend(&mut self, other: Self) {
        let base_commands = self.commands.len();
        let base_pipelines = self.pipelines.len();
        self.commands
            .extend(other.commands.into_iter().map(|mut command| {
                if let Some(membership) = &mut command.pipeline_membership {
                    membership.pipeline_index += base_pipelines;
                }
                command
            }));
        self.pipelines
            .extend(other.pipelines.into_iter().map(|mut pipeline| {
                for command_index in pipeline.stages.iter_mut().flatten() {
                    *command_index += base_commands;
                }
                pipeline
            }));
    }
}

struct ScriptWalker<'a> {
    context: &'a LoweringContext<'a>,
}

impl ScriptWalker<'_> {
    fn walk_program(
        &self,
        program: &Program,
        scopes: &mut Vec<ShellScope>,
        cwd: &mut WorkingDirState,
        stdout_diverted: bool,
        out: &mut LoweredSink,
    ) {
        let multiple_lines = program.complete_commands.len() > 1;
        let pushed = multiple_lines && push_unique_scope(scopes, ShellScope::ChainedList);
        for list in &program.complete_commands {
            self.walk_compound_list(list, scopes, cwd, stdout_diverted, out);
        }
        if pushed {
            scopes.pop();
        }
    }

    fn walk_compound_list(
        &self,
        list: &CompoundList,
        scopes: &mut Vec<ShellScope>,
        cwd: &mut WorkingDirState,
        stdout_diverted: bool,
        out: &mut LoweredSink,
    ) {
        let has_multiple_items = list.0.len() > 1;
        for CompoundListItem(and_or, sep) in &list.0 {
            let is_async = matches!(sep, SeparatorOperator::Async);
            let pushed_chain =
                has_multiple_items && push_unique_scope(scopes, ShellScope::ChainedList);
            let pushed_bg = is_async && push_unique_scope(scopes, ShellScope::Background);
            if is_async {
                let mut bg_cwd = cwd.clone();
                self.walk_and_or_list(and_or, scopes, &mut bg_cwd, stdout_diverted, out);
            } else {
                self.walk_and_or_list(and_or, scopes, cwd, stdout_diverted, out);
            }
            if pushed_bg {
                scopes.pop();
            }
            if pushed_chain {
                scopes.pop();
            }
        }
    }

    fn walk_and_or_list(
        &self,
        and_or: &AndOrList,
        scopes: &mut Vec<ShellScope>,
        cwd: &mut WorkingDirState,
        stdout_diverted: bool,
        out: &mut LoweredSink,
    ) {
        let is_chained = !and_or.additional.is_empty();
        let pushed = is_chained && push_unique_scope(scopes, ShellScope::ChainedList);
        let mut before_step = cwd.clone();
        self.walk_pipeline(&and_or.first, scopes, cwd, stdout_diverted, out);
        for item in &and_or.additional {
            match item {
                AndOr::And(pipeline) => {
                    before_step = cwd.clone();
                    self.walk_pipeline(pipeline, scopes, cwd, stdout_diverted, out);
                }
                AndOr::Or(pipeline) => {
                    let mut or_cwd = before_step.clone();
                    self.walk_pipeline(pipeline, scopes, &mut or_cwd, stdout_diverted, out);
                    if or_cwd != before_step {
                        cwd.merge(&or_cwd);
                    }
                }
            }
        }
        if pushed {
            scopes.pop();
        }
    }

    fn walk_pipeline(
        &self,
        pipeline: &Pipeline,
        scopes: &mut Vec<ShellScope>,
        cwd: &mut WorkingDirState,
        stdout_diverted: bool,
        out: &mut LoweredSink,
    ) {
        let is_pipeline = pipeline.seq.len() > 1;
        let pushed = is_pipeline && push_unique_scope(scopes, ShellScope::Pipeline);
        if is_pipeline {
            let pipeline_index = out.pipelines.len();
            out.pipelines.push(CommandPipeline { stages: Vec::new() });
            let mut stages = Vec::with_capacity(pipeline.seq.len());
            let last_index = pipeline.seq.len() - 1;
            for (stage_index, cmd) in pipeline.seq.iter().enumerate() {
                let stage_stdout_diverted = stdout_diverted || stage_index < last_index;
                let mut stage_cwd = cwd.clone();
                let stage_cmd_index = if let Command::Simple(simple) = cmd {
                    let cmd_index = self.walk_simple_command(
                        simple,
                        scopes,
                        &mut stage_cwd,
                        stage_stdout_diverted,
                        out,
                    );
                    if let Some(index) = cmd_index {
                        out.commands[index].pipeline_membership = Some(PipelineMembership {
                            pipeline_index,
                            stage_index,
                        });
                    }
                    cmd_index
                } else {
                    self.walk_command(cmd, scopes, &mut stage_cwd, stage_stdout_diverted, out);
                    None
                };
                stages.push(stage_cmd_index);
            }
            out.pipelines[pipeline_index].stages = stages;
        } else if let Some(cmd) = pipeline.seq.first() {
            if pipeline.bang {
                let mut negated_cwd = cwd.clone();
                self.walk_command(cmd, scopes, &mut negated_cwd, stdout_diverted, out);
            } else {
                self.walk_command(cmd, scopes, cwd, stdout_diverted, out);
            }
        }
        if pushed {
            scopes.pop();
        }
    }

    fn walk_command(
        &self,
        command: &Command,
        scopes: &mut Vec<ShellScope>,
        cwd: &mut WorkingDirState,
        stdout_diverted: bool,
        out: &mut LoweredSink,
    ) {
        match command {
            Command::Simple(simple) => {
                let _ = self.walk_simple_command(simple, scopes, cwd, stdout_diverted, out);
            }
            Command::Compound(compound, redirects) => {
                let redirect_cwd = cwd.clone();
                let modifies_stdout = self.redirect_list_modifies_stdout(redirects.as_ref());
                self.walk_compound_command(
                    compound,
                    scopes,
                    cwd,
                    stdout_diverted || modifies_stdout,
                    out,
                );
                let mut sink = NestedSink {
                    scopes,
                    cwd: &redirect_cwd,
                    out,
                };
                self.walk_redirect_list(redirects.as_ref(), &mut sink);
            }
            Command::Function(FunctionDefinition {
                body: FunctionBody(compound, redirects),
                ..
            }) => {
                let pushed = push_unique_scope(scopes, ShellScope::CompoundBlock);
                let redirect_cwd = cwd.clone();
                let mut fn_cwd = cwd.clone();
                self.walk_compound_command(compound, scopes, &mut fn_cwd, true, out);
                let mut sink = NestedSink {
                    scopes,
                    cwd: &redirect_cwd,
                    out,
                };
                self.walk_redirect_list(redirects.as_ref(), &mut sink);
                if pushed {
                    scopes.pop();
                }
            }
            Command::ExtendedTest(_, redirects) => {
                let mut sink = NestedSink { scopes, cwd, out };
                self.walk_redirect_list(redirects.as_ref(), &mut sink);
            }
        }
    }

    fn walk_compound_command(
        &self,
        compound: &CompoundCommand,
        scopes: &mut Vec<ShellScope>,
        cwd: &mut WorkingDirState,
        stdout_diverted: bool,
        out: &mut LoweredSink,
    ) {
        match compound {
            CompoundCommand::Subshell(SubshellCommand { list, .. }) => {
                let pushed = push_unique_scope(scopes, ShellScope::Subshell);
                let mut sub_cwd = cwd.clone();
                self.walk_compound_list(list, scopes, &mut sub_cwd, stdout_diverted, out);
                if pushed {
                    scopes.pop();
                }
            }
            CompoundCommand::BraceGroup(brace) => {
                let pushed = push_unique_scope(scopes, ShellScope::CompoundBlock);
                self.walk_compound_list(&brace.list, scopes, cwd, stdout_diverted, out);
                if pushed {
                    scopes.pop();
                }
            }
            CompoundCommand::ForClause(ForClauseCommand { values, body, .. }) => {
                if let Some(words) = values {
                    let mut sink = NestedSink { scopes, cwd, out };
                    for word in words {
                        let _ = self.parse_word(word, &mut sink);
                    }
                }
                let pushed = push_unique_scope(scopes, ShellScope::CompoundBlock);
                let mut loop_cwd = cwd.clone();
                self.walk_compound_list(&body.list, scopes, &mut loop_cwd, stdout_diverted, out);
                cwd.merge(&loop_cwd);
                if pushed {
                    scopes.pop();
                }
            }
            CompoundCommand::CaseClause(case_clause) => {
                self.walk_case_clause(case_clause, scopes, cwd, stdout_diverted, out);
            }
            CompoundCommand::IfClause(if_clause) => {
                self.walk_if_clause(if_clause, scopes, cwd, stdout_diverted, out);
            }
            CompoundCommand::WhileClause(WhileOrUntilClauseCommand(cond, body, _))
            | CompoundCommand::UntilClause(WhileOrUntilClauseCommand(cond, body, _)) => {
                let pushed = push_unique_scope(scopes, ShellScope::CompoundBlock);
                let mut loop_cwd = cwd.clone();
                self.walk_compound_list(cond, scopes, &mut loop_cwd, stdout_diverted, out);
                self.walk_compound_list(&body.list, scopes, &mut loop_cwd, stdout_diverted, out);
                cwd.merge(&loop_cwd);
                if pushed {
                    scopes.pop();
                }
            }
            CompoundCommand::ArithmeticForClause(arith_for) => {
                let pushed = push_unique_scope(scopes, ShellScope::CompoundBlock);
                let mut loop_cwd = cwd.clone();
                self.walk_compound_list(
                    &arith_for.body.list,
                    scopes,
                    &mut loop_cwd,
                    stdout_diverted,
                    out,
                );
                cwd.merge(&loop_cwd);
                if pushed {
                    scopes.pop();
                }
            }
            CompoundCommand::Coprocess(coproc) => {
                let mut coproc_cwd = cwd.clone();
                self.walk_command(&coproc.body, scopes, &mut coproc_cwd, true, out);
            }
            CompoundCommand::Arithmetic(_) => {}
        }
    }

    fn walk_case_clause(
        &self,
        CaseClauseCommand { value, cases, .. }: &CaseClauseCommand,
        scopes: &mut Vec<ShellScope>,
        cwd: &mut WorkingDirState,
        stdout_diverted: bool,
        out: &mut LoweredSink,
    ) {
        {
            let mut sink = NestedSink { scopes, cwd, out };
            let _ = self.parse_word(value, &mut sink);
        }
        let pushed = push_unique_scope(scopes, ShellScope::CompoundBlock);
        let entry_cwd = cwd.clone();
        let mut merged_cwd = entry_cwd.clone();
        for case_item in cases {
            {
                let mut sink = NestedSink {
                    scopes,
                    cwd: &entry_cwd,
                    out,
                };
                for pattern in &case_item.patterns {
                    let _ = self.parse_word(pattern, &mut sink);
                }
            }
            if let Some(case_commands) = &case_item.cmd {
                let mut arm_cwd = entry_cwd.clone();
                self.walk_compound_list(case_commands, scopes, &mut arm_cwd, stdout_diverted, out);
                merged_cwd.merge(&arm_cwd);
            }
        }
        *cwd = merged_cwd;
        if pushed {
            scopes.pop();
        }
    }

    fn walk_if_clause(
        &self,
        IfClauseCommand {
            condition,
            then,
            elses,
            ..
        }: &IfClauseCommand,
        scopes: &mut Vec<ShellScope>,
        cwd: &mut WorkingDirState,
        stdout_diverted: bool,
        out: &mut LoweredSink,
    ) {
        let pushed = push_unique_scope(scopes, ShellScope::CompoundBlock);
        let entry_cwd = cwd.clone();
        let mut then_cwd = entry_cwd.clone();
        self.walk_compound_list(condition, scopes, &mut then_cwd, stdout_diverted, out);
        self.walk_compound_list(then, scopes, &mut then_cwd, stdout_diverted, out);
        let mut merged_cwd = then_cwd;
        let mut has_unconditional_else = false;
        if let Some(else_clauses) = elses {
            for else_clause in else_clauses {
                let mut else_cwd = entry_cwd.clone();
                if let Some(else_cond) = &else_clause.condition {
                    self.walk_compound_list(else_cond, scopes, &mut else_cwd, stdout_diverted, out);
                } else {
                    has_unconditional_else = true;
                }
                self.walk_compound_list(
                    &else_clause.body,
                    scopes,
                    &mut else_cwd,
                    stdout_diverted,
                    out,
                );
                merged_cwd.merge(&else_cwd);
            }
        }
        if !has_unconditional_else {
            merged_cwd.merge(&entry_cwd);
        }
        *cwd = merged_cwd;
        if pushed {
            scopes.pop();
        }
    }

    /// Checks whether any redirect in `redirects` modifies `STDOUT_FD` without lowering nested
    /// substitutions, preserving source-order cursor traversal for compound commands.
    fn redirect_list_modifies_stdout(&self, redirects: Option<&RedirectList>) -> bool {
        let Some(RedirectList(list)) = redirects else {
            return false;
        };
        list.iter().any(|redirect| {
            self.parse_io_redirect(redirect, None)
                .is_some_and(|lowered| lowered.modifies_fd(STDOUT_FD))
        })
    }

    fn walk_redirect_list(&self, redirects: Option<&RedirectList>, sink: &mut NestedSink<'_>) {
        if let Some(RedirectList(list)) = redirects {
            for redirect in list {
                let _ = self.parse_io_redirect(redirect, Some(sink));
            }
        }
    }

    fn walk_simple_command(
        &self,
        simple: &SimpleCommand,
        scopes: &mut Vec<ShellScope>,
        cwd: &mut WorkingDirState,
        stdout_diverted: bool,
        out: &mut LoweredSink,
    ) -> Option<usize> {
        let mut env_assignments = Vec::new();
        let mut redirects = Vec::new();
        let mut arguments = Vec::new();
        let mut nested_sink = LoweredSink::new();

        let program = {
            let mut sink = NestedSink {
                scopes,
                cwd,
                out: &mut nested_sink,
            };

            if let Some(prefix) = &simple.prefix {
                for item in &prefix.0 {
                    self.collect_prefix_or_suffix_item(
                        item,
                        &mut sink,
                        AssignmentSink::Env(&mut env_assignments),
                        &mut redirects,
                        &mut arguments,
                    );
                }
            }

            let program = simple
                .word_or_name
                .as_ref()
                .map(|word| self.parse_word(word, &mut sink));

            if let Some(suffix) = &simple.suffix {
                for item in &suffix.0 {
                    self.collect_prefix_or_suffix_item(
                        item,
                        &mut sink,
                        AssignmentSink::SuffixArg,
                        &mut redirects,
                        &mut arguments,
                    );
                }
            }

            program
        };

        let command_index = program.map(|program| {
            let cd_effect = classify_cd_effect(&program, &arguments);
            let mut span = program.span;
            for env in &env_assignments {
                span = span.hull(env.span);
            }
            for arg in &arguments {
                span = span.hull(arg.span);
            }
            for redirect in &redirects {
                span = span.hull(redirect.span);
            }
            let index = out.commands.len();
            out.commands.push(InterceptedCommand {
                span,
                program,
                arguments,
                env_assignments,
                redirects,
                enclosing_scopes: scopes.clone(),
                working_dir: cwd.clone(),
                stdout_diverted,
                pipeline_membership: None,
            });
            match cd_effect {
                CdEffect::None => {}
                CdEffect::Static(target) => cwd.apply_static_cd(Path::new(&target)),
                CdEffect::Unknown => *cwd = WorkingDirState::unknown(),
            }
            index
        });

        out.extend(nested_sink);
        command_index
    }

    fn collect_prefix_or_suffix_item(
        &self,
        item: &CommandPrefixOrSuffixItem,
        sink: &mut NestedSink<'_>,
        assignment_sink: AssignmentSink<'_>,
        redirects: &mut Vec<CommandRedirect>,
        arguments: &mut Vec<CommandArg>,
    ) {
        match item {
            CommandPrefixOrSuffixItem::AssignmentWord(assignment, full_word) => {
                match assignment_sink {
                    AssignmentSink::Env(env_assignments) => {
                        env_assignments.push(self.parse_assignment(assignment, full_word, sink));
                    }
                    AssignmentSink::SuffixArg => match &assignment.value {
                        AssignmentValue::Scalar(_) => {
                            arguments.push(self.parse_word(full_word, sink));
                        }
                        AssignmentValue::Array(_) => {
                            let assigned = self.parse_assignment(assignment, full_word, sink);
                            let static_prefix_len = if assigned.value.is_dynamic() {
                                full_word
                                    .value
                                    .get(assigned.name.len()..)
                                    .and_then(|after_name| {
                                        after_name
                                            .find('=')
                                            .map(|eq_index| assigned.name.len() + eq_index + 1)
                                    })
                                    .unwrap_or(0)
                            } else {
                                full_word.value.len()
                            };
                            arguments.push(CommandArg {
                                text: full_word.value.clone(),
                                span: assigned.span,
                                has_expansion: assigned.value.is_dynamic(),
                                static_prefix_len,
                            });
                        }
                    },
                }
            }
            CommandPrefixOrSuffixItem::Word(word) => {
                arguments.push(self.parse_word(word, sink));
            }
            CommandPrefixOrSuffixItem::IoRedirect(io_redirect) => {
                if let Some(redirect) = self.parse_io_redirect(io_redirect, Some(sink)) {
                    redirects.push(redirect);
                }
            }
            CommandPrefixOrSuffixItem::ProcessSubstitution(_, subshell) => {
                let span = self.context.char_offsets.map_span(&subshell.loc);
                arguments.push(CommandArg {
                    text: String::new(),
                    span,
                    has_expansion: true,
                    static_prefix_len: 0,
                });
                let pushed = push_unique_scope(sink.scopes, ShellScope::ProcessSubstitution);
                let mut proc_cwd = sink.cwd.clone();
                self.walk_compound_list(&subshell.list, sink.scopes, &mut proc_cwd, true, sink.out);
                if pushed {
                    sink.scopes.pop();
                }
            }
        }
    }

    fn parse_assignment(
        &self,
        assignment: &Assignment,
        full_word: &Word,
        sink: &mut NestedSink<'_>,
    ) -> EnvAssignment {
        let name = match &assignment.name {
            AssignmentName::VariableName(var) => var.clone(),
            AssignmentName::ArrayElementName(var, subscript) => format!("{var}[{subscript}]"),
        };
        let mut full_span = self.word_span(full_word);
        let after_name = full_word
            .value
            .get(name.len()..)
            .unwrap_or(&full_word.value);
        let value_offset = after_name
            .find('=')
            .map_or(0, |index| name.len() + index + 1);
        let value_span = SourceSpan::new(full_span.start + value_offset, full_span.end);
        let value = match &assignment.value {
            AssignmentValue::Scalar(val_word) => {
                let scalar_span = val_word
                    .location()
                    .map_or(value_span, |loc| self.context.char_offsets.map_span(&loc));
                self.parse_word_at_span(&val_word.value, scalar_span, Some(sink))
            }
            AssignmentValue::Array(_) => {
                self.parse_array_assignment(&mut full_span, value_span, sink)
            }
        };
        EnvAssignment {
            name,
            value,
            append: assignment.append,
            span: full_span,
        }
    }

    fn parse_array_assignment(
        &self,
        full_span: &mut SourceSpan,
        fallback_value_span: SourceSpan,
        sink: &mut NestedSink<'_>,
    ) -> CommandArg {
        let mut has_expansion = false;
        let mut value_span = fallback_value_span;
        let search_start = self.context.array_token_cursor.get();
        let head_offset = self.context.tokens[search_start..]
            .windows(2)
            .position(|pair| {
                matches!(&pair[0], Token::Word(head, _) if head.ends_with('='))
                    && matches!(&pair[1], Token::Operator(op, _) if op == "(")
            });
        if let Some(relative_head) = head_offset {
            let head_index = search_start + relative_head;
            full_span.start = self.context.token_spans[head_index].start;
            value_span.start = self.context.token_spans[head_index + 1].start;
            let mut depth = 1usize;
            for index in (head_index + 2)..self.context.tokens.len() {
                let token_span = self.context.token_spans[index];
                match &self.context.tokens[index] {
                    Token::Operator(op, _) if op == "(" => depth += 1,
                    Token::Operator(op, _) if op == ")" => {
                        depth -= 1;
                        if depth == 0 {
                            full_span.end = token_span.end;
                            value_span.end = token_span.end;
                            self.context.array_token_cursor.set(index + 1);
                            break;
                        }
                    }
                    Token::Word(word_text, _) if depth == 1 => {
                        has_expansion |= self
                            .parse_word_at_span(word_text, token_span, Some(sink))
                            .is_dynamic();
                    }
                    _ => {}
                }
            }
        }
        CommandArg {
            text: String::new(),
            span: value_span,
            has_expansion,
            static_prefix_len: 0,
        }
    }

    fn parse_io_redirect(
        &self,
        io_redirect: &IoRedirect,
        sink: Option<&mut NestedSink<'_>>,
    ) -> Option<CommandRedirect> {
        match io_redirect {
            IoRedirect::File(raw_fd, kind, target) => {
                let fd = raw_fd.and_then(|value| u32::try_from(value).ok());
                self.parse_file_redirect(fd, raw_fd.is_some(), kind, target, sink)
            }
            IoRedirect::OutputAndError(word, append) => {
                let arg = self.parse_word_with_sink(word, sink);
                let span = self.extend_redirect_span_left(arg.span, false);
                Some(CommandRedirect {
                    fd: None,
                    kind: if *append {
                        RedirectKind::AppendOutputAndError
                    } else {
                        RedirectKind::OutputAndError
                    },
                    target: RedirectTarget::File(arg),
                    span,
                })
            }
            IoRedirect::HereString(raw_fd, word) => {
                let fd = raw_fd.and_then(|value| u32::try_from(value).ok());
                let arg = self.parse_word_with_sink(word, sink);
                let span = self.extend_redirect_span_left(arg.span, raw_fd.is_some());
                Some(CommandRedirect {
                    fd,
                    kind: RedirectKind::HereString,
                    target: RedirectTarget::HereString(arg),
                    span,
                })
            }
            IoRedirect::HereDocument(
                raw_fd,
                IoHereDocument {
                    requires_expansion,
                    here_end,
                    doc,
                    ..
                },
            ) => {
                let fd = raw_fd.and_then(|value| u32::try_from(value).ok());
                let end_span = self.word_span(here_end);
                let header_span = self.extend_redirect_span_left(end_span, raw_fd.is_some());
                let doc_span = doc
                    .location()
                    .map(|loc| {
                        let local = trim_trailing_newline(
                            self.context.source,
                            self.context.char_offsets.map_local_span(&loc),
                        );
                        self.context.char_offsets.shift_local_span(local)
                    })
                    .filter(|span| span.end > span.start);
                let target_span = doc_span.map_or(end_span, |body_span| end_span.hull(body_span));
                let span = doc_span.map_or(header_span, |body_span| header_span.hull(body_span));
                let has_expansion = *requires_expansion
                    && heredoc_body_has_expansion(&doc.value, &self.context.parser_options);
                Some(CommandRedirect {
                    fd,
                    kind: RedirectKind::HereDoc,
                    target: RedirectTarget::HereDoc {
                        delimiter: here_end.value.clone(),
                        body: doc.value.clone(),
                        has_expansion,
                        span: target_span,
                    },
                    span,
                })
            }
        }
    }

    fn parse_file_redirect(
        &self,
        fd: Option<u32>,
        has_explicit_fd: bool,
        kind: &IoFileRedirectKind,
        target: &IoFileRedirectTarget,
        sink: Option<&mut NestedSink<'_>>,
    ) -> Option<CommandRedirect> {
        let mut redirect_kind = match kind {
            IoFileRedirectKind::Read => RedirectKind::Read,
            IoFileRedirectKind::Write => RedirectKind::Write,
            IoFileRedirectKind::Append => RedirectKind::Append,
            IoFileRedirectKind::ReadAndWrite => RedirectKind::ReadWrite,
            IoFileRedirectKind::Clobber => RedirectKind::Clobber,
            IoFileRedirectKind::DuplicateInput => RedirectKind::DuplicateInput,
            IoFileRedirectKind::DuplicateOutput => RedirectKind::DuplicateOutput,
        };
        let (resolved_target, target_span) = match target {
            IoFileRedirectTarget::Filename(word) => {
                let arg = self.parse_word_with_sink(word, sink);
                let span = arg.span;
                (RedirectTarget::File(arg), span)
            }
            IoFileRedirectTarget::Duplicate(word) => {
                let arg = self.parse_word_with_sink(word, sink);
                let span = arg.span;
                let dup_target = classify_duplicate_target(arg);
                // Bare `>&word` (without an explicit fd, fd close, fd move, or numeric dup)
                // redirects both stdout and stderr in Bash when the target is static.
                if redirect_kind == RedirectKind::DuplicateOutput
                    && !has_explicit_fd
                    && matches!(&dup_target, RedirectTarget::File(file) if !file.is_dynamic())
                {
                    redirect_kind = RedirectKind::OutputAndError;
                }
                (dup_target, span)
            }
            IoFileRedirectTarget::ProcessSubstitution(_, subshell) => {
                let sub_span = self.context.char_offsets.map_span(&subshell.loc);
                if let Some(sink) = sink {
                    let pushed = push_unique_scope(sink.scopes, ShellScope::ProcessSubstitution);
                    let mut proc_cwd = sink.cwd.clone();
                    self.walk_compound_list(
                        &subshell.list,
                        sink.scopes,
                        &mut proc_cwd,
                        true,
                        sink.out,
                    );
                    if pushed {
                        sink.scopes.pop();
                    }
                }
                (
                    RedirectTarget::ProcessSubstitution { span: sub_span },
                    sub_span,
                )
            }
            // Synthesized by brush_parser for `|&` pipelines; not a source-level redirect.
            IoFileRedirectTarget::Fd(_) => return None,
        };
        Some(CommandRedirect {
            fd,
            kind: redirect_kind,
            target: resolved_target,
            span: self.extend_redirect_span_left(target_span, has_explicit_fd),
        })
    }

    /// Includes the preceding redirection operator token (and optional explicit file-descriptor
    /// token, such as `2` in `2>&1`) in a redirection's span.
    fn extend_redirect_span_left(
        &self,
        target_span: SourceSpan,
        has_explicit_fd: bool,
    ) -> SourceSpan {
        // Binary search the pre-trimmed, start-sorted token spans rather than raw `token_spans`:
        // tokens buffered after `<<EOF` on the header line are emitted out of order with leading
        // blanks, and sorting after blank trimming keeps binary search aligned with `word_span`.
        let target_token_position = self
            .context
            .sorted_token_spans
            .partition_point(|span| span.start < target_span.start);
        if target_token_position == 0 {
            return target_span;
        }
        let op_span = self.context.sorted_token_spans[target_token_position - 1];
        let start = if has_explicit_fd && target_token_position >= 2 {
            let fd_span = self.context.sorted_token_spans[target_token_position - 2];
            if fd_span.end == op_span.start {
                fd_span.start
            } else {
                op_span.start
            }
        } else {
            op_span.start
        };
        SourceSpan::new(start.min(target_span.start), target_span.end)
    }

    fn parse_word(&self, word: &Word, sink: &mut NestedSink<'_>) -> CommandArg {
        self.parse_word_with_sink(word, Some(sink))
    }

    fn parse_word_with_sink(&self, word: &Word, sink: Option<&mut NestedSink<'_>>) -> CommandArg {
        self.parse_word_at_span(&word.value, self.word_span(word), sink)
    }

    fn parse_word_at_span(
        &self,
        raw: &str,
        span: SourceSpan,
        sink: Option<&mut NestedSink<'_>>,
    ) -> CommandArg {
        let Ok(pieces) = brush_parser::word::parse(raw, &self.context.parser_options) else {
            return CommandArg {
                text: raw.to_owned(),
                span,
                has_expansion: true,
                static_prefix_len: 0,
            };
        };

        let brace_raw_offset = first_brace_expansion_offset(raw, &self.context.parser_options);
        let mut builder = WordBuilder::with_capacity(raw.len());
        Self::collect_word_pieces(
            &pieces,
            span.start,
            raw,
            false,
            brace_raw_offset,
            &mut builder,
            sink,
        );
        if brace_raw_offset.is_some() {
            builder.mark_expansion_at_start_if_unmarked();
        }
        builder.finish(span)
    }

    fn collect_word_pieces(
        pieces: &[WordPieceWithSource],
        word_byte_start: usize,
        raw_word: &str,
        in_double_quotes: bool,
        brace_raw_offset: Option<usize>,
        builder: &mut WordBuilder,
        mut sink: Option<&mut NestedSink<'_>>,
    ) {
        for piece_with_source in pieces {
            match &piece_with_source.piece {
                WordPiece::Text(text) => {
                    if in_double_quotes {
                        builder.push_static(text);
                    } else {
                        let glob_offset = text.find(['*', '?', '[']);
                        let brace_offset = brace_raw_offset
                            .filter(|raw_off| {
                                (piece_with_source.start_index..piece_with_source.end_index)
                                    .contains(raw_off)
                            })
                            .map(|raw_off| raw_off - piece_with_source.start_index);
                        let expansion_offset =
                            [glob_offset, brace_offset].into_iter().flatten().min();
                        if let Some(offset) = expansion_offset {
                            builder.push_static_and_expansion_tail(text, offset);
                        } else {
                            builder.push_static(text);
                        }
                    }
                }
                WordPiece::SingleQuotedText(text) | WordPiece::AnsiCQuotedText(text) => {
                    builder.push_static(text);
                }
                WordPiece::EscapeSequence(seq) => {
                    builder.push_static(seq.strip_prefix('\\').unwrap_or(seq));
                }
                WordPiece::DoubleQuotedSequence(inner)
                | WordPiece::GettextDoubleQuotedSequence(inner) => {
                    Self::collect_word_pieces(
                        inner,
                        word_byte_start,
                        raw_word,
                        true,
                        None,
                        builder,
                        sink.as_deref_mut(),
                    );
                }
                WordPiece::CommandSubstitution(inner_script) => {
                    builder.push_expansion(
                        raw_word,
                        piece_with_source.start_index,
                        piece_with_source.end_index,
                    );
                    if let Some(sink) = sink.as_deref_mut() {
                        // `$(` is 2 ASCII bytes before `inner_script`.
                        let inner_base = word_byte_start + piece_with_source.start_index + 2;
                        let pushed =
                            push_unique_scope(sink.scopes, ShellScope::CommandSubstitution);
                        let _ = parse_script_into(
                            inner_script,
                            inner_base,
                            sink.scopes,
                            sink.cwd,
                            true,
                            sink.out,
                        );
                        if pushed {
                            sink.scopes.pop();
                        }
                    }
                }
                WordPiece::BackquotedCommandSubstitution(inner_script) => {
                    builder.push_expansion(
                        raw_word,
                        piece_with_source.start_index,
                        piece_with_source.end_index,
                    );
                    if let Some(sink) = sink.as_deref_mut() {
                        // `` ` `` is 1 ASCII byte before `inner_script`.
                        let inner_base = word_byte_start + piece_with_source.start_index + 1;
                        let pushed =
                            push_unique_scope(sink.scopes, ShellScope::CommandSubstitution);
                        let _ = parse_script_into(
                            inner_script,
                            inner_base,
                            sink.scopes,
                            sink.cwd,
                            true,
                            sink.out,
                        );
                        if pushed {
                            sink.scopes.pop();
                        }
                    }
                }
                WordPiece::ParameterExpansion(_)
                | WordPiece::ArithmeticExpression(_)
                | WordPiece::TildeExpansion(_) => {
                    builder.push_expansion(
                        raw_word,
                        piece_with_source.start_index,
                        piece_with_source.end_index,
                    );
                }
            }
        }
    }

    fn word_span(&self, word: &Word) -> SourceSpan {
        word.location().map_or_else(
            || SourceSpan::new(0, 0),
            |loc| {
                self.context
                    .char_offsets
                    .map_trimmed_span(self.context.source, &loc)
            },
        )
    }
}

struct WordBuilder {
    text: String,
    first_expansion_offset: Option<usize>,
}

impl WordBuilder {
    fn with_capacity(capacity: usize) -> Self {
        Self {
            text: String::with_capacity(capacity),
            first_expansion_offset: None,
        }
    }

    fn push_static(&mut self, piece: &str) {
        self.text.push_str(piece);
    }

    fn push_static_and_expansion_tail(&mut self, text: &str, split_offset: usize) {
        let prefix = text.get(..split_offset).unwrap_or("");
        let rest = text.get(split_offset..).unwrap_or(text);
        self.text.push_str(prefix);
        self.first_expansion_offset.get_or_insert(self.text.len());
        self.text.push_str(rest);
    }

    fn mark_expansion_at_start_if_unmarked(&mut self) {
        self.first_expansion_offset.get_or_insert(0);
    }

    fn push_expansion(&mut self, raw_word: &str, start_index: usize, end_index: usize) {
        self.first_expansion_offset.get_or_insert(self.text.len());
        if let Some(raw_slice) = raw_word.get(start_index..end_index) {
            self.text.push_str(raw_slice);
        }
    }

    fn finish(self, span: SourceSpan) -> CommandArg {
        let has_expansion = self.first_expansion_offset.is_some();
        let static_prefix_len = self.first_expansion_offset.unwrap_or(self.text.len());
        CommandArg {
            text: self.text,
            span,
            has_expansion,
            static_prefix_len,
        }
    }
}

/// Bundled tokenization and span state shared across AST lowering passes for a single script fragment.
struct LoweringContext<'a> {
    source: &'a str,
    tokens: Vec<Token>,
    char_offsets: CharToByteMap,
    token_spans: Vec<SourceSpan>,
    sorted_token_spans: Vec<SourceSpan>,
    parser_options: ParserOptions,
    array_token_cursor: Cell<usize>,
}

impl<'a> LoweringContext<'a> {
    fn from_tokens(
        source: &'a str,
        base_byte_offset: usize,
        tokens: Vec<Token>,
        parser_options: ParserOptions,
    ) -> Self {
        let char_offsets = CharToByteMap::new(source, base_byte_offset);
        // Strip leading horizontal blanks from every token span once so array-assignment
        // lookup (`token_spans`) and sorted redirect lookup (`sorted_token_spans`) stay exact
        // even when `brush-parser` buffers `NextLineIsHereDoc` tokens starting on a blank.
        let token_spans: Vec<SourceSpan> = tokens
            .iter()
            .map(|token: &Token| char_offsets.map_trimmed_span(source, token.location()))
            .collect();
        let mut sorted_token_spans = token_spans.clone();
        sorted_token_spans.sort_by_key(|span| (span.start, span.end));
        Self {
            source,
            tokens,
            char_offsets,
            token_spans,
            sorted_token_spans,
            parser_options,
            array_token_cursor: Cell::new(0),
        }
    }
}

fn heredoc_body_has_expansion(body: &str, parser_options: &ParserOptions) -> bool {
    let Ok(pieces) = brush_parser::word::parse_heredoc(body, parser_options) else {
        return true;
    };
    pieces.iter().any(|piece| {
        matches!(
            piece.piece,
            WordPiece::ParameterExpansion(_)
                | WordPiece::ArithmeticExpression(_)
                | WordPiece::CommandSubstitution(_)
                | WordPiece::BackquotedCommandSubstitution(_)
        )
    })
}

fn classify_duplicate_target(arg: CommandArg) -> RedirectTarget {
    if arg.is_dynamic() {
        return RedirectTarget::File(arg);
    }
    if arg.text == "-" {
        return RedirectTarget::Close;
    }
    if let Some(moved_fd) = arg.text.strip_suffix('-').and_then(parse_ascii_fd) {
        return RedirectTarget::MoveFd(moved_fd);
    }
    if let Some(fd) = parse_ascii_fd(&arg.text) {
        return RedirectTarget::Fd(fd);
    }
    RedirectTarget::File(arg)
}

fn parse_ascii_fd(text: &str) -> Option<u32> {
    if text.is_empty() || !text.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    text.parse::<u32>().ok()
}

fn first_brace_expansion_offset(raw: &str, options: &ParserOptions) -> Option<usize> {
    if !raw.contains('{') {
        return None;
    }
    let Ok(maybe_parts) = brush_parser::word::parse_brace_expansions(raw, options) else {
        return Some(0);
    };
    let parts = maybe_parts?;
    let mut offset = 0usize;
    for part in parts {
        match part {
            BraceExpressionOrText::Text(text) => offset += text.len(),
            BraceExpressionOrText::Expr(_) => return Some(offset),
        }
    }
    None
}

struct NestedSink<'a> {
    scopes: &'a mut Vec<ShellScope>,
    cwd: &'a WorkingDirState,
    out: &'a mut LoweredSink,
}

enum AssignmentSink<'a> {
    Env(&'a mut Vec<EnvAssignment>),
    SuffixArg,
}

/// Pushes `scope` onto `scopes` if it is not already the innermost scope, returning `true` when pushed.
fn push_unique_scope(scopes: &mut Vec<ShellScope>, scope: ShellScope) -> bool {
    if scopes.last().copied() == Some(scope) {
        false
    } else {
        scopes.push(scope);
        true
    }
}

//! Exact UTF-8 byte-span recovery for `brush-parser` AST nodes and multi-stage pipelines.
//!
//! Centralizes all `brush-parser` `SourceLocation` workarounds (missing `IoRedirect` locations,
//! `ProcessSubstitution` prefixes and trailing heredocs, truncated `IfClauseCommand` end
//! locations, unspanned leading `function` / `!` pipeline prefixes, array-assignment element spans,
//! and buffered heredoc tokens) so `lowering` can walk shell semantics without span plumbing.

use std::cell::OnceCell;
use std::collections::HashMap;

use brush_parser::Token;
use brush_parser::ast::{
    AndOr, AndOrList, CaseClauseCommand, Command, CommandPrefixOrSuffixItem, CompoundCommand,
    CompoundList, CompoundListItem, ForClauseCommand, FunctionBody, FunctionDefinition,
    IfClauseCommand, IoFileRedirectTarget, IoHereDocument, IoRedirect, Pipeline, Program,
    RedirectList, SimpleCommand, SourceLocation, SubshellCommand, WhileOrUntilClauseCommand, Word,
};

use super::span_projection::{CharToByteMap, trim_trailing_newline};
use crate::diagnostic::SourceSpan;

/// Recovers UTF-8 byte spans for parsed shell constructs within a single script fragment.
pub(super) struct AstSpanIndex<'a> {
    source: &'a str,
    tokens: Vec<Token>,
    char_offsets: CharToByteMap,
    token_spans: Vec<SourceSpan>,
    sorted_token_spans: Vec<SourceSpan>,
    end_byte_to_next_token: OnceCell<HashMap<usize, usize>>,
}

impl<'a> AstSpanIndex<'a> {
    /// Builds a span index over `tokens` within `source`, offset by `base_byte_offset`.
    pub(super) fn new(source: &'a str, base_byte_offset: usize, tokens: Vec<Token>) -> Self {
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
            end_byte_to_next_token: OnceCell::new(),
        }
    }

    pub(super) fn word_span(&self, word: &Word) -> SourceSpan {
        self.optional_word_span(word)
            .unwrap_or_else(|| SourceSpan::new(0, 0))
    }

    /// Recovers the full `<(...)` or `>(...)` span for a process substitution (including its
    /// leading `<`/`>` operator token and any trailing here-document bodies inside its list).
    pub(super) fn process_substitution_span(&self, subshell: &SubshellCommand) -> SourceSpan {
        self.process_substitution_extent(subshell).span
    }

    pub(super) fn scalar_assignment_spans(
        &self,
        name: &str,
        full_word: &Word,
    ) -> ScalarAssignmentSpans {
        let full_span = self.word_span(full_word);
        let value_span = assignment_value_span(name, full_word, full_span);
        ScalarAssignmentSpans {
            full_span,
            value_span,
        }
    }

    pub(super) fn array_assignment_spans(
        &self,
        name: &str,
        full_word: &Word,
    ) -> ArrayAssignmentSpans<'_> {
        let full_span = self.word_span(full_word);
        let fallback = || ArrayAssignmentSpans {
            full_span,
            value_span: assignment_value_span(name, full_word, full_span),
            element_words: Vec::new(),
        };
        let Some(head_index) = self
            .tokens
            .windows(2)
            .enumerate()
            .position(|(index, pair)| {
                let token_span = self.token_spans[index];
                token_span.start == full_span.start
                    && matches!(&pair[0], Token::Word(head, _) if head.ends_with('='))
                    && matches!(&pair[1], Token::Operator(op, _) if op == "(")
            })
        else {
            return fallback();
        };
        let open_span = self.token_spans[head_index + 1];
        let mut element_words = Vec::new();
        for (token, &token_span) in self.tokens[(head_index + 2)..]
            .iter()
            .zip(&self.token_spans[(head_index + 2)..])
        {
            match token {
                Token::Operator(op, _) if op == ")" => {
                    return ArrayAssignmentSpans {
                        full_span: SourceSpan::new(full_span.start, token_span.end),
                        value_span: SourceSpan::new(open_span.start, token_span.end),
                        element_words,
                    };
                }
                Token::Word(word_text, _) => {
                    element_words.push(ArrayElementWord {
                        text: word_text.as_str(),
                        span: token_span,
                    });
                }
                Token::Operator(..) => {}
            }
        }
        fallback()
    }

    /// Includes the preceding redirection operator token (and optional explicit file-descriptor
    /// token, such as `2` in `2>&1`) in a redirection's span.
    pub(super) fn extend_redirect_span_left(
        &self,
        target_span: SourceSpan,
        has_explicit_fd: bool,
    ) -> SourceSpan {
        // Binary search the pre-trimmed, start-sorted token spans rather than raw `token_spans`:
        // tokens buffered after `<<EOF` on the header line are emitted out of order with leading
        // blanks, and sorting after blank trimming keeps binary search aligned with `word_span`.
        let target_token_position = self
            .sorted_token_spans
            .partition_point(|span| span.start < target_span.start);
        if target_token_position == 0 {
            return target_span;
        }
        let operator_span = self.sorted_token_spans[target_token_position - 1];
        let start = if has_explicit_fd && target_token_position >= 2 {
            let fd_span = self.sorted_token_spans[target_token_position - 2];
            if fd_span.end == operator_span.start {
                fd_span.start
            } else {
                operator_span.start
            }
        } else {
            operator_span.start
        };
        SourceSpan::new(start.min(target_span.start), target_span.end)
    }

    pub(super) fn heredoc_spans(
        &self,
        has_explicit_fd: bool,
        here_end: &Word,
        document: &Word,
    ) -> HeredocSpans {
        self.heredoc_geometry(has_explicit_fd, here_end, document)
            .spans
    }

    /// Returns the full UTF-8 byte span enclosing every stage and leading `time` / `!` prefixes
    /// of a multi-stage `pipeline`, or `None` when no stage has a location.
    pub(super) fn pipeline_span(&self, pipeline: &Pipeline) -> Option<SourceSpan> {
        self.pipeline_node_extent(pipeline)
            .map(|extent| extent.span)
    }

    /// Extracts POSIX §2.3 Rule 9 shell comment spans (`# ...` excluding trailing `\r`/`\n`) from
    /// gaps between outer-script tokens, masking arithmetic `(( ... ))` and `for (( ... ))`
    /// headers where Bash does not recognize `#` comments.
    ///
    /// Call only for outer-script parses (`base_byte_offset == 0`) where `token_spans` index
    /// directly into `self.source`.
    pub(super) fn top_level_comment_spans(&self, program: &Program) -> Vec<SourceSpan> {
        // `brush-parser` attaches skipped `# ...` comments preceding a line break to the
        // `Token::Operator("\n", _)` span, so exclude bare newline operators when computing
        // non-comment occupied intervals, and mask arithmetic `(( ... ))` spans where
        // `brush-parser` 0.4.0 skips `#` lines that Bash treats as syntax errors.
        let mut occupied: Vec<SourceSpan> = self
            .tokens
            .iter()
            .zip(&self.token_spans)
            .filter_map(|(token, &span)| match token {
                Token::Operator(op, _) if op == "\n" => None,
                _ => Some(span),
            })
            .collect();
        self.collect_program_arithmetic_masks(program, &mut occupied);
        occupied.sort_by_key(|span| (span.start, span.end));

        let mut comments = Vec::new();
        let mut cursor = 0usize;
        for token_span in occupied {
            if token_span.start > cursor {
                collect_gap_comments(self.source, cursor, token_span.start, &mut comments);
            }
            cursor = cursor.max(token_span.end);
        }
        if cursor < self.source.len() {
            collect_gap_comments(self.source, cursor, self.source.len(), &mut comments);
        }
        comments
    }

    fn collect_program_arithmetic_masks(&self, program: &Program, out: &mut Vec<SourceSpan>) {
        for list in &program.complete_commands {
            self.collect_list_arithmetic_masks(list, out);
        }
    }

    fn collect_list_arithmetic_masks(&self, list: &CompoundList, out: &mut Vec<SourceSpan>) {
        for CompoundListItem(and_or, _) in &list.0 {
            self.collect_pipeline_arithmetic_masks(&and_or.first, out);
            for item in &and_or.additional {
                let pipeline = match item {
                    AndOr::And(pipeline) | AndOr::Or(pipeline) => pipeline,
                };
                self.collect_pipeline_arithmetic_masks(pipeline, out);
            }
        }
    }

    fn collect_pipeline_arithmetic_masks(&self, pipeline: &Pipeline, out: &mut Vec<SourceSpan>) {
        for command in &pipeline.seq {
            self.collect_command_arithmetic_masks(command, out);
        }
    }

    fn collect_command_arithmetic_masks(&self, command: &Command, out: &mut Vec<SourceSpan>) {
        match command {
            Command::Simple(_) | Command::ExtendedTest(_, _) => {}
            Command::Compound(compound, _)
            | Command::Function(FunctionDefinition {
                body: FunctionBody(compound, _),
                ..
            }) => self.collect_compound_arithmetic_masks(compound, out),
        }
    }

    fn collect_compound_arithmetic_masks(
        &self,
        compound: &CompoundCommand,
        out: &mut Vec<SourceSpan>,
    ) {
        match compound {
            CompoundCommand::Arithmetic(_) => {
                if let Some(extent) = self.extent_of(compound) {
                    out.push(extent.span);
                }
            }
            CompoundCommand::ArithmeticForClause(arith_for) => {
                if let Some(for_extent) = self.extent_of(compound) {
                    let header_end = self
                        .find_keyword_start_after(for_extent.span.start, "do")
                        .unwrap_or(for_extent.span.end);
                    out.push(SourceSpan::new(for_extent.span.start, header_end));
                }
                self.collect_list_arithmetic_masks(&arith_for.body.list, out);
            }
            CompoundCommand::Subshell(SubshellCommand { list, .. }) => {
                self.collect_list_arithmetic_masks(list, out);
            }
            CompoundCommand::BraceGroup(brace) => {
                self.collect_list_arithmetic_masks(&brace.list, out);
            }
            CompoundCommand::ForClause(ForClauseCommand { body, .. }) => {
                self.collect_list_arithmetic_masks(&body.list, out);
            }
            CompoundCommand::CaseClause(CaseClauseCommand { cases, .. }) => {
                for case_item in cases {
                    if let Some(case_commands) = &case_item.cmd {
                        self.collect_list_arithmetic_masks(case_commands, out);
                    }
                }
            }
            CompoundCommand::IfClause(if_clause) => {
                self.collect_list_arithmetic_masks(&if_clause.condition, out);
                self.collect_list_arithmetic_masks(&if_clause.then, out);
                if let Some(elses) = &if_clause.elses {
                    for else_clause in elses {
                        if let Some(cond) = &else_clause.condition {
                            self.collect_list_arithmetic_masks(cond, out);
                        }
                        self.collect_list_arithmetic_masks(&else_clause.body, out);
                    }
                }
            }
            CompoundCommand::WhileClause(WhileOrUntilClauseCommand(condition, body, _))
            | CompoundCommand::UntilClause(WhileOrUntilClauseCommand(condition, body, _)) => {
                self.collect_list_arithmetic_masks(condition, out);
                self.collect_list_arithmetic_masks(&body.list, out);
            }
            CompoundCommand::Coprocess(coprocess) => {
                self.collect_command_arithmetic_masks(&coprocess.body, out);
            }
        }
    }

    fn find_keyword_start_after(&self, after: usize, keyword: &str) -> Option<usize> {
        self.tokens
            .iter()
            .zip(&self.token_spans)
            .find_map(|(token, &span)| {
                (span.start >= after && matches!(token, Token::Word(word, _) if word == keyword))
                    .then_some(span.start)
            })
    }

    fn compound_list_extent(&self, list: &CompoundList) -> Option<LoweredExtent> {
        let mut extent = None;
        for CompoundListItem(and_or, _) in &list.0 {
            extent = hull_extent(extent, self.and_or_list_extent(and_or));
        }
        extent
    }

    fn and_or_list_extent(&self, and_or: &AndOrList) -> Option<LoweredExtent> {
        let mut extent = self.pipeline_node_extent(&and_or.first);
        for item in &and_or.additional {
            let next_pipeline = match item {
                AndOr::And(pipeline) | AndOr::Or(pipeline) => pipeline,
            };
            extent = hull_extent(extent, self.pipeline_node_extent(next_pipeline));
        }
        extent
    }

    fn pipeline_node_extent(&self, pipeline: &Pipeline) -> Option<LoweredExtent> {
        let mut extent = pipeline
            .timed
            .as_ref()
            .and_then(|timed| self.extent_of(timed));
        for command in &pipeline.seq {
            extent = hull_extent(extent, self.command_extent(command));
        }
        if let Some(current) = &mut extent {
            current.span = self.extend_leading_bangs_left(current.span);
        }
        extent
    }

    fn extend_leading_bangs_left(&self, mut span: SourceSpan) -> SourceSpan {
        let Some(start_index) = self.token_spans.iter().position(|token_span| {
            token_span.start == span.start && token_span.start != token_span.end
        }) else {
            return span;
        };
        for (token, &token_span) in self.tokens[..start_index]
            .iter()
            .zip(&self.token_spans[..start_index])
            .rev()
        {
            if token_span.start == token_span.end {
                continue;
            }
            if matches!(token, Token::Word(word, _) if word == "!") {
                span = span.hull(token_span);
            } else {
                break;
            }
        }
        span
    }

    fn command_extent(&self, command: &Command) -> Option<LoweredExtent> {
        match command {
            Command::Simple(simple) => self.simple_command_extent(simple),
            Command::Compound(compound, redirects) => hull_extent(
                self.compound_command_extent(compound),
                self.redirect_list_extent(redirects.as_ref()),
            ),
            Command::Function(FunctionDefinition {
                fname,
                body: FunctionBody(compound, redirects),
                ..
            }) => {
                let name_extent = self
                    .extent_of(fname)
                    .map(|fname_extent| self.extend_function_keyword_left(fname_extent));
                let body_extent = self.compound_command_extent(compound);
                let redirect_extent = self.redirect_list_extent(redirects.as_ref());
                hull_extent(hull_extent(name_extent, body_extent), redirect_extent)
            }
            Command::ExtendedTest(expression, redirects) => hull_extent(
                self.extent_of(expression),
                self.redirect_list_extent(redirects.as_ref()),
            ),
        }
    }

    fn compound_command_extent(&self, compound: &CompoundCommand) -> Option<LoweredExtent> {
        let ast_extent = self.extent_of(compound);
        let child_extent = match compound {
            CompoundCommand::Subshell(SubshellCommand { list, .. }) => {
                self.compound_list_extent(list)
            }
            CompoundCommand::BraceGroup(brace) => self.compound_list_extent(&brace.list),
            CompoundCommand::ForClause(ForClauseCommand { body, .. }) => {
                self.compound_list_extent(&body.list)
            }
            CompoundCommand::CaseClause(case_clause) => self.case_clause_extent(case_clause),
            CompoundCommand::IfClause(if_clause) => {
                return self
                    .close_if_clause(hull_extent(ast_extent, self.if_clause_extent(if_clause)));
            }
            CompoundCommand::WhileClause(WhileOrUntilClauseCommand(condition, body, _))
            | CompoundCommand::UntilClause(WhileOrUntilClauseCommand(condition, body, _)) => {
                hull_extent(
                    self.compound_list_extent(condition),
                    self.compound_list_extent(&body.list),
                )
            }
            CompoundCommand::ArithmeticForClause(arith_for) => {
                self.compound_list_extent(&arith_for.body.list)
            }
            CompoundCommand::Coprocess(coprocess) => self.command_extent(&coprocess.body),
            CompoundCommand::Arithmetic(_) => None,
        };
        hull_extent(ast_extent, child_extent)
    }

    fn case_clause_extent(
        &self,
        CaseClauseCommand { cases, .. }: &CaseClauseCommand,
    ) -> Option<LoweredExtent> {
        let mut extent = None;
        for case_item in cases {
            if let Some(case_commands) = &case_item.cmd {
                extent = hull_extent(extent, self.compound_list_extent(case_commands));
            }
        }
        extent
    }

    fn if_clause_extent(
        &self,
        IfClauseCommand {
            condition,
            then,
            elses,
            ..
        }: &IfClauseCommand,
    ) -> Option<LoweredExtent> {
        let mut extent = hull_extent(
            self.compound_list_extent(condition),
            self.compound_list_extent(then),
        );
        if let Some(else_clauses) = elses {
            for else_clause in else_clauses {
                if let Some(else_condition) = &else_clause.condition {
                    extent = hull_extent(extent, self.compound_list_extent(else_condition));
                }
                extent = hull_extent(extent, self.compound_list_extent(&else_clause.body));
            }
        }
        extent
    }

    fn simple_command_extent(&self, simple: &SimpleCommand) -> Option<LoweredExtent> {
        let mut extent = simple
            .word_or_name
            .as_ref()
            .and_then(|word| self.extent_of(word));
        for item in simple
            .prefix
            .iter()
            .flat_map(|prefix| prefix.0.iter())
            .chain(simple.suffix.iter().flat_map(|suffix| suffix.0.iter()))
        {
            let item_extent = match item {
                CommandPrefixOrSuffixItem::Word(word)
                | CommandPrefixOrSuffixItem::AssignmentWord(_, word) => self.extent_of(word),
                CommandPrefixOrSuffixItem::IoRedirect(redirect) => self.redirect_extent(redirect),
                CommandPrefixOrSuffixItem::ProcessSubstitution(_, subshell) => {
                    Some(self.process_substitution_extent(subshell))
                }
            };
            extent = hull_extent(extent, item_extent);
        }
        extent
    }

    fn redirect_list_extent(&self, redirects: Option<&RedirectList>) -> Option<LoweredExtent> {
        let mut extent = None;
        if let Some(RedirectList(list)) = redirects {
            for redirect in list {
                extent = hull_extent(extent, self.redirect_extent(redirect));
            }
        }
        extent
    }

    fn redirect_extent(&self, io_redirect: &IoRedirect) -> Option<LoweredExtent> {
        match io_redirect {
            IoRedirect::File(raw_fd, _, target) => {
                self.file_redirect_extent(raw_fd.is_some(), target)
            }
            IoRedirect::OutputAndError(word, _) => {
                let word_span = self.optional_word_span(word)?;
                let span = self.extend_redirect_span_left(word_span, false);
                Some(self.extent_for_span(span))
            }
            IoRedirect::HereString(raw_fd, word) => {
                let word_span = self.optional_word_span(word)?;
                let span = self.extend_redirect_span_left(word_span, raw_fd.is_some());
                Some(self.extent_for_span(span))
            }
            IoRedirect::HereDocument(raw_fd, IoHereDocument { here_end, doc, .. }) => {
                Some(self.heredoc_extent(raw_fd.is_some(), here_end, doc))
            }
        }
    }

    fn file_redirect_extent(
        &self,
        has_explicit_fd: bool,
        target: &IoFileRedirectTarget,
    ) -> Option<LoweredExtent> {
        match target {
            IoFileRedirectTarget::Filename(word) | IoFileRedirectTarget::Duplicate(word) => {
                let word_span = self.optional_word_span(word)?;
                let span = self.extend_redirect_span_left(word_span, has_explicit_fd);
                Some(self.extent_for_span(span))
            }
            IoFileRedirectTarget::ProcessSubstitution(_, subshell) => {
                let inner = self.process_substitution_extent(subshell);
                let span = self.extend_redirect_span_left(inner.span, has_explicit_fd);
                Some(self.extent_for_span(span).hull(inner))
            }
            // Synthesized by brush_parser for `|&` pipelines; not a source-level redirect.
            IoFileRedirectTarget::Fd(_) => None,
        }
    }

    fn process_substitution_extent(&self, subshell: &SubshellCommand) -> LoweredExtent {
        let mut span = self
            .char_offsets
            .map_trimmed_span(self.source, &subshell.loc);
        let sub_start_index = self
            .sorted_token_spans
            .partition_point(|token_span| token_span.start < span.start);
        if let Some(op_span) = sub_start_index
            .checked_sub(1)
            .map(|op_index| self.sorted_token_spans[op_index])
            .filter(|op_span| op_span.end == span.start)
        {
            span.start = op_span.start;
        }
        let outer = self.extent_for_span(span);
        self.compound_list_extent(&subshell.list)
            .map_or(outer, |inner| outer.hull(inner))
    }

    fn heredoc_extent(
        &self,
        has_explicit_fd: bool,
        here_end: &Word,
        document: &Word,
    ) -> LoweredExtent {
        let geometry = self.heredoc_geometry(has_explicit_fd, here_end, document);
        let mut end_token = self.extent_for_span(geometry.header_span).end_token;
        if let Some(raw_end) = geometry.raw_doc_end
            && let Some(&doc_end_token) = self.end_byte_to_next_token().get(&raw_end)
        {
            end_token = end_token.max(doc_end_token);
        }
        LoweredExtent {
            span: geometry.spans.redirect_span,
            end_token,
        }
    }

    /// Extends an `IfClause` extent past its final body statement to its closing `fi` token in
    /// parser token-stream order (working around `brush-parser`'s `IfClauseCommand::loc` ending at
    /// `if` instead of `fi`).
    fn close_if_clause(&self, extent: Option<LoweredExtent>) -> Option<LoweredExtent> {
        let mut current = extent?;
        let tokens_and_spans = self
            .tokens
            .iter()
            .zip(&self.token_spans)
            .enumerate()
            .skip(current.end_token);
        for (token_index, (token, &token_span)) in tokens_and_spans {
            if token_span.start == token_span.end {
                continue;
            }
            match token {
                Token::Operator(operator, _)
                    if matches!(operator.as_str(), ";" | "&" | "\n" | "&&" | "||") => {}
                Token::Word(word, _) if matches!(word.as_str(), "!" | "then" | "elif" | "else") => {
                }
                Token::Word(word, _) if word == "fi" => {
                    current = current.hull(LoweredExtent {
                        span: token_span,
                        end_token: token_index + 1,
                    });
                    break;
                }
                _ => break,
            }
        }
        Some(current)
    }

    fn extend_function_keyword_left(&self, mut extent: LoweredExtent) -> LoweredExtent {
        if let Some(fname_index) = extent.end_token.checked_sub(1)
            && let Some(previous_index) = fname_index.checked_sub(1)
            && matches!(
                self.tokens.get(previous_index),
                Some(Token::Word(word, _)) if word == "function"
            )
            && let Some(&keyword_span) = self.token_spans.get(previous_index)
        {
            extent.span = extent.span.hull(keyword_span);
        }
        extent
    }

    fn heredoc_geometry(
        &self,
        has_explicit_fd: bool,
        here_end: &Word,
        document: &Word,
    ) -> HeredocGeometry {
        let end_span = self.word_span(here_end);
        let header_span = self.extend_redirect_span_left(end_span, has_explicit_fd);
        let doc_local_span = document
            .location()
            .map(|location| self.char_offsets.map_local_span(&location));
        let raw_doc_end = doc_local_span
            .filter(|span| span.end > span.start)
            .map(|span| self.char_offsets.shift_local_span(span).end);
        let doc_span = doc_local_span
            .map(|local| {
                self.char_offsets
                    .shift_local_span(trim_trailing_newline(self.source, local))
            })
            .filter(|span| span.end > span.start);
        let target_span = doc_span.map_or(end_span, |body_span| end_span.hull(body_span));
        let redirect_span = doc_span.map_or(header_span, |body_span| header_span.hull(body_span));
        HeredocGeometry {
            spans: HeredocSpans {
                redirect_span,
                target_span,
            },
            header_span,
            raw_doc_end,
        }
    }

    fn optional_word_span(&self, word: &Word) -> Option<SourceSpan> {
        let location = word.location()?;
        Some(self.char_offsets.map_trimmed_span(self.source, &location))
    }

    fn extent_of<T: SourceLocation>(&self, node: &T) -> Option<LoweredExtent> {
        let brush_span = node.location()?;
        let span = self.char_offsets.map_trimmed_span(self.source, &brush_span);
        Some(self.extent_for_span(span))
    }

    fn extent_for_span(&self, span: SourceSpan) -> LoweredExtent {
        let end_token = self
            .end_byte_to_next_token()
            .get(&span.end)
            .copied()
            .unwrap_or(0);
        LoweredExtent { span, end_token }
    }

    fn end_byte_to_next_token(&self) -> &HashMap<usize, usize> {
        self.end_byte_to_next_token.get_or_init(|| {
            let mut map = HashMap::with_capacity(self.token_spans.len());
            for (index, token) in self.tokens.iter().enumerate() {
                let local_span = self.char_offsets.map_local_span(token.location());
                if local_span.end > local_span.start {
                    let shifted_end = self.char_offsets.shift_local_span(local_span).end;
                    map.insert(shifted_end, index + 1);
                }
            }
            map
        })
    }
}

/// Source spans recovered for a scalar variable assignment.
pub(super) struct ScalarAssignmentSpans {
    pub(super) full_span: SourceSpan,
    pub(super) value_span: SourceSpan,
}

/// Source spans and inner element words recovered for an array variable assignment.
pub(super) struct ArrayAssignmentSpans<'idx> {
    pub(super) full_span: SourceSpan,
    pub(super) value_span: SourceSpan,
    pub(super) element_words: Vec<ArrayElementWord<'idx>>,
}

/// A top-level word token inside an array variable assignment (`ARR=(...)`).
pub(super) struct ArrayElementWord<'idx> {
    pub(super) text: &'idx str,
    pub(super) span: SourceSpan,
}

/// Source spans recovered for a here-document redirection (`redirect_span`) and its delimiter/body
/// (`target_span`).
pub(super) struct HeredocSpans {
    pub(super) redirect_span: SourceSpan,
    pub(super) target_span: SourceSpan,
}

struct HeredocGeometry {
    spans: HeredocSpans,
    header_span: SourceSpan,
    raw_doc_end: Option<usize>,
}

/// Lowered byte span and exclusive end index into [`AstSpanIndex::tokens`].
#[derive(Clone, Copy)]
struct LoweredExtent {
    span: SourceSpan,
    end_token: usize,
}

impl LoweredExtent {
    fn hull(self, other: Self) -> Self {
        Self {
            span: self.span.hull(other.span),
            end_token: self.end_token.max(other.end_token),
        }
    }
}

fn hull_extent(left: Option<LoweredExtent>, right: Option<LoweredExtent>) -> Option<LoweredExtent> {
    match (left, right) {
        (Some(first), Some(second)) => Some(first.hull(second)),
        (Some(single), None) | (None, Some(single)) => Some(single),
        (None, None) => None,
    }
}

fn assignment_value_span(name: &str, full_word: &Word, full_span: SourceSpan) -> SourceSpan {
    let value_offset = full_word
        .value
        .strip_prefix(name)
        .and_then(|after_name| after_name.find('='))
        .map_or(0, |index| name.len() + index + 1);
    SourceSpan::new(
        (full_span.start + value_offset).min(full_span.end),
        full_span.end,
    )
}

fn collect_gap_comments(source: &str, start: usize, end: usize, out: &mut Vec<SourceSpan>) {
    let Some(gap) = source.get(start..end) else {
        return;
    };
    let mut line_start = start;
    for raw_line in gap.split('\n') {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        let trimmed = line.trim_start_matches([' ', '\t']);
        if trimmed.starts_with('#') {
            let hash_offset = line_start + (line.len() - trimmed.len());
            out.push(SourceSpan::new(hash_offset, line_start + line.len()));
        }
        line_start += raw_line.len() + 1;
    }
}

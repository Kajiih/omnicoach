# Declaration Lookups via Text Search: 04 Design

> **Status: NOT IMPLEMENTED — DROPPED AT VALIDATION.** Both `graph find --body` (v1) and `declaration-body-text-search` failed offline gates G3, G4, and G5 in [03_validation.md](03_validation.md) and are recorded in [not_pursued_rules.md](../not_pursued_rules.md). Kept as design context if the graph indexing and trivia triggers are met later.

This document designs the `declaration-body-text-search` command rule and the `omnicoach graph find --body` option it depends on. Scope and evidence are in [01_understand.md](01_understand.md); sources are in [02_references.md](02_references.md).

## 1. First-Principles Analysis ([rule_design_guide.md](../rule_design_guide.md) §7)

1. **Intent.** The agent wants a declaration in Python or Rust code: where it is (locate), what it contains (read its body), or which declarations a file holds (list).
2. **Pit of success.** Each intent needs its own tool, and only one intent has a clear win over text search today:
   - *Read a body*: a fixed `-A N` rarely matches the body (§2), and agents re-read: after up to 33% of body reads (16 of 48), one of the next three tool calls reads the same file again. `graph` knows each declaration's span, but `find` prints only the span, so reading still takes a second call. **This is the gap to close** (D2).
   - *Locate without the body*: `rg` returns one line in about 10 ms; `graph find` returns up to 20 ranked entries in about 1.5 s. A denied call buys little here.
   - *Locate several names*: one `rg` alternation becomes one `find` per name (up to 14 in the corpus), which is strictly worse until `find` accepts several patterns.
   - *List a file's declarations*: served by `graph <file> --depth full`, but it has a different harm and fix, so it is a separate rule if it is ever built ([rule_design_guide.md](../rule_design_guide.md) §1).
3. **Abstraction.** The rule keys on a **body read expressed as a text search**: a `rg`/`grep` invocation whose pattern is exactly one named declaration and which prints lines after the match, over Python or Rust files named on the command line. Keyword presence alone is the wrong abstraction: it would also match the mixed searches that 01_understand.md N1 excludes.
4. **Exceptions as evidence.**
   - *Unbounded `--body` output.* `find` is a ranked fuzzy search (case-insensitive exact name, name prefix, qualified substring, file-path substring, signature substring). Printing bodies for every shown match would print 538 unrelated lines for `fn render\(` in `src/`, and even case-insensitive exact matching prints `class Config` for `def config`. The right semantics: bodies only for declarations whose name equals the pattern case-sensitively (D2).
   - *Kinds `graph find` does not index* return no named declaration: members of `impl Trait for Type` blocks, trait items, items in inline `mod` blocks (including `#[cfg(test)]` test modules), nested and `extern` functions, Python nested and conditional definitions (`if TYPE_CHECKING:`, `try:`), and declarations inside string fixtures. The command alone cannot tell these apart, so they cannot be excluded syntactically. `find --body` says so explicitly instead of degrading silently (D2), and the gap is a deferred `graph` change (§4). Rust names starting with `test_` are excluded, since they are test functions by convention.
   - *Lines before the declaration.* `-B` and `-C` print decorators, attributes, and doc comments (`@dataclasses.dataclass(frozen=True)`, `#[derive(...)]`), which carry meaning; `graph` spans start at the declaration line. Widening spans to include leading trivia is a `graph`-wide change (LSP 3.17 distinguishes `DocumentSymbol.range` from `selectionRange`), not a `--body` special case ([ADR 012](../decisions/012_module_placement_by_abstraction.md) P6). v1 requires `-A` alone, where the suggestion prints the same starting line as the agent's search.
   - *Directory operands* drive most of the remaining complexity (language filters, scoping relative to the working directory, monorepo cost) and contribute 2 of the 31 body-read successes in the replay. v1 admits file operands only.
5. **Redesign.** A `find --body` that prints the declarations named exactly like the pattern, plus a rule that recognizes one narrow, unambiguous shape.

## 2. Evidence and Cost

The final shape (D3, D4) matches 38 distinct searches (44 commands, counting repeats) in 23 conversations over 30 days. Replaying each suggestion today with the current `graph find` (names whose declaration `rg` no longer finds are counted as drift):

| Outcome | Searches |
| :--- | ---: |
| Suggestion returns the declaration | 19 |
| Suggestion returns no named declaration | 0 |
| Code drifted since the command ran | 9 |
| Relative path in an unknown workspace (no working directory in transcripts) | 10 |

Comparing each agent's `-A N` window with the real span of the 19 replayed declarations: the window cut the body short 4 times (`PolynomialDecay`: 43 of 150 lines; `launch_wave`: 36 of 62), overran it by more than 5 lines 14 times (`parse_assignment_word`: 46 lines for a 5-line function), and fit once. The spans total 474 lines against 613 printed by the agents.

**Cost.** A command rule denies the call, so the first body read in a conversation costs two calls (the denied search, then `find --body`) instead of one plus an occasional re-read. The rule is justified on output precision, not call count: the agent gets the whole declaration and nothing else. A non-blocking delivery that lets the original search run while attaching the suggestion would remove that cost; it needs its own hook design (§4).

## 3. Decisions

### D1. Rule identity and message

- **Name:** `declaration-body-text-search` (the flagged construct, per [naming_and_message_style_guide.md](../naming_and_message_style_guide.md) §1). **Topic:** `Topic::TOOL_CHOICE`, like `shell-file-read`.
- **Summary:** ``Text search `{program}` reads the declaration `{symbol}` through a fixed line count.``
- **Rationale:** ``A fixed line count cuts a body short or runs past its end into unrelated code.``
- **Suggestion:** ``Run `{replacement}` to print the source of each declaration named `{symbol}`.``, where `{replacement}` is `omnicoach graph find --body <symbol> <files>` with shell-quoted operands.
- `{symbol}` (a declaration name looked up by a command) is a new placeholder, added to the naming guide §3 and its vocabulary test in the same change.

### D2. `graph find --body`

- Under each shown match whose name equals the pattern case-sensitively, print the source lines of its span with a `{line}:` gutter. The name is the unqualified last `::` segment, as `find` already ranks it, so methods (`Type::method`) match their bare name. Other matches print as today.
- When no match at all (shown or beyond `--limit`) has that name, print one line instead of bodies: no declaration named `<pattern>` is indexed, followed by the kinds `find` does not index and a pointer to reading the file directly. The ranked entries still follow.
- The printed lines are the span `graph` already reports: from the line holding `def`/`class`/`fn`/`struct`/`enum`/`trait` to the end of the body. Python decorators, Rust attributes, and Rust `///` doc comments precede the span and are not printed, as with `rg -A` starting at the declaration line; Python docstrings are inside the span. Class and trait bodies print whole (the longest replayed span is 150 lines), because a body read of a class asks for the class. The help text states all of this.
- `find` already holds each file's source next to each declaration's span (`LanguageQueryIndex::sources_by_file`), so the change is local to `code_lint::graph::query` and the `GraphFindArgs` CLI struct.

### D3. Recognized invocation

- **Programs:** `rg`, `grep`, `egrep`, each with a rule-local closed-world `StrictCliSpec` (like `CAT_SPEC` in `shell_file_read.rs`); any option outside the spec makes the rule silent.
- **Required:** `-A N` or `--after-context N`.
- **Admitted:** `-n`, `-H`, `--no-heading`, `--line-number`, `-w`, `grep -r`/`-R`, `grep -E`/`-F`, `rg -F`, and `-e`/`--regexp` with a single pattern.
- **Silent:** `-B`, `-C`, `--context`, `-i`, any other option, redirected output, piped input, and `git grep` (§4).
- **Operands:** one or more static file operands, each ending in `.py` or `.rs`, with no glob characters and no leading `~`.

### D4. Declaration pattern (`DeclarationLookup`)

- The pattern must be exactly one named atom: optional `^` or leading-whitespace class, optional `pub`, `pub(crate)`, or `pub\(crate\)`, optional `async`, a keyword, whitespace, an identifier, and an optional terminator (`(`, `\(`, `\b`, `<`, `:`, `{`). Any `|` (alternation in `rg` and ERE, `\|` in GNU BRE) makes the rule silent, which removes the need to model regex dialects.
- **Keywords:** `fn`, `struct`, `enum`, `trait` (Rust) and `def`, `class` (Python). `type`, `const`, and `static` are excluded: `find` does not index type aliases and constants, and `static mut X` and `const fn f` would misparse.
- **Language consistency:** Rust keywords require every operand to end in `.rs`, Python keywords `.py`. This rejects Python `class` fixtures inside Rust test files.
- **Excluded names:** Rust identifiers starting with `test_`.
- The type owns the replacement it renders (including shell quoting), so unit tests and mutation testing cover the exact command the agent sees, and one test parses each rendered replacement with the `omnicoach` clap `Cli` so it cannot drift from the CLI.

### D5. Placement ([ADR 012](../decisions/012_module_placement_by_abstraction.md))

- `src/command_lint/rules/declaration_body_text_search.rs` owns the `rg`/`grep` specs and `DeclarationLookup`. The admitted option subset is this rule's policy (ADR 012 P7), not a general `rg` schema, so it stays in the rule.
- No change to `command_lint::command`: `InterceptedCommand`, `CommandArg`, and `StrictCliSpec` suffice. Analyzing the content of a pattern argument is domain analysis of a word, not shell parsing, so ADR 015 P5 holds.
- Like `rg -A`, `find --body` prints file contents through the shell rather than the harness's file-read tool. It is no worse than the command it replaces on that axis (`shell-file-read`'s concern), and it reads exactly the declaration.

### D6. Known problems (`RuleDoc::known_problems`)

Mixed text-and-declaration searches, history and piped input, directory operands, `-B`/`-C` searches, and the kinds `find` does not index (D2), for which `--body` prints the not-indexed notice instead of a body.

## 4. Deferred Options and Triggers

| Option | Trigger |
| :--- | :--- |
| Non-blocking delivery for command rules (run the search, attach the suggestion through the hook's warning channel, as file edits already do) | A hook design for advisory command diagnostics; it would remove the denied-call cost and could revive locate-without-body. |
| Locate without a body (no context flags) | Non-blocking delivery exists, or `find` becomes cheaper than a denied call plus 1.5 s. |
| Several names | `find` accepts several patterns. |
| Listing declarations (`graph <file> --depth full`) as a separate rule | A listing-specific harm is shown in transcripts (7 listings in 30 days today). |
| Leading decorators, attributes, and doc comments in `graph` spans (LSP `range` vs `selectionRange`), then admitting `-B`/`-C` | Any `graph` consumer needs leading trivia; 8 of the 19 replayed declarations have some. |
| Directory operands and language filters | Directory body reads grow beyond the 2 replay successes in 30 days, with a scoping design for monorepo clients (one monorepo directory took 12.5 s cold). |
| `git grep` on the working tree | Comparable volume to `rg` (about 4 working-tree searches in 30 days). |
| Indexing trait-impl members, trait items, inline-module items, test code, and nested or conditional definitions in `graph find` | Any rule or user relies on exact lookups of those kinds; the not-indexed notice then fires less. |

## 5. Plan

Each task runs Audit, RED, GREEN, Verify (`cargo fmt`, `cargo clippy --workspace --all-targets`, `cargo test --workspace`, `omnicoach code`), then diff-scoped `cargo mutants`.

1. **`graph find --body`:** RED tests on `run_find_query` output for one Python and one Rust named match, a method matched by its bare name, a case-only match printing no body, several same-named declarations, and the not-indexed notice; GREEN in `query.rs` and `cli.rs`.
2. **Rule skeleton:** declaration, `RuleDoc` with examples and known problems, registration, `{symbol}` placeholder and vocabulary test, CLI snapshots.
3. **`DeclarationLookup`:** unit tests over named atoms, keywords, terminators, alternation rejection, shell quoting, and rendered replacements parsed by the clap `Cli`.
4. **Invocation and operands:** `command_rule_test!` pass and fail cases drawn from the corpus, including each false-positive class in 01_understand.md and the shapes excluded above.

Commits: (1) `feat(graph): add find --body for named declarations`; (2) `feat(command_lint): add declaration-body-text-search rule`, which also updates ROADMAP.md.

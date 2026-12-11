# Declaration Lookups via Text Search: 02 References

This document records the sources that shaped the design in [04_design.md](04_design.md) and what each establishes. Scope and evidence are in [01_understand.md](01_understand.md).

## 1. External References

| Source | What it establishes for this rule |
| :--- | :--- |
| [SWE-agent (Yang et al. 2024), arXiv:2405.15793](https://arxiv.org/abs/2405.15793), §5.1 and §A.1 | Shell `grep`/`find` flood agents with irrelevant lines and inconsistent formats; purpose-built search commands with concise, capped output raise solve rates. Supports steering to a compact structured tool. |
| [LocAgent (Chen et al. 2025), arXiv:2503.09089](https://arxiv.org/abs/2503.09089), §3.2 | Reduces code navigation to three tools, one of which (RetrieveEntity) returns an entity's full code by identifier. Precedent for a body option on `graph find`, so that locating and reading a declaration is one call. |
| [Language Server Protocol 3.17](https://microsoft.github.io/language-server-protocol/specifications/lsp/3.17/specification/), `workspace/symbol` and `textDocument/documentSymbol` | The standard split between a project-wide symbol query and a per-document symbol list. Maps to `graph find` (locate) and `graph <file>` (list). |
| [Aider repository map](https://aider.chat/docs/repomap.html) | A per-file list of key symbols with signatures, ranked within a token budget: the listing intent served structurally. |
| [Serena tools](https://oraios.github.io/serena/01-about/035_tools.html) | Symbol tools (`find_symbol`, `get_symbols_overview`) sit next to a regex search tool rather than replacing it, and LSP-backed declaration lookup in external dependencies "will generally not work". Supports keeping mixed searches on `rg` (N1) and treating dependency sources with care (Q2). |
| [Claude Code code intelligence](https://code.claude.com/docs/en/plugins/code-intelligence.md) | Harnesses steer agents by *offering* a symbol tool; none found lints `grep` commands to redirect them, so no prior art exists for the message itself. |
| [Sourcegraph query syntax](https://sourcegraph.com/docs/code-search/queries), symbol search | `type:symbol` supports regex, anchors, and kind filters, which `graph find` lacks. Bounds what the rule may translate: a bare name, not a regex. |

## 2. Internal References

| Reference | Relevance |
| :--- | :--- |
| [ADR 015](../decisions/015_command_coaching_scope.md) | P2 (interpret only as far as needed), P3 (silent when unsure), P4 (no launcher unwrapping), P5 (rules never parse shell text by hand). |
| [rule_design_guide.md](../rule_design_guide.md) §7 | The intent, pit-of-success, abstraction, exceptions, redesign method applied in 04_design.md §1. |
| [naming_and_message_style_guide.md](../naming_and_message_style_guide.md) | Rule naming and message form. |
| [shell_file_read.rs](../../../src/command_lint/rules/shell_file_read.rs) | Model for rule-local `StrictCliSpec`s (`CAT_SPEC`, `HEAD_TAIL_SPEC`) and for analyzing an argument's content (`sed -n` scripts) without parsing shell text. |
| [graph/query.rs](../../../src/code_lint/graph/query.rs) | `graph find` matches one literal substring against declaration names and signatures, ranks matches, and already holds each file's source (`LanguageQueryIndex::sources_by_file`) next to each declaration's span. |

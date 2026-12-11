# Declaration Lookups via Text Search: 01 Understand

This document scopes a command-coaching rule that steers agents from `rg`/`grep` declaration lookups to `omnicoach graph`. It is the first design document under Prioritized Next Steps #1 in [ROADMAP.md](../../../ROADMAP.md) ("Command Coaching Rules from First Principles"), and it follows [ADR 015](../decisions/015_command_coaching_scope.md) and the method in [rule_design_guide.md](../rule_design_guide.md) §7.

## 1. Problem

Agents working in Python and Rust code look up declarations with text search:

```text
rg --line-number 'fn render\(' src/
rg -n 'fn lexical_normalize|fn is_rooted_path' src/
grep -nE '^class |^def ' experimental/.../variance_report_test.py
rg -n "fn assert_command_documented_examples" -A 45 src/test_utils.rs
```

`omnicoach graph` answers the same questions structurally: `graph find <pattern> [paths]` lists matching declarations with their span (`file:start..end`), signature, and caller and callee counts; `graph <file>` lists every declaration of a file with its span. Text search matches lines, not declarations, so agents guess body length with `-A N` and reread when the guess is short, and a name prefix such as `fn render` also matches `fn render_all`.

## 2. Evidence

The evidence comes from every `run_command` call in the Jetski transcripts on one workstation between 2026-11-10 and 2026-12-10: 59,049 commands in 1,270 conversations, checked against the existing command rules first.

| Population | Segments | Conversations |
| :--- | ---: | ---: |
| `rg`/`grep` searches whose pattern contains a declaration keyword | 450 | 134 |
| Of those, patterns made only of declaration lookups (no plain-text alternatives) on confirmed Python or Rust targets | 115 | 58 |

The 115 pure lookups split by intent as follows:

| Intent | Segments | Reads the body with `-A`/`-C` |
| :--- | ---: | ---: |
| Locate one named declaration | 82 | 58 |
| Locate several named declarations (alternation) | 18 | 3 |
| Locate a family by name prefix (`fn parse_`) | 8 | 0 |
| List a file's declarations (keyword only) | 7 | 0 |

Mixed patterns, which combine declaration terms with plain text (`grep -n 'def \|threshold\|0\.5'`), are 47% of the keyword-bearing searches. They ask for text matches that `graph` cannot return.

## 3. Goals and Non-Goals

### Goals

- **G1. Steer pure declaration lookups to `omnicoach graph`** with a suggestion that, when run, returns the declaration the agent asked for. A suggestion that returns nothing teaches agents to ignore the rule (ADR 015 P3).
- **G2. Serve the dominant intent in one call.** Locating a declaration and reading its body is the largest intent (58 of 115), so the proper tool must return the body without a second call.
- **G3. Stay silent whenever the rule cannot be sure** that the search is a declaration lookup in a language `graph` supports, over a target `graph` can index quickly.

### Non-Goals

- **N1. Mixed text-and-declaration searches.** They ask for text matches; `rg` is the proper tool.
- **N2. Searches over history, diffs, or piped input** (`git grep <rev>`, `git show rev:f | grep`, `jj diff | grep`). `graph` reads the working tree only.
- **N3. Languages `graph` does not support** (Kotlin, Lean, TypeScript, proto, nix, nushell).
- **N4. Translating arbitrary regular expressions.** The rule recognizes a small grammar of declaration patterns and stays silent on anything else.
- **N5. Unwrapping launchers or pipelines** (`xargs grep`, `find -exec grep`), which ADR 015 P4 defers.

## 4. Decisions and Open Questions

- **D1. The rule keys on the *pattern* being purely a declaration query**, not on the presence of a declaration keyword. Keyword presence alone would flag the 47% of mixed searches (N1).
- **D2. Language is confirmed from the command itself** (file operand extensions consistent with the declaration keyword), never by probing the filesystem.
- **Q1. Body reads:** should `graph find` gain an option that prints each match's source, so G2 holds, or should the rule stay silent on `-A`/`-C` searches? *(Resolved in [04_design.md](04_design.md) D2: `find --body` for exact matches; v1 covers body reads only.)*
- **Q2. Target scope:** how should the rule treat directory operands, such as dependency crates under `~/.cargo/registry/src` (fast per crate, over three minutes for the whole registry)? *(Resolved in 04_design.md D3: file operands only; directories deferred.)*
- **Q3. Several names:** `graph find` takes one pattern. Should the suggestion list one `find` per name, or should `find` accept several patterns? *(Resolved in 04_design.md D4: silent on alternation; deferred until `find` accepts several patterns.)*
- **Q4. `git grep` on the working tree** (no revision operand): include it, or defer it? *(Resolved in 04_design.md §4: deferred.)*

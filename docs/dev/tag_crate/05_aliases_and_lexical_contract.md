# `tagonomy`: Per-Tag Alias Access & `Vocabulary`–`Expr` Lexical Contract

**Issues:** [#22](https://github.com/Kajiih/omnicoach/issues/22) (per-tag alias lookup), [#24](https://github.com/Kajiih/omnicoach/issues/24) (`Vocabulary`–`Expr` lexical contract and round-trip completeness).

## TL;DR

- **Per-tag aliases ([#22](https://github.com/Kajiih/omnicoach/issues/22))**: `TagRecord::Open` preserves runtime aliases alongside each tag and `Vocabulary::aliases(&self, id: TagId) -> impl ExactSizeIterator<Item = &str> + '_` yields alternative labels in declaration order (excluding the canonical label), restoring symmetry with `Tag::aliases()` and `OpenTagSpec::with_aliases` while keeping `TagInfo<'a>` `Copy` and zero-allocation.
- **Complete `Expr` lexical contract ([#24](https://github.com/Kajiih/omnicoach/issues/24))**: `Vocabulary` stays decoupled from query syntax (so natural labels like `"or"`, `"R&B"`, `"K-ON!"`, or `"foo bar"` remain valid taxonomy labels), while `Expr` is complete over **every** `Vocabulary` via double-quoted labels (`"..."` with the 5 fixed two-character escapes `\"`, `\\`, `\n`, `\r`, `\t`) in `Expr::parse`, minimal auto-quoting in `Expr::display` and `ExprWarning::display`, and `Expr::is_bare_label(&str) -> bool` as the single source of truth for consumers that enforce unquoted CLI slugs.
- **Explicit boundary**: Rejecting `Expr` keywords inside `VocabularyBuilder` is avoided (it would invert the `expr → vocabulary` dependency direction and break valid non-English and symbol labels). Partitioned-poset views ([#25](https://github.com/Kajiih/omnicoach/issues/25)) and post-`0.2` non-propagating links / punned metadata ([#23](https://github.com/Kajiih/omnicoach/issues/23)) remain separate research tracks.

---

## 1. Problem & Scope

### Goals

1. **Eliminate per-tag alias asymmetry ([#22](https://github.com/Kajiih/omnicoach/issues/22))**: Every other field supplied to `Tag` and `OpenTagSpec` (`label`, `group`, `description`, `scope_note`, `implies`) can be queried back by `TagId`. Direct per-tag alias lookup eliminates consumer reverse-index boilerplate (`BTreeMap<TagId, Vec<&str>>` over `Vocabulary::labels()`) and preserves declaration order.
2. **Guarantee `Expr` round-trip soundness ([#24](https://github.com/Kajiih/omnicoach/issues/24))**: For every `Vocabulary` and every normalized non-constant `Expr` (`Expr::Tag`, `Expr::ExplicitTag`, `Expr::Not`, `Expr::And`, `Expr::Or` without empty or constant leaves), `Expr::parse(&vocab, &expr.display(&vocab).to_string())` must succeed and produce the same `Expr`, regardless of what Unicode characters, spaces, operators, leading `=`, control characters, or English keywords appear in tag labels.
3. **Provide one source of truth for bare-token validation ([#24](https://github.com/Kajiih/omnicoach/issues/24))**: Consumers that deliberately restrict open tags to unquoted CLI-friendly tokens can query `Expr`'s exact bare-label rule without duplicating lexer logic.

### Explicit Non-Goals

| Non-Goal | Rationale |
| :--- | :--- |
| **Enforcing `Expr` lexer rules inside `VocabularyBuilder`** | Inverts module layering (`expr` depends on `vocabulary`, not vice versa) and leaks English query keywords (`and`, `or`, `not`) and operators (`&`, `!`, `(`, `)`) into taxonomy modeling (breaking valid labels such as French `"or"`, US state `"OR"`, `"R&B"`, `"D&D"`, `"K-ON!"`). |
| **Single-quoted `'...'` strings, Unicode `\u{...}` escapes, or regexes in `Expr`** | `Expr` matches exact tag labels, not regexes. Adding `'...'` breaks apostrophes in bare labels (`o'reilly`); `\u{...}` adds hex/brace/surrogate parser machinery when raw non-`"` non-`\` UTF-8 inside `"..."` is already lossless and unrecognized escapes remain reserved (`InvalidEscape`) for additive expansion later. |
| **Partitioned-poset views & coarse-to-fine subtree projection** | Separate research track ([#25](https://github.com/Kajiih/omnicoach/issues/25)); cross-group semantics are documented directly on the existing `Vocabulary` traversal methods. |
| **Non-propagating links & punned rich-tag metadata** | Separate post-`0.2` exploration track ([#23](https://github.com/Kajiih/omnicoach/issues/23)). |

---

## 2. State-of-the-Art Survey

Six primary specifications converge on the same separation of concerns: keep lexical labels unconstrained in the taxonomy/storage model, and make the query language complete via minimal double-quoting while preferring unquoted bare tokens for common identifiers.

| Reference | Bare vs. Quoted Separation | Escaping & Printer Policy | Takeaway for `tagonomy` |
| :--- | :--- | :--- | :--- |
| **Prometheus 3.0 PromQL** ([querying/basics.md](https://github.com/prometheus/prometheus/blob/main/docs/querying/basics.md)) | Separates storage/ingestion names from query syntax; keywords (`Inf`, `NaN`, `on`) are valid names queried in quotes (`{"Inf"}`). | Printer auto-quotes names outside bare syntax; exact code-point comparison with no silent case folding or Unicode normalization. | Never push query keywords into `Vocabulary`; auto-quote in `Expr::display` whenever `!Expr::is_bare_label(s)`. |
| **Jujutsu (`jj`)** ([revsets.md](https://github.com/jj-vcs/jj/blob/main/docs/revsets.md), [templates.md](https://github.com/jj-vcs/jj/blob/main/docs/templates.md)) | Bare symbols for ergonomic CLI usage; quotes prevent operator misparsing (`"x-"` vs. `x-`). | Explicit small escape table (`\"`, `\\`, `\t`, `\r`, `\n`, `\0`, `\e`, `\xHH`); unrecognized escapes fail loudly. | Reject invalid `\` escapes loudly (`InvalidEscape`) rather than silently dropping backslashes. |
| **TOML** ([toml.md](https://github.com/toml-lang/toml/blob/main/toml.md)) | Bare keys vs. quoted keys; quoted keys carry the exact same string grammar; best practice favors bare keys unless needed. | Escapes `\"`, `\\`, control chars, and Unicode scalar values (`\uHHHH`/`\UHHHHHHHH`); reserves all unknown escapes as errors. | Use one bare-label predicate (`Expr::is_bare_label`) shared by lexer, formatter, and strict CLI consumers. |
| **Notmuch / Xapian** ([notmuch-search-terms(7)](https://notmuchmail.org/manpages/notmuch-search-terms-7/)) | Double quotes protect boolean terms containing whitespace or syntax operators (`tag:"a tag"`). | Keeps bare boolean queries friction-free while ensuring no tag is unqueryable. | Supports `=label` and `="quoted label"` uniformly for explicit-only matching. |
| **W3C SKOS §5** ([skos-reference](https://www.w3.org/TR/skos-reference/)) | `prefLabel` and `altLabel` are per-concept properties over unrestricted Unicode literals, pairwise disjoint (S13). | Application-specific lexical conventions stay outside the core vocabulary schema. | Grounds both `Vocabulary::aliases(id)` (`altLabel` per concept) and keeping `Vocabulary` syntax-agnostic. |
| **IETF RFC 8259 §7 & §8.3** ([RFC 8259](https://www.rfc-editor.org/rfc/rfc8259.txt)) | Standard double-quoted string delimiters with exact post-unescape scalar equality. | Minimal single-character escapes (`\"`, `\\`, `\n`, `\r`, `\t`) handle quote, backslash, and line/tab formatting cleanly without UTF-16 surrogate complexity. | Adopt only the 5 fixed two-character escapes (`\"`, `\\`, `\n`, `\r`, `\t`) and reserve all other `\X` as `InvalidEscape` so future Unicode escapes stay strictly additive. |

---

## 3. Architecture & API Design

### Figure 1: `Expr` owns bare-vs-quoted syntax and round-trip completeness so `Vocabulary` stays decoupled from query keywords

```mermaid
flowchart LR
    subgraph EXPR["Query Syntax Layer (expr.rs)"]
        direction TB
        PRED["Expr::is_bare_label(&str)\nSingle source of truth for unquoted labels"]
        PARSE["Expr::parse(&vocab, input)\nBare tokens + double-quoted labels\n(=bare and =quoted)"]
        FMT["Expr::display & ExprWarning::display\nBare when is_bare_label(s),\nelse minimal escaped quotes"]
        PRED -. "bare token rule" .-> PARSE
        PRED -. "quote when false" .-> FMT
        PARSE <-->|"parse(display(e)) == Ok(e)"| FMT
    end

    subgraph VOCAB["Vocabulary Layer (vocabulary.rs)"]
        direction TB
        INPUT["Tag & OpenTagSpec\nlabel, aliases, implies, group,\ndescription, scope_note"]
        MODEL["TagRecord (Sealed | Open)\nPreserves per-tag aliases\nZero query-keyword coupling"]
        QUERY["Read APIs\ninfo(id), aliases(id),\nresolve(&str), labels()"]
        INPUT --> MODEL --> QUERY
    end

    EXPR -- "depends downward on" --> VOCAB

    style EXPR fill:#eef4ff,stroke:#4a76c5,stroke-width:1.5px,color:#1a1a1a
    style VOCAB fill:#f6faf6,stroke:#2e8540,stroke-width:1.5px,color:#1a1a1a
```

### 3.1 Per-Tag Alias Access ([#22](https://github.com/Kajiih/omnicoach/issues/22) — [vocabulary.rs](../../../crates/tagonomy/src/vocabulary.rs))

- **Per-tag storage and zero-allocation accessor:**
  - `TagRecord::Open` stores `aliases: Vec<Cow<'static, str>>` (populated in `VocabularyDraft::ingest_open_specs` and preserved across `Vocabulary::extend`), while `TagRecord::Sealed(Tag)` reuses `Tag::aliases(): &'static [&'static str]` at zero additional cost.
  - `Vocabulary::aliases(&self, id: TagId) -> impl ExactSizeIterator<Item = &str> + '_` checks ownership via `self.assert_owns(id)` (panicking on foreign `TagId`s) and delegates to `TagRecord::aliases`, returning a zero-allocation `ExactSizeIterator` matching `Vocabulary::tags()` and `Vocabulary::groups()`.
  - **Why a method on `Vocabulary` instead of a field on `TagInfo<'a>`:** `TagInfo<'a>` stays `Copy` and zero-allocation (`Vec<Cow<'static, str>>` cannot coerce to `&[&str]` without duplicating slices), and `Vocabulary` already separates flat fields (`info`) from per-tag relations (`direct_parents`, `direct_children`).
- **Ordering, structural equality, and future `hiddenLabel` compatibility:**
  - `Vocabulary::aliases(id)` yields alternative labels in **declaration order**, excluding the canonical label (matching `Tag::aliases()` and `Vocabulary::direct_parents(id)`). Duplicate aliases are rejected at build time (`VocabularyError::DuplicateLabel`).
  - Because `TagRecord::Open` stores `aliases`, `self.labels` is uniquely determined by `self.tags` across every construction and `extend` path (just like `children`, `closures`, and `strict_narrower`). `Vocabulary::PartialEq` compares `self.tags == other.tags` directly (without a redundant `self.labels` loop), making sealed and open alias-order equality symmetric with no unreachable branches.
  - If hidden search aliases (`skos:hiddenLabel`) are ever introduced later, `Vocabulary::aliases(id)` continues to return visible active aliases (`skos:altLabel`), keeping evolution strictly additive.

### 3.2 `Expr` Lexical Grammar & Round-Trip Completeness ([#24](https://github.com/Kajiih/omnicoach/issues/24) — [expr.rs](../../../crates/tagonomy/src/expr.rs))

- **Exact bare-label predicate (`Expr::is_bare_label`):**
  - `Expr::is_bare_label(label: &str) -> bool` is the public single source of truth for whether a label parses as a single unquoted tag identifier: `label` must be non-empty, must not start with `'='`, must contain only characters where `!is_whitespace() && !is_control() && !matches!(c, '(' | ')' | '!' | '&' | '|' | '"')`, and must not be an ASCII case-insensitive boolean keyword (`and`, `or`, `not`).
  - `Expr::is_bare_label` and `tokenize` share the same internal `is_ident_char` and `const fn keyword_kind` helpers in [expr.rs](../../../crates/tagonomy/src/expr.rs), enforcing an exact **bijection**: `tokenize(s)` produces a single unquoted `TokenKind::Ident` equal to `s` **if and only if** `Expr::is_bare_label(s)` is `true`.
  - In `tokenize`, `character.is_whitespace()` runs first (treating `\t`, `\n`, `\r`, `\u{0085}`, and Unicode whitespace as separators), and any remaining non-whitespace control character (`character.is_control()`) emits a single-character `TokenKind::Unexpected` token (advancing by `character.len_utf8()`) so `Parser` reports errors strictly left-to-right.
  - Internal `'='` remains valid in bare labels (`status=done`, `=status=done`), while leading `'='` requires quoting (`"=lead"`, `="=lead"`). Double quote `'"'` is excluded from `is_ident_char` everywhere so `'"'` always opens a quoted literal (matching TOML, JSON, PromQL, and `jj`).
- **Double-quoted label literals in `Expr::parse`:**
  - A token beginning with `'"'` parses a double-quoted label (`TokenKind::Ident(Cow<'a, str>)`), borrowing directly (`Cow::Borrowed`) when no `'\'` appears and unescaping into `Cow::Owned` only when `'\'` appears.
  - Any non-`'"'` non-`'\'` Unicode scalar value inside `"..."` passes through verbatim without newline normalization (matching Rust and `jj` string literals), keeping every Rust `&str` expressible without hex-escape machinery.
  - Supported escape sequences (5 fixed two-character escapes, zero lookahead/brace state):
    - `\"` → `"` (`U+0022`)
    - `\\` → `\` (`U+005C`)
    - `\n` → LF (`U+000A`)
    - `\r` → CR (`U+000D`)
    - `\t` → TAB (`U+0009`)
  - Error boundaries and UTF-8 span safety:
    - Reaching end-of-input before the closing `'"'` — including a trailing single `'\'` immediately before EOF (`"foo\`) — returns `ExprParseErrorKind::UnclosedString` (``"unclosed `"`"``) with the byte span of the opening `'"'` (paralleling `UnclosedParen`).
    - Any other `\X` escape returns `ExprParseErrorKind::InvalidEscape { escape: String }` (``"invalid escape `{escape}`"``) spanning `backslash..backslash + 1 + X.len_utf8()` (safe for multi-byte UTF-8 such as `"\é"`, reserving `\u` and all other letters for future additive escapes).
  - Explicit-only prefix `'='` composes orthogonally with quoted labels using the existing adjacency check (`next.span.start` equal to the `'='` token's end offset): `="foo bar"` and `!="foo bar"` parse as `Expr::ExplicitTag` / `Expr::Not(Expr::ExplicitTag)`, whereas `= "foo bar"` (with whitespace) is rejected as `UnexpectedToken { token: "=" }`.
  - When a quoted token appears in an unexpected position (such as `"a" "b"` or `a"b"`), `UnexpectedToken { token }` preserves the raw slice (e.g., `"\"b\""`), while `Group` and `UnknownTag` report the unescaped label with the full quoted token span.
- **Minimal auto-quoting in `Expr::display` and `ExprWarning::display`:**
  - One shared private formatter (`fmt_label`) emits `label` verbatim whenever `Expr::is_bare_label(label)` holds (byte-for-byte identical output for all bare labels) and otherwise wraps it in `"..."`, escaping only `"`, `\`, `\n`, `\r`, and `\t` while emitting all other Unicode scalar values verbatim.
  - Both `ExprDisplay` and `LiteralDisplay` (used across all `ExprWarningDisplay` tag references, including `Antichain` and `ExclusiveGroup`) format tag literals through `fmt_label`, while `group.name()` stays unquoted because it is a human-readable group display name rather than an `Expr` literal.
  - `<all>` and `<none>` remain diagnostic-only placeholders in `Expr::display` (not `Expr::parse` keywords). Every normalized non-constant `Expr` over any `Vocabulary` round-trips identically through `Expr::parse(&vocab, &expr.display(&vocab).to_string())` (and manually constructed unflattened non-constant ASTs parse back to semantically equivalent flattened `Expr`s).
- **Unchanged `VocabularyError` boundary:**
  - Every `VocabularyError` enforces a structural poset or namespace invariant; `Vocabulary` remains syntax-agnostic with no lexical rejection rules. Blank strings (`""`, `"   "`) preserve every invariant in `Vocabulary`, `TagSet`, `Catalog`, and quoted `Expr` (`""` round-trips cleanly), while `Expr::is_bare_label` rejects them for consumers that enforce slugged labels.

---

## 4. Behavioral Guarantees

1. **Per-tag alias export & inspection ([#22](https://github.com/Kajiih/omnicoach/issues/22))**: Across both sealed and runtime open tags (including tags added via `Vocabulary::extend` and tags with zero aliases), `vocab.aliases(id)` yields alternative labels in declaration order, excludes the canonical label, reports exact `len()`, distinguishes open alias order in `Vocabulary::PartialEq`, and panics on a foreign `TagId`.
2. **Strict slug bijection ([#24](https://github.com/Kajiih/omnicoach/issues/24))**: `Expr::is_bare_label(s)` accepts valid bare identifiers (`ebpf`, `arts/anime`, `status=done`, `日本語`, `o'reilly`) and rejects empty strings, whitespace, `(`, `)`, `!`, `&`, `|`, `"`, non-whitespace control characters (`\0`, `\u{0080}`), leading `=`, and ASCII case-insensitive `and`/`or`/`not` — matching single-token unquoted `Expr::parse` identically.
3. **Complete query & round-trip formatting ([#24](https://github.com/Kajiih/omnicoach/issues/24))**: Tags with spaces (`"foo bar"`), operators (`"R&B"`, `"K-ON!"`, `"a(b)"`), leading `=` (`"=lead"`), quotes/backslashes (`"say \"hi\" \\ bye"`), line/tab escapes (`"a\nb\rc\td"`), non-whitespace control characters (`"a\0b"`), Unicode line separators (`"a\u{2028}b"`), empty labels (`""`), and keywords (`"and"`, `"OR"`, `"not"`) parse in effective (`"quoted"`) and explicit (`="quoted"`) forms, auto-quote minimally in `Expr::display` and `ExprWarning::display` (keeping `group.name()` unquoted), and satisfy `Expr::parse(&vocab, &expr.display(&vocab).to_string()) == Ok(expr)` for normalized non-constant ASTs (including `TagSelection::to_expr(&vocab)`).
4. **Precise lexer diagnostics & whitespace-control precedence ([#24](https://github.com/Kajiih/omnicoach/issues/24))**: Whitespace control characters (`\t`, `\n`, `\r`, `\u{0085}`) act as query separators (with `"\u{0085}"` reporting `Empty`), whereas unquoted non-whitespace control characters (`\0`, `\u{0080}`), unclosed quotes (`"foo`, `"foo\`, `"foo\"`), invalid escapes (`"\q"`, `"\é"`, `"\u"`), spaced explicit quotes (`= "foo"`), quoted group names (`"Operating system"`, `="Operating system"`), adjacent tokens (`linux"b"`, `"linux""b"`), and left-to-right precedence (`"linux & & \0"` reporting `&`) report exact UTF-8 byte spans and error kinds without panicking.

---

## References

- [Prometheus 3.0 PromQL Querying Basics (`docs/querying/basics.md`)](https://github.com/prometheus/prometheus/blob/main/docs/querying/basics.md) — Separating storage/ingestion name validity from query quoting, quoting reserved keywords (`{"Inf"}`), and auto-quoting in default printers.
- [Jujutsu Revsets (`docs/revsets.md`)](https://github.com/jj-vcs/jj/blob/main/docs/revsets.md) & [Templates (`docs/templates.md`)](https://github.com/jj-vcs/jj/blob/main/docs/templates.md) — Bare symbols vs. double-quoted string literals with explicit escape tables and strict rejection of invalid escapes.
- [TOML Specification (`toml.md`, Keys & Basic Strings)](https://github.com/toml-lang/toml/blob/main/toml.md) — Bare keys vs. quoted keys sharing one string grammar, rejecting unrecognized escapes, and favoring bare keys when safe.
- [Notmuch Search Terms (`notmuch-search-terms(7)`)](https://notmuchmail.org/manpages/notmuch-search-terms-7/) — Double-quoting boolean tag terms containing whitespace or syntax operators.
- [W3C SKOS Reference §5: Lexical Labels (Miles & Bechhofer, 2009)](https://www.w3.org/TR/skos-reference/) — Per-concept `prefLabel` and `altLabel` over unrestricted Unicode literals with pairwise disjointness (S13) and syntax-agnostic core modeling.
- [IETF RFC 8259 §7 & §8.3: JSON Strings (Bray, 2017)](https://www.rfc-editor.org/rfc/rfc8259.txt) — Double-quoted string escape rules and exact post-unescape Unicode scalar comparison.

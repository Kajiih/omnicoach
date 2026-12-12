# `repeated-literal` calibration: 01 Understand

> [!NOTE]
> **Status: VALIDATED (lead, 2026-12-12).**
> Scope: false positives of [`repeated-literal`](../../../src/code_lint/rules/repeated_literal.rs) on literals that are right to repeat. Python and Rust.
> Corpus: 20 of the lead's GitHub repositories, linted with omnicoach 0.7.1, one file at a time as the agent hook does. Six of them are private; they are reported only as aggregates and unnamed examples.

## 1. Conclusion

`repeated-literal` treats two equal literals as one piece of knowledge, and most of the time they are not. The cost shows up in two places:

- **Repositories not yet using omnicoach (noise):** about 90% of finding groups are false positives.
- **Repositories developed under the omnicoach hook (code damage):** coding agents cleared the findings as they appeared. They added 161 constants whose name only restates their value (`const TAG_BR: &str = "br";`), and left match arms, JSON objects and argument arrays half named, half inline.

## 2. Evidence

### 2.1 Repositories not using omnicoach: about 90% of groups are false positives

15 of the 20 repositories produce 1,249 findings in 538 (file, literal) groups. All but 2 findings come from repositories that do not use omnicoach, and one project is cloned twice (the benchmark of [02_prototype_benchmark.md](02_prototype_benchmark.md) drops the duplicate). Every group was classified by reading its source:

| Category | Groups | Findings | Example |
| :--- | ---: | ---: | :--- |
| Genuine magic value or values that must change together | 52 | 90 | `timeout=5` ×4; a long task description returned by two methods |
| Self-describing vocabulary token | 297 | 716 | dict and config keys, `"Content-Type"`, ai2thor's `"forceAction"` |
| Data table or fixture | 137 | 344 | scene names in scene lists, expected matrices |
| Number from a formula or a shape | 19 | 56 | smoothstep `3*x**2 - 2*x**3`, `kernel_size=(3, 3)` |
| Equal numbers by coincidence | 18 | 22 | `split(rng, 3)` vs. 3 image channels |
| Same value as an unrelated constant | 7 | 9 | `min(angle, 90) / 90` vs. `SHIELD_MIN_ANGLE = 90` |
| Other (the real fix is to deduplicate a block) | 8 | 12 | a copied `clear_screen` helper |

- **Key positions hold no genuine group.** Subscript keys and dict-display keys account for 189 of the 297 vocabulary groups. None of the 52 genuine groups sits in a key position.
- **The "reuse the existing constant" suggestion was wrong in all 7 collision groups.** Following it couples unrelated concepts: a formula coefficient would be replaced by a lap-count constant.

### 2.2 Repositories developed under the hook: almost no findings, 214 constants whose names restate their value

Six repositories are developed under the hook: adfontes, cohabity, CrabForge and three private ones. Five report no finding and one reports two. A name-equals-value scan finds 214 constants in them, and each was read:

- **Tautological (161, 75%):** the name only restates the value plus a role prefix (`KEY_`, `TAG_`, `FIELD_`, `CMD_`).
  - 45 are referenced at most once.
  - 63 more exist only because of a two-site repetition.
- **Deliberate schema tables (53):** for example, field lists feeding allow-list validation.
- **Constants whose name adds meaning:** none.

The harm patterns:

- **Mixed styles inside one construct.** Only the arm or key that crossed the threshold is named:
  - adfontes `html.rs`: `match tag { TAG_BR => …, TAG_PRE => …, "code" => …, "ul" => …, TAG_LI => … }`.
  - adfontes `xml.rs`: `"sec" | TAG_APP =>`.
  - adfontes `mcp.rs`: `{ FIELD_TOOLS: { "listChanged": false } }`.
  - cohabity `report.rs`: keeps `"status"` inline in `Verb::as_str` but routes `Info` through `CMD_INFO`.
- **Still not a single source.** Serde attributes, doc comments and test fixtures keep the literal.
- **Drifting names for one value across files.** The file-scoped rule makes cross-file duplication worse:
  - adfontes: `"title"` is `FIELD_TITLE` in two files and `TAG_TITLE` in two others.
  - cohabity: `CMD_STATUS` is defined three times; `"group"` is `FIELD_GROUP` in one codec and `KEY_GROUP` in another.
- **Opaque numeric names.** `_HALF = 0.5` and `_FIVE_THIRDS` inside a Matérn kernel; `const FOUR_I128: i128 = 4`.
- **Suppressions (8).** Mostly file-wide disables on CLI and JSON-RPC test harnesses. One is a serde attribute written inside `macro_rules!`: the collector exempts attributes, but it can't see attributes inside macro bodies.

## 3. Root causes

1. **Grouping by value ignores what the literal is.** A key, tag, flag or protocol word is its own name. A constant only adds a role prefix.
2. **The threshold of 2 is lower than comparable rules.** SonarSource and goconst default to 3; PMD allows 4 copies. A serializer plus a parser is already two sites.
3. **Strings and numbers share one policy.** Numbers carry more than half the genuine groups (timeouts, DPI, widths), and also most of the formula, coincidence and collision noise.
4. **Matching against existing constants is too broad.** Any inline use equal to a scalar constant's value is flagged, even across unrelated concepts.
5. **The guidance pushes agents to comply.**
   - The suggestion is always "extract a constant".
   - `when_to_allow` advises against suppressing.
   - The hook footer makes "refactor" the default resolution.

   Nothing names the right fix: inline for vocabulary words, a typed schema (serde struct, `TypedDict`, `Enum`) for a payload, or a helper for a duplicated expression.
6. **One diagnostic per extra copy.** 538 groups produce 1,249 findings. SonarSource reports one issue per group and lists the other copies as secondary locations.

## 4. How other linters handle this

| Linter | Threshold | Strings | Numbers | Context exemptions |
| :--- | :--- | :--- | :--- | :--- |
| omnicoach 0.7.1 `repeated-literal` | 2 | length ≥ 2, not all punctuation | yes; only −1..2 count as trivial | annotations, `Literal[...]`, `TypedDict` keys, Rust attributes, format macros |
| SonarSource S1192 (Python) | 3 | length ≥ 5; skips identifier-like `[_\-a-zA-Z0-9]+`, format strings, colors | no (magic numbers are a separate rule) | decorators, type annotations, docstrings, test files |
| goconst | 2 (golangci-lint: 3) | length ≥ 3 | opt-in, with min/max range | options: `-ignore-map-keys`, `-ignore-composite-literals`, `-ignore-calls`; tests skipped |
| PMD AvoidDuplicateLiterals | 4 copies allowed | length ≥ 3 | no | `skipAnnotations`, `exceptionList` |

## 5. Scope

## Goals

- **G1.** Stop flagging literals that are right to repeat, without losing genuine catches: timeouts, repeated messages, URLs, labels that must stay in sync.
- **G2.** Steer agents to the right fix: leave it inline, use a typed schema or `Enum`, extract a helper, or name a constant.
- **G3.** Validate every change by replaying it on the consumer corpus (§2) and on the untuned holdout of [02_prototype_benchmark.md](02_prototype_benchmark.md).

## Non-goals

- **Rewriting existing tautological constants in consumer repositories.** That belongs to those repositories.
- **Cross-file duplication detection.** It needs project context and targets constants, not literals. It is listed as a separate [ROADMAP](../../../ROADMAP.md) item.
- **Config scoping for directory runs.** A run from a repository root applies only the root `.omnicoach.toml`, not nested ones. It was found incidentally and is unrelated.

## References

- [sonar-python `StringLiteralDuplicationCheck.java`](https://github.com/SonarSource/sonar-python/blob/master/python-checks/src/main/java/org/sonar/python/checks/StringLiteralDuplicationCheck.java): primary source for threshold 3, minimum length 5, and the identifier-like, format and color exclusions.
- [sonar-java `StringLiteralDuplicatedCheck.java`](https://github.com/SonarSource/sonar-java/blob/master/java-checks/src/main/java/org/sonar/java/checks/StringLiteralDuplicatedCheck.java): the Java variant with threshold 3, minimal length 5 and annotations exempt.
- [goconst README](https://github.com/jgautheron/goconst): opt-in numbers, the map-key, composite-literal and call exemptions, and `-find-duplicates` for constants sharing a value.
- [PMD AvoidDuplicateLiterals](https://pmd.github.io/pmd/pmd_rules_java_errorprone.html#avoidduplicateliterals): 4 copies allowed, annotation skipping, and an exception list.
- [05_greenfield_rust_dogfood_report.md §4.3](../agent_coaching/05_greenfield_rust_dogfood_report.md): an earlier adfontes measurement where this rule produced 37.5% of all findings, mostly on grammar and wire tokens.

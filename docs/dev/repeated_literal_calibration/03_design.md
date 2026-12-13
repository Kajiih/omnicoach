# `repeated-literal` calibration: 03 Design

> [!NOTE]
> **Status: IMPLEMENTED (2026-12-13).** Validated by the lead; results in §8.
> Implements the direction validated in [02_prototype_benchmark.md](02_prototype_benchmark.md): identifier-like strings stop counting, numbers keep their policy, and the suggestion text changes.
> §3, §4, §6 and §7 describe the code before the implementation commits (§10) and the edits to it, so they quote contracts and name items those commits changed, removed or renamed.

## 1. Decisions

| ID | Decision | Evidence or reason |
| :-- | :--- | :--- |
| D1 | A string or byte string whose decoded content is identifier-like (only identifier characters and `-`, D2) is self-explanatory: `repeated-literal` never counts it. | [02 §4–5](02_prototype_benchmark.md): false-positive groups 482 → 68, holdout re-flags 92 → 9; accepted trade-off ([02 §5](02_prototype_benchmark.md)). |
| D2 | An identifier character is a character of Unicode `XID_Continue`, the property from which Python and Rust build identifiers (mainly letters, the combining marks that spell them, decimal digits and `_`). Not ASCII only as in SonarSource, and not `char::is_alphanumeric`. | **Principle:** D1 claims the string is one name-like token, and both languages define that token from this property ([UAX #31](https://www.unicode.org/reports/tr31/)). **Data** ([02 §9](02_prototype_benchmark.md)): on code written in other scripts, an ASCII test reports keys and words, and `char::is_alphanumeric` reports or skips a word depending on which combining mark spells it. The cost is in §2: unpunctuated phrases in scripts written without spaces. |
| D3 | The test joins the shared "not worth naming" policy predicate, renamed `is_trivial_literal` → `is_self_explanatory_literal`. No new option. | §3. The predicate already means "not worth naming"; no adopter asks for a configurable exemption (§11). |
| D4 | Collector exemptions that are rule policy rather than language facts are deleted; exemptions that encode a language or API requirement stay. | §4, [ADR 012](../decisions/012_module_placement_by_abstraction.md) P7. D1 makes the policy exemptions redundant. |
| D5 | Numbers are unchanged: grouped by value, `-1..=2` self-explanatory, constants pair with inline uses. | [02 §7](02_prototype_benchmark.md): every tested number policy lost more real repeats than it saved. |
| D6 | The suggestion names the fix per case and drops "reuse the existing one"; reuse is qualified to constants with the same meaning. | [02 §8](02_prototype_benchmark.md): unqualified reuse was wrong in every observed collision. |
| D7 | The rule documentation states the known limits: identifier-like values that a name would clarify are not reported, and equal small or round numbers with unrelated meanings are. | Accepted trade-off ([02 §5](02_prototype_benchmark.md)) and residual noise ([02 §7](02_prototype_benchmark.md)). |

## 2. Behavior

A literal counts toward a repetition group when the collector reports it (§4) and it is not self-explanatory. Strings are tested on their decoded content: the parsers resolve escapes, so a backslash remains only where the source escapes it (`"a\\b"`) or the string is raw (`r"a\b"`).

| Kind | Self-explanatory when | Examples skipped | Examples still counted |
| :--- | :--- | :--- | :--- |
| String, byte string | no alphanumeric character (unchanged) | `""`, `", "`, `"--"` | — |
| String, byte string | **every character is an identifier character (D2) or `-` (new)** | `"a"`, `"batch_size"`, `"h2"`, `"--dry-run"`, `"primary-db"`, `"größe"`, `"ศูนย์"`, `"500"`, `b"GET"` | `"expected string"`, `".pdf"`, `"application/json"`, `"title: "`, `"a\nb"`, `r"a\b"`, `"²¹"` |
| Integer, float | `-1`, `0`, `1`, `2` (unchanged) | `0`, `1.0` | `3`, `100`, `0.5` |

Grouping, the threshold (`min-occurrences`, default 2), constant pairing, and leaving the first use unflagged are unchanged.

- **Single characters.** The earlier "fewer than 2 characters" condition is removed. A single character is an identifier character or has no alphanumeric character, so it stays skipped. The exception is a character that `char::is_alphanumeric` accepts and `XID_Continue` does not, such as `"²"`, which is now counted.
- **Digit-only strings** (`"500"`) are identifier-like and skipped, as in SonarSource. They are usually wire values whose meaning comes from their key.
- **Values a name would clarify.** The test looks at characters only, so it also skips an application-owned identifier (`"primary-db"`), an opaque value such as a date, a UUID or a hash, and an inline copy of a value that a constant already holds ([02 §5](02_prototype_benchmark.md)).
- **Scripts written without spaces.** In Chinese, Japanese or Thai, a whole phrase is made only of identifier characters, so a repeated message without punctuation is skipped. Counting these scripts is deferred (§11).
- **Superscripts, fractions and circled digits** (`"²¹"`, `"½"`) are not identifier characters, so strings holding them are counted.

## 3. Abstraction layers

```mermaid
flowchart TD
    subgraph CodeLintAst["code_lint::ast: language facts"]
        V["LiteralValue: decoded, normalized value"]
        C["collect_literal_occurrences: literals outside positions the language or an API requires"]
    end
    subgraph CodeLintPolicy["code_lint::policy: shared policy"]
        P["is_self_explanatory_literal: a name cannot improve the value"]
    end
    subgraph Consumers
        R["repeated-literal: group, threshold, report"]
        T["test_utils DistinctLiterals: rewrite literals worth naming"]
    end
    C --> V
    P --> V
    R --> C
    R --> P
    T --> C
    T --> P
```

- **`ast` reports facts.**
  - The collectors report every literal except where the language or an API requires a literal. Their contract is "a literal that could be replaced by a named constant" ([`ast/literals.rs`](../../../src/code_lint/ast/literals.rs)).
  - Whether a word deserves a name is not such a fact: the hyphen in `"--dry-run"` belongs to no identifier grammar, and another rule could want a strict identifier test (ADR 012 P7, rule-disagreement test).
- **`policy` owns "not worth naming".**
  - The predicate has two consumers. The rule uses it to decide what counts. The `DistinctLiterals` test harness uses it to decide which literals to rewrite, and gates its collision check on it.
  - Its documented contract is "literal values not worth naming". Identifier-like strings fit that contract, so the predicate grows instead of a second predicate appearing next to it.
  - The identifier-like test stays a private helper of the predicate; it has no contract of its own.
- **Rename.** "Trivial" no longer describes `"batch_size"`. `is_self_explanatory_literal` covers all three kinds: tiny values, punctuation, and words that name themselves. It also matches the magic-literal criterion: a literal is a problem when its meaning is not evident.
- **Harness consistency.** `DistinctLiterals` changes one ASCII letter's case or one digit, which keeps a literal on the same side of the identifier-like test. The exception is a digit inside an escape (`"\x20a"` becomes `"\x30a"`, that is `"0a"`); such a `fail` case fails. With one shared predicate, a self-explanatory literal is neither counted by the rule nor rewritten by the harness.

## 4. Collector exemptions

D4 applies the ADR 012 P7 vocabulary test to each exemption in the literal collectors. A language or API requirement is a fact and stays, even where D1 already skips the value. A rule preference written in the collector is policy and goes; D1 now covers it.

| Exemption | Location | Fact or policy | Action |
| :--- | :--- | :--- | :--- |
| First argument of `TypeVar`, `NewType`, `ParamSpec`, `TypeVarTuple`, `NamedTuple`, `TypedDict`, `cast` | `ast/python/literals.rs`: `TYPE_NAME_FIRST_ARGUMENT_CALLS` | **Fact.** For the type-variable and named-type calls, the typing specification requires a string literal equal to the variable name, and type checkers reject a constant (`TypeVar(NAME)`). For `cast`, the first argument is a type expression, where a string is a forward reference and a variable is not a valid type. | Keep. |
| Strings inside `define_architecture!` | `ast/rust/literals.rs`: `DEFINE_ARCHITECTURE_MACRO` in `LITERAL_REQUIRED_MACROS` | **Fact.** The architecture checker reads the macro from source as literals. | Keep. |
| `TypedDict` keys in key positions (subscript, dict display, `.get`/`.pop`/`.setdefault`, `in`, mapping patterns) | `ast/python/literals.rs`: `typed_dict_keys` field, `visit_dict_key`, `DICT_KEY_FIRST_ARGUMENT_METHODS`, the `Dict`, `Compare` and `MatchMapping` branches; `ast/python/classes.rs`: `typed_dict_keys` | **Policy.** `td[KEY]` with a `Final` constant is legal, so no requirement forces the literal. Class-syntax keys are Python identifiers, so D1 skips them wherever they appear. | Delete. The `Subscript` branch keeps only its `Literal[...]` skip. |
| Field names in `object.__setattr__` inside frozen-dataclass `__init__`/`__post_init__` | `ast/python/literals.rs`: `frozen_dataclass_field_name_spans`, the `extract_classes` call | **Policy.** `object.__setattr__(self, NAME, value)` is legal. Field names are Python identifiers, so D1 skips them. | Delete. |

**Consequences in `ast/python/classes.rs`.** `PythonFrozenFieldInit`, the `frozen_dataclass_field_inits_in(classes)` split and its "symmetric with `typed_dict_keys`" doc exist only so the literal collector could reuse its extracted classes. After the deletion:

- Fold `frozen_dataclass_field_inits_in` into `collect_frozen_dataclass_field_init_spans`, the function `dynamic-attribute-access` calls.
- Delete `PythonFrozenFieldInit`.
- Reduce `object_setattr_field_name_span` to the yes/no test its remaining caller needs.
- Move `local_ancestors` and `local_base_classes` into the helper cluster of `collect_frozen_dataclass_field_init_spans`. With `typed_dict_keys` gone they have a single owner, and `uncolocated-helper` requires a single-owner helper to sit with it.

**Doc contracts to update.**

- `collect_literal_occurrences` in `ast/literals.rs` lists the removed exemptions.
- `is_trivial_literal` in `policy.rs` documents the old contract, and `group_literals` in the rule says "non-trivial literals".
- `with_distinct_literals`, `RepeatCheck::DistinctLiterals` and `changed_digit` in `test_utils.rs` say "non-trivial".
- ROADMAP.md ("Rule test harness") cites the `'fast'` / `"fast"` fixture that §7 rewrites.

**Difference from the findings before the change, besides D1:**

- **Occurrence order in mapping patterns.** The deleted `MatchMapping` branch visited all keys, then all values. The default walk visits each key with its value, in source order. In `case {"x": "a.b", "a.b": _}`, the flagged copy moves from the value to the key; the count is unchanged and the new order is source order.

Class-syntax `TypedDict` keys and field names are Python identifiers, so every one of them is made of identifier characters (D2) and stays skipped.

## 5. Message template

```rust
const TEMPLATE: ViolationTemplate = violation_template! {
    summary: "Literal `{expression}` appears {count} times in this file.",
    rationale: "Copies of one value drift apart when it changes: updating some and missing one silently desynchronizes the file.",
    suggestion: "Extract `{expression}` into one constant named after its meaning, or reference the constant that already has that meaning; when the expression around it repeats too, extract that expression into a helper. Extract copies that are equal by coincidence into separate constants, each named after its meaning, and never reuse a constant that means something else.",
};
```

- **Summary:** unchanged.
- **Rationale (new).** It states the harm for the case the rule targets: one value whose copies drift when it changes. It holds when a constant already exists, because an inline copy that bypasses the constant drifts from it. It contains no judgement word (`tests/registry.rs` checks every field).
- **Suggestion.**
  - Two sentences, both starting with the listed verb `Extract` ([naming_and_message_style_guide.md §2.4](../naming_and_message_style_guide.md)).
  - The guide asks for one canonical replacement, but also says to state the criterion when the rule cannot know the right fix. The rule cannot tell one value from a coincidence, so the suggestion states the criterion: one meaning, a repeated expression, or a coincidence.
  - Each branch clears the finding: a constant or helper removes the copies, and copies each held in its own constant are constant definitions, which do not pair with each other (pass case `constants_sharing_a_value`). A constant here is what the collectors record as a definition: in Python, a module- or class-level assignment of a single literal to an `UPPER_SNAKE_CASE` or `Final` name; in Rust, a `const`, a non-`mut` `static` or an enum discriminant. Any other name, such as one assigned inside a function, is an inline use.
  - Pilot status: the [pilot](02_prototype_benchmark.md) (§8) tested the same three branches as three sentences starting with an unlisted verb. This exact wording is untested, and the pilot showed a direction, not an effect size. The coincidence branch follows the resolution that pilot agents chose most often under the new text (`RECORD_FIELD_COUNT - 1`).
- **Existing constant with the same meaning.** The first sentence names it: when an inline copy bypasses a constant, the fix is to reference that constant, not to add a second one. The rule cannot catch a second constant, because it never compares constants with each other.

## 6. `RuleDoc` changes

| Field | Change |
| :--- | :--- |
| `summary` | Unchanged. |
| `what_it_does` | List the self-explanatory literals (§2), including identifier-like strings. Keep the language-required positions (`Literal[...]` values, type-variable and `cast` names, Rust attributes, formatting and assertion macros, `define_architecture!`) and the f-string and `#[cfg(test)]` exclusions. Remove the `TypedDict` and frozen-dataclass mentions. |
| `why_is_this_bad` | Replace the `"primary-db"` example (now skipped): the reader must guess what `30` stands for, and changing `"https://api.example.com/orders"` (the rule's own example) means finding every copy. Qualify reuse (commit 3, with D6): reference an existing constant only when it means the same thing. Replace the dictionary-key advice (`TypedDict` or `Final` key constants) with: vocabulary words such as keys, tags and flags are not reported; when typo safety matters for them, declare a typed schema or an `Enum`. Keep the `case` pattern advice. |
| `when_to_allow` | Copies that are equal by coincidence and mean different things: keep them apart, each in its own constant named after its meaning or inline with a suppression that states the coincidence, and never share or reuse one constant. |
| `known_problems` | Keep: Rust negative numbers inside macros; unpacked and chained Python constants. Remove: imported or functional `TypedDict` keys; inherited frozen-dataclass fields (both skipped as identifier-like). Add: (1) an identifier-like value that a name would clarify is not reported: an application-owned identifier such as a row label or a resource name, an opaque value such as a date or a hash, or an inline copy of a value that a constant already holds; (2) in scripts written without spaces, a repeated phrase without punctuation is not reported; (3) equal small or round numbers with unrelated meanings, such as `3` or `1000`, are still reported. |
| `references` | Add the sonar-python `StringLiteralDuplicationCheck` source as the origin of the identifier-like exclusion. |
| `examples` | Unchanged: the URL and `"omni.toml"` examples are not identifier-like. |

## 7. Tests

Tests go through the public surface (`rule_test!`, the policy predicate). Inputs are asymmetric, so swapping a condition fails a case. Literal values in fixtures change only where D1 would otherwise change what the case tests.

**Policy predicate** (`policy.rs`)

- Self-explanatory: `"batch_size"`, `"--dry-run"`, `"größe"`, `"ศูนย์"`, `"cafe\u{301}"`, `"500"`, `b"GET"`.
- Not self-explanatory: `"a b"`, `"a.b"`, `"a/b"`, `"title: "`, `"²¹"`. The existing `word_with_escape` case already covers decoded content with a backslash.
- Existing case `short_word("jj")`: its expectation flips from `false` to `true`. Keep it with the new expectation.

**`rule_test!` pass cases**

- **Add** one pass case, `identifier_like_strings`, per language. It repeats identifier-like vocabulary in key, call-argument, comparison and pattern positions.
  - Python: dict keys, `case "deploy"`, `log("deploy")`.
  - Rust: `match tag { "br" => … }` and `.attr("class")`.
- **Add** four `known_gap_*` pass cases (Python), the accepted false negatives of D7:
  - `known_gap_application_owned_identifiers`: `connect("primary-db")` with `reconnect("primary-db")`.
  - `known_gap_inline_copy_of_identifier_like_constant`: `MODE = "fast"` with `run("fast")`.
  - `known_gap_opaque_identifier_like_values`: a date repeated in two calls.
  - `known_gap_phrase_in_script_without_spaces`: a Chinese message repeated in two calls.
  - The harness requires an accepted false negative to be a `known_gap_*` pass case with a ROADMAP entry; commit 1 names the cases in the ROADMAP "Accepted trade-off" entry.
- **Delete** `single_char_strings` (Python, Rust). With the "fewer than 2 characters" condition gone, a single letter is skipped as identifier-like, which `identifier_like_strings` already covers.
- **Rename** `trivial_integers` and `trivial_floats` to `self_explanatory_integers` and `self_explanatory_floats`, following the predicate's rename.
- **Rewrite** cases whose literal is identifier-like but whose purpose is something else, so each keeps testing its purpose:
  - `single_occurrence` (Python, Rust): `"primary-db"`.
  - `composite_constant_does_not_pair_with_single_use` (Python, Rust): `"primary-db"`.
  - `test_module_literals_are_ignored`: `"primary-db"`.
  - `str_distinct_from_bytes` (Python, Rust): `"ping"`.
  - `repeated_string_annotations`: `"Node"` → `"list[Node]"`.
  - `repeated_literal_type_values`: `"on"` → `"read only"`.
  - `repeated_type_names_in_cast`: `cast("Node", …)` → `cast("list[Node]", …)`.
  - `known_gap_values_inside_exempt_macros`: `"expected"`.
- **Delete** cases that only exercised the deleted exemptions:
  - `repeated_typed_dict_keys_in_key_positions`
  - `repeated_frozen_dataclass_field_names_in_object_setattr`
  - `frozen_dataclass_field_name_matching_constant_skipped`
  - `frozen_dataclass_field_name_equal_to_single_value_literal`
  - `undecorated_frozen_subclass_field_name_skipped`
- **Delete** `crate_owned_by_several_architecture_components` and `repeated_extern_abi` at the rule level. Crate names and ABI strings (`"C"`, `"system"`) are always identifier-like, so neither case can fail for its own reason any more. The collector unit tests keep covering both skips: `test_collect_literal_occurrences_rust_skips_every_literal_required_macro` and `extern_abi_skipped`.

**`rule_test!` fail cases**

- **Rewrite** identifier-like values to non-identifier ones with the same structure:
  - `"primary-db"`, `"fast"`, `"safe"`, `"deploy"`, `"jj"`, `"omni"`, `"status"`.
  - `b"ping"` in both `repeated_byte_string` cases.

  `"data.csv"` and `"connection refused"` are already not identifier-like.
- **Delete** three cases that asserted identifier-like strings are flagged, now inverted by design and covered by the new pass cases:
  - `repeated_frozen_dataclass_value_literal_matching_field_name_still_flagged`
  - `non_frozen_dataclass_repeated_object_setattr_field_name_flagged`
  - `typed_dict_key_repeated_in_non_key_position`

## Collector and class unit tests

- `ast/python/literals.rs`:
  - Remove the frozen-dataclass collector case. Keep the type-name first-argument test.
  - Replace `typed_dict_keys_skipped_only_in_dict_key_positions` with `keys_collected_in_source_order`, a traversal case without `TypedDict`. It pins source order across every position the deleted branches handled: dict display, subscript, `.get`, `in`, comparison, and mapping pattern (`case {'px': 'qx', 'py': _}` collects `'px'`, `'qx'`, `'py'`).
- `ast/python/classes.rs`:
  - Remove `typed_dict_keys_reads_typed_dict_classes_and_local_subclasses`.
  - Rewrite `test_collect_frozen_dataclass_field_inits_extracts_call_and_field_name_spans` to assert call spans only, through `collect_frozen_dataclass_field_init_spans`.

**Test harness unit tests** (`test_utils.rs`)

These use identifier-like strings that the shared predicate now skips. Switch them to non-identifier values with the same purpose:

- `test_with_distinct_literals_rewrites_in_place`: `'ab'`, `"ab"` and `b"by"` → `'a b'`, `"a b"` and `b"b y"`.
- `test_with_distinct_literals_rejects_ambiguous_cases`: `f('ab', 'Ab')` → `f('a.b', 'A.b')`; `f('日本')` → `f('日本 語')`.

## Elsewhere in the repository

- `hook/runner.rs`: two tests use `"settled"` to trigger `repeated-literal`, and one also asserts on `"settled"` in the message. Change the literal to a non-identifier value.
- `src/diff.rs`: the `repeated-literal` suppression on `"diff"` becomes unused (`unused-suppression`). Remove it.
- `benches/fixtures/rs_kitchen_sink.rs.fixture`: the suppression on `"ready-for-dispatch"` would stop exercising the consumed-suppression path. Change the literal to a non-identifier value.
- `ROADMAP.md` and `docs/dev/not_pursued_rules.md` say non-trivial repeated literals are covered by the rule, and the `rule_test!` doc in `test_utils.rs` cites the `'fast'` fixture. Update the three statements.

## 8. Verification

- **Standard checks:** `cargo fmt`, `cargo clippy --all-targets`, `cargo test`, and `omnicoach code` on the repository itself (`test_self_dogfooding_code_lint`). Each commit of §10 passes them on its own.
- **Mutation testing**, scoped to the changed functions with `cargo mutants --cap-lints=true -f <file> --re <functions> -- --lib`:
  - The predicate and its identifier-like helper: 11 mutants, all caught.
  - The refactored collector and class-model functions: 33 mutants, of which 29 were caught, 3 did not compile and 1 survived. The survivor is in an arm this change does not touch: the unary-minus guard of the Python collector, where no test applies another unary operator to a number.
- **One-off replay.** The investigation's benchmark was rerun on the implementation. The benchmark scripts and corpus stay outside the repository because six corpus repositories are private ([01_understand.md](01_understand.md)).

  | Measure | Prototype (ASCII) | Implementation |
  | :--- | ---: | ---: |
  | Genuine groups kept (of 49) | 42 | 42 |
  | False-positive groups kept (of 482) | 68 | 68 |
  | Holdout tautological constants re-flagged (of 160) | 9 | 9 |
  | Holdout schema-table constants re-flagged (of 53) | 0 | 0 |

  No group changed with the switch to Unicode identifier characters (D2) or with the removal of the two collector exemptions (§4): the consumer corpus holds no repeated non-ASCII string. On the non-ASCII sample of [02 §9](02_prototype_benchmark.md), the implementation reports 14 of the 4,771 groups that hold no space, punctuation or symbol. On the numeric holdout of [02 §7](02_prototype_benchmark.md), numbers behave as before the change: 185 of 231 repeated constants caught and 51 of 275 single-use constants merged.

## 9. Adopter impact

The repository keeps no changelog; the commit history since the previous tag is the record ([releasing.md](../releasing.md)). This change alters findings, so the next release takes a minor version bump. Commit 1's description states two effects on repositories that already use omnicoach:

- **Some suppressions become unused.** `omni:ignore` or `omni:disable-file [repeated-literal]` directives that only covered identifier-like literals now trigger `unused-suppression`, whose suggestion is to remove them.
- **Existing constants are not flagged.** Constants that agents extracted for identifier-like values, such as `TAG_BR = "br"`, stay in adopter code. No rule reports them, and inlining them back is optional.

No migration tooling.

## 10. Commits

The investigation and this design are recorded in two docs commits that precede the implementation.

1. **`feat(repeated-literal): treat identifier-like strings as self-explanatory`:** D1–D3 and D7.
   - The predicate and its rename, with its doc and the harness doc wording.
   - The `RuleDoc` text except the D6 parts (reuse qualification, `when_to_allow`).
   - Every §7 fixture rewrite (rule, harness, hook runner, bench), the new `identifier_like_strings` pass cases and the four `known_gap_*` pass cases, the deletion of the two rule-level cases for kept exemptions, the three inverted fail-case deletions, and the `diff.rs` suppression. With the exemptions still present, commit 1 must already delete the inverted fail cases: D1 makes them pass.
   - The description carries the adopter impact (§9) and the replay numbers (§8). The ROADMAP "Accepted trade-off" entry names the new `known_gap_*` cases, and the ROADMAP harness example follows the rewritten fixture.
2. **`refactor(literals): drop TypedDict-key and frozen-field exemptions`:** D4.
   - Deletes the policy exemptions and the class-model indirection only they needed (§4), the five exemption pass cases, and the collector and class unit tests of §7, replacing the `TypedDict` traversal test with the plain mapping-pattern case.
   - Updates the `collect_literal_occurrences` doc.
   - The description states the difference listed in §4.
3. **`feat(repeated-literal): name the fix per case in the suggestion`:** D6, the template's new rationale and suggestion, the reuse qualification in `why_is_this_bad`, and `when_to_allow`.
4. **`docs(repeated-literal): record calibration outcome`:** the status and results in this document, and the ROADMAP status.

## 11. Rejected and deferred options

| Option | Status | Reason | Trigger to revisit |
| :--- | :--- | :--- | :--- |
| Position filters (key, pattern, comparison) | Rejected | Dominated by D1 ([02 §4](02_prototype_benchmark.md)). | — |
| Slot-based number grouping, named-slot split | Rejected | Lost real repeats on the numeric holdout ([02 §7](02_prototype_benchmark.md)). | — |
| Weighted multi-signal score | Rejected | A diagnostic must name why it fires ([02 §6](02_prototype_benchmark.md)). | — |
| Deleting language-required exemptions that D1 happens to cover | Rejected | They state facts other policies may need (§4). | — |
| Reporting an inline copy of an identifier-like value that a constant already holds | Rejected | Measured on the labelled findings: it re-reports 5 groups, all collisions with a constant that means something else ([02 §5](02_prototype_benchmark.md)). | An adopter reports drift between such a constant and its inline copies. |
| ASCII-only identifier-like test | Rejected | On code written in other scripts it reports the keys and words the exemption exists to skip ([02 §9](02_prototype_benchmark.md)). | — |
| `char::is_alphanumeric` as the identifier character | Rejected | It accepts some combining marks (vowel signs) and rejects others (tone marks, viramas), so it reports strings that differ from their skipped neighbours only by spelling ([02 §9](02_prototype_benchmark.md)). | — |
| Counting identifier-like strings in scripts written without spaces | Deferred | No consumer writes applications in these scripts, and counting them needs a table of scripts. How often such a string is a message depends on the repository ([02 §9](02_prototype_benchmark.md)). Shape and length do not separate a message from a key; position might. | An adopter application reports missed repeated messages in such a script. |
| Counting opaque identifier-like values (dates, UUIDs, hashes) | Deferred | None among the genuine losses; telling them from vocabulary needs a shape heuristic. | An adopter finding shows the miss. |
| Option to disable the identifier-like exemption | Deferred | No adopter asks for it; it adds a configuration path to test and document. | An adopter needs typo safety for string vocabularies and cannot adopt a typed schema. |
| Distinctiveness prior for numbers (small and round values) | Deferred | Needs a fresh holdout; tuning it on the current one would be circular. | A new corpus shows number noise in production code. |
| One diagnostic per group | Deferred | Reduces finding count only, independent of this change. | Hook output length becomes a reported problem. |
| Attributes written inside `macro_rules!` bodies | Deferred | Not identifier-like (`"Option::is_none"`); one known suppression. | A second adopter suppression. |
| Cross-file constant duplication | Separate roadmap item | Project-level rule on constants, not literals. | — |

## References

- [sonar-python `StringLiteralDuplicationCheck.java`](https://github.com/SonarSource/sonar-python/blob/master/python-checks/src/main/java/org/sonar/python/checks/StringLiteralDuplicationCheck.java): the identifier-like exclusion (`[_\-a-zA-Z0-9]+`) that D1 adopts with Unicode identifier characters (D2).
- [Unicode Standard Annex #31, Unicode Identifiers and Syntax](https://www.unicode.org/reports/tr31/): defines `XID_Continue` and recommends it for identifiers (§2); combining marks belong to it because many languages need them to spell a word (§2.1). D2 uses it.
- [PEP 3131](https://peps.python.org/pep-3131/) and [The Rust Reference: Identifiers](https://doc.rust-lang.org/reference/identifiers.html): both languages build identifiers from `XID_Start` and `XID_Continue`, the reason D2 names that property.
- [Python typing specification: generics](https://typing.readthedocs.io/en/latest/spec/generics.html): a `TypeVar` name argument must be a string literal equal to the variable name, the fact kept in §4.
- [ADR 012](../decisions/012_module_placement_by_abstraction.md): P7 (facts in `ast`, policy in `policy`), which decides §3 and §4.
- [naming_and_message_style_guide.md](../naming_and_message_style_guide.md): template form and the suggestion verb list used in §5.
- [releasing.md](../releasing.md): versioning for behavior changes, used in §9.

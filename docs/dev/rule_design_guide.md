# Rule Design Guide & Best Practices

This guide outlines principles for designing high-signal, actionable lint rules in Omni. It focuses on the design philosophy of rules—not engine implementation details. When designing a new rule or re-evaluating an existing one, start from the method in §7.

Command rules additionally follow [ADR 015](decisions/015_command_coaching_scope.md), which bounds how deeply a rule may interpret a shell command, and [ADR 017](decisions/017_command_hook_escalation.md), which governs two-step `Deny` → `ForceAsk` hook escalation.

---

## 1. Rule Granularity: 1 Rule = 1 Antipattern

A lint rule is not a broad category (e.g. avoid rules like `async-hygiene` or `test-cleanliness`). A rule must target **one specific antipattern**.

* **Why Granularity Matters**: Configuration, CI blocking, and suppressions operate at the rule level. If two distinct antipatterns share a rule name, teams cannot suppress or configure one without affecting the other.
* **The Split Test**: If two violations differ in **why** they are bad or **how** to fix them, they are separate rules.
  * *Example*: Wall-clock `sleep(5)` causes flaky tests and slow CI (`sleep-in-tests`). Zero-duration `sleep(0)` is an attempt to yield to the scheduler (`zero-sleep-in-tests`). Different rationales and remedies mean different rules.
* **When to Parameterize**: If the concept, rationale, and fix are identical across syntax variations (e.g., compound boolean assertions vs. tuple equality packing), keep them under one rule and parameterize the message.

---

## 2. Actionability: Why & How, Not Just What

A diagnostic that only says "X is banned" causes frustration. Developers need to understand the harm and the idiomatic path forward.

Every rule diagnostic is split into three strictly orthogonal fields—**never repeat information across them**:

1. **What (`summary`)**: State the factual syntactic or semantic condition observed on the flagged construct (e.g., `"Name `{name}` is a single letter."` or `"Multiline string literal is not wrapped in a dedent helper."`). Do **not** embed the rationale (e.g., *"obscures intent"*, *"bypasses type checking"*) or filler judgment (*"is discouraged"*, *"is prohibited"*) in `summary`.
2. **Why (`rationale`)**: Explain the concrete failure mode or maintenance hazard (flakiness, hidden tracebacks, corrupted runtime values, broken searchability). Do **not** restate what construct was matched or explain how to fix it.
3. **How (`suggestion`)**: Prescribe a **single canonical pit-of-success replacement** per language so a developer or AI agent can fix the violation autonomously (e.g., `inspect.cleandoc(...)` in Python, `indoc::indoc!` in Rust). Do **not** repeat `"instead of <bad construct>"` or re-state why the original code was harmful.

The wording of each field (sentence form, tense, quoting, placeholders) and the naming of rules, keys and components are fixed by `naming_and_message_style_guide.md`.

---

## 3. Anticipate Perverse Incentives

Developers under pressure will take the path of least resistance to satisfy a linter. A poorly designed rule often incentivizes worse code.

* **Assertion Limits**: Limiting assertions per test can tempt developers to pack multiple conditions into boolean tuples (`assert (a, b) == (1, 2)`) or wrap assertions in obscure closures solely to bypass the count. Anticipate this by pairing limits with rules against assertion packing, and encourage domain assertions or snapshot testing instead.
* **Blanket Avoidance**: Make sure rules encourage the correct abstraction, not superficial workarounds that defeat static analysis.

---

## 4. Universal Concepts, Idiomatic Guidance

The architectural antipattern is usually language-agnostic; the solution is almost always language-specific.

* **Unify the concept**: Antipatterns like unstructured concurrency, arbitrary test delays, or Hungarian notation exist across languages.
* **Specialize the guidance**: Tailor suggestions to native idioms and libraries (e.g., recommend `@pytest.mark.parametrize` in Python vs. `#[rstest]` in Rust). Avoid generic advice when language-standard tools exist.

---

## 5. Extensibility Over Dogma

Static rules should establish sane defaults while respecting domain vocabulary.

* **Allowlists & Denylists**: Name-checking rules (abbreviations, type suffixes) must let a project replace, extend, or remove items from the default list. Certain terms may be primitive keywords in one language or valid domain acronyms in a specific codebase (e.g., `str` is a primitive in Rust, not an abbreviation).
* **Thresholds**: Numeric bounds (e.g., maximum assertions per test) must be configurable so teams can adjust the strictness without disabling the rule entirely.
* **Enforcement mode default: `ban` unless suppressions would be noise**: A legitimate exception to a `ban` rule is still possible: `omni:ignore[rule] -- reason` names the rule, states the reason, and is checked by the suppression audits. `require-explanation` is weaker: any comment of three or more words excuses the finding, without naming the rule, and a comment above a header excuses every finding on that header. So "a legitimate case exists" is not a reason to choose it. The question is whether legitimate cases are so common that a suppression at each one is noise. Default to `require-explanation` only when:
  * the rule exists to record a reason, so the explanation is the fix (`suppressed-exception`); or
  * a legitimate case is common and documented in the rule (`nullable-collection-return`: `None` meaning something other than empty); or
  * the rule's false positives are common and structural, such as single-file analysis missing mutations in other modules (`mutable-collection-return`, `mutable-collection-attribute`).

  A rule whose exception is deliberate and rare (`concrete-collection-return`: callers that `sort()` the result) defaults to `ban`.

---

## 6. Predictable Documentation

A rule's documentation exists so that a reader can **predict whether the rule flags their code** without reading its implementation. A rule that surprises its users loses their trust, whether it fires where they did not expect or stays silent where they did.

* **The Prediction Test**: Read the `--explain` output as a user would and ask, for common code: *would I guess right whether this is flagged?* Every sentence must help answer that question; one that does not is noise and hides the behavior that matters.
* **State what changes the answer**: An exemption, a cross-rule hand-off (`zero-sleep-in-tests` takes zero-duration sleeps from `sleep-in-tests`), or an exception to an exemption (a `Mapping` annotation exempts a `dict`, but not a `defaultdict(...)`) belongs in the doc as soon as a reader would otherwise mispredict common code.
* **Separate legitimate exceptions from static-analysis limits**: Legitimate domain, boundary, or architectural cases where the flagged construct is intentional go in `when_to_allow` (`## When to allow`); static-analysis false positives and false negatives go in `known_problems` (`## Known problems`).
* **Say it once, where the reader looks**: The doc never restates what `--explain` renders from the declaration or documents elsewhere: list defaults and thresholds (`## Configuration`), file scope (`## Tags`), import-aware name matching (`docs/name_resolution.md`). A behavior that overrides an option belongs in that option's `doc`, which is rendered next to it (`os.environ[...]` is flagged whatever the `environment-variable-in-function` deny list holds).
* **Leave edge cases to the tests**: Rare constructs that no reader would guess about are `rule_test!` cases, not prose. An exhaustive list of covered and exempt constructs fails the Prediction Test by burying the cases that matter.

The field-by-field contract is `RuleDoc` (`src/rule_declaration/documentation.rs`).

---

## 7. Design from First Principles; Exceptions Are Signals

Design a new rule, or re-evaluate an existing one, by answering these questions in order:

1. **Intent**: What was the author (developer or agent) trying to do when writing the flagged construct?
2. **Pit of success**: Which single proper tool or idiom serves that intent, and is it available wherever the rule runs? If none exists, the rule has nothing to suggest (§2).
3. **Abstraction**: Which concept does the rule key on, and does it match the intent, or only a surface syntax that happens to correlate with it?
4. **Exceptions as evidence**: For every exemption, and every known false positive or false negative, which assumption does it expose?
5. **Redesign**: Correct the abstraction first, then weigh the exceptions that remain.

An exception is a design signal, not only a cost. Before adding one, check that the rule is still RICR (robust, idiomatic, coherent, readable) and that it rests on the right abstraction and assumptions. If either fails, fix the rule instead. Only when both hold, balance the complexity the exception adds against the expressiveness it buys. Exceptions that survive are documented as §6 describes.

---

## 8. Where the Mechanics Live

This guide is about *why*. Whether a candidate is worth building at all is decided first, by the gates in [validating_a_rule.md](validating_a_rule.md). For the steps to add a rule, follow [adding_a_rule.md](adding_a_rule.md). The contracts live next to the code, so they cannot drift from it:

| Topic | Reference |
| :--- | :--- |
| Rule contract, options typing, opaque AST nodes | `CodeRule` (`src/code_lint/contract.rs`), `RuleOptions` (`src/rule_declaration/options.rs`) |
| Message template fields | `ViolationTemplate` (`src/diagnostic.rs`) |
| User-facing doc and executed examples | `RuleDoc`, `Example` (`src/rule_declaration/documentation.rs`) |
| Testing contract and case-writing standards | `rule_test!` (`src/test_utils.rs`) |
| Components, layering, sibling isolation, single public path | `src/architecture.rs` module doc |
| Classification | [tag_guide.md](tag_guide.md) |
| Names and message wording | [naming_and_message_style_guide.md](naming_and_message_style_guide.md) |

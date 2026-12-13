# Collection-Parameter Coaching UX: 01 Understand

> **Status: VALIDATED (user, 2026-12-13).** Scopes the empirical investigation, competing prototypes, and double-blind benchmark for Python collection-parameter coaching across `concrete-collection-parameter`, `mutable-collection-parameter`, and `specific-collection-parameter`.

## 1. Problem

Two recurring UX defects undermine how developers and coding agents resolve `omnicoach`'s Python collection-parameter rules:

1. **Two-hop parameter widening cascade (`concrete-collection-parameter` / `mutable-collection-parameter` → `specific-collection-parameter`):**
   - In [03_double_blind_prototype_benchmark.md](../agent_coaching/03_double_blind_prototype_benchmark.md), `88%` of Development trials hit a secondary lint cycle: `concrete-collection-parameter` flagged `list[T]` and suggested `collections.abc.Sequence`; the agent rewrote `list[T]` to `Sequence[T]`, re-ran `omnicoach code`, and immediately triggered `specific-collection-parameter` (`Replace Sequence with collections.abc.Iterable`).
   - Root cause in code: both [concrete_collection_parameter.rs](../../../src/code_lint/rules/concrete_collection_parameter.rs) and [mutable_collection_parameter.rs](../../../src/code_lint/rules/mutable_collection_parameter.rs) call `read_only_collection_replacements(&matched)` ([policy.rs](../../../src/code_lint/policy.rs)), unconditionally mapping every sequence-shaped type (`list`, `tuple[T, ...]`, `deque`, `MutableSequence`) to `collections.abc.Sequence`. `mutable-collection-parameter` already computes `summarize_parameter_usages(&signature)` and then discards `usage.collection_capability()`; `concrete-collection-parameter` never inspects body usage at all, so it also puts `Sequence` ahead of `MutableSequence` when a body explicitly mutates the parameter in place (`items.append(...)`).
2. **False-rationale suppressions on `Sequence[str]` vs. `Iterable[str]` and missing boundary guidance:**
   - Real-world users and agents suppress `specific-collection-parameter` with comments such as:

     ```python
     # omni:ignore[specific-collection-parameter] -- Sequence[str] avoids bare-str iteration
     tokens: Sequence[str],
     ```

   - In Python's runtime data model and `typeshed` (`mypy`, `pyright`, `ty`), **`str` is a subtype of `Sequence[str]`** (and `bytes` is a subtype of `Sequence[int]`). Keeping `Sequence[str]` over `Collection[str]` or `Iterable[str]` provides zero static or runtime protection against a caller passing a bare `"hello"`.
   - Meanwhile, [specific_collection_parameter.rs](../../../src/code_lint/rules/specific_collection_parameter.rs) declares `when_to_allow: None`, documenting neither the genuine reasons to keep `Sequence[T]` over `Collection[T]`/`Iterable[T]` (requiring ordered inputs and rejecting unordered `set[T]`, or reserving indexing on a public contract) nor the `str ∈ Sequence[str]` subtype fact.
   - Conversely, keeping a concrete `list[str]` under `concrete-collection-parameter` solely to reject bare `str` sacrifices covariance and rejects `tuple[str, ...]`, `Sequence[str]`, and custom sequences; clean non-concrete alternatives exist (`SequenceNotStr` structural `Protocol` or a runtime `isinstance(..., str)` guard).

## 2. Goals and Non-Goals

### Goals

1. **Eliminate avoidable two-hop cascades** from `concrete-collection-parameter` and `mutable-collection-parameter` into `specific-collection-parameter` (and avoid suggesting read-only `Sequence` on explicitly mutated `list` parameters) without compromising soundness on nested covariant annotations (`Mapping[str, list[int]]`), stubs, `@abstractmethod`, `Protocol` methods, or concrete-only mutation methods (`list.sort`).
2. **Clarify `specific-collection-parameter` and `concrete-collection-parameter` boundary semantics** (`RuleDoc::when_to_allow` and `known_problems`) so developers and agents distinguish:
   - genuine ordering contracts (`Sequence[T]` rejects unordered `set[T]`) and re-iterability contracts (`Collection[T]` rejects single-use generators);
   - the `str ∈ Sequence[str]` / `bytes ∈ Sequence[int]` subtype trap, pointing to non-concrete patterns (`SequenceNotStr` protocol or runtime `isinstance(..., str)` check) rather than false `Sequence[str]` suppressions or retaining concrete `list[str]`.
3. **Compare text-only wording against AST body-aware suggestions empirically ([G6](../validating_a_rule.md))** before committing to production changes, using double-blind evaluation with disjoint Development and unhinted Holdout splits, sealed behavioral + AST oracles, and transcript telemetry.

### Non-Goals

- **No exemption for `Sequence[str]` in `specific-collection-parameter`:** Because `str` subclasses `Sequence[str]`, exempting `Sequence[str]` would encode a false safety guarantee into the linter.
- **No blanket exemption for `list[str]` in `concrete-collection-parameter`:** Concrete `list[str]` is one of the highest-frequency concrete collection annotations in Python and rejects `tuple[str, ...]` and `Sequence[str]`; bare-`str` rejection belongs to non-concrete protocols (`SequenceNotStr`) or runtime guards, not concrete `list`.
- **No mixing with orthogonal UX work:** Body-span test suppression scope (`logic-in-tests` / `sleep-in-tests`), `primitive-duration` `_min`, and `environment-variable-in-function` helpers remain separate tracks so benchmark measurements are unconfounded.
- **No new lint rule:** This work improves existing rules, `ParameterUsage` facts, and coaching documentation.

## 3. Scoping Decisions

- **Bare-`str` stance:** Do not exempt `Sequence[str]` or endorse keeping concrete `list[str]` to block bare `str`; document the `str ∈ Sequence[str]` fact and point to non-concrete solutions (`SequenceNotStr` protocol or runtime `isinstance(..., str)` guard).
- **Three competing arms:** Benchmark **Arm A (Baseline `main`)**, **Arm B (Text-Only Capability Ladder + `RuleDoc` Clarity)**, and **Arm C (Body-Aware One-Hop Suggestions via `ParameterUsage` with `UseRole::Mutated` vs. `UseRole::Escape` in [parameter_usage.rs](../../../src/code_lint/ast/python/parameter_usage.rs) + `RuleDoc` Clarity)**.
- **Isolated scope:** Benchmark only collection-parameter UX plus 2–3 unrelated guardrail rules; do not fold in test-body suppression UX.

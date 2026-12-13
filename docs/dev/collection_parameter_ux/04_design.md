# Collection-Parameter Coaching UX: 04 Design

> **Status: IMPLEMENTED.** Implements the benchmark-winning **Arm C (Body-Aware One-Hop Suggestions + `RuleDoc` Clarity)** validated in [03_validation.md](03_validation.md) (`18` double-blind trials; `-21.8%` mean output tokens vs. baseline, `-60.0%` Holdout lint runs vs. Arm B—the static text-only capability ladder, which breached inline stdout truncation on `4/4` full-split trials—`0% → 100%` bare-`str` runtime guarding, `100.0%` RICR and guardrail accuracy).

## 1. Scope, Goals, and Non-Goals

### Goals

1. **Eliminate two-hop collection-parameter widening cascades at the source:** Make `concrete-collection-parameter` and `mutable-collection-parameter` emit body-aware `collections.abc` targets (`Iterable`, `Collection`, `Sequence`, `Mapping`, `Set`, or `Mutable*`) directly on top-level non-exempt parameters, while preserving sound fallbacks for nested covariant wrappers (`Mapping[str, list[int]]`, `tuple[tuple[int, ...], ...]`, `list[int] | Mapping[str, list[int]]`), immutable concrete types (`tuple[T, ...]`, `frozenset[T]`), mixed unions, escaping parameters, stubs, `@abstractmethod`s, `Protocol` methods, and unused parameters.
2. **Derive collection nesting and direct mutation cleanly in `CodeLintAst`:**
   - Track `in_nested_covariant` in one traversal inside [annotations.rs](../../../src/code_lint/ast/python/annotations.rs) via depth-free `collect_covariant_collection_types` (merging via `|=` on path deduplication) so deduplicated top-level + nested paths never misclassify nested collections as top-level.
   - Split `UseRole::Mutated` from `UseRole::Escape` in [parameter_usage.rs](../../../src/code_lint/ast/python/parameter_usage.rs) (reusing `effects::MUTATING_METHODS` from [effects.rs](../../../src/code_lint/ast/python/effects.rs)), storing a single monotonic `UsageLevel` lattice (`Unused < Iterable < Collection < SequenceRead < Escaped < MutatedInPlace`) so illegal combinations are unrepresentable while keeping `is_mutated_or_escaping()` identical for `mutable-collection-parameter`.
   - Classify positional-only object-inspection builtins (2-arg `isinstance` arg `0`, 1-arg non-starred `id`/`type`) as `UseRole::Identity` so adding a runtime `isinstance(labels, str)` guard does not silence `specific-collection-parameter` on `Sequence[str]` or prevent `concrete-collection-parameter` from suggesting `Iterable[str]`.
3. **Clarify ordering contracts and the `str ∈ Sequence[str]` subtype trap without weakening concrete-type enforcement:** Add `RuleDoc::when_to_allow` and an inline boundary note to `specific-collection-parameter` (plus `RuleDoc::known_problems` on `concrete-collection-parameter`) documenting legitimate `Sequence`/`Collection` suppressions and explaining that `Sequence[str]` does not exclude bare `str` (pointing instead to `Iterable[str]` + runtime `isinstance(..., str)` or a structural `Protocol` such as `SequenceNotStr`).
4. **Verify dynamic suggestions end-to-end under mutation testing:** Unify `CommandFailExpectation` into a shared `FailExpectation` in [src/test_utils.rs](../../../src/test_utils.rs) and extend `rule_test!` with optional `{ span, summary, suggestion }` fail expectations (for both `Single` and `Project` fail cases) so every branch of `concrete-collection-parameter`, `mutable-collection-parameter`, and `specific-collection-parameter` is exercised and mutation-tested without leaking single-rule prose into `CodeLintPolicy`.

### Non-Goals

- **No detector weakening for `str` elements:** Neither `specific-collection-parameter` nor `concrete-collection-parameter` exempts `Sequence[str]` or `list[str]`.
- **No per-container vs. per-ABC method-availability matrix:** `ParameterUsage` detects whether a parameter is mutated in place using `effects::MUTATING_METHODS` (which includes standard-library mutators across concrete and abstract containers), without modeling a per-type compatibility table distinguishing `Mutable*` ABC methods from concrete-only mutators (`list.sort`, `set.update`, `deque.popleft`, `OrderedDict.move_to_end`; unknown methods like `Counter.subtract` conservatively escape). `concrete-collection-parameter` qualifies mutable suggestions concisely by shape and leaves concrete-only retention to `# omni:ignore[concrete-collection-parameter]`.
- **No changes to attribute/return rules or test-body suppression scope:** `concrete-collection-attribute`, `concrete-collection-return`, `mutable-collection-attribute`, `mutable-collection-return`, and `logic-in-tests` / `sleep-in-tests` are out of scope.

---

## 2. Architecture and Module Placement

All changes respect the component DAG ([ADR 006](../decisions/006_architectural_dag_and_conformance.md)), module-placement rules ([ADR 012](../decisions/012_module_placement_by_abstraction.md) P6–P7), and intra-file declaration ordering ([ADR 011](../decisions/011_colocated_abstraction_ordering.md)):

```mermaid
flowchart TD
    subgraph Ast["CodeLintAst (language facts only)"]
        Annotations["annotations.rs<br/>AnnotationCollectionType { collection, in_nested_covariant }<br/>collect_covariant_collection_types()"]
        Effects["effects.rs<br/>MUTATING_METHODS (+ deque & OrderedDict mutators)"]
        ParamUsage["parameter_usage.rs<br/>UsageLevel lattice & UseRole::Mutated vs Escape<br/>isinstance/id/type(x) -> Identity<br/>ParameterUsage::is_mutated_in_place()"]
        Effects --> ParamUsage
    end

    subgraph Policy["CodeLintPolicy (shared across >= 2 rules)"]
        ReadOnlyParam["policy.rs<br/>read_only_parameter_replacements()<br/>backticked_read_only_abc(), joined_unique_replacements()"]
    end

    subgraph Rules["CodeLintRules (per-rule policy & messages)"]
        Concrete["concrete_collection_parameter.rs<br/>parameter_replacement(matched, Option&lt;ParameterUsage&gt;)<br/>RuleDoc::why_is_this_bad / known_problems"]
        Mutable["mutable_collection_parameter.rs<br/>direct capability replacement<br/>RuleDoc::what_it_does / why_is_this_bad"]
        Specific["specific_collection_parameter.rs<br/>Suggestion + RuleDoc::when_to_allow"]
    end

    subgraph Harness["TestUtils"]
        TestUtils["test_utils.rs<br/>shared FailExpectation for<br/>rule_test! & command_rule_test!"]
    end

    Annotations --> Policy
    Annotations --> Concrete
    ParamUsage --> Policy
    ParamUsage --> Concrete
    ParamUsage --> Mutable
    ParamUsage --> Specific
    ReadOnlyParam --> Concrete
    ReadOnlyParam --> Mutable
    TestUtils -.->|#[cfg(test)]| Rules
```

### Placement Rationale

| Item | Component / Module | Why it belongs here (ADR 012) |
| :--- | :--- | :--- |
| `AnnotationCollectionType` & `collect_covariant_collection_types` | `CodeLintAst` (`ast/python/annotations.rs`; `collect_covariant_collection_types` re-exported `pub(in crate::code_lint)` via `ast/python.rs`) | Derives whether a collection type occurred inside a covariant generic argument in one walk (merging `in_nested_covariant \|=` on path deduplication) without accepting a vacuous `TransparentWrappersOnly` depth; leaves `PythonCollectionType` pure for non-annotation callers (`collection_type`, `collection_display`). |
| `deque` and `OrderedDict` mutating method names (`appendleft`, `extendleft`, `popleft`, `rotate`, `move_to_end`) | `CodeLintAst` (`ast/python/effects.rs`) | Single source of truth for Python standard-library in-place mutating collection methods, shared by `in_place_mutated_receiver_expr`, `positional_reads`, and `parameter_usage`. |
| `UsageLevel` lattice, `UseRole::Mutated`, `ParameterUsage::is_mutated_in_place()`, `isinstance`/`id`/`type` `Identity` classification | `CodeLintAst` (`ast/python/parameter_usage.rs`) | Pure Python language facts derived in one walk of a function body; zero rule vocabulary and zero representable illegal states. |
| `read_only_parameter_replacements`, `backticked_read_only_abc`, `joined_unique_replacements` | `CodeLintPolicy` (`code_lint/policy.rs`) | Shared across two rules (`concrete-collection-parameter` and `mutable-collection-parameter`) to keep capability-to-ABC formatting and zero-clone unique joining consistent; rule-name-free. |
| `parameter_replacement`, `read_only_or_mutable`, `concrete_only_mutation_note`, `mutable_counterparts`, `mutable_abc_for_shape` | `CodeLintRules` (`rules/concrete_collection_parameter.rs`) | Single-rule policy specific to `concrete-collection-parameter` (branching on nested covariance `Option::None`, mutable vs. immutable concrete types, and concrete-only suppression note). |
| Shared `FailExpectation` + optional `{ span, summary, suggestion }` in `rule_test!` | `TestUtils` (`test_utils.rs`) | Single test-harness expectation type across `rule_test!` and `command_rule_test!`, allowing any code rule with dynamic suggestions to verify emitted text directly under `cargo test --lib` and `cargo mutants`. |

---

## 3. Detailed Design

### 3.1 `CodeLintAst`: `annotations.rs`, `effects.rs`, and `parameter_usage.rs`

#### `src/code_lint/ast/python/annotations.rs`

Add a crate-internal wrapper struct and collector that preserve nesting depth across path deduplication without altering `PythonCollectionType`:

```rust
/// A standard-library collection type extracted from a type annotation, paired with whether
/// any occurrence appeared inside a covariant generic argument.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnnotationCollectionType {
    /// The resolved standard-library collection type.
    pub collection: PythonCollectionType,
    /// True if at least one occurrence of this path sat inside a covariant generic position
    /// (such as `Mapping[str, list[int]]`, `tuple[tuple[int, ...], ...]`, or
    /// `list[int] | Sequence[list[int]]`) rather than solely at top level or under transparent
    /// wrappers (`|`, `Optional`, `Union`, `Annotated`, `Final`, `ClassVar`, `InitVar`,
    /// `Required`, `NotRequired`, `ReadOnly`).
    pub in_nested_covariant: bool,
}
```

- Implement private `collect_collection_types_in_node(type_node, depth)` by threading `in_nested_covariant: bool` through `collect_collection_types_expr`:
  - Starts `false` at the annotation root and stays unchanged when unwrapping transparent union/qualifier wrappers (`|`, `Optional`, `Union`, `Annotated`, `Final`, `ClassVar`, `InitVar`, `Required`, `NotRequired`, `ReadOnly`).
  - Flips to `true` when descending into covariant generic arguments (`SINGLE_ARG_COVARIANT_CONTAINERS` including `frozenset`, `tuple`/`Tuple`, `Mapping` value, `Callable` return, `Generator`/`Coroutine` yield & return, `AsyncGenerator` yield).
  - In `push_collection_type`: if an entry with `seen.collection.path == collection.path` already exists in `out`, update `seen.in_nested_covariant |= in_nested_covariant`; otherwise push `AnnotationCollectionType { collection, in_nested_covariant }`.
- Expose depth-free `collect_covariant_collection_types(type_node)` hardcoding `AnnotationTraversalDepth::CovariantPositions` (so `(TransparentWrappersOnly, in_nested_covariant)` is unrepresentable at compile time), and re-export it as `pub(in crate::code_lint)` from `src/code_lint/ast/python.rs` (`AnnotationCollectionType` stays `pub` on `annotations` so `unused_imports` is not triggered while callers read `.collection` and `.in_nested_covariant`).
- Existing `collect_collection_types(type_node, depth)` delegates to `collect_collection_types_in_node(type_node, depth).into_iter().map(|entry| entry.collection).collect()`, keeping a single traversal implementation and zero caller churn.

#### `src/code_lint/ast/python/effects.rs`

Add the five unambiguous standard-library in-place mutators missing from `MUTATING_METHODS`: `"appendleft"`, `"extendleft"`, `"popleft"`, `"rotate"` (`collections.deque`), and `"move_to_end"` (`collections.OrderedDict`). Update the doc comment to list `list`, `dict`, `set`, `deque`, and `OrderedDict`. Existing consumers (`in_place_mutated_receiver_expr` and `positional_reads`) gain accurate `deque` and `OrderedDict` mutation detection automatically.

#### `src/code_lint/ast/python/parameter_usage.rs`

1. **Single monotonic `UsageLevel` lattice on `ParameterUsage`:**

   ```rust
   #[derive(Debug, Clone, Copy, Default)]
   pub struct ParameterUsage {
       level: UsageLevel,
   }

   #[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
   enum UsageLevel {
       #[default]
       Unused,
       Iterable,
       Collection,
       SequenceRead,
       Escaped,
       MutatedInPlace,
   }

   impl ParameterUsage {
       #[must_use]
       pub(in crate::code_lint) const fn is_mutated_or_escaping(self) -> bool {
           matches!(self.level, UsageLevel::Escaped | UsageLevel::MutatedInPlace)
       }

       /// Returns true if the parameter is directly mutated in place (mutating method call,
       /// subscript store/delete, or augmented assignment).
       #[must_use]
       pub(in crate::code_lint) const fn is_mutated_in_place(self) -> bool {
           matches!(self.level, UsageLevel::MutatedInPlace)
       }

       #[must_use]
       pub(in crate::code_lint) const fn collection_capability(self) -> ParameterCollectionCapability {
           match self.level {
               UsageLevel::Unused => ParameterCollectionCapability::Unused,
               UsageLevel::Iterable => ParameterCollectionCapability::Iterable,
               UsageLevel::Collection => ParameterCollectionCapability::Collection,
               UsageLevel::SequenceRead | UsageLevel::Escaped | UsageLevel::MutatedInPlace => {
                   ParameterCollectionCapability::Sequence
               }
           }
       }
   }
   ```

2. **`UseRole::Mutated` recording semantics and sites:**
   - In `record`:

     ```rust
     UseRole::Mutated => usage.level = UsageLevel::MutatedInPlace,
     UseRole::Escape => usage.level = usage.level.max(UsageLevel::Escaped),
     UseRole::Read => usage.level = usage.level.max(UsageLevel::SequenceRead),
     UseRole::Truthiness | UseRole::Sized => {
         usage.level = usage.level.max(UsageLevel::Collection);
     }
     UseRole::Iterated => {
         let needed = if self.loop_or_closure_depth > 0
             || usage.level == UsageLevel::Iterable
         {
             UsageLevel::Collection
         } else {
             UsageLevel::Iterable
         };
         usage.level = usage.level.max(needed);
     }
     UseRole::Identity => {}
     ```

     Because `UsageLevel` is a total order (`Unused < Iterable < Collection < SequenceRead < Escaped < MutatedInPlace`), a second top-level iteration is detected directly from `usage.level == UsageLevel::Iterable` without a separate counter, and `MutatedInPlace` / `Escaped` always map to `ParameterCollectionCapability::Sequence` (preventing `specific-collection-parameter` false positives on `def f(items: Sequence[int]): items += (1,); return sum(items)` and ensuring `tuple[int, ...] += (1,)` resolves to `Sequence`, not `Unused`).
   - **Mutating method call (`visit_call_expr`):** When `call.func` is `Expr::Attribute(attr)` and `MUTATING_METHODS.contains(&attr.attr.as_str())`, visit `&attr.value` with `UseRole::Mutated`. Arguments still flow through `self.visit_arguments(&call.arguments)` so `x.append(y)` records `x` as `MutatedInPlace` and `y` as `Escaped`, `out.append(x)` records `x` as `Escaped` (`is_mutated_in_place() == false`, `is_mutated_or_escaping() == true`), and `x.append(x)` records `MutatedInPlace` (covering both `is_mutated_in_place()` and `is_mutated_or_escaping()`). Nested element mutations (`rows[0].append(1)`) have `attr.value` as `Expr::Subscript(Load)`, which recurses into `visit_expr` and records `rows` as `UseRole::Read` (`SequenceRead`, never `MutatedInPlace`). Unknown methods (`x.custom()`) fall through to `self.visit_expr(func)` → `UseRole::Escape` (`Escaped`).
   - **Subscript access (`visit_expr` on `Expr::Subscript`):** Use an unguarded `match sub.ctx` so `ExprContext::Invalid` folds into `Store | Invalid` (zero unreachable guard-false branch under `llvm-cov --branch`):
     - `ExprContext::Load`: `self.visit_expr_as(&sub.value, UseRole::Read); self.visit_expr_as(&sub.slice, UseRole::Read);`
     - `ExprContext::Store | ExprContext::Invalid`: `self.visit_expr_as(&sub.value, UseRole::Mutated); self.visit_expr(&sub.slice);` (visiting `sub.slice` as `Escape` so `cache[key] = 1` preserves escape tracking when a parameter is stored as a mapping key).
     - `ExprContext::Del`: `self.visit_expr_as(&sub.value, UseRole::Mutated); self.visit_expr_as(&sub.slice, UseRole::Read);` (`del d[key]` reads `key` without storing it).
     - Nested `rows[0][1] = 2` resolves `rows` as `UseRole::Read` because the inner subscript has `ExprContext::Load`.
   - **Augmented assignment (`visit_stmt` on `Stmt::AugAssign`):** When `aug_assign.target` is `Expr::Name(name)`, record `UseRole::Mutated` on `name.id`; otherwise visit `&aug_assign.target` normally (so `x[0] += 1` records `UseRole::Mutated` via `Expr::Subscript(Store)` and `x.attr += 1` records `UseRole::Escape`). Always visit `&aug_assign.value` (so `out += x` marks `x` as `Escape`).
   - **Plain rebinding (`x = [1]`), aliasing (`y = x`), returning, yielding, container storage, and unknown calls:** continue hitting `Expr::Name` → `UseRole::Escape` (`UsageLevel::Escaped`: `is_mutated_in_place() == false`, `is_mutated_or_escaping() == true`).

3. **Object-inspection builtins (`isinstance`, 1-arg `id`, 1-arg `type`) as `UseRole::Identity`:**
   - Remove `BOOL_CONSTRUCTOR`, `"isinstance"`, `"type"`, and `"id"` from `SAFE_READONLY_BUILTINS`, and inline `SINGLE_PASS_ITERABLE_BUILTINS.contains(&name)` / `SAFE_READONLY_BUILTINS.contains(&name)` directly in `visit_call_expr` (removing the unreachable `name == BUILTIN_LEN || is_single_pass_iterable_builtin(name)` checks and single-caller wrappers, eliminating dead branches under `llvm-cov --branch`).
   - In `visit_call_expr`, visit `call.func` first (preserving `UseRole::Escape` if a parameter named `type` or `id` is called directly, and recording `UseRole::Read` / `UseRole::Mutated` on receiver attributes), then destructure `let Expr::Name(func_name) = call.func.as_ref() else { self.visit_arguments(&call.arguments); return; };` and handle positional-only object-inspection calls when `call.arguments.keywords.is_empty()`:
     - `("isinstance", [object_arg, classinfo_arg])`: `self.visit_expr_as(object_arg, UseRole::Identity); self.visit_expr_as(classinfo_arg, UseRole::Read); return;`
     - `("id" | "type", [object_arg])`: `self.visit_expr_as(object_arg, UseRole::Identity); return;`
     - Non-`Name` expressions (including `Expr::Starred` such as `isinstance(*x, str)` or `type(*x)`) automatically delegate from `visit_expr_as` to `visit_expr` → `UseRole::Escape`, and mismatched arities or keyword calls (`type(name, bases, ns)`, `isinstance(*x)`, `isinstance(x, str, kw=1)`, `type(x, kw=1)`) fall through to `self.visit_arguments(&call.arguments)` → `UseRole::Escape` without redundant starred guards or extra helpers.
   - `UseRole::Identity` leaves `usage.level` unchanged:
     - `if isinstance(x, str): raise TypeError(); return frozenset(s.lower() for s in x)` yields `ParameterCollectionCapability::Iterable`.
     - `return isinstance(x, str)` alone yields `ParameterCollectionCapability::Unused` (skipped by `specific-collection-parameter`, gets capability ladder in `concrete-collection-parameter`).
     - `if isinstance(x, str): return [x]; return [s for s in x]` yields `UsageLevel::Escaped` (`is_mutated_or_escaping() == true`, `ParameterCollectionCapability::Sequence`).
     - `repr`, `str`, `print`, `hash`, `reversed`, `range`, `next`, and `issubclass` remain in `SAFE_READONLY_BUILTINS` (`UseRole::Read`).

---

### 3.2 `CodeLintPolicy`: `src/code_lint/policy.rs`

Keep `read_only_collection_replacements` untouched for the 4 attribute/return rules.

Add one shared function for parameter rules (used by both `concrete-collection-parameter` and `mutable-collection-parameter`), structured so `clippy::match_same_arms` under `pedantic = "deny"` is satisfied cleanly:

```rust
const BACKTICKED_SEQUENCE_CAPABILITY_LADDER: &str =
    "`collections.abc.Iterable` (single pass), `collections.abc.Collection` \
     (`len`/`in`/multi-pass), or `collections.abc.Sequence` (indexing)";

/// Formatted read-only `collections.abc` replacements for `collection_types` scoped to a
/// parameter's observed [`ParameterCollectionCapability`], carrying their own backticks so rule
/// templates interpolate `{replacement}` bare.
#[must_use]
pub(super) fn read_only_parameter_replacements(
    collection_types: &[PythonCollectionType],
    capability: ParameterCollectionCapability,
) -> String {
    let all_sequence_like = collection_types.iter().all(|collection_type| {
        matches!(
            collection_type.shape,
            CollectionShape::Sequence | CollectionShape::Iterable
        )
    });
    replacements_by_shape(collection_types, |shape| match shape {
        CollectionShape::Sequence | CollectionShape::Iterable => match capability {
            ParameterCollectionCapability::Iterable => "`collections.abc.Iterable`",
            ParameterCollectionCapability::Collection => "`collections.abc.Collection`",
            ParameterCollectionCapability::Unused if all_sequence_like => {
                BACKTICKED_SEQUENCE_CAPABILITY_LADDER
            }
            ParameterCollectionCapability::Sequence | ParameterCollectionCapability::Unused => {
                backticked_read_only_abc(shape)
            }
        },
        CollectionShape::Mapping | CollectionShape::Set => backticked_read_only_abc(shape),
    })
}
```

Also expose two small shared primitives in `policy.rs` (`backticked_read_only_abc(shape)` and `joined_unique_replacements(iter)`, with `replacements_by_shape` delegating to `joined_unique_replacements`) so `concrete-collection-parameter` formats mutable and mixed-mutability unions without intermediate `Vec<String>` or `Vec<PythonCollectionType>` clones.

Key properties:

- Pure sequence/iterable shapes (`list`, `tuple`, `deque`, `MutableSequence`) with `Unused` emit the concise 3-tier capability ladder.
- Mixed unions (`list[int] | dict[str, int]`, `MutableSequence[int] | MutableMapping[str, int]`) with `Unused` emit clean comma-separated ABCs (`` `collections.abc.Sequence`, `collections.abc.Mapping` ``) instead of broken nested commas (`... or Sequence (indexing), Mapping`).
- `Mapping` and `Set` always resolve to `` `collections.abc.Mapping` `` and `` `collections.abc.Set` ``.

---

### 3.3 `CodeLintRules`: Templates, Suggestion Matrix, and `RuleDoc`

#### A. `src/code_lint/rules/concrete_collection_parameter.rs`

- **Template:**
  - `summary` and `rationale`: unchanged.
  - `suggestion`: `"Replace `{token}` in `{name}` with {replacement}."` (bare `{replacement}` carrying backticks per [naming_and_message_style_guide.md](../naming_and_message_style_guide.md) §3).
- **Context derivation in `check_file`:**
  - Compute `body_exempt = is_exempt_from_body_usage_rules(&signature)` and `usages = LazyCell::new(|| summarize_parameter_usages(&signature))` once per non-imposed signature.
  - Iterate `collect_covariant_collection_types(type_node)` in a single pass, filtering `entry.collection.abstraction == CollectionAbstraction::Concrete` while accumulating `has_nested_concrete |= entry.in_nested_covariant` and `matched.push(entry.collection)`.
  - Compute `usage: Option<ParameterUsage>`:
    - `has_nested_concrete` → `None` (nested covariant fallback)
    - `body_exempt` → `Some(ParameterUsage::default())` (`Unused` contract ladder without forcing `LazyCell`)
    - otherwise → `Some(usages.get(param.name.as_str()).copied().unwrap_or_default())`
- **Local formatting helpers (single-rule policy in `concrete_collection_parameter.rs`):**
  - `read_only_or_mutable(matched, mutable_clause)`: formats `"{read_only} for read-only access"` plus `", or {mutable} {mutable_clause}"` when `mutable_counterparts(matched)` is non-empty (shared by nested-covariant and escaping branches).
  - `concrete_only_mutation_note(matched)`: dispatches cleanly by shape (only called when `usage.is_mutated_in_place() && matched.iter().any(|collection_type| collection_type.mutability == CollectionMutability::Mutable)`, so every call site has at least one mutable container):
    - `matched.iter().all(|collection_type| collection_type.shape == CollectionShape::Sequence)` → `"(or suppress with `# omni:ignore[concrete-collection-parameter]` for concrete-only methods such as `list.sort`)"`
    - `matched.iter().all(|collection_type| collection_type.shape == CollectionShape::Set)` → `"(or suppress with `# omni:ignore[concrete-collection-parameter]` for concrete-only methods such as `set.update`)"`
    - Otherwise (`Mapping`, or mixed shapes) → `"(or suppress with `# omni:ignore[concrete-collection-parameter]` for concrete-only methods)"`
  - `mutable_counterparts(matched)`: zero-clone iterator over `matched` filtering `CollectionMutability::Mutable` into `joined_unique_replacements`. Never maps immutable `tuple`/`frozenset` to `Mutable*`.
  - `const fn mutable_abc_for_shape(shape: CollectionShape) -> &'static str`: shared 3-arm `const` mapper (`Mapping` → `` `collections.abc.MutableMapping` ``, `Set` → `` `collections.abc.MutableSet` ``, `Sequence | Iterable` → `` `collections.abc.MutableSequence` ``).
- **Suggestion decision matrix (`parameter_replacement(matched, usage)`):**

  For `Some(usage)` in-place mutation (`usage.is_mutated_in_place() && matched.iter().any(|collection_type| collection_type.mutability == CollectionMutability::Mutable)`), join unique replacements via `joined_unique_replacements` mapping mutable items with `mutable_abc_for_shape` and immutable items with `backticked_read_only_abc`. For non-mutated, non-escaping usage, compute `let target = read_only_parameter_replacements(matched, capability);` once across all four `ParameterCollectionCapability` arms before the 4-arm `match capability` (returning early on `Unused` and mapping `Iterable`, `Collection`, and `Sequence` to their sequence reason, or `"read-only access"` when `!only_sequences`).

  | `usage` & State | `any_mutable` | Synthesized `{replacement}` |
  | :--- | :---: | :--- |
  | `None` (nested covariant: `Mapping[str, list[int]]`, `list[int] \| Mapping[str, list[int]]`) | `true` | `` <read_only_seq> for read-only access, or <mutable_counterparts> for in-place mutation `` |
  | `None` (nested covariant: `Mapping[str, tuple[int, ...]]`, `tuple[tuple[int, ...], ...]`) | `false` | `` <read_only_seq> for read-only access `` |
  | `Some(Unused)` (exempt `Protocol`/stub/`@abstractmethod` or non-stub unused) | `true` | `` the most general `collections.abc` type for its contract: <ladder> for read-only access, or <mutable_counterparts> for in-place mutation `` |
  | `Some(Unused)` | `false` | `` the most general `collections.abc` type for its contract: <ladder> `` |
  | `Some(is_mutated_in_place())` | `true` | `` <in_place_replacements> for in-place mutation <concrete_only_mutation_note> `` |
  | `Some(is_mutated_or_escaping())` (escaped) | `true` | `` <read_only_seq> for read-only access, or <mutable_counterparts> if mutated downstream `` |
  | `Some(is_mutated_or_escaping())` (escaped, or immutable `tuple`/`frozenset` with `+=`/`\|=`) | `false` | `` <read_only_seq> for read-only access `` |
  | `Some` read-only (`Mapping`, `Set`, or mixed union: `!only_sequences`) | any | `` <read_only_target> (read-only access) `` |
  | `Some` read-only, `Iterable` (`only_sequences`) | any | `` `collections.abc.Iterable` (single-pass read) `` |
  | `Some` read-only, `Collection` (`only_sequences`) | any | `` `collections.abc.Collection` (`len`, `in`, truthiness, or multi-pass read) `` |
  | `Some` read-only, `Sequence` (`only_sequences`) | any | `` `collections.abc.Sequence` (indexed or reversible read-only access) `` |

  Here `<read_only_seq>` is `read_only_parameter_replacements(matched, ParameterCollectionCapability::Sequence)`, `<ladder>` is `read_only_parameter_replacements(matched, ParameterCollectionCapability::Unused)`, `<read_only_target>` is `read_only_parameter_replacements(matched, capability)`, and `<in_place_replacements>` is built inline via `joined_unique_replacements(...)` mapping mutable items with `mutable_abc_for_shape` and immutable items with `backticked_read_only_abc`. Shared suffix fragments are extracted into local `const`s where repeated so `omnicoach code .`'s `repeated-literal` check passes cleanly.

  **Key soundness invariants guaranteed by this matrix:**
  1. Deduplicated top-level + nested annotations (`list[int] | Mapping[str, list[int]]`, `tuple[tuple[int, ...], ...]`, `frozenset[frozenset[str]]`) always pass `usage = None` (nested covariant).
  2. Immutable concrete types (`tuple`, `frozenset`) never receive `Mutable*` suggestions, even inside mixed unions (`list[int] | frozenset[str]`) or with augmented assignment (`tuple += (1,)`).
  3. Mutated mixed unions (`list[int] | set[str]` with `items.clear()`) interpolate both `` `collections.abc.MutableSequence`, `collections.abc.MutableSet` `` and the generic concrete-only note—never hardcoding `MutableMapping` or `list.sort`.
  4. Inline `{replacement}` text stays compact (`~45–110` bytes for common read-only, escaping, and nested cases; `~170–280` bytes only on mutated-in-place and stub/unused contract ladders), avoiding the `~10 KB` inline stdout truncation cliff observed in Arm B.
- **`RuleDoc` updates:**
  - `why_is_this_bad`: replace the outdated final sentence with an accurate explanation that for top-level parameters of concrete bodies, the message inspects body usage to suggest the matching `collections.abc` type directly, falling back to read-only or mutable counterparts for nested covariant wrappers and to the capability ladder for stubs, `@abstractmethod` declarations, `Protocol` methods, and unused parameters.
  - `known_problems`: list three concise bullets:
    1. Type aliases (`Names: TypeAlias = list[str]`) are not expanded.
    2. Neither `Sequence[str]` nor `Iterable[str]` rejects a bare `str` (`str` subclasses `Sequence[str]`, `bytes` subclasses `Sequence[int]`); rather than keeping concrete `list[str]`, use a structural `Protocol` excluding `str` (such as `SequenceNotStr`) or guard with `isinstance(..., str)` at runtime.
    3. `collections.defaultdict.__getitem__` mutates on missing keys even though subscript reads look read-only syntactically (`index[key].append(value)`); verify whether a `defaultdict` parameter relies on missing-key insertion before switching it to `Mapping`.

#### B. `src/code_lint/rules/mutable_collection_parameter.rs`

- **Template:**
  - `summary` and `rationale`: unchanged.
  - `suggestion`: `"Replace `{token}` in `{name}` with {replacement} if `{function}` is not meant to mutate `{name}`."`
- **`check_file`:**
  - Replace `read_only_collection_replacements(&matched)` with `read_only_parameter_replacements(&matched, usage.collection_capability())`.
- **`RuleDoc` updates:**
  - `what_it_does`: replace the outdated two-hop sentence with `"Suggests `Iterable`, `Collection`, or `Sequence` directly for read-only `MutableSequence` parameters based on body usage, and `Mapping` or `Set` for `MutableMapping` and `MutableSet`."`.
  - `why_is_this_bad`: replace `"use `Sequence`, `Mapping`, or `Set`"` with `"use `Iterable`, `Collection`, `Sequence`, `Mapping`, or `Set`"` (preserving the existing `(imported as `AbstractSet`)` that immediately follows).

#### C. `src/code_lint/rules/specific_collection_parameter.rs`

- **Template:**
  - `summary` and `rationale`: unchanged.
  - `suggestion`: `"Replace `{token}` in `{name}` with `{replacement}` unless the narrower interface is a deliberate contract of `{function}` (such as preserving element order against unordered sets); note that `Sequence[str]` does not reject a bare `str`."`
  - *(Why the bare-`str` clause is static: `{replacement}` is already interpolated inside backticks in `summary`, so keeping the short note in `suggestion` keeps the template single-variant and matched to the validated Arm B/C wording without introducing a new placeholder.)*
- **`RuleDoc::when_to_allow`:** replace `None` with `Some(...)` (avoiding `"e.g."`, `"comment"`, and `"require-explanation"` per [naming_and_message_style_guide.md](../naming_and_message_style_guide.md) §2.1):
  - Ordering-sensitive API contracts (for example, priority chains or sequential deltas where callers passing an unordered `set` or `frozenset` would break behavior): keep `Sequence` and suppress that parameter with `# omni:ignore[specific-collection-parameter]` and a reason.
  - Re-iterability or future indexing contracts (rejecting single-use generators): keep `Collection` or `Sequence` and suppress with `# omni:ignore[specific-collection-parameter]` and a reason.
  - Bare-`str` subtype warning: do not keep `Sequence[str]` to reject a bare `str` (in Python and typeshed, `str` subclasses `Sequence[str]` and `bytes` subclasses `Sequence[int]`); widen to `Iterable[str]` with a runtime `isinstance(..., str)` guard, or use a structural `Protocol` excluding `str` (such as `SequenceNotStr`).

---

### 3.4 `TestUtils`: Shared `FailExpectation` in `src/test_utils.rs`

- Rename `CommandFailExpectation<'a>` to a single crate-public `pub struct FailExpectation<'a>` with flat fields `{ pub span: Option<&'a str>, pub summary: Option<&'a str>, pub suggestion: Option<&'a str> }` and `pub const EMPTY: Self`.
- Replace `expected_snippet: Option<&'a str>` on both `FailCaseInput::Single` and `FailCaseInput::Project` with `expectation: FailExpectation<'a>`.
- Extract one shared `fail_expectation!` helper macro used by both `rule_test!` and `command_rule_test!`, with an exact 3-field struct-literal arm before the general `..FailExpectation::EMPTY` arm so supplying all 3 fields never triggers `clippy::needless_update` under `-D warnings` while duplicate fields remain a compile error (`E0062`):

  ```rust
  macro_rules! fail_expectation {
      () => { $crate::test_utils::FailExpectation::EMPTY };
      ($snippet:literal) => {
          $crate::test_utils::FailExpectation {
              span: Some(indoc::indoc! { $snippet }),
              ..$crate::test_utils::FailExpectation::EMPTY
          }
      };
      ({ $f1:ident : $v1:literal, $f2:ident : $v2:literal, $f3:ident : $v3:literal $(,)? }) => {
          $crate::test_utils::FailExpectation {
              $f1: Some(indoc::indoc! { $v1 }),
              $f2: Some(indoc::indoc! { $v2 }),
              $f3: Some(indoc::indoc! { $v3 }),
          }
      };
      ({ $( $field:ident : $val:literal ),+ $(,)? }) => {
          $crate::test_utils::FailExpectation {
              $( $field: Some(indoc::indoc! { $val }), )+
              ..$crate::test_utils::FailExpectation::EMPTY
          }
      };
  }
  ```

- Generalize `rule_test!`'s two `@fail_input` arms (`Single` and `Project`) via `$expectation:tt` delegating directly to `fail_expectation!`.
- Share one `validate_fail_expectation(case_label, expectation)` (rejecting empty `summary`/`suggestion` substrings) and one `assert_message_matches(case_label, diagnostic, expectation)` passing the harness-specific case label (`"rule_test! [{rule_name}] ({lang:?}) FAIL case '{case_name}'"` vs. `"command_rule_test! [{rule_name}] FAIL case '{case_name}'"`), calling `validate_fail_expectation` before executing the rule and `assert_message_matches` inside `verify_single_diagnostic` (automatically covering both `Single` and `Project` cases). Declare `validate_fail_expectation` and `assert_message_matches` *below* their callers in `src/test_utils.rs` to satisfy ADR 011 (`callee-before-caller`).
- Update rustdoc on `rule_test!` and `assert_rule_fail_input`, add unit tests in `src/test_utils.rs::tests` exercising pass, mismatch panic, empty-substring panic, and 3-field `{ span, summary, suggestion }` expansion for both `Single` and `Project` fail inputs, and update the 1-line note in [AGENTS.md](../../../AGENTS.md).

---

## 4. Verification, Mutation Testing, and Coverage Plan

1. **Registry & style conformance:** `cargo test --test registry` verifies all three modified `ViolationTemplate`s and `RuleDoc`s (`SUGGESTION_VERBS`, `PLACEHOLDERS`, punctuation, zero judgement words, zero abbreviations, zero quotes, no `_and_` in `pass` case names).
2. **Unit tests in `annotations.rs` (`rstest`):**
   - `collect_covariant_collection_types` covering bare top-level `list` (`false`), top-level `list[int]` (`false`), transparent wrappers `Annotated[Optional[list[int]], "meta"]` (`false`), invariant `list[set[str]]` (`list: false`, no nested recursion), nested `Mapping[str, list[int]]` (`true`), nested transparent wrappers `Mapping[str, Annotated[Optional[list[int]], "meta"] | None]` (`true`), nested union right branch `Mapping[str, None | list[int]]` (`true`), nested bare `Mapping[str, list]` (`true`), `Callable[[int], list[str]]` (`true`), `Generator[list[int], set[str], dict[str, int]]` (`list: true, dict: true`), `AsyncGenerator[list[int], set[str]]` (`list: true`), deduplicated `list[int] | list[str]` (`false | false → false`), `list[int] | Mapping[str, list[int]]` (`false | true → true`), reversed `Mapping[str, list[int]] | list[int]` (`true | false → true`), double-nested deduplicated `Mapping[str, list[int]] | Sequence[list[int]]` (`true | true → true`, killing `|=` → `^=`!), `tuple[tuple[int, ...], ...]` (`true`), `frozenset[frozenset[str]]` (`true`), `tuple[list[int], ...]` (`tuple: false`, `list: true`), and non-union `list[int] + dict[str, int]` (`[]`).
3. **Unit tests in `parameter_usage.rs` (`rstest`):**
   - `(is_mutated_in_place(), is_mutated_or_escaping())` matrix: `x.append(1)`, `x.sort()`, `x.popleft()` (`deque`), `x.move_to_end("k")` (`OrderedDict`), `x[0] = 1`, `del x[0]`, `x += [1]`, `x[0] += 1`, `x.append(x)` → `MutatedInPlace` `(true, true)`; `x.custom()`, `out.append(x)` (parameter as mutating-method argument), `helper(x)`, `return x`, `yield x`, `y = x`, `x = [1]`, `out = []; out += x` (RHS of `+=`), `x.attr += 1`, `cache[x] = 1` (`sub.slice` in `Store` escapes) → `Escaped` `(false, true)`; `del cache[x]` (`sub.slice` in `Del` does not escape), `rows[0].append(1)`, `rows[0][1] = 2`, `len(x)`, shadowed nested `def`/`lambda` → read-only/unused `(false, false)`.
   - `test_parameter_collection_capability` additions: `x += [1]` → `Sequence`, `x.append(1)` → `Sequence`, `for i in x: pass; x.append(1)` → `Sequence`, `isinstance(x, str)` + single pass → `Iterable`, `isinstance(x, str)` + `len(x)` → `Collection`, `isinstance(x, str)` alone → `Unused`, `isinstance(val, x)` (arg `1`) → `Sequence`, `isinstance(*x)` → `Sequence` (`Escaped`), `isinstance(*x, str)` → `Sequence` (`Escaped`), `isinstance(x, str, extra=1)` → `Sequence` (`Escaped`), `id(x)` + single pass → `Iterable`, `type(x)` + single pass → `Iterable`, `type("C", (), x)` → `Sequence` (`Escaped`), `type(*x)` → `Sequence` (`Escaped`), `type(x, extra=1)` → `Sequence` (`Escaped`), `id(x, extra=1)` → `Sequence` (`Escaped`), and parameter named `type` called as `type(val)` → `Sequence` (`Escaped`).
4. **Unit tests in `policy.rs` (`rstest`):**
   - `read_only_parameter_replacements` covering all 4 `ParameterCollectionCapability` values (`Iterable`, `Collection`, `Sequence`, `Unused`) across `CollectionShape::Sequence`, `CollectionShape::Iterable`, `CollectionShape::Mapping`, `CollectionShape::Set`, and mixed unions (`[Sequence, Mapping]` with `Unused` verifying clean comma-separated ABCs rather than the prose ladder, and `[Sequence, Mapping, Iterable]` with `Iterable` verifying deduplication and order).
5. **End-to-end `rule_test!` `{ span, suggestion }` cases (using closing-punctuation anchors wherever asserting the absence of a suffix):**
   - `concrete_collection_parameter.rs`:
     - Single-pass `list` → ``"`collections.abc.Iterable` (single-pass read)."``
     - Sized/multi-pass `list` → ``"`collections.abc.Collection` (`len`, `in`, truthiness, or multi-pass read)."``
     - Indexed `list` → ``"`collections.abc.Sequence` (indexed or reversible read-only access)."``
     - Non-stub unused `list`, `dict`, and `set` (`return 0`, exercising `Some(ParameterUsage::default())` / `Unused`) → verifying `mutable_counterparts` emits `MutableSequence`, `MutableMapping`, and `MutableSet` respectively.
     - Non-stub unused immutable `tuple[int, ...]` (`return 0`, exercising `Some(ParameterUsage::default())` / `Unused`) → capability ladder ending with ``"`collections.abc.Sequence` (indexing)."`` (no `Mutable`).
     - Escaping mixed mutable+immutable `list[int] | frozenset[str]` (`helper(items)`) → ``"`collections.abc.Sequence`, `collections.abc.Set` for read-only access, or `collections.abc.MutableSequence` if mutated downstream."`` (kills deleting `mutable_counterparts`'s mutability filter and covers its `false` branch).
     - Non-stub `Protocol` / `@abstractmethod` whose body calls `return sum(records)` → capability ladder (kills mutating `body_exempt` to `false`).
     - Nested `Mapping[str, list[int]]` with body `return sum(1 for _ in index)` → ``"`collections.abc.Sequence` for read-only access, or `collections.abc.MutableSequence` for in-place mutation."``
     - Nested immutable `Mapping[str, tuple[int, ...]]` → ``"`collections.abc.Sequence` for read-only access."``
     - Deduplicated nested `list[int] | Mapping[str, list[int]]` and `tuple[tuple[int, ...], ...]` with single-pass body → ``"`collections.abc.Sequence` for read-only access"`` (kills any regression to `Iterable`).
     - Mutated `list.append` / `list.sort` → ``"`collections.abc.MutableSequence` for in-place mutation (or suppress with `# omni:ignore[concrete-collection-parameter]` for concrete-only methods such as `list.sort`)."``
     - Mutated same-shape union `list[int] | deque[int]` (`items.clear()`) → ``"`collections.abc.MutableSequence` for in-place mutation (or suppress with `# omni:ignore[concrete-collection-parameter]` for concrete-only methods such as `list.sort`)."`` (exercises `joined_unique_replacements` deduplication).
     - Mutated `set.add` → ``"`collections.abc.MutableSet` for in-place mutation (or suppress with `# omni:ignore[concrete-collection-parameter]` for concrete-only methods such as `set.update`)."``
     - Mutated `dict.setdefault` → ``"`collections.abc.MutableMapping` for in-place mutation (or suppress with `# omni:ignore[concrete-collection-parameter]` for concrete-only methods)."``
     - Mutated mixed union `list[int] | set[str]` (`items.clear()`) → ``"`collections.abc.MutableSequence`, `collections.abc.MutableSet` for in-place mutation (or suppress with `# omni:ignore[concrete-collection-parameter]` for concrete-only methods)."``
     - Mutated mixed mutable+immutable `list[int] | frozenset[str]` (`if isinstance(items, list): items.append(1)`) → ``"`collections.abc.MutableSequence`, `collections.abc.Set` for in-place mutation (or suppress with `# omni:ignore[concrete-collection-parameter]` for concrete-only methods)."``
     - Escaping `list` → ``"`collections.abc.Sequence` for read-only access, or `collections.abc.MutableSequence` if mutated downstream."``
     - Escaping immutable `tuple[int, ...]` and `tuple += (1,)` → ``"`collections.abc.Sequence` for read-only access."``
     - `isinstance(labels, str)` + single-pass `list[str]` → ``"`collections.abc.Iterable` (single-pass read)."``
     - Read-only `dict` and mixed read-only `list[int] | set[str]` (`len(items)`) → ``"`collections.abc.Mapping` (read-only access)."`` and ``"`collections.abc.Collection`, `collections.abc.Set` (read-only access)."``
   - `mutable_collection_parameter.rs`:
     - Single-pass `MutableSequence` → ``"with `collections.abc.Iterable` if"``
     - Sized/multi-pass `MutableSequence` → ``"with `collections.abc.Collection` if"``
     - Indexed `MutableSequence` → ``"with `collections.abc.Sequence` if"``
     - Non-stub unused `MutableSequence` (`return 0`) → capability ladder
     - Read-only `MutableMapping` → ``"with `collections.abc.Mapping` if"``
     - Read-only `MutableSet` → ``"with `collections.abc.Set` if"``
   - `specific_collection_parameter.rs`:
     - `isinstance(labels, str)` + single-pass `Sequence[str]` → fail case asserting `span: "Sequence[str]"` and `suggestion: "collections.abc.Iterable"` (plus `"does not reject a bare `str`"`).
     - `isinstance(labels, str)` alone → pass case (`Unused`).
6. **Gates:**
   - `cargo test` (full workspace + doc tests + `tests/registry.rs` + `tests/architecture_conformance.rs`)
   - `cargo clippy --all-targets -- -D warnings`
   - `RUSTDOCFLAGS="-D warnings" cargo doc --no-deps --document-private-items`
   - `cargo mutants --cap-lints=true --in-diff -- --lib` (`0` surviving mutants)
   - `cargo +nightly llvm-cov --lib --branch` (100% branch coverage on modified functions)
   - `omnicoach code .` (`0` self-lint findings) and `rumdl check --disable MD013`.

---

## 5. Atomic Commit Plan

1. **Commit 1 (`feat(test-utils): support message assertions in rule_test!`):**
   - `src/test_utils.rs`: unify `CommandFailExpectation` → `FailExpectation`, add optional `{ span, summary, suggestion }` arms to `rule_test!` (`Single` and `Project`), update rustdoc, and add unit tests in `test_utils::tests`.
   - `AGENTS.md`: update the 1-line `rule_test!` verification note.
   - `ROADMAP.md`: retire the `*Suggestion text verification (rule_test!)*` tracking bullet under *Rule test harness*.
2. **Commit 2 (`feat(code-lint): emit body-aware suggestions for collection parameters`):**
   - `src/code_lint/ast/python/annotations.rs` & `src/code_lint/ast/python.rs`: `AnnotationCollectionType` and `collect_covariant_collection_types` + unit tests.
   - `src/code_lint/ast/python/effects.rs`: add `deque` and `OrderedDict` mutators to `MUTATING_METHODS`.
   - `src/code_lint/ast/python/parameter_usage.rs`: single monotonic `UsageLevel` lattice, `UseRole::Mutated` vs. `UseRole::Escape`, `is_mutated_in_place()`, `Subscript(Store)` slice escape, `isinstance`/`id`/`type` `Identity` handling, and unit tests.
   - `src/code_lint/policy.rs`: `read_only_parameter_replacements`, `backticked_read_only_abc`, `joined_unique_replacements` + unit tests.
   - `src/code_lint/rules/{concrete,mutable,specific}_collection_parameter.rs`: updated templates, body-aware suggestions, `RuleDoc` clarifications, and `{ span, suggestion }` `rule_test!` cases.
   - `docs/dev/collection_parameter_ux/04_design.md`: finalized design document.
   - `ROADMAP.md`: retire the resolved `tokens: Sequence[str]` ad-hoc note, retire `*Single-hop read-only parameter narrowing*`, and update Prioritized Next Steps item 3.

---

## References

- [Python `collections.abc` — Abstract Base Classes for Containers](https://docs.python.org/3/library/collections.abc.html) — Defines the `Iterable` $\supset$ `Collection` $\supset$ `Sequence` / `Mapping` / `Set` hierarchy, `Mutable*` method surfaces (excluding `list.sort`, `set.update`, and `deque.*left`), and `str` / `bytes` registration under `Sequence`.
- [PEP 585: Type Hinting Generics In Standard Collections](https://peps.python.org/pep-0585/) — Establishes built-in and `collections.abc` generic parameter syntax and container variance rules.
- [`python/typing#256`: `Sequence[str]` includes `str`](https://github.com/python/typing/issues/256) and [`hauntsaninja/useful_types` (`SequenceNotStr`)](https://github.com/hauntsaninja/useful_types) — Primary references for why `Sequence[str]` provides zero bare-`str` exclusion and how structural protocols exclude `str` without concrete `list[str]`.
- [ADR 006: Architectural DAG & Conformance](../decisions/006_architectural_dag_and_conformance.md), [ADR 011: Co-Located Abstraction Ordering](../decisions/011_colocated_abstraction_ordering.md), and [ADR 012: Module Placement by Abstraction](../decisions/012_module_placement_by_abstraction.md) — Govern component boundaries, `CodeLintAst` vs. `CodeLintPolicy` vs. `CodeLintRules` placement, and intra-file declaration ordering.
- [Naming and Message Style Guide](../naming_and_message_style_guide.md) — Specifies bare `{replacement}` prose with inline backticks (§3), `SUGGESTION_VERBS` (§2.4), and `tests/registry.rs` enforcement (§7).

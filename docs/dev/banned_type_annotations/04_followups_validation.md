# Type-Annotation Rules: 04 Follow-ups Validation

> **Status: PRE-REGISTERED (awaiting G2–G4 measurements).** Written and committed on 2026-12-11 before running any prototype detector over the corpora below.

This document pre-registers offline G2–G4 validation for the two type-annotation coverage follow-ups in [ROADMAP.md](../../../ROADMAP.md) Prioritized Next Step #2, extending [03_design.md](03_design.md) and the collection signature rules (`concrete-collection-*`, `mutable-collection-*`, `specific-collection-parameter`, `nullable-collection-return`).

## 1. Corpora

Six pinned Python corpora (`1,119` non-test files) and three pinned Rust corpora (non-test `src/` / `crates/` files):

| Language | Corpus | Commit SHA | Subtree |
| :--- | :--- | :--- | :--- |
| Python | `cpython` | `8e6e75d9102e` | `Lib/` (non-test) |
| Python | `tach` | `7c27c8162f42` | `python/` (non-test) |
| Python | `anyio` | `ab0a88f80c7c` | `src/` (non-test) |
| Python | `trio` | `057924cee1e9` | `src/` (non-test) |
| Python | `starlette` | `3b1f01ec1e19` | `starlette/` (non-test) |
| Python | `mcp-python-sdk` | `643f5e9242b1` | `src/` (non-test) |
| Rust | `omnicoach` | `b184244c402f` | `src/` (self-dogfooding) |
| Rust | `ripgrep` | `e89fff89ac9a` | `crates/` (non-test) |
| Rust | `cargo` | `5f94df4789f0` | `src/` (non-test) |

## 2. Candidates (`B1` and `B2`)

### B1: Module-level `TypeAlias`, PEP 695 `type X = ...`, and Rust `type X = ...;` RHS inspection

- **B1-adhoc (`adhoc-type-annotation`, Python & Rust):** include explicit type-alias right-hand sides (`X: TypeAlias = <rhs>`, PEP 695 `type X[...] = <rhs>`, Rust `type X<...> = <rhs>;`, excluding trait associated types inside `impl Trait for Type` blocks) in `collect_type_annotation_candidates`. Check empirically how often alias names match a configured replacement name (testing whether `alias_name == replacement` must be exempt so `type Dimensions = (Width, Height);` is not flagged when banning `(Width, Height) => Dimensions`).
- **B1-tuple (positional tuples on type aliases, Python & Rust):** inspect all explicit Python (`TypeAlias` / `type X = ...`) and Rust (`type X = ...;`) aliases whose top-level unwrapped RHS is a fixed-length tuple of `≥ 2` elements. Evaluate (1) whether real-world tuple type aliases are defects (hiding an unnamed tuple) or legitimate domain aliases / stdlib plumbing, and (2) whether a new `positional-tuple-alias` rule would be needed (since none of `-parameter`, `-return`, or `-attribute` owns type aliases).

### B2: In-repo `Protocol`, `ABC`, `@abstractmethod`, and Rust `trait` member annotations

Currently `collect_parameter_annotations`, `collect_attribute_annotations`, `collect_function_returns`, and `is_exempt_from_signature_rules` skip **both** interface declarations (`Protocol`, `ABC`, `@abstractmethod`, Rust `trait` items) and implementations (`@override`, `impl Trait for Type`), leaving in-repo interface contracts unchecked.

Measure the exact newly flagged sites when interface **declarations** are inspected while keeping implementations (`@override`, `@overload`, `impl Trait for Type`, dunders) exempt across:

- **B2-tuple:** `positional-tuple-parameter`, `positional-tuple-return`, `positional-tuple-attribute` (Python `Protocol`/`ABC`/`@abstractmethod`, Rust `trait` fn params & returns).
- **B2-concrete:** `concrete-collection-parameter`, `concrete-collection-return`, `concrete-collection-attribute` (Python `Protocol`/`ABC`/`@abstractmethod`).
- **B2-mutable:** `mutable-collection-return`, `mutable-collection-attribute` (Python `Protocol`/`ABC`/`@abstractmethod`, default `RequireExplanation`).
- **B2-nullable:** `nullable-collection-return` (Python `Protocol`/`ABC`/`@abstractmethod`, Rust `trait` fn returns, default `RequireExplanation`).
- **B2-specific:** `specific-collection-parameter` on non-stub `ABC` default methods (stub `Protocol`/`@abstractmethod` bodies remain exempt via `is_exempt_from_body_usage_rules`).
- **B2-adhoc:** `adhoc-type-annotation` (opt-in configured patterns; verify no structural conflicts on `Protocol`/`ABC`/`trait` declarations).

## 3. Labeling Rubric and Pre-Registered Thresholds

For each sub-check, label `100%` of newly added hits when `n ≤ 50`, or a deterministic `50`-hit sample (`seed = 20261211`):

- **TP:** the flagged interface declaration or type alias genuinely violates the rule's stated contract (e.g., an in-repo `Protocol`/`ABC`/`trait` parameter typed as `list[str]` or `(int, int)`, or a nullable collection return `-> Option<Vec<T>>` with no three-state reason) and fixing the declaration site (once, rather than in every `@override` / `impl`) is valid.
- **FP:** the flagged declaration is constrained externally (e.g., stdlib/third-party protocol stubs mirroring an external API, generic/callback signatures that cannot change, or legitimate named tuple aliases in `B1-tuple`).

### Decision Gates

- **B1-adhoc** proceeds if alias RHS extraction is clean and any self-definition edge case (`alias == replacement`) is resolved.
- **B1-tuple** proceeds only if labeled tuple aliases show `< 10%` effective FP rate and justify either a dedicated rule or scope expansion.
- **B2** proceeds for each rule family whose newly added interface-declaration hits show `< 10%` effective FP rate (or clean `RequireExplanation` alignment for `mutable-collection-*` / `nullable-collection-return`) and zero false positives on `omnicoach` itself (`src/`).

## 4. Results

*Pending execution.*

# Explicit Protocol Inheritance: 05 Follow-ups Validation

> **Status: PRE-REGISTERED (awaiting G2–G4 measurements).** Written and committed on 2026-12-11 before running any prototype detector over the corpora below.

This document pre-registers offline G2–G4 validation for the three [uninherited-protocol](../../../src/code_lint/rules/uninherited_protocol.rs) follow-ups listed in [ROADMAP.md](../../../ROADMAP.md) Prioritized Next Step #2, following [validating_a_rule.md](../validating_a_rule.md).

## 1. Corpora

Six pinned public Python repositories (`1,119` non-test `.py` files, plus test files scanned separately because `uninherited-protocol` runs with `RuleTarget::All`):

| Corpus | Commit SHA | Subtree | Non-test `.py` files |
| :--- | :--- | :--- | ---: |
| `cpython` | `8e6e75d9102e` | `Lib/` (excluding tests) | 661 |
| `tach` | `7c27c8162f42` | `python/` | 146 |
| `anyio` | `ab0a88f80c7c` | `src/` | 46 |
| `trio` | `057924cee1e9` | `src/` | 92 |
| `starlette` | `3b1f01ec1e19` | `starlette/` | 36 |
| `mcp-python-sdk` | `643f5e9242b1` | `src/` | 138 |

## 2. Baseline and Candidate Follow-ups (`A1`–`A3`)

- **A0 (Baseline — current `main`):** `uninherited-protocol` with `min-methods = 2`, checking `Protocol`s defined in the same file or runtime-imported (excluding `if TYPE_CHECKING:`), counting public non-property `def` / `async def` methods only.
- **A1 (Unimported workspace `Protocol` discovery):** Extend `A0` to discover all `Protocol`s declared anywhere under the repository's Python source root (including `TYPE_CHECKING`-only imports and unimported modules), keeping the `min-methods = 2` bar and most-derived deduplication. Also measure **A1-tc** (`TYPE_CHECKING` imports only, without scanning unimported modules) as an intermediate point.
- **A2 (External-base `@override` false-positive guard):** When a candidate class has at least one explicit non-structural base class (outside `object`, `Generic`, `Any`) and every method on the class matching the matched `Protocol` carries `@override` (and the `Protocol` is not in the class's resolved MRO), exempt the match. Evaluated over both `A0` and `A1` hits.
- **A3 (Kind-compatible `@property` and annotated-attribute `Protocol` members):** Extend `Protocol` member extraction and concrete class matching to include `@property` getters and class-body `AnnAssign` attributes (matched against concrete class-body `AnnAssign`, `__init__` `self.<attr>` assignments, and `@property` getters), requiring at least one method or `@property` match on the `Protocol` so pure data-attribute `Protocol`s do not collide with unrelated dataclasses or models. Evaluated as **A3-local** (on top of `A0`) and **A3-workspace** (on top of `A1`).

## 3. Labeling Rubric and Pre-Registered Thresholds

Every newly added hit (for `A1`, `A1-tc`, `A3`) and every suppressed hit (for `A2`) is labeled (`100%` if `≤ 50`, else a deterministic `50`-hit random sample with `seed = 20261211`):

- **TP (for `A1` / `A3`):** the concrete class is genuinely intended to implement the matched `Protocol` (same domain responsibility, compatible method semantics), so adding `(ProtocolName)` to its bases is valid and beneficial.
- **FP (for `A1` / `A3`):** incidental bare-name collision with an unrelated `Protocol` (e.g., two unrelated classes both having `read`/`write` or `get`/`set`, or metaclass/circular-import incompatibility).
- **TP (for `A2`):** an `A0`/`A1` hit that `A2` suppresses is genuinely an unrelated collision where `@override` fulfills an external base class; **FN (for `A2`):** `A2` suppresses a true uninherited `Protocol`.

### Decision Gates

- **A1 / A1-tc / A3 proceed** only when the delta hits achieve an effective FP rate `< 10%` (Wilson 95% upper bound `< 10%`, or `0` systematic bare-name collisions when hit count is `< 35`), and at least `≥ 1` genuine TP demonstrates real recall gain (for `A1`, also check cold-scan overhead via prefilter hit rate `source.contains("Protocol")`).
- **A2 proceeds** if it introduces `0` false negatives on all labeled hits and cleanly closes the documented `@override` false-positive class.

## 4. Results

*Pending execution.*

# Unordered Docstring Parameters: 03 Validation

> **Status: PRE-REGISTERED (awaiting G2–G4 measurements).** Written and committed on 2026-12-11 before running any prototype detector over the corpora below.

This document pre-registers offline G2–G4 validation for `unordered-docstring-parameter` ([01_understand.md](01_understand.md)), following [validating_a_rule.md](../validating_a_rule.md). G1 redundancy and references are in [02_references.md](02_references.md).

## 1. Corpora

Six pinned public Python repositories (`1,119` non-test `.py` files) plus `omnicoach`'s own Python scripts and tests (`scripts/`, `tests/`):

| Corpus | Commit SHA | Subtree | Non-test `.py` files |
| :--- | :--- | :--- | ---: |
| `cpython` | `8e6e75d9102e` | `Lib/` (non-test) | 661 |
| `tach` | `7c27c8162f42` | `python/` (non-test) | 146 |
| `anyio` | `ab0a88f80c7c` | `src/` (non-test) | 46 |
| `trio` | `057924cee1e9` | `src/` (non-test) | 92 |
| `starlette` | `3b1f01ec1e19` | `starlette/` (non-test) | 36 |
| `mcp-python-sdk` | `643f5e9242b1` | `src/` (non-test) | 138 |
| `omnicoach` | `b184244c402f` | `scripts/`, `tests/` | self-check |

## 2. Variants

Both variants reuse the exact Google-style section header and entry-parsing rules of `src/code_lint/ast/python/docstrings.rs` (`Args:`, `Arguments:`, `Parameters:`, `Params:`, `Keyword Args:`, `Keyword Arguments:`, `Other Parameters:`), normalize parameter names by stripping leading `*` / `**`, skip `self` / `cls` receivers, ignore documented entries not matching any signature parameter, and ignore undocumented signature parameters:

- **V1 (per-section relative order):** Within each `DocstringSectionKind::Args` section independently, verify that matched signature parameter indices are strictly non-decreasing (duplicates are noted separately).
- **V2 (cross-section combined order):** Concatenate all `DocstringSectionKind::Args` sections in a single docstring (e.g., `Args:` followed by `Keyword Args:`) and verify that matched signature parameter indices are strictly non-decreasing across the combined sequence.

## 3. Labeling Rubric and Pre-Registered Thresholds

Label `100%` of hits when `n ≤ 50`, or a deterministic `50`-hit sample (`seed = 20261211`):

- **TP:** the docstring actually lists documented parameters in an order that disagrees with the function signature, and reordering the docstring entries to match the signature is a clean improvement.
- **FP:** parser artifact (e.g., an indented prose/example line misparsed as a parameter name, a NumPy/reST docstring misread as Google style, or a valid split section / forwarded `**kwargs` key colliding with a parameter name).

### Decision Gates

- **G2 (Problem):** At least `≥ 5` labeled TPs across the corpora (recognizing that Google-style `Args:` sections are concentrated in `mcp-python-sdk`, `tach`, and `omnicoach` rather than `cpython` stdlib).
- **G3 (Remedy):** Reordering entries in `Args:` to match the signature is deterministic and lossless.
- **G4 (Detection):** Wilson 95% upper bound on effective FP rate `< 10%` (or `0` FPs when hit count is modest, with zero parser-artifact false positives).
- **G5 (Mechanism):** Non-blocking code warning (`Consensus::Unopinionated`).
- **G6 (Live benchmark):** Not required (deterministic AST/docstring check with a mechanical fix; [validating_a_rule.md](../validating_a_rule.md) §4).

## 4. Results

*Pending execution.*

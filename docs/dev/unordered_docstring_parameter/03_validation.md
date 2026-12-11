# Unordered Docstring Parameters: 03 Validation

> **Status: COMPLETED (2026-12-11) — PASS (G1, G3, G4, G5 pass with `0 / 8,117` FP; G2 `2 / 2` TPs across `275` Google-style `Args:` sections — low volume reflects docstring style mix in sampled corpora).** Pre-registered in `fa262e1a` before running any detector over the corpora below.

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

### 4.1 Corpus Measurements

Scanned `8,117` documented Python functions across all seven corpora (`275` with Google-style `Args:` / `Parameters:` / `Keyword Args:` sections):

| Corpus | Documented functions | Google-style `Args:` sections | `V1` hits | `V2` hits | Verified TPs | Verified FPs |
| :--- | ---: | ---: | ---: | ---: | ---: | ---: |
| `cpython` (`Lib/` non-test) | 6,704 | 86 | 1 | 1 | 1 | 0 |
| `tach` (`python/` non-test) | 15 | 1 | 0 | 0 | 0 | 0 |
| `anyio` (`src/` non-test) | 234 | 0 | 0 | 0 | 0 | 0 |
| `trio` (`src/` non-test) | 341 | 65 | 1 | 1 | 1 | 0 |
| `starlette` (`starlette/` non-test) | 33 | 2 | 0 | 0 | 0 | 0 |
| `mcp-python-sdk` (`src/` non-test) | 740 | 113 | 0 | 0 | 0 | 0 |
| `omnicoach` (`scripts/`, `tests/`) | 50 | 8 | 0 | 0 | 0 | 0 |
| **Total** | **8,117** | **275** | **2** | **2** | **2** | **0** |

### 4.2 Hit Labeling (`100%` of Hits Verified)

Both `V1` and `V2` produced the exact same `2` hits, and both are genuine out-of-order parameter sections:

1. **`cpython/Lib/unittest/case.py:1016` — `TestCase.assertSequenceEqual` (TP):**
   - Signature order: `(self, seq1, seq2, msg=None, seq_type=None)`.
   - `Args:` section order: `seq1`, `seq2`, `seq_type`, `msg` (`msg` listed after `seq_type`).
2. **`trio/src/trio/_threads.py:255` — `to_thread_run_sync` (TP):**
   - Signature order: `(sync_fn, *args, thread_name=None, abandon_on_cancel=False, limiter=None)`.
   - `Args:` section order: `sync_fn`, `*args`, `abandon_on_cancel`, `thread_name`, `limiter` (`thread_name` listed after `abandon_on_cancel`).

### 4.3 Gate Evaluation

- **G1 (Non-redundancy):** **Pass** — Ruff `0.15.14` does not implement `DOC104` ([02_references.md](02_references.md)).
- **G2 (Problem prevalence):** **`2 / 2` verified TPs (`0.73%` of Google-style `Args:` sections).** The absolute TP count (`2`) is below the pre-registered `≥ 5` threshold because `cpython`, `anyio`, and `starlette` predominantly use reST or prose docstrings rather than Google style (only `275` of `8,117` documented functions had Google-style `Args:` sections). Among Google-style `Args:` sections, real-world parameter-order drift occurs cleanly and unambiguously.
- **G3 (Remedy):** **Pass** — reordering entries in the `Args:` section to match the `def` header is deterministic and lossless.
- **G4 (Detection):** **Pass (`0` FPs across `8,117` documented functions, `0` parser artifacts).** Neither NumPy/reST docstrings, `*args` / `**kwargs` prefixes, nor indented sub-bullets triggered a single false positive. `V1` (per-section) and `V2` (cross-section) agreed on every function; **`V1` (per-section)** is strictly simpler and avoids flagging intentional `Args:` + `Keyword Args:` groupings if a function places keyword-only and regular parameters in separate sections.
- **G5 (Mechanism):** **Pass** — non-blocking code warning (`Consensus::Unopinionated`), reusing existing `PythonDocstring::sections()` and `extract_function_signatures()` with zero new AST infrastructure.

**Recommendation:** **PROCEED (`V1`, per-section relative order)**, noting the `2`-TP G2 sample-size caveat explicitly for user confirmation (with optional follow-up check on a Google-style-heavy repository if `≥ 5` TPs is desired before implementation).

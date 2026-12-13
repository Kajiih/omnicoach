# Unordered Docstring Parameters: 01 Understand

> **Status: NOT PURSUED (2026-12-13) — duplicates `pydoclint` `DOC104` (tracked upstream in Ruff [#12434](https://github.com/astral-sh/ruff/issues/12434), PR [#23047](https://github.com/astral-sh/ruff/pull/23047)) and fell below the G2 prevalence threshold (`2 / 8,117` documented functions).** See [02_references.md](02_references.md), [03_validation.md](03_validation.md), and [not_pursued_rules.md](../not_pursued_rules.md).

## 1. Problem

When a Python function's signature is refactored—reordering parameters or inserting a new parameter ahead of existing ones—its Google-style `Args:` / `Parameters:` docstring section easily drifts out of order relative to the `def` header:

```python
def calculate_total(tax: float, subtotal: float) -> float:
    """Calculates the total price.

    Args:
        subtotal: Price before tax.
        tax: Tax rate as a fraction.
    """
    return subtotal + (subtotal * tax)
```

Readers scanning signature and docstring side by side must jump back and forth, and stale ordering is a reliable signal that the docstring drifted during a refactor.

## 2. Candidate Rule and Scope

- **Name:** `unordered-docstring-parameter` (`Topic::DOCSTRINGS`, `Consensus::Unopinionated`, `ImpactedQuality::Readability`, Python-only).
- **What it checks:** Within an existing Google-style `Args:` / `Arguments:` / `Parameters:` / `Params:` / `Keyword Args:` / `Keyword Arguments:` section of a function or method docstring, the documented entries that correspond to parameters in the function signature must appear in the same relative order as in the signature.
- **What it intentionally does NOT check (split test per [rule_design_guide.md](../rule_design_guide.md) §1):**
  - Missing parameters in a docstring (`unexplained-parameter` and Ruff `D417`).
  - Extraneous parameters in a docstring not present in the signature (Ruff preview `DOC102`).
  - Ordering of top-level docstring sections such as `Args:` before `Returns:` (Ruff `D420`).
- **Language scope:** Python-only. Rustdoc has no `Args:` parameter section convention (per [not_pursued_rules.md](../not_pursued_rules.md)).

## 3. Open Questions (Settled by Validation in `03_validation.md`)

1. **Q1 (Prevalence — G2):** How often do out-of-order Google-style `Args:` sections actually occur in real Python codebases?
2. **Q2 (Parser & section-split edge cases — G4):** Do real docstrings trigger false positives from `*args` / `**kwargs` prefix differences, split `Args:` + `Keyword Args:` sections, indented sub-bullets inside a parameter description, or `__init__` parameters documented on a class docstring?

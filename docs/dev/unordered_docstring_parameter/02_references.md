# Unordered Docstring Parameters: 02 References

## 1. G1 Redundancy Audit

Checked against installed Ruff `0.15.14` (`961` rules), `pydoclint`, Pylint, and `omnicoach`:

| Tool | Relevant rules | Covers `unordered-docstring-parameter`? |
| :--- | :--- | :--- |
| **Ruff (`D` & `DOC`)** | `D417` (`undocumented-param`), `D420` (`incorrect-section-order`), preview `DOC102` (`docstring-extraneous-parameter`), `DOC201`/`202`/`402`/`403`/`501`/`502` | **Tracked upstream.** Not yet merged in Ruff `0.15.14`, but tracked under [astral-sh/ruff#12434](https://github.com/astral-sh/ruff/issues/12434) with open PR [astral-sh/ruff#23047](https://github.com/astral-sh/ruff/pull/23047) implementing `DOC104`. |
| **`pydoclint`** | `DOC104` ("Arguments are the same in the docstring and the function signature, but are in a different order") | **Yes.** `pydoclint` checks `DOC104` whenever the documented and signature parameter sets match. Because existing Google-style `Args:` sections are already expected to be complete (`97%–100%` complete in [03c_section_requirements.md](../complex_function_docstring/03c_section_requirements.md), enforced by Ruff `D417` + `DOC102`), checking relative order on partial subsets is not a distinct user workflow worth duplicating `DOC104` for. |
| **Pylint / Mypy / Pyright** | None | **No.** |

**G1 verdict:** **Not pursued** — mechanical docstring-vs-signature parity (`D417`, `D420`, `DOC102`, `DOC104`, `DOC201`, `DOC402`, `DOC501`) belongs in Ruff and `pydoclint` rather than duplicating `DOC104` in Omni (see [not_pursued_rules.md](../not_pursued_rules.md)). Omni's docstring rules focus on semantic and cross-file MRO checks (`unexplained-parameter`, `unexplained-optional-*`, `annotated-type-in-docstring`, `verb-led-*`, `@override` docstring rules) that neither Ruff nor `pydoclint` perform.

## 2. Shared-Helper Inventory

`omnicoach` already has both inputs required by the rule with zero new AST parsing:

- Signature parameter order: `extract_function_signatures(file)` (`src/code_lint/ast/python/functions.rs`, preserving positional-only, positional-or-keyword, `*args`, keyword-only, and `**kwargs` in exact source order).
- Google-style `Args:` section entries in source order: `PythonDocstring::sections()` (`src/code_lint/ast/python/docstrings.rs`, `DocstringSectionKind::Args` and `section.entries`, already preserving entry names and line indices in declaration order).

## References

- [Google Python Style Guide §3.8.3: Functions and Methods (`Args:`)](https://google.github.io/styleguide/pyguide.html#383-functions-and-methods): defines Google-style `Args:` sections, listing `*foo` and `**bar` with their leading asterisks and matching the function signature.
- [`pydoclint` Violation Codes (`DOC104`)](https://jsh9.github.io/pydoclint/violation_codes.html): defines `DOC104` for signature-vs-docstring argument ordering mismatches.
- [Ruff Rules Reference (`pydocstyle` `D` & `pydoclint` `DOC`)](https://docs.astral.sh/ruff/rules/): confirms Ruff implements `D417`, `D420`, and `DOC102`/`201`/`202`/`402`/`403`/`501`/`502`.
- [astral-sh/ruff#12434](https://github.com/astral-sh/ruff/issues/12434) and [astral-sh/ruff#23047](https://github.com/astral-sh/ruff/pull/23047): upstream Ruff tracking issue and open PR implementing `DOC104` (`docstring-different-order-parameters`).

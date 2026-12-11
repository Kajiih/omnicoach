# Unordered Docstring Parameters: 02 References

## 1. G1 Redundancy Audit

Checked against installed Ruff `0.15.14` (`961` rules), `pydoclint`, Pylint, and `omnicoach`:

| Tool | Relevant rules | Covers `unordered-docstring-parameter`? |
| :--- | :--- | :--- |
| **Ruff `0.15.14`** | `D417` (`undocumented-param`), `D420` (`incorrect-section-order`), preview `DOC102` (`docstring-extraneous-parameter`), `DOC201`/`202`/`402`/`403`/`501`/`502` | **No.** Ruff has not implemented `DOC104`. |
| **`pydoclint`** | `DOC104` ("Arguments are the same in the docstring and the function signature, but are in a different order") | **Partial.** Standalone tool (`pydoclint`) only checks `DOC104` when the full argument sets match (pairing with `DOC101`, which `omnicoach` intentionally rejected in [03c_section_requirements.md](../complex_function_docstring/03c_section_requirements.md)). `unordered-docstring-parameter` checks relative order even when an `Args:` section documents only a subset of parameters. |
| **Pylint / Mypy / Pyright** | None | **No.** |

**G1 verdict:** **Pass** (not covered by Ruff `0.15.14` or any standard linter/type checker in Omni's baseline stack).

## 2. Shared-Helper Inventory

`omnicoach` already has both inputs required by the rule with zero new AST parsing:

- Signature parameter order: `extract_function_signatures(file)` (`src/code_lint/ast/python/functions.rs`, preserving positional-only, positional-or-keyword, `*args`, keyword-only, and `**kwargs` in exact source order).
- Google-style `Args:` section entries in source order: `PythonDocstring::sections()` (`src/code_lint/ast/python/docstrings.rs`, `DocstringSectionKind::Args` and `section.entries`, already preserving entry names and line indices in declaration order).

## References

- [Google Python Style Guide §3.8.3: Functions and Methods (`Args:`)](https://google.github.io/styleguide/pyguide.html#383-functions-and-methods): defines Google-style `Args:` sections, listing `*foo` and `**bar` with their leading asterisks and matching the function signature.
- [`pydoclint` Violation Codes (`DOC104`)](https://jsh9.github.io/pydoclint/violation_codes.html): defines `DOC104` for signature-vs-docstring argument ordering mismatches.
- [Ruff Rules Reference (`pydocstyle` `D` & `pydoclint` `DOC`)](https://docs.astral.sh/ruff/rules/): confirms Ruff implements `D417`, `D420`, and `DOC102`/`201`/`202`/`402`/`403`/`501`/`502`, without `DOC104`.

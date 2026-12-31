# Inline Teardown in Python Tests: 02 References

This document records the G1 redundancy audit across existing Python linters and summarizes the primary SOTA sources grounding the candidate variants and labeling rubric in [03_validation.md](03_validation.md).

## 1. G1 Redundancy Audit

Checked against Ruff's complete rule catalog (`docs.astral.sh/ruff/rules/`), Pylint, `eslint-plugin-jest`, `tsDetect`, and `PyNose`:

| Existing tool / rule | What it checks | Gap relative to inline test teardown |
| :--- | :--- | :--- |
| **Ruff `B012` / `SIM107` / `PLE0116`** | `return`, `break`, or `continue` inside `finally:` (which silently swallows exceptions) | Does not check non-jumping manual teardown, multi-statement cleanup leaks, or bypassed context managers / fixtures. |
| **Ruff `RUF072`** (`useless-finally`) | Empty `finally: pass` blocks | Does not check non-empty teardown blocks. |
| **Ruff `SIM115` / Pylint `R1732`** | Stdlib file-opening calls (`open`, `Path.open`, `TemporaryFile`, etc.) used without `with` | Hardcoded to stdlib file/resource constructors; misses user servers, sockets, async generators, `os.close`, `chmod`, `signal.signal`, `ContextVar.reset`, and multi-statement `finally:` leak bugs. |
| **Ruff `PT017`** (`pytest-assert-in-except`) | `assert` inside `except` blocks | Targets `except`, not `try`/`finally`. |
| **Ruff `PT021`** (`pytest-fixture-finalizer-callback`) | `request.addfinalizer` inside `@pytest.fixture` | Explicitly prefers `yield` fixtures over `request.addfinalizer`; does not flag `try`/`finally` inside `test_*` functions. |
| **`tsDetect` / `PyNose` / `eslint-plugin-jest`** | *Conditional Test Logic* (`if`/`for`/`while`/`switch`/ternary) and *Exception Handling* (`try/except`, `catch`, `throw`/`raise`) | None flag bare `try`/`finally` teardown blocks. |

**G1 verdict:** **Pass (uncovered).** No existing Python linter or test-smell detector flags inline `try`/`finally` teardown in test functions or multi-statement `finally:` cleanup leak hazards.

## 2. Key Insights from Primary SOTA Sources

1. **Why Python introduced `with` and `ExitStack` over `try`/`finally` (PEP 343 & Python `contextlib` docs):**
   - PEP 343 explicitly introduced `with` *"to make it possible to factor out standard uses of `try/finally` statements"* without hiding control flow.
   - Python's `contextlib` documentation (*Replacing any use of `try-finally` and flag variables*) identifies two structural costs of `try`/`finally`: (a) setup and cleanup end up separated by arbitrarily long bodies, hurting code review and maintenance, and (b) managing multiple or conditional cleanups without `ExitStack` forces flag variables or nested `try`/`finally` chains. `ExitStack` / `AsyncExitStack` register cleanup up front alongside acquisition (`stack.callback(fn, *args)` / `stack.push_async_callback(...)`) and execute every callback LIFO even if an earlier cleanup raises.
2. **Test-teardown hierarchy in xUnit and `pytest` (Meszaros; `pytest` *Safe teardowns*; `unittest`):**
   - Meszaros (*Inline Teardown*, *Implicit Teardown*, *Automated Teardown*) notes that teardown logic *"is not important from the perspective of Tests as Documentation"* and warns that multi-resource inline teardown in `finally:` requires nesting `try`/`finally` around every cleanup step so one cleanup failure does not abort the rest—otherwise later resources leak silently.
   - `pytest`'s *Safe teardowns* documentation recommends **composable single-resource `yield` fixtures** (one state-changing action per fixture) so setup failures halfway through a test still tear down every already-acquired resource automatically in reverse order, and explicitly recommends `yield` fixtures ahead of `request.addfinalizer` (mirrored by Ruff `PT021`).
   - Python's `unittest.TestCase` provides `addCleanup(fn, *args, **kwargs)`, `IsolatedAsyncioTestCase` provides `addAsyncCleanup(...)` (since Python 3.8), and both provide `enterContext(cm)` / `enterAsyncContext(cm)` (since Python 3.11) to replace inline `try`/`finally` inside `unittest` suites.
3. **Counter-pressure from DAMP tests (Software Engineering at Google, Ch. 12):**
   - Google SWE Book Ch. 12 (*Make Your Tests Complete and Concise* and *Tests and Code Sharing: DAMP, Not DRY*) cautions against extracting one-off, test-specific setup/cleanup into distant fixtures when doing so hides test behavior and forces readers to jump between helpers.
   - This directly informs our candidate comparison in [03_validation.md](03_validation.md): extracting a one-off single-line `finally:` cleanup into a distant `@pytest.fixture` can reduce clarity, whereas `with` / `contextlib.closing` / `aclosing` / `monkeypatch` / `ExitStack` keep cleanup local (DAMP) while fixing multi-step leak hazards.

## 3. Shared-Helper Inventory (`rule_batch_playbook.md` §0)

Existing helpers in `omnicoach` that any surviving rule would reuse (no production code added until G2–G5 validation passes):

- **`src/code_lint/ast/python/test_analysis.rs`:** `collect_outer_python_test_functions` (outermost `def test` / `def test_*`, sync and async), `SourceOrderVisitor` stopping at `Stmt::FunctionDef` / `Stmt::ClassDef` / `Expr::Lambda`.
- **`src/code_lint/ast/python/statement_spans.rs`:** `Stmt::Try` header-span resolution (already supports `omni:ignore` placement on `try:` headers).

## References

- [PEP 343 — The "with" Statement](https://peps.python.org/pep-0343/): establishes `with` and context managers as Python's mechanism for factoring out repetitive `try`/`finally` resource management without obscuring control flow.
- [Python Documentation: `contextlib` — Replacing any use of `try-finally` and flag variables](https://docs.python.org/3/library/contextlib.html#replacing-any-use-of-try-finally-and-flag-variables): documents why `try`/`finally` separates setup from cleanup and establishes `ExitStack` / `AsyncExitStack` (`callback`, `push_async_callback`) and `closing` / `aclosing` as standard-library replacements.
- [`pytest` Documentation: Teardown/Cleanup & Safe teardowns](https://docs.pytest.org/en/stable/how-to/fixtures.html#teardown-cleanup-aka-fixture-finalization): recommends composable single-resource `yield` fixtures ahead of `request.addfinalizer` to prevent partial-teardown leaks.
- [Python Documentation: `unittest.TestCase.addCleanup` & `enterContext`](https://docs.python.org/3/library/unittest.html#unittest.TestCase.addCleanup): defines LIFO cleanup registration and context-manager entry for `unittest` / `IsolatedAsyncioTestCase`.
- [Gerard Meszaros, *xUnit Test Patterns* — Inline Teardown, Implicit Teardown, Automated Teardown](http://xunitpatterns.com/Inline%20Teardown.html): classifies inline `try`/`finally` teardown costs and shows why sequential multi-resource cleanup inside one `finally:` silently skips later cleanups on error.
- [Software Engineering at Google, ch. 12: Unit Testing (Winters, Manshreck & Wright, 2020)](https://abseil.io/resources/swe-book/html/ch12.html): establishes DAMP over DRY clarity trade-offs when deciding whether to keep single-test setup/teardown inline versus extracting fixtures.
- [Ruff Rules: `B012`, `PT017`, `PT021`, `SIM115`, `RUF072`](https://docs.astral.sh/ruff/rules/) and [Pylint `R1732` (`consider-using-with`)](https://pylint.readthedocs.io/en/stable/user_guide/messages/refactor/consider-using-with.html): authoritative G1 redundancy baseline for existing Python lint rules.
- [Wang et al., *PyNose: A Test Smell Detector For Python*, ASE 2021 (`arXiv:2108.04639`)](https://arxiv.org/abs/2108.04639) and [Peruma et al., *Test Smell Types* (`tsDetect`)](https://testsmells.org/pages/testsmells.html): confirm standard test-smell detectors separate conditional/exception-catching smells from bare `try`/`finally` teardown.

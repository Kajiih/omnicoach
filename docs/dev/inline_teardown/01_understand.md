# Inline Teardown in Python Tests: 01 Understand

> **Status: DECIDED — DROPPED FOR NOW AT G4 (TRACKED FOR FUTURE INVESTIGATION).** Offline G1–G5 validation across six previously uninspected Python test suites (`3,821` files, `11,195` tests) completed in [03_validation.md](03_validation.md): under the pre-registered rubric (factually corrected, with population-weighted stratified estimates), only `V4` (`8.1%` Strict FP, `0.0%` Hard FP) cleared `< 10%` (`V3`: `10.9%` / `0.0%`; `V2`: `32.6%` / `5.2%`, or `30.9%` / `2.7%` fixture-guarded), while under a stricter single-antipattern sensitivity rubric excluding repetition credit on single-resource `asyncio.StreamWriter` two-step closes (`22/46` of `V3`), every pre-registered variant exceeded `25%` Strict FP (`V3` `50.0%`, `V4` `38.4%`, `V2` `43.0%`). Recorded in [not_pursued_rules.md](../not_pursued_rules.md) and tracked for future investigation in [ROADMAP.md](../../../ROADMAP.md). Prior art and G1 redundancy are in [02_references.md](02_references.md).

## 1. Problem

Issue [#16](https://github.com/Kajiih/omnicoach/issues/16) separated bare Python `try: ... finally:` teardown blocks (no `except` or `except*` handlers) from [`logic-in-tests`](../../../src/code_lint/rules/logic_in_tests.rs). That separation fixed a category error—bare `try`/`finally` cannot skip assertions conditionally or swallow exceptions via an `except` clause—while surfacing a distinct test-hygiene and reliability question: **should a dedicated rule flag manual `try`/`finally` teardown inside Python test functions, and at what granularity?**

Exploratory calibration across six modern Python `pytest` repositories (`pytest`, `trio`, `anyio`, `httpx`, `starlette`, `mcp-python-sdk`; `650` test files, `10,760` test functions) identified `165` top-level bare `try`/`finally` blocks (`104` without inner branching or loops, `61` with inner `if`/`for`/`while`/`try-except` now caught directly by `logic-in-tests`). Manual audit of all `104` logic-free blocks exposed four concrete failure modes and maintenance costs:

1. **Silent resource leaks on multi-statement `finally:` blocks (`19 / 104`, `18.3%`):** Sequential cleanup statements inside one `finally:` (`stdout_double.close(); os.close(out_r); os.close(out_w)`, or `popen.kill(); popen.wait(); popen.stdin.close(); popen.stdout.close()`) abort on the first exception, skipping all subsequent cleanups and leaking file descriptors, child processes, or global state.
2. **Repeated inline teardown boilerplate (`47 / 104`, `45.2%`):** Identical `finally:` teardown blocks copied `2–8×` inside a single test file (such as `8× await iterator.aclose()`, `6× portal_cm.__exit__`, `5× root.handlers = handlers`, `6× auth_context_var.reset(reset)`), obscuring test intent and duplicating lifecycle plumbing that belongs in a composable `@pytest.fixture` (`yield`), a `@contextmanager` helper, or stdlib `contextlib.aclosing`.
3. **Bypassed context managers and built-in fixtures:** Wrapping resources that already support `with` / `async with` (files, sockets, HTTP clients, `anyio` streams), stdlib `contextlib.closing` / `aclosing`, or `pytest`'s `monkeypatch` / `tmp_path` in manual `try`/`finally` hides missing lifecycle ergonomics on the SUT and separates acquisition from release across the test body.
4. **Legitimate exceptions that constrain any blanket ban:** The same calibration audit found three narrow legitimate uses of bare `try`/`finally` in tests:
   - testing Python's `finally:` / cancellation-unwinding semantics directly (`4 / 165`, `2.4%`, e.g., `try: await c.wait() finally: assert c.locked()`),
   - testing a manual lifecycle API directly (`~6 / 165`, `3.6%`, e.g., `lock.acquire()` / `lock.release()`, `client.close()`, `monkeypatch.undo()`), and
   - single-statement, one-off, non-context-manager restores—especially when scoped mid-test inside an enclosing `with` / `async with` block (`20 / 104` are directly inside `with`/`async with`, where test-end teardown would run too late and deadlock or break subsequent assertions).

## 2. Pit of Success and Rule Granularity

Per [rule_design_guide.md](../rule_design_guide.md) §1 and §7, inline test teardown fails the Split Test against `logic-in-tests` because both its failure mode (resource leaks on partial cleanup, bypassed scoped lifecycles, duplicated teardown boilerplate) and its pit-of-success remedies differ completely from conditional branching:

```mermaid
flowchart TD
    T["Need deterministic cleanup in a Python test"] --> Q1{"Process/env/cwd/attr\nor temp file?"}
    Q1 -->|yes| F1["Built-in fixture\nmonkeypatch / tmp_path"]
    Q1 -->|no| Q2{"Resource supports with/async with\nor .close() / .aclose()?"}
    Q2 -->|yes| F2["with / async with\nor contextlib.closing / aclosing"]
    Q2 -->|no| Q3{"Shared across >= 2 tests\nand test-end scoped?"}
    Q3 -->|yes| F3["Composable @pytest.fixture (yield)\nor @contextmanager helper"]
    Q3 -->|no| F4["contextlib.ExitStack / AsyncExitStack\nstack.callback(fn, *args)"]
```

- **Why `request.addfinalizer` is not the primary remedy:** `pytest`'s own fixture guide recommends `yield` fixtures over `request.addfinalizer`, Ruff `PT021` flags unnecessary `request.addfinalizer` in fixtures, and `request.addfinalizer` is sync-only, `pytest`-only, zero-argument (forcing `lambda`), and test-end scoped only (cannot clean up before exiting an enclosing `async with` task group). By contrast, `contextlib.ExitStack` / `AsyncExitStack` is standard-library Python, works in both `pytest` and `unittest`, handles both sync and async callbacks with `*args`, keeps cleanup colocated next to setup (DAMP), runs every callback LIFO even if an earlier cleanup raises, and scopes cleanly to inner `with` blocks.

## 3. Language Scope

This candidate is **Python-only**:

- Rust has no `try`/`finally` statement; deterministic scope-bound teardown is already encoded in the language via `Drop` RAII guards (and `scopeguard` / `tempfile::TempDir`).

## 4. Scope Decisions and Open Questions

### Scope Decisions

- **D1 (Separate rule from `logic-in-tests`):** Keep `logic-in-tests` strictly about conditional branches and loops (`#16`); any teardown rule ships under its own rule name, rationale, suggestion, and `when_to_allow` documentation.
- **D2 (Test functions only):** Target `RuleTarget::TestsOnly` and inspect outermost `def test` / `def test_*` (sync and async) bodies, skipping nested `def`, `class`, and `lambda` definitions (consistent with `logic-in-tests`, `too-many-assertions`, and `multi-phase-test`). Production `try`/`finally` is out of scope because `@contextmanager` / `__enter__`/`__exit__` implementations legitimately wrap `yield` in `try`/`finally`.
- **D3 (Calibration-vs-evaluation separation):** The six repositories inspected during `#16` exploration (`pytest`, `trio`, `anyio`, `httpx`, `starlette`, `mcp-python-sdk`) are quarantined as the **Calibration Set** and must not score the candidate variants in [03_validation.md](03_validation.md).

### Non-Goals

- **N1 (Jump statements in `finally:`):** Already owned by Ruff `B012` (`jump-statement-in-finally`), `SIM107`, and `PLE0116`.
- **N2 (Empty `finally: pass` blocks):** Already owned by Ruff `RUF072` (`useless-finally`).
- **N3 (Bare `open(...)` without `with` in production or tests):** Already owned by Ruff `SIM115` (`open-file-without-context-manager`) and Pylint `R1732` (`consider-using-with`).
- **N4 (Branching or loops inside `try`/`finally`):** Already caught directly on the inner `if`/`for`/`while`/`try-except` by `logic-in-tests` after `#16`.

### Open Questions (Settled by Validation in `03_validation.md`)

1. **Q1 (Prevalence on unseen corpora):** How often do bare `try`/`finally` blocks—and each structural sub-pattern (multi-statement `finally:`, nested bare `try`/`finally`, single `.close()`/`.aclose()`, single-statement custom restore, `assert`-in-`finally`)—occur across unseen general and async/networking Python test suites?
2. **Q2 (Effective FP rate across variants):** On unseen test suites, which detector granularity (`V1` all bare `try`/`finally`, `V2` excluding `assert`-in-`finally`, `V3` multi-statement or nested bare `try`/`finally`, `V4` `V3` plus single `.close()`/`.aclose()`) meets [validating_a_rule.md](../validating_a_rule.md)'s `< 10%` effective false-positive bar under strict labeling?
3. **Q3 (Enforcement mode and default activation):** Does a surviving variant belong as a default-on `ban` rule (`Opinionated`), a `require-explanation` rule ([rule_design_guide.md](../rule_design_guide.md) §5), or should broad `V1`/`V2` be dropped in favor of a narrower high-precision variant (`V3`/`V4`)?

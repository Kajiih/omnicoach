# Structured-Concurrency Service Lifecycle Rules: 03 Validation

> **Status: PRE-REGISTERED (awaiting G2–G5 measurements).** Written and committed on 2026-12-11 before running any candidate detector over the corpora below.

This document pre-registers the offline G2–G5 validation of the five structured-concurrency service lifecycle checks described in [01_understand.md](01_understand.md), following [validating_a_rule.md](../validating_a_rule.md). G1 redundancy and primary sources are in [02_references.md](02_references.md).

## 1. Corpora

Six pinned public Python repositories (`1,119` non-test `.py` files total), split into two slices so general-Python false positives and structured-concurrency async usage are measured separately (test files are scanned separately for C5 to compare `RuleTarget::Production` vs. `RuleTarget::All`):

| Slice | Corpus | Commit SHA | Subtree | Non-test `.py` files | Role |
| :--- | :--- | :--- | :--- | ---: | :--- |
| **General** | `cpython` | `8e6e75d9102e` | `Lib/` (excluding `test/`, `tests/`, `test_*.py`) | 661 | Stdlib sync Python + `asyncio` |
| **General** | `tach` | `7c27c8162f42` | `python/` | 146 | Modern typed sync Python application |
| **Async** | `anyio` | `ab0a88f80c7c` | `src/` | 46 | Reference structured-concurrency `TaskGroup` / `AsyncResource` library |
| **Async** | `trio` | `057924cee1e9` | `src/` | 92 | Nursery / structured-concurrency reference library |
| **Async** | `starlette` | `3b1f01ec1e19` | `starlette/` | 36 | Typed ASGI async web framework (`anyio` lifespans, streams) |
| **Async** | `mcp-python-sdk` | `643f5e9242b1` | `src/` | 138 | Typed async service SDK (`anyio.TaskGroup`, `AsyncExitStack`, `@asynccontextmanager`, `Protocol`) |

All detectors are implemented with Python 3.13 `ast` plus per-file import resolution (matching `omnicoach`'s `ImportMap` semantics) and run locally without modifying product code.

## 2. Candidates and Variants

Each candidate is evaluated both in its [ROADMAP.md](../../../ROADMAP.md) baseline shape and in SOTA-informed narrowed variants designed to address the tensions identified in [02_references.md](02_references.md) §2:

### C1: `two-phase-lifecycle`

- **C1a (ROADMAP core):** non-`Protocol` class defines `def` or `async def` named in `{start, stop, close, aclose}`, exempting `@override` and `@abstractmethod`.
- **C1a+ (ROADMAP extended):** `C1a` with `{start, stop, close, aclose, run, reset}`.
- **C1b (async-only):** `async def` named in `{start, stop, close, aclose}` on a non-`Protocol` class, exempting `@override` and `@abstractmethod`.
- **C1c-all (paired two-phase, sync + async):** non-`Protocol` class defines at least one startup verb in `{start, connect, initialize}` **and** at least one teardown verb in `{stop, close, aclose, disconnect}` (exempting `@override` and `@abstractmethod`).
- **C1c-async (paired two-phase, async):** `C1c-all` where at least one of the paired lifecycle methods is `async def`.
- **C1c-no-cm (paired two-phase without context manager):** `C1c-async` additionally exempting classes that define `__aenter__` / `__aexit__` or inherit `AsyncResource`.

### C2: `protocol-lifecycle-method`

- **C2a (ROADMAP full):** `Protocol` subclass (`typing.Protocol` / `typing_extensions.Protocol`, resolved via imports) declares any method in `{open, run, start, stop, close, aclose, reset}`, exempting `@override`.
- **C2b (narrow lifecycle verbs):** `Protocol` subclass declares any method in `{start, stop, close, aclose}`, exempting `@override`.
- **C2c (mixed operational + lifecycle `Protocol`):** `C2b` AND the `Protocol` declares at least one non-dunder operational method outside `{open, run, start, stop, close, aclose, reset}` (exempting pure resource-closing protocols such as `SupportsClose` / `AsyncCloseable`).

### C3: `task-group-parameter`

- **C3a (ROADMAP all-functions):** any function or method (including `Protocol` and `ABC` methods) has a parameter whose annotation resolves (including `Optional[X]` / `X | None`) to `asyncio.TaskGroup`, `anyio.abc.TaskGroup`, `anyio.TaskGroup`, or `trio.Nursery`, exempting `__init__`, `__new__`, `@classmethod`, and `@override`.
- **C3b (methods & `Protocol`s only):** `C3a` restricted to methods inside a class body (excluding module-level functions and `@(async)contextmanager` functions).
- **C3c (public operational methods only):** `C3b` also excluding private methods (`_...`) and `__enter__` / `__aenter__`.

### C4: `unscoped-open-method`

- **C4a (ROADMAP all `open`):** non-`Protocol` class defines `def open` or `async def open` lacking `@classmethod` + `@(async)contextmanager`, exempting `@override` and `@abstractmethod`.
- **C4b (async `open` only):** non-`Protocol` class defines `async def open` lacking `@classmethod` + `@asynccontextmanager`, exempting `@override` and `@abstractmethod`.
- **C4c (`@classmethod` `open` not returning a CM):** `@classmethod` `def open` / `async def open` lacking `@(async)contextmanager` whose return annotation is not a recognized context manager (`AbstractContextManager`, `AbstractAsyncContextManager`, `ContextManager`, `AsyncContextManager`, `Self`, or a class in the same file defining `__enter__`/`__aenter__`).

### C5: `unscoped-service`

- **C5a-prod / C5a-test (explicit `@classmethod @(async)contextmanager open` bypass):** across each corpus, find every class defining a `@classmethod` + `@(async)contextmanager` `open` method, then flag direct `Service(...)` calls (resolved via same-file definition or module imports) and `cls(...)` calls in other `@classmethod`s of `Service`, outside `Service.open` (measured separately on non-test files `C5a-prod` and test files `C5a-test`).
- **C5b (diagnostic prevalence check):** count all classes across the six corpora defining *any* `@classmethod` + `@(async)contextmanager` factory method regardless of name (`open`, `create`, `connect`, `start`, etc.) and any module-level `@(async)contextmanager` factory functions returning/yielding a service class, to measure real-world prevalence of the born-running pattern.

## 3. Labeling Rubric and Pre-Registered Thresholds

### Effective False-Positive Rubric (`validating_a_rule.md` §1)

Every labeled hit is classified as a **true positive (TP)** or an **effective false positive (FP)**:

- **TP:** the flagged code actually exhibits the targeted lifetime/two-phase defect **and** the rule's prescribed remedy (replacing with `@classmethod @(async)contextmanager open`, removing lifecycle methods from the `Protocol`, capturing `TaskGroup` on `self`, or calling `Service.open`) is semantically valid without breaking the type's public contract or idiomatic Python/Trio/AnyIO/asyncio resource protocols.
- **FP:** the flagged construct is idiomatic or required by a valid contract—for example:
  - `AsyncResource.aclose()` or context-manager-backed `close()`/`aclose()` on streams, files, sockets, pools, or clients;
  - domain verbs unrelated to service lifetime (`Timer.start/stop`, `Parser.reset`, `Command.run`, `Path.open`, `ZipFile.open`, `TarFile.open`, `Browser.open`);
  - pure resource-closing structural protocols (`SupportsClose`, `AsyncCloseable`);
  - helper functions or task-spawning coroutines taking `nursery` / `TaskGroup` in the pattern explicitly documented by Smith (2018), Trio, AnyIO, and CPython;
  - `@classmethod` `open()` factories returning an `Abstract(Async)ContextManager` object directly;
  - valid subclass `super().__init__` or internal delegation inside a scoped factory.

### Sampling Plan

- When a variant produces `≤ 50` hits across the 6 corpora, label **100%** of hits.
- When a variant produces `> 50` hits, draw a deterministic stratified random sample (`seed = 20261211`, up to `25` from General and `25` from Async; if one slice has `< 25`, take all of it and fill up to `50` from the other slice) and report both per-slice and pooled Wilson 95% confidence intervals.

### Decision Gates

| Gate | Threshold for **Default-On** | Threshold for **Opt-In / Explicit-Contract** | Drop when |
| :--- | :--- | :--- | :--- |
| **G2 Problem** | `≥ 5` labeled TPs across the 6 corpora showing concrete harm | Either `≥ 5` labeled TPs, or an explicit opt-in architectural contract (`C5`) whose precondition (`@classmethod @(async)contextmanager open`) is rare in general OSS but structurally unambiguous when adopted | `0` TPs and no explicit opt-in structural contract |
| **G3 Remedy** | Single canonical remedy is sound on every TP and does not contradict SOTA | Same | Remedy contradicts primary SOTA or introduces a worse hazard (e.g., dangling closed `TaskGroup`) |
| **G4 Detection** | Wilson 95% upper bound on effective FP rate **`< 10%`** on **both** General and Async slices | Point-estimate effective FP rate **`< 10%`** on Async slice (or `0%` structural FP on explicit-contract `C5`), with clearly documented scope | Effective FP rate `≥ 10%` on the target slice |
| **G5 Mechanism** | Non-blocking code warning with low churn (`< 10%` FP) on general Python | Non-blocking code warning disabled by default (opt-in) so general Python repositories pay zero churn | Churn exceeds benefit even when opted in |
| **G6 Live benchmark** | Not required (deterministic AST/project code rules with established fixes; [validating_a_rule.md](../validating_a_rule.md) §4) | Same | — |

## 4. Execution Order

1. Commit `01_understand.md`, `02_references.md`, and this pre-registered `03_validation.md` before collecting measurements.
2. Run a standalone offline Python validation script over the six pinned corpora to compute hit counts for C1–C5 and emit deterministic stratified samples (`seed = 20261211`).
3. Manually inspect and label every hit in each sample against the rubric above, compute exact TP/FP counts and Wilson 95% intervals, and evaluate G2–G5.
4. Record all results and gate verdicts in `## 5. Results` below, update [not_pursued_rules.md](../not_pursued_rules.md) for any dropped candidates, and report which candidates (if any) proceed to `04_design.md`.

## 5. Results

*Pending execution.*

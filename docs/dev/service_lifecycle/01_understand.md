# Structured-Concurrency Service Lifecycle Rules: 01 Understand

> **Status: DECIDED — DROPPED AT VALIDATION.** All five candidates failed G2–G5 in [03_validation.md](03_validation.md) and are recorded in [not_pursued_rules.md](../not_pursued_rules.md). G1 redundancy and primary sources are in [02_references.md](02_references.md).

This document scopes the structured-concurrency service lifecycle rule candidates listed under Prioritized Next Steps #2 in [ROADMAP.md](../../../ROADMAP.md), complementing [unstructured-task](../../../src/code_lint/rules/unstructured_task.rs) (`Topic::CONCURRENCY`).

## 1. Problem

Structured concurrency binds the lifetime of background tasks and resources to a lexical scope (`asyncio.TaskGroup`, `anyio.create_task_group()`, `trio.open_nursery()`, `contextlib.asynccontextmanager`, `AsyncExitStack`). Even in codebases that ban bare `asyncio.create_task` via `unstructured-task`, four service-design anti-patterns can re-introduce lifetime bugs and invalid intermediate states:

1. **Two-phase object initialization and manual teardown:** A service is constructed idle (`svc = Service()`), started imperatively (`await svc.start()`), and torn down manually (`await svc.stop()` / `await svc.close()`). Between `__init__` and `start()`, or after `stop()`, the object exists in an invalid "zombie" state, forcing `Optional` fields and defensive checks across methods (violating C++ Core Guidelines C.41) and risking leaked tasks or skipped cleanup on exception paths.
2. **Lifecycle verbs leaking onto consumer `Protocol`s:** Declaring `open`, `start`, `stop`, `close`, `aclose`, `run`, or `reset` on an operational `typing.Protocol` couples consumers (and test fakes) to lifetime management that belongs to the composition root's `async with` scope, allowing a consumer to stop or close a shared service prematurely.
3. **Threading a `TaskGroup` through operational calls:** Passing `asyncio.TaskGroup` or `anyio.abc.TaskGroup` into operational methods instead of capturing it when the service is created leaks concurrency plumbing into business signatures and hides which scope owns tasks spawned by the service.
4. **Unscoped `open` factories and bypassed service constructors:** Defining a class `open` method without `@classmethod` + `@(async)contextmanager`, or instantiating `Service(...)` directly outside `Service.open` when `Service` declares a scoped `@classmethod @(async)contextmanager` `open` factory, lets callers obtain an unmanaged instance whose background tasks or cleanup never run.

## 2. Candidate Rules and Split Test

Per [rule_design_guide.md](../rule_design_guide.md) §1, the four roadmap items correspond to five distinct checks with separate failure modes and remedies:

| ID | Candidate rule | Target construct (ROADMAP baseline) | Prescribed remedy |
| :--- | :--- | :--- | :--- |
| **C1** | `two-phase-lifecycle` | Non-`Protocol` class defining imperative lifecycle methods (`start`, `stop`, `close`, `aclose`, and optionally `run`, `reset`), exempting `@override` and `@abstractmethod` | Replace with a `@classmethod` `@(async)contextmanager` `open(cls, ...)` factory (or `AsyncExitStack`-backed context scope) |
| **C2** | `protocol-lifecycle-method` | `typing.Protocol` / `typing_extensions.Protocol` declaring lifecycle methods (`open`, `run`, `start`, `stop`, `close`, `aclose`, `reset`), exempting `@override` | Keep operational methods on the `Protocol` and manage lifetime at the composition root |
| **C3** | `task-group-parameter` | Parameter annotated with `asyncio.TaskGroup` / `anyio.abc.TaskGroup` (or `trio.Nursery`), including `Optional` / `| None`, on functions or methods other than `__init__`, `__new__`, `@classmethod`, or `@override` | Capture the `TaskGroup` at service construction (`__init__` / `open`) instead of threading it through calls |
| **C4** | `unscoped-open-method` | Non-`Protocol` class defining `def open` / `async def open` without `@classmethod` + `@(async)contextmanager`, exempting `@override` and `@abstractmethod` | Decorate `open` with `@classmethod` and `@(async)contextmanager` so callers must enter a `with` / `async with` scope |
| **C5** | `unscoped-service` | Direct `Service(...)` call (or `cls(...)` in another `@classmethod`) outside `Service.open` when `Service` defines a `@classmethod` `@(async)contextmanager` `open` factory | Construct the service via `async with Service.open(...)` / `with Service.open(...)` |

## 3. Relationship to Existing Rules and Prior Work

- **`unstructured-task`** ([unstructured_task.rs](../../../src/code_lint/rules/unstructured_task.rs)): flags bare `asyncio.create_task` / `ensure_future` / `loop.create_task` calls outside a task group (`Topic::CONCURRENCY`, `Consensus::Opinionated`, Python-only).
- **`uninherited-protocol`** ([uninherited_protocol.rs](../../../src/code_lint/rules/uninherited_protocol.rs)): uses `ProjectCodeRule` and `PythonModuleContext` import resolution over `PythonClassSummary`—the same project-context seam C5 would need for cross-file `Service(...)` resolution.
- **Dropped legacy `ServiceLifecycleRule` heuristics** ([not_pursued_rules.md](../not_pursued_rules.md)): previously dropped Check 1 (`connect`/`disconnect`/`close` without `__enter__`/`__aenter__`) and Check 2 (`stop` with `threading` and no `.join()`) for high false-positive rates, and delegated Check 3 (`@classmethod` below `@(async)contextmanager`) to Ruff `RUF074`.

## 4. Language Scope

All five candidates are **Python-only** (matching `unstructured-task` and [rule_batch_playbook.md](../rule_batch_playbook.md) §0):

- **Rust has no `async Drop`.** Idiomatic Rust/Tokio services cannot perform async teardown on scope exit; Tokio's official graceful-shutdown pattern explicitly relies on cooperative cancellation (`CancellationToken`) plus `TaskTracker::close()` and `TaskTracker::wait().await` ([02_references.md](02_references.md) §2). Banning teardown methods or task-tracker parameters would contradict standard Rust.
- **No `@classmethod` / `@asynccontextmanager` factory syntax or structural `Protocol`s.** Rust constructors are already plain associated functions (`async fn connect(...) -> Result<Self, E>`), and Rust traits are nominal.

## 5. Goals, Non-Goals, and Open Questions

### Goals

- **G1. Validate before designing.** Measure occurrence, remedy soundness, and effective false-positive rate for C1–C5 across both general Python and modern structured-concurrency async Python corpora ([03_validation.md](03_validation.md)).
- **G2. Separate universal checks from house-style conventions.** Determine for each candidate whether it clears the `< 10%` effective false-positive bar for default-on inclusion, fits only as an opt-in / explicit-contract rule, or should be dropped.

### Non-Goals

- **N1. Decorator ordering (`@asynccontextmanager` above `@classmethod`).** Already owned by Ruff preview `RUF074` (`incorrect-decorator-order`).
- **N2. Async cancellation safety and checkpoint analysis.** Owned by Ruff `ASYNC` and `flake8-async` (`ASYNC100`–`ASYNC128`, `ASYNC900`–`ASYNC913`).
- **N3. Enforcing a single naming convention on arbitrary third-party resources.** Standard Python, Trio, and AnyIO resource protocols (`io.IOBase.close()`, `AsyncResource.aclose()`, `pathlib.Path.open()`) are valid idioms, not defects.

### Open Questions (Settled by Validation in `03_validation.md`)

1. **Q1 (C1 precision):** Does broad lifecycle method-name matching (`start`, `stop`, `close`, `aclose`, `run`, `reset`) drown in false positives on `AsyncResource.aclose()`, streams, files, timers, and commands, and does narrowing to async-only or paired two-phase classes (`start` + `stop`/`close`/`aclose`) achieve `< 10%` effective FP?
2. **Q2 (C2 scope):** Do pure structural resource protocols (`SupportsClose`, `AsyncCloseable`) and single-method `Runnable` protocols cause high false positives unless C2 targets mixed operational-plus-lifecycle `Protocol`s?
3. **Q3 (C3 soundness):** Because Smith (2018), Trio, and CPython's `asyncio.TaskGroup` docs explicitly endorse passing a `nursery`/`TaskGroup` to helper functions, is C3 only defensible (if at all) on instance/`Protocol` methods rather than free functions?
4. **Q4 (C4 precision):** How often does `def open` appear on non-service classes (`Path`, archives, storage, HTTP openers) or `@classmethod` factories returning a context manager object directly rather than using `@(async)contextmanager`?
5. **Q5 (C5 prevalence):** Does the `@classmethod` + `@(async)contextmanager` `open` factory contract appear in real public async Python codebases, or is it a house-style convention whose value is opt-in enforcement on projects that adopt it?

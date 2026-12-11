# Structured-Concurrency Service Lifecycle Rules: 02 References

This document records the G1 redundancy audit across existing Python linters and type checkers, the primary SOTA references grounding the validation variants in [03_validation.md](03_validation.md), and the shared-helper inventory in `omnicoach`.

## 1. G1 Redundancy Audit

Checked against installed Ruff `0.15.14` (`961` rules, `15` `ASYNC` rules + `RUF074`), upstream `flake8-async` (`rules.html`), Pylint, Mypy, and Pyright:

| Candidate | Ruff `0.15.14` | `flake8-async` | Pylint / Mypy / Pyright | G1 verdict |
| :--- | :--- | :--- | :--- | :--- |
| **C1** `two-phase-lifecycle` | None (`ASYNC` covers cancel scopes, sleeps, blocking I/O) | None (`ASYNC113` checks `start_soon` inside `__aenter__`, not `start`/`stop`/`close` methods) | None | **Pass (uncovered)** |
| **C2** `protocol-lifecycle-method` | None (`PYI046` only checks unused private protocols) | None | None | **Pass (uncovered)** |
| **C3** `task-group-parameter` | None (`ASYNC109` bans `timeout` parameters, not `TaskGroup`) | None (`ASYNC112` explicitly exempts nurseries passed as a parameter) | None | **Pass (uncovered)** |
| **C4** `unscoped-open-method` | Partial neighbor: preview `RUF074` checks decorator order (`@(async)contextmanager` above `@classmethod`), not missing decorators | None | Pylint `E1145`/`E1701` check `with`/`async with` call sites, not `def open` definitions | **Pass (uncovered)** |
| **C5** `unscoped-service` | None | None | Mypy `unused-awaitable` flags unawaited coroutines, not direct `Service(...)` construction | **Pass (uncovered)** |

Related async and decorator rules that stay delegated to Ruff / `flake8-async`:

- **Decorator ordering:** Ruff preview `RUF074` (`incorrect-decorator-order`) covers `@(async)contextmanager` placed above `@classmethod` (already recorded in [not_pursued_rules.md](../not_pursued_rules.md)).
- **Structured-concurrency misuse:** `flake8-async` covers `ASYNC101` (`yield` in cancel scope / nursery), `ASYNC111` (context-manager variable passed to `start_soon` inside nursery), `ASYNC112` (redundant single-call nursery), `ASYNC113` (`start_soon` in `__aenter__` instead of `start`), `ASYNC121` (`return`/`break`/`continue` in `TaskGroup`), `ASYNC128` (`task_status` never started), and `ASYNC300` (`create_task` without saving reference).

## 2. Primary SOTA Tensions and Literature

Reading the primary structured-concurrency specifications verbatim surfaces three direct tensions between the roadmap candidate shapes and ecosystem idioms:

1. **Passing a `Nursery` / `TaskGroup` as a function parameter is explicitly endorsed by primary sources (tension with C3):**
   - Smith (2018), *"There is an escape"*, specifies passing a nursery object as a function argument (`def helper(..., nursery)`) as the explicit, locally visible mechanism for functions that spawn background tasks outliving the call.
   - Trio's core reference (*"Spawning tasks without becoming a parent"*) demonstrates passing `nursery` into `new_connection_listener(handler, nursery)`.
   - Python's `asyncio.TaskGroup` documentation explicitly notes passing `tg` into coroutines so child tasks can call `tg.create_task()` or `tg.cancel()`.
   - Even `flake8-async` `ASYNC112` explicitly treats passing a nursery as a parameter as legitimate. Conversely, storing a `TaskGroup` on an object in `__init__` risks a dangling closed `TaskGroup` if the object escapes the `async with` block.
2. **`close()` and `aclose()` are canonical resource teardown primitives, not defects by themselves (tension with C1 and C2):**
   - Both Trio (`trio.abc.AsyncResource`) and AnyIO (`anyio.abc.AsyncResource`) define `abstractmethod async def aclose(self) -> None` as the standard async resource interface, with default `__aenter__` and `__aexit__` delegating to `aclose()`.
   - Python's `contextlib` (`closing`, `aclosing`) relies on `close()` and `aclose()` as structural teardown protocols, and PEP 544 explicitly endorses small structural protocols (`SupportsInt`, `SupportsClose`) for duck-typed capabilities.
   - By contrast, **two-phase initialization** (constructing an unusable zombie object in `__init__` and requiring a separate `start()` / `connect()` call before use, paired with `stop()` / `close()`) is the actual anti-pattern criticized by C++ Core Guidelines C.41 and structured-concurrency service guidance.
3. **Async teardown in Rust uses cooperative `close()` + `wait().await` (why Rust is out of scope):**
   - Because Rust's `Drop::drop` is synchronous, Tokio's official graceful-shutdown guide prescribes `CancellationToken::cancel()`, `TaskTracker::close()`, and `TaskTracker::wait().await`.

## 3. Shared-Helper Inventory (`rule_batch_playbook.md` §0)

Existing helpers in `omnicoach` that any surviving rule would reuse (no new framework code is added until validation passes):

- **Class & interface classification (`src/code_lint/ast/python/classes.rs`):** `extract_classes(file)`, `PythonClassInfo::is_protocol()`, `is_abc()`, `is_interface()`, `constructor()`.
- **Method & decorator inspection (`src/code_lint/ast/python/functions.rs`):** `extract_function_signatures(file)`, `PythonFunctionSignature::has_override_decorator()`, `is_constructor()`, `is_nested()`, `parameters`, plus decorator inspection (`@classmethod`, `@abstractmethod`, `@contextmanager`, `@asynccontextmanager` via `ImportMap` in `src/code_lint/ast/imports.rs`).
- **Cross-file class/import resolution (`src/code_lint/project/python/`):** `PythonIndex`, `PythonModuleContext`, and `PythonClassSummary` (currently used by `uninherited-protocol` and C3 MRO docstrings; would need a lightweight `has_scoped_open_factory: bool` summary fact only if C5 proceeds).

## References

- [Nathaniel J. Smith, *Notes on structured concurrency, or: Go statement considered harmful*, 2018](https://vorpus.org/blog/notes-on-structured-concurrency-or-go-statement-considered-harmful/): establishes nursery lifetime invariants and explicitly documents passing a nursery as a function argument ("There is an escape") as structured concurrency's controlled escape hatch.
- [Trio Documentation: Core Functionality (`Nurseries`, `start()`, `Spawning tasks without becoming a parent`, `Async generators`)](https://trio.readthedocs.io/en/stable/reference-core.html): specifies `nursery.start()` readiness handshakes, passing nurseries to child tasks, and why `@asynccontextmanager` is safe for scoping nurseries while plain async generators are not.
- [Trio Documentation: I/O (`trio.abc.AsyncResource`)](https://trio.readthedocs.io/en/stable/reference-io.html): defines `aclose()` as the canonical abstract teardown method underlying `__aenter__` / `__aexit__` for async resources.
- [Trio Documentation: Design and Internals](https://trio.readthedocs.io/en/stable/design.html): establishes explicit task spawning, exception propagation, and async context manager semantics.
- [AnyIO Documentation: Creating and Managing Tasks](https://anyio.readthedocs.io/en/stable/tasks.html): documents `TaskGroup`, `start()` / `start_soon()`, and semantic differences from `asyncio.TaskGroup`.
- [Python Documentation: `asyncio` Task Groups](https://docs.python.org/3/library/asyncio-task.html#task-groups): specifies `asyncio.TaskGroup` semantics and explicitly documents passing `tg` into coroutines for task spawning and cancellation.
- [Python Documentation: `contextlib` (`@asynccontextmanager`, `closing`, `aclosing`, `AsyncExitStack`)](https://docs.python.org/3/library/contextlib.html): defines Python's standard scoped resource management primitives and structural `close()` / `aclose()` adapters.
- [PEP 544 — Protocols: Structural Subtyping (Static Duck Typing)](https://peps.python.org/pep-0544/): establishes structural subtyping and small single-capability protocols versus explicit nominal implementation.
- [`flake8-async` Rule Reference](https://flake8-async.readthedocs.io/en/latest/rules.html): authoritative catalog of existing structured-concurrency lint rules (`ASYNC100`–`ASYNC913`) for G1 redundancy.
- [C++ Core Guidelines C.41: A constructor should create a fully initialized object](https://isocpp.github.io/CppCoreGuidelines/CppCoreGuidelines#c41-a-constructor-should-create-a-fully-initialized-object): canonical formulation of why two-phase initialization creates invalid intermediate object states.
- [Tokio Guide: Graceful Shutdown](https://tokio.rs/tokio/topics/shutdown): establishes why Rust's lack of `async Drop` makes explicit `CancellationToken` + `TaskTracker::close()` + `wait().await` lifecycles idiomatic in Rust (bounding these candidates to Python).

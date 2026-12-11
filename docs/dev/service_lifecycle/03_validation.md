# Structured-Concurrency Service Lifecycle Rules: 03 Validation

> **Status: DECIDED — DROPPED (C1–C4 failed G4/G5, C3 failed G3, C5 failed G2 on OSS).** Pre-registered on 2026-12-11 (`b57a303dda63f7`); offline measurements collected on 2026-12-11 across six pinned Python corpora (`1,119` non-test files).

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

**Decision: drop all five candidates (`two-phase-lifecycle`, `protocol-lifecycle-method`, `task-group-parameter`, `unscoped-open-method`, and `unscoped-service`) without proceeding to design or implementation.** Across `1,119` non-test Python files spanning both general Python (`cpython/Lib`, `tach/python`) and four structured-concurrency async codebases (`anyio`, `trio`, `starlette`, `mcp-python-sdk`), `C1`–`C4` had `73.3%–100.0%` effective false-positive rates across every baseline and SOTA-narrowed variant (`0` true positives across all four async corpora), `C3` also fails G3 because primary SOTA explicitly endorses passing `TaskGroup`/`Nursery` as a parameter, and `C5` (`unscoped-service`) had `0` target classes across all six corpora (not even under another `@classmethod @(async)contextmanager` method name).

### 5.1 Hit Counts and Effective False-Positive Rates (G2 & G4)

Every variant with `≤ 50` hits (plus all `58` hits of `C1b`) was labeled `100%`; `C1a` and `C1a+` were labeled on the pre-registered `50`-hit stratified sample (`25` General + `25` Async, `seed = 20261211`):

| Variant | Total hits | General FP (Wilson 95% CI) | Async FP (Wilson 95% CI) | Pooled FP (Wilson 95% CI) | Gate verdict |
| :--- | ---: | :--- | :--- | :--- | :--- |
| **C1a** (`start/stop/close/aclose`) | 258 | `96.0%` (`24/25`, `[80.5%, 99.3%]`) | `100.0%` (`25/25`, `[86.7%, 100.0%]`) | `98.0%` (`49/50`, `[89.5%, 99.6%]`) | **Fail G4, G5** |
| **C1a+** (`+ run, reset`) | 351 | `96.0%` (`24/25`, `[80.5%, 99.3%]`) | `100.0%` (`25/25`, `[86.7%, 100.0%]`) | `98.0%` (`49/50`, `[89.5%, 99.6%]`) | **Fail G4, G5** |
| **C1b** (`async def start/stop/close/aclose`) | 58 | `100.0%` (`2/2`, `[34.2%, 100.0%]`) | `100.0%` (`56/56`, `[93.6%, 100.0%]`) | `100.0%` (`58/58`, `[93.8%, 100.0%]`) | **Fail G2, G4, G5** |
| **C1c-all** (paired startup + teardown) | 15 | `63.6%` (`7/11`, `[35.4%, 84.8%]`) | `100.0%` (`4/4`, `[51.0%, 100.0%]`) | `73.3%` (`11/15`, `[48.0%, 89.1%]`) | **Fail G4, G5** |
| **C1c-async** (paired, `≥ 1` async) | 3 | — (`0/0`) | `100.0%` (`3/3`, `[43.9%, 100.0%]`) | `100.0%` (`3/3`, `[43.9%, 100.0%]`) | **Fail G2, G4, G5** |
| **C1c-no-cm** (paired async, no async CM) | 3 | — (`0/0`) | `100.0%` (`3/3`, `[43.9%, 100.0%]`) | `100.0%` (`3/3`, `[43.9%, 100.0%]`) | **Fail G2, G4, G5** |
| **C2a** (`Protocol` full verb list) | 7 | `100.0%` (`1/1`, `[20.7%, 100.0%]`) | `100.0%` (`6/6`, `[61.0%, 100.0%]`) | `100.0%` (`7/7`, `[64.6%, 100.0%]`) | **Fail G2, G4, G5** |
| **C2b** (`Protocol` narrow verbs) | 5 | — (`0/0`) | `100.0%` (`5/5`, `[56.6%, 100.0%]`) | `100.0%` (`5/5`, `[56.6%, 100.0%]`) | **Fail G2, G4, G5** |
| **C2c** (`Protocol` mixed op + lifecycle) | 2 | — (`0/0`) | `100.0%` (`2/2`, `[34.2%, 100.0%]`) | `100.0%` (`2/2`, `[34.2%, 100.0%]`) | **Fail G2, G4, G5** |
| **C3a** (`TaskGroup`/`Nursery` param, all) | 10 | — (`0/0`) | `100.0%` (`10/10`, `[72.2%, 100.0%]`) | `100.0%` (`10/10`, `[72.2%, 100.0%]`) | **Fail G2, G3, G4** |
| **C3b / C3c** (`TaskGroup` param, methods) | 5 | — (`0/0`) | `100.0%` (`5/5`, `[56.6%, 100.0%]`) | `100.0%` (`5/5`, `[56.6%, 100.0%]`) | **Fail G2, G3, G4** |
| **C4a** (any `def`/`async def open`) | 39 | `100.0%` (`28/28`, `[87.9%, 100.0%]`) | `100.0%` (`11/11`, `[74.1%, 100.0%]`) | `100.0%` (`39/39`, `[91.0%, 100.0%]`) | **Fail G2, G4, G5** |
| **C4b** (`async def open`) | 10 | — (`0/0`) | `100.0%` (`10/10`, `[72.2%, 100.0%]`) | `100.0%` (`10/10`, `[72.2%, 100.0%]`) | **Fail G2, G4, G5** |
| **C4c** (`@classmethod open`, non-CM ret) | 1 | `100.0%` (`1/1`, `[20.7%, 100.0%]`) | — (`0/0`) | `100.0%` (`1/1`, `[20.7%, 100.0%]`) | **Fail G2, G4, G5** |
| **C5a-prod / C5a-test** (`Service(...)` bypass) | 0 / 0 | — (`0/0`) | — (`0/0`) | — (`0/0`) | **Fail G2 (OSS)** |

### 5.2 Per-Candidate Failure Analysis

- **C1 (`two-phase-lifecycle`):** Method names do not distinguish two-phase services from valid Python and structured-concurrency idioms.
  - All `58 / 58` async hits (`C1b`) are false positives: `48` are `AsyncResource` / `AsyncGenerator` `aclose()` implementations (including `AsyncExitStack` and every Trio/AnyIO stream, channel, listener, socket, file, and process), `5` are `TaskGroup.start` / `Nursery.start` itself, `1` is `anyio.from_thread.BlockingPortal.stop` (graceful shutdown signal on an async CM), and `4` are Starlette `UploadFile` / `FormData` / `Request` / `WebSocket.close`.
  - Adding `run` and `reset` (`C1a+`) only adds noise (`Thread.run`, `TextTestRunner.run`, `MCPServer.run`, `DirectDispatcher.run(task_status=...)`, parser/turtle/codec `reset`).
  - Even pairing startup + teardown verbs (`C1c-all`, `n = 15`) yields `73.3%` FP (`11/15`): XML SAX callbacks (`TreeBuilder.start`/`close`, `Unmarshaller.start`/`close`), GUI animation (`ttk.Progressbar.start`/`stop`), `unittest.mock._patch` (`setUp`/`addCleanup` dual API), `multiprocessing.BaseProcess`, `IocpProactor.connect`/`close`, Trio's `DTLSEndpoint.connect` (factory returning a new channel), and Trio's POSIX BSD `SocketType` / `_SocketType` / `FakeSocket` (`async def connect` + `close`, which account for all `3 / 3` hits in `C1c-async` and `C1c-no-cm`). Only `4` legacy synchronous CPython stdlib classes (`QueueListener`, `HTTPConnection`, `FTP`, `SMTP`) even arguably exhibit two-phase construction, and `3` of those already implement `__enter__`/`__exit__`.
- **C2 (`protocol-lifecycle-method`):** Every hit across `C2a` (`7/7`), `C2b` (`5/5`), and `C2c` (`2/2`) is an effective false positive: stdlib `importlib.resources.abc.Traversable.open`, three single-method closing protocols (`trio._CanClose`, `trio.Closable`, `starlette.SupportsAsyncClose`), `mcp-python-sdk`'s `ReadStream.aclose` and `WriteStream.aclose` (structural `AsyncResource` stream protocols pairing `receive`/`send` with `aclose` and `__aenter__`/`__aexit__`), and `mcp-python-sdk`'s `Dispatcher.run(..., *, task_status=anyio.TASK_STATUS_IGNORED)` (a structured-concurrency coroutine protocol run via `await tg.start(dispatcher.run, ...)`).
- **C3 (`task-group-parameter`):** Every hit (`10/10` in `C3a`, `5/5` in `C3b`/`C3c`; `9/9` excluding `trio/_core/_tests/type_tests/nursery_start.py`) is idiomatic structured concurrency: AnyIO's `Listener.serve(handler, task_group=None)` (`4` hits), Trio's `serve_tcp` / `serve_listeners` / `serve_ssl_over_tcp` `handler_nursery` API (`4` hits), and `mcp-python-sdk`'s `StreamableHTTPTransport.post_writer(..., tg: TaskGroup)` (`1` hit). In `streamable_http.py`, `streamable_http_client` creates `transport = StreamableHTTPTransport(url)` outside `async with anyio.create_task_group() as tg:` and passes `tg` strictly into `post_writer`; capturing `self._tg` in `__init__` (C3's prescribed remedy) would couple the transport object to a `TaskGroup` whose lifetime is narrower than the object itself (failing G3 as well as G4).
- **C4 (`unscoped-open-method`):** All `39 / 39` hits are false positives: `pathlib.Path.open`, `anyio.Path.open` (`3`), `trio.Path.open` (`8`, accounting for all `10/10` hits in `C4b`), `Traversable.open` implementations (`6`), `ZipFile.open`, `zipfile.Path.open`, `TarFile.open` (the sole `C4c` hit: a `@classmethod` returning a `TarFile` context manager without a return annotation), `OpenerDirector.open`, `webbrowser.*.open` (`8`), IDLE GUI dialogs (`6`), and `IMAP4*.open` (`3`, an internal overridable hook called by `IMAP4.__init__`).
- **C5 (`unscoped-service` & `C5b` prevalence):** Across `1,119` non-test files—including `anyio`, `trio`, `starlette`, and `mcp-python-sdk`—**zero classes** define `@classmethod` + `@(async)contextmanager` `open`, and **zero classes** define `@classmethod` + `@(async)contextmanager` under *any* method name. Real structured-concurrency Python codebases write scoped async factories in three other idioms instead:
  1. **Module-level `@(async)contextmanager` functions** (`41` across the six corpora: `13` in `mcp-python-sdk` such as `streamable_http_client`, `stdio_client`, `sse_client`, `stdio_server`, `lifespan`; `12` in `trio`; `7` in `anyio`; `8` in `cpython`; `1` in `starlette`);
  2. **Instance `@asynccontextmanager` methods** on configured transport/manager objects (`mcp-python-sdk`: `StreamableHTTPSessionManager.run`, `StreamableHTTPServerTransport.connect`, `SseServerTransport.connect_sse`, `InMemoryTransport._connect`; `starlette`: `FileResponse._open_file`);
  3. **Direct `__aenter__` / `__aexit__` async context managers** (`AsyncFile`, `BlockingPortal`, `AsyncExitStack`, `ClientSession`, `ServerSession`).

  Although `C5` has `0%` structural false-positive risk on unrelated code (because it activates only when a class explicitly defines `@classmethod @(async)contextmanager open`), adding cross-file `ProjectCodeRule` and `PythonClassSummary` machinery for a convention with `0` occurrences in `1,119` OSS files fails G2.

### 5.3 Triggers to Revisit

- **`C1`–`C4`:** Not pursued. Generic method-name heuristics cannot separate two-phase service bugs from `AsyncResource.aclose()`, `TaskGroup.start()`, `Path.open()`, `task_status` `run()`, or idiomatic `nursery`/`TaskGroup` passing, and `C3`'s remedy contradicts Smith (2018), Trio, AnyIO, and CPython.
- **`C5` (`unscoped-service`):** Revisit only as an **opt-in** rule (or via user-defined project rules once supported) if real downstream Python codebases adopt the `@classmethod @(async)contextmanager def open(cls)` factory convention and exhibit concrete direct-construction bypasses (`G2 ≥ 5` TPs).

### 5.4 Lessons Learned

- **Validating on flagship async libraries prevents encoding a local house style as a universal lint rule:** Testing on `anyio`, `trio`, `starlette`, and `mcp-python-sdk` exposed immediately that the Python structured-concurrency ecosystem uses `AsyncResource.aclose()`, `TaskGroup`/`Nursery` parameter passing, `task_status` `run()`, and module-level `@asynccontextmanager` functions—not `@classmethod @(async)contextmanager def open(cls)`.
- **Explicit-contract rules (`C5`) have fundamentally different precision properties from name-heuristic rules (`C1`–`C4`):** `C1`–`C4` guessed intent from overloaded verbs (`start`, `stop`, `close`, `aclose`, `open`, `run`) and suffered `73%–100%` false-positive rates even after narrowing; `C5` keyed on an explicit declaration contract (`0` structural FPs) and failed only on ecosystem prevalence (G2).

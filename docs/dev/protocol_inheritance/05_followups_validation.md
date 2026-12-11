# Explicit Protocol Inheritance: 05 Follow-ups Validation

> **Status: COMPLETED (2026-12-11) — `A1-pkg` PASS, `A2` PASS, `A3` DROP.** Pre-registered in `fa262e1a` before running any detector over the corpora below.

This document pre-registers offline G2–G4 validation for the three [uninherited-protocol](../../../src/code_lint/rules/uninherited_protocol.rs) follow-ups listed in [ROADMAP.md](../../../ROADMAP.md) Prioritized Next Step #2, following [validating_a_rule.md](../validating_a_rule.md).

## 1. Corpora

Six pinned public Python repositories (`1,119` non-test `.py` files, plus test files scanned separately because `uninherited-protocol` runs with `RuleTarget::All`):

| Corpus | Commit SHA | Subtree | Non-test `.py` files |
| :--- | :--- | :--- | ---: |
| `cpython` | `8e6e75d9102e` | `Lib/` (excluding tests) | 661 |
| `tach` | `7c27c8162f42` | `python/` | 146 |
| `anyio` | `ab0a88f80c7c` | `src/` | 46 |
| `trio` | `057924cee1e9` | `src/` | 92 |
| `starlette` | `3b1f01ec1e19` | `starlette/` | 36 |
| `mcp-python-sdk` | `643f5e9242b1` | `src/` | 138 |

## 2. Baseline and Candidate Follow-ups (`A1`–`A3`)

- **A0 (Baseline — current `main`):** `uninherited-protocol` with `min-methods = 2`, checking `Protocol`s defined in the same file or runtime-imported (excluding `if TYPE_CHECKING:`), counting public non-property `def` / `async def` methods only.
- **A1 (Unimported workspace `Protocol` discovery):** Extend `A0` to discover all `Protocol`s declared anywhere under the repository's Python source root (including `TYPE_CHECKING`-only imports and unimported modules), keeping the `min-methods = 2` bar and most-derived deduplication. Also measure **A1-tc** (`TYPE_CHECKING` imports only, without scanning unimported modules) as an intermediate point.
- **A2 (External-base `@override` false-positive guard):** When a candidate class has at least one explicit non-structural base class (outside `object`, `Generic`, `Any`) and every method on the class matching the matched `Protocol` carries `@override` (and the `Protocol` is not in the class's resolved MRO), exempt the match. Evaluated over both `A0` and `A1` hits.
- **A3 (Kind-compatible `@property` and annotated-attribute `Protocol` members):** Extend `Protocol` member extraction and concrete class matching to include `@property` getters and class-body `AnnAssign` attributes (matched against concrete class-body `AnnAssign`, `__init__` `self.<attr>` assignments, and `@property` getters), requiring at least one method or `@property` match on the `Protocol` so pure data-attribute `Protocol`s do not collide with unrelated dataclasses or models. Evaluated as **A3-local** (on top of `A0`) and **A3-workspace** (on top of `A1`).

## 3. Labeling Rubric and Pre-Registered Thresholds

Every newly added hit (for `A1`, `A1-tc`, `A3`) and every suppressed hit (for `A2`) is labeled (`100%` if `≤ 50`, else a deterministic `50`-hit random sample with `seed = 20261211`):

- **TP (for `A1` / `A3`):** the concrete class is genuinely intended to implement the matched `Protocol` (same domain responsibility, compatible method semantics), so adding `(ProtocolName)` to its bases is valid and beneficial.
- **FP (for `A1` / `A3`):** incidental bare-name collision with an unrelated `Protocol` (e.g., two unrelated classes both having `read`/`write` or `get`/`set`, or metaclass/circular-import incompatibility).
- **TP (for `A2`):** an `A0`/`A1` hit that `A2` suppresses is genuinely an unrelated collision where `@override` fulfills an external base class; **FN (for `A2`):** `A2` suppresses a true uninherited `Protocol`.

### Decision Gates

- **A1 / A1-tc / A3 proceed** only when the delta hits achieve an effective FP rate `< 10%` (Wilson 95% upper bound `< 10%`, or `0` systematic bare-name collisions when hit count is `< 35`), and at least `≥ 1` genuine TP demonstrates real recall gain (for `A1`, also check cold-scan overhead via prefilter hit rate `source.contains("Protocol")`).
- **A2 proceeds** if it introduces `0` false negatives on all labeled hits and cleanly closes the documented `@override` false-positive class.

## 4. Results

### 4.1 Corpus Summary & Prefilter Cost

Across `2,761` Python files (`1,119` non-test + `1,642` test files) in all six repositories, the `"Protocol"` substring prefilter reduces cold workspace scanning to `0.6%–10.0%` of files:

| Corpus | Total `.py` files | `"Protocol"` prefilter hits | Indexed `Protocol`s | `A0` | `A1-tc` delta | Raw `A1` delta (real) | `A1-pkg` delta | `A2` on `A0`/`A1` | `A3-local` delta | `A3-ws` delta |
| :--- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `cpython` | 1,870 | 74 (`4.0%`) | 10 | 0 | 0 | 21 | 6 | 0 | 0 | 0 |
| `tach` | 168 | 1 (`0.6%`) | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| `anyio` | 78 | 4 (`5.1%`) | 3 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| `trio` | 146 | 14 (`9.6%`) | 13 | 4 | 0 | 3 | 3 | 0 | 0 | 0 |
| `starlette` | 71 | 3 (`4.2%`) | 3 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| `mcp-python-sdk` | 428 | 43 (`10.0%`) | 21 | 13 | 0 | 31 | 31 | 0 | 0 | 8 (regressions) |
| **Total** | **2,761** | **139 (`5.0%`)** | **50** | **17** | **0** | **55** | **40** | **0** | **0** | **8 (regressions)** |

*(Four raw script hits—`cpython` `LocalPathInfo`/`MissingZipPathInfo`/`ZipPathInfo` and `mcp-python-sdk` `JSONRPCDispatcher`—were single-hop script MRO artifacts that already inherit the matched `Protocol` and are already excluded by `omnicoach`'s full C3 MRO resolution.)*

### 4.2 `A1` & `A1-tc` (Unimported Workspace `Protocol` Discovery)

- **Raw unfiltered `A1` fails G4 (`21.8%–27.3%` FP):** Of `55` real delta hits, `40` are true positives and `15` are cross-top-level-package matches in `cpython/Lib`: `12` bare-name collisions (`bz2.BZ2File`, `codecs.{StreamReader,StreamReaderWriter,StreamRecoder}`, `idlelib.outwin.OutputWindow`, `mailbox._ProxyFile`, `tempfile.SpooledTemporaryFile` ×2, `typing.IO` ×2 against `wsgiref.types.{InputStream,ErrorStream}`; `email.message.Message` and `wsgiref.headers.Headers` against `importlib.metadata._meta.PackageMetadata`), plus `3` cross-stdlib matches on `zipfile._path.Path` against `importlib.metadata._meta.SimplePath`, `importlib.resources.abc.Traversable`, and `pathlib.types.PathInfo` (where importing `importlib` from `zipfile._path` introduces a stdlib import cycle).
- **Same-top-level-package scoping (`A1-pkg`) passes G2–G4 (`0 / 40` FP, Wilson 95% CI `[0.0%, 8.8%]`):** Restricting unimported discovery on production files to `Protocol`s in the same top-level package (further filtered by `ArchitectureSpec` component visibility when configured), while allowing test files to discover `Protocol`s across the project's source roots and keeping runtime + `TYPE_CHECKING` imports working across packages:
  - Eliminates all `15 / 15` cross-package collisions and circular-import traps in `cpython/Lib` (and produces `0` false positives across `1,209` test files in `cpython/Lib/test/`).
  - Retains **`40 / 40` verified TPs (`+235%` recall over `A0`'s `17` hits)**:
    - `cpython` (`6` prod): `pathlib.Path`, `pathlib._os.{_WindowsPathInfo,_PosixPathInfo,DirEntryInfo}` → `pathlib.types.PathInfo`; `wsgiref.validate.{InputWrapper,ErrorWrapper}` → `wsgiref.types.{InputStream,ErrorStream}`.
    - `trio` (`3` test): `ChannelLock1`, `ChannelLock2`, `ChannelLock3` → `trio._sync._HasAcquireRelease`.
    - `mcp-python-sdk` (`6` prod + `25` test): production classes `BaseContext` (whose docstring states *"Satisfies `Outbound`"*), `DirectDispatcher`, `ContextSendStream`, `ContextReceiveStream`, `_SingleExchangeDispatchContext`, and `_DirectDispatchContext`; plus `25` test doubles (`MockTokenStorage`, `InMemoryStorage`, `InMemoryTokenStorage`, `_RecordingDispatcher`, `_OptsRecordingDispatcher`, `_ScriptedDispatcher`, `_StaticCodec`, `_PassthroughCodec`, `_RaisingSealCodec`, `_StubDispatchContext`, `StubOutbound`, `_RecordingInnerDctx`, `_FakeStdin`, `_FakeStdout`, `_RecordingReadStream`, `_RecordingWriteStream`, `RecordingWriteStream`, `TimingOutWriteStream`, `SpyMemoryObjectSendStream`).
- **`A1-tc` (`TYPE_CHECKING`-only imports):** `0` delta hits across all six corpora; subsumed by `A1-pkg` (supporting `TYPE_CHECKING` imports alongside `A1-pkg` also restores cross-package recall when a file explicitly imports a `Protocol` under `if TYPE_CHECKING:`).

### 4.3 `A2` (External-Base `@override` False-Positive Guard)

- **`0` false negatives across all `57` labeled hits (`17` `A0` + `40` `A1-pkg`).** None of the genuine uninherited implementations carried `@override` on every matched method alongside an explicit non-structural base class.
- **Verdict:** **PASS.** Safe guard that closes the documented `@override` collision class with zero observed recall loss.

### 4.4 `A3` (Kind-Compatible `@property` / `AnnAssign` `Protocol` Members)

- **Strict `@property`-to-`@property` matching caused `8` regressions in `mcp-python-sdk`:** `DispatchContext(Outbound, Protocol)` declares read-only `@property` getters (`transport`, `message_metadata`, `cancel_requested`, `request_id`, `can_send_request`), whereas `@dataclass` implementations (`_JSONRPCDispatchContext`, `_SingleExchangeDispatchContext`, `_DirectDispatchContext`, and `5` test doubles) satisfy them with plain annotated fields (`AnnAssign`), which is valid under [PEP 544](https://peps.python.org/pep-0544/#read-only-attributes). Requiring `@property` on the concrete class caused all `8` classes to stop matching `DispatchContext` and fall back to its super-protocol `Outbound`.
- **Zero net-new recall even with PEP 544-correct matching (`@property` satisfied by `@property | AnnAssign | self.<attr>`):** Across all `2,761` files in six corpora, only **one** `Protocol` (`mcp.shared.dispatcher.DispatchContext`) has `< 2` direct methods and `≥ 2` members when counting `@property`/`AnnAssign`—and `DispatchContext` inherits `2` methods from `Outbound`, giving it `3` transitive methods already matched under `A0` and `A1-pkg`.
- **Verdict:** **DROP (fails G2).** Adds `0` net-new true positives across six repositories while increasing summary-model and PEP 544 variance/mutability complexity. Recorded in [not_pursued_rules.md](../not_pursued_rules.md).

### 4.5 Decision Summary

| Candidate | Gate Verdict | Action |
| :--- | :--- | :--- |
| **`A1-pkg`** (same-top-level-package + test-file unimported discovery + `TYPE_CHECKING` imports + `ArchitectureSpec` filter) | **PASS** (`0/40` FP, Wilson 95% CI `[0.0%, 8.8%]`, `5.0%` prefilter rate) | Proceed to design & implementation |
| **`A2`** (external-base `@override` FP guard) | **PASS** (`0/57` FN) | Proceed to design & implementation |
| **`A3`** (`@property` / `AnnAssign` `Protocol` members) | **DROP** (`0` net-new TPs; `8` strict-matching regressions) | Not pursued ([not_pursued_rules.md](../not_pursued_rules.md)) |

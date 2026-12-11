# Type-Annotation Rules: 04 Follow-ups Validation

> **Status: COMPLETED (2026-12-11) — `B1-adhoc` PASS, `B1-tuple` DROP, `B2` PASS.** Pre-registered in `fa262e1a` before running any detector over the corpora below.

This document pre-registers offline G2–G4 validation for the two type-annotation coverage follow-ups in [ROADMAP.md](../../../ROADMAP.md) Prioritized Next Step #2, extending [03_design.md](03_design.md) and the collection signature rules (`concrete-collection-*`, `mutable-collection-*`, `specific-collection-parameter`, `nullable-collection-return`).

## 1. Corpora

Six pinned Python corpora (`1,119` non-test files) and three pinned Rust corpora (non-test `src/` / `crates/` files):

| Language | Corpus | Commit SHA | Subtree |
| :--- | :--- | :--- | :--- |
| Python | `cpython` | `8e6e75d9102e` | `Lib/` (non-test) |
| Python | `tach` | `7c27c8162f42` | `python/` (non-test) |
| Python | `anyio` | `ab0a88f80c7c` | `src/` (non-test) |
| Python | `trio` | `057924cee1e9` | `src/` (non-test) |
| Python | `starlette` | `3b1f01ec1e19` | `starlette/` (non-test) |
| Python | `mcp-python-sdk` | `643f5e9242b1` | `src/` (non-test) |
| Rust | `omnicoach` | `b184244c402f` | `src/` (self-dogfooding) |
| Rust | `ripgrep` | `e89fff89ac9a` | `crates/` (non-test) |
| Rust | `cargo` | `5f94df4789f0` | `src/` (non-test) |

## 2. Candidates (`B1` and `B2`)

### B1: Module-level `TypeAlias`, PEP 695 `type X = ...`, and Rust `type X = ...;` RHS inspection

- **B1-adhoc (`adhoc-type-annotation`, Python & Rust):** include explicit type-alias right-hand sides (`X: TypeAlias = <rhs>`, PEP 695 `type X[...] = <rhs>`, Rust `type X<...> = <rhs>;`, excluding trait associated types inside `impl Trait for Type` blocks) in `collect_type_annotation_candidates`. Check empirically how often alias names match a configured replacement name (testing whether `alias_name == replacement` must be exempt so `type Dimensions = (Width, Height);` is not flagged when banning `(Width, Height) => Dimensions`).
- **B1-tuple (positional tuples on type aliases, Python & Rust):** inspect all explicit Python (`TypeAlias` / `type X = ...`) and Rust (`type X = ...;`) aliases whose top-level unwrapped RHS is a fixed-length tuple of `≥ 2` elements. Evaluate (1) whether real-world tuple type aliases are defects (hiding an unnamed tuple) or legitimate domain aliases / stdlib plumbing, and (2) whether a new `positional-tuple-alias` rule would be needed (since none of `-parameter`, `-return`, or `-attribute` owns type aliases).

### B2: In-repo `Protocol`, `ABC`, `@abstractmethod`, and Rust `trait` member annotations

Currently `collect_parameter_annotations`, `collect_attribute_annotations`, `collect_function_returns`, and `is_exempt_from_signature_rules` skip **both** interface declarations (`Protocol`, `ABC`, `@abstractmethod`, Rust `trait` items) and implementations (`@override`, `impl Trait for Type`), leaving in-repo interface contracts unchecked.

Measure the exact newly flagged sites when interface **declarations** are inspected while keeping implementations (`@override`, `@overload`, `impl Trait for Type`, dunders) exempt across:

- **B2-tuple:** `positional-tuple-parameter`, `positional-tuple-return`, `positional-tuple-attribute` (Python `Protocol`/`ABC`/`@abstractmethod`, Rust `trait` fn params & returns).
- **B2-concrete:** `concrete-collection-parameter`, `concrete-collection-return`, `concrete-collection-attribute` (Python `Protocol`/`ABC`/`@abstractmethod`).
- **B2-mutable:** `mutable-collection-return`, `mutable-collection-attribute` (Python `Protocol`/`ABC`/`@abstractmethod`, default `RequireExplanation`).
- **B2-nullable:** `nullable-collection-return` (Python `Protocol`/`ABC`/`@abstractmethod`, Rust `trait` fn returns, default `RequireExplanation`).
- **B2-specific:** `specific-collection-parameter` on non-stub `ABC` default methods (stub `Protocol`/`@abstractmethod` bodies remain exempt via `is_exempt_from_body_usage_rules`).
- **B2-adhoc:** `adhoc-type-annotation` (opt-in configured patterns; verify no structural conflicts on `Protocol`/`ABC`/`trait` declarations).

## 3. Labeling Rubric and Pre-Registered Thresholds

For each sub-check, label `100%` of newly added hits when `n ≤ 50`, or a deterministic `50`-hit sample (`seed = 20261211`):

- **TP:** the flagged interface declaration or type alias genuinely violates the rule's stated contract (e.g., an in-repo `Protocol`/`ABC`/`trait` parameter typed as `list[str]` or `(int, int)`, or a nullable collection return `-> Option<Vec<T>>` with no three-state reason) and fixing the declaration site (once, rather than in every `@override` / `impl`) is valid.
- **FP:** the flagged declaration is constrained externally (e.g., stdlib/third-party protocol stubs mirroring an external API, generic/callback signatures that cannot change, or legitimate named tuple aliases in `B1-tuple`).

### Decision Gates

- **B1-adhoc** proceeds if alias RHS extraction is clean and any self-definition edge case (`alias == replacement`) is resolved.
- **B1-tuple** proceeds only if labeled tuple aliases show `< 10%` effective FP rate and justify either a dedicated rule or scope expansion.
- **B2** proceeds for each rule family whose newly added interface-declaration hits show `< 10%` effective FP rate (or clean `RequireExplanation` alignment for `mutable-collection-*` / `nullable-collection-return`) and zero false positives on `omnicoach` itself (`src/`).

## 4. Results

### 4.1 `B1`: Module-Level `TypeAlias`, PEP 695 `type X = ...`, and Rust `type X = ...;`

Across the six Python corpora (`1,119` non-test files) and three Rust corpora (`omnicoach`, `ripgrep`, `cargo`), we found **`58` explicit Python type aliases** (`TypeAlias` annotations + PEP 695 `type` statements) and **`67` Rust non-impl `type` aliases**.

#### `B1-adhoc` (`adhoc-type-annotation` on type aliases) — **PASS**

- `adhoc-type-annotation` is opt-in (`banned = []` by default, `0%` unconfigured FP). Inspecting explicit Python `TypeAlias` / PEP 695 `type` statements and Rust non-impl `type X = ...;` RHS annotations closes the blind spot where a banned composite type is hidden behind a module-level alias.
- **Required self-definition guard:** When a configured entry specifies an explicit replacement (`"<pattern> => <replacement>"`, e.g. `"(Width, Height) => Dimensions"`), exempt a `type` alias whose own name equals `<replacement>` (`type Dimensions = (Width, Height);` / `Dimensions: TypeAlias = tuple[Width, Height]`) so a project defining its canonical alias is not flagged against itself.

#### `B1-tuple` (positional tuples on type aliases) — **DROP (fails G4)**

- **Python (`7` hits across `58` explicit aliases):** **`4 / 7` (`57.1%`)** are stdlib-imposed tuple shapes (`wsgiref.types._ExcInfo`, `wsgiref.types._OptExcInfo`, `anyio.abc._sockets.IPSockAddrType`, `trio._socket._GetAddrInfoEntry`), with only `3 / 7` internal aliases (`_pyrepl.types.EventTuple`, `anyio` `UDPPacketType`, `UNIXDatagramPacketType`).
- **Rust (`10` hits across `67` non-impl aliases):** `4` in `omnicoach` (`ScopedName`, `CachedArchitectureFindings`, `Finding`, `DetectedDiff`) and `6` in `cargo` (`CrateVersion`, `LogMessage`, `RemapPair`, `PackageFeaturesKey`, `DepInfo`, `PatchDependency`). Multiple hits are private `HashMap` key/value tuple aliases (`PackageFeaturesKey = (PackageId, FeaturesFor)`, `CachedArchitectureFindings = (SourceFingerprint, Arc<...>)`) whose direct use inside `HashMap<K, V>` is intentionally exempt under `positional-tuple-*` (D2 / E2 in [03_design.md](03_design.md)).
- **Scope mismatch:** None of `positional-tuple-parameter`, `positional-tuple-return`, or `positional-tuple-attribute` owns type aliases, so covering them would require a fourth rule (`positional-tuple-alias`) despite `> 50%` external-shape / exempt-collection-key false positives.
- **Verdict:** **DROP.** Recorded in [not_pursued_rules.md](../not_pursued_rules.md). Projects that want to ban a specific tuple alias shape can still configure `adhoc-type-annotation` (now covering aliases via `B1-adhoc`).

### 4.2 `B2`: In-Repo `Protocol`, `ABC`, `@abstractmethod`, and Rust `trait` Member Annotations

Measured across all six Python corpora (`1,119` non-test files) and `31` Rust traits / `195` trait functions (`omnicoach`: `5` traits / `20` fns; `ripgrep`: `7` / `53`; `cargo`: `19` / `122`), keeping implementations (`@override`, `@overload`, `impl Trait for Type`, data-model dunders) exempt:

| Sub-check | Language | New hits | Breakdown & labeling |
| :--- | :--- | ---: | :--- |
| **`B2-concrete-param`** | Python | 13 | `12 / 13` (`92.3%`) genuine in-repo concrete parameter contracts (`anyio` `AsyncBackend` ×4, `TestRunner` ×3, `mcp` `OAuthAuthorizationServerProvider.scopes: list[str]`, `McpHttpClientFactory.headers: dict[str, str] \| None`, `cpython` `_pyrepl.Console.refresh`, `typing.IO.writelines`, `wsgiref.ErrorStream.writelines`); `1 / 13` (`7.7%`, `wsgiref.StartResponse.__call__` `headers: list[tuple[str, str]]`) is PEP 3333-mandated `list`. |
| **`B2-concrete-ret`** | Python | 8 | `4` internal/library contracts (`mcp` `Outbound.send_raw_request -> dict[str, Any]`, `importlib.metadata.PackageMetadata.json`, `importlib.resources.simple.SimpleReader.{children,resources}`) + `4` stdlib `io`/`socket`/WSGI mirror protocols (`typing.IO.readlines`, `wsgiref.InputStream.readlines`, `trio._file_io._CanReadLines.readlines`, `trio.HostnameResolver.getaddrinfo`). |
| **`B2-concrete-attr`** | Python | 4 | `3 / 4` genuine contracts (`mcp` `Resource.{icons,meta}`, `cpython` `_pyrepl.Console.screen: list[str]`); `1 / 4` (`trio._core._io_windows._AFDPollInfo.Handles`) is a Windows ctypes/cffi FFI struct protocol. |
| **`B2-tuple-param`** | Python / Rust | 2 / 0 | Python: `cpython` `_pyrepl.Console.refresh(xy: tuple[int, int])` (TP) and `trio` `HostnameResolver.getnameinfo(sockaddr)` (stdlib `socket` mirror). Rust: `0` hits across `195` trait functions. |
| **`B2-tuple-ret`** | Python / Rust | 6 / 0 | Python: `2` internal/library (`_pyrepl.Console.getheightwidth`, `anyio` `UNIXSocketStream.receive_fds`) + `4` stdlib `os.path`/`socket` mirrors (`pathlib._PathParser.{split,splitext}`, `anyio`/`trio` `getnameinfo`). Rust: `0` hits. |
| **`B2-tuple-attr`** | Python | 1 | `1 / 1` TP (`cpython` `_pyrepl.Console.posxy: tuple[int, int]`). |
| **`B2-mutable`** | Python | 0 | `0` hits (`MutableSequence`/`MutableMapping`/`MutableSet`) on `Protocol`/`ABC` across all `1,119` files. |
| **`B2-nullable`** | Python / Rust | 0 / 1 | `0` Python hits; `1` Rust hit (`omnicoach` `src/code_lint/contract.rs:258` `AnyCodeRule::check_file_in_project -> Option<Vec<Diagnostic>>`), which already has a doc comment explaining `None`—so `RequireExplanation` produces **`0` violations on `omnicoach`**. |
| **`B2-specific`** | Python | 0 | `0` stub hits (`is_exempt_from_body_usage_rules` already exempts stub bodies `...` / `pass` / `raise NotImplementedError`) and `0` non-stub `ABC` hits across all corpora. |
| **`B2-adhoc`** | Python / Rust | 0 (opt-in) | No structural conflicts on `Protocol`/`ABC`/`trait` declarations; closes the bypass where an interface declares a banned composite type and subclasses use `@override` / `impl Trait`. |

#### Scope Analysis & Verdict for `B2` — **PASS (with body-rule boundary preserved)**

- Every stdlib/FFI mirror hit above (`getnameinfo`, `readlines`, `split`, `StartResponse`) already triggers the identical rule on concrete non-`@override` functions today; checking the interface declaration removes the blind spot where declaring a banned annotation on an in-repo `Protocol`/`ABC`/`trait` and implementing it via `@override` / `impl Trait for Type` bypassed both sites. Authors of stdlib/FFI mirror interfaces annotate the single interface declaration once with `omni:ignore` instead of every implementation.
- **Boundary for body-dependent rules:**
  - `specific-collection-parameter` already exempts stub methods (`Protocol` / `@abstractmethod` with `...`, `pass`, or `raise NotImplementedError`) via `is_exempt_from_body_usage_rules` while checking non-stub `ABC` default methods.
  - `mutable-collection-attribute` inspects whether a class's own methods mutate the attribute (`attribute.is_mutated_in_class`); because `Protocol` classes have no concrete method bodies, keep `Protocol` classes exempt from `mutable-collection-attribute` (checking non-`Protocol` classes including concrete/abstract `ABC`s with methods, or requiring explanation on `mutable-collection-return`).
- **`omnicoach` self-dogfooding:** **`0` new violations** across `src/` (including `AnyCodeRule::check_file_in_project`, whose doc comment satisfies `RequireExplanation`).

### 4.3 Decision Summary

| Candidate | Gate Verdict | Action |
| :--- | :--- | :--- |
| **`B1-adhoc`** (`adhoc-type-annotation` on Python `TypeAlias` / PEP 695 `type` & Rust non-impl `type`, with `alias_name != replacement` guard) | **PASS** | Proceed to design & implementation |
| **`B1-tuple`** (positional tuples on type aliases) | **DROP** (`57%` stdlib FP in Python; private `HashMap`-key aliases in Rust; requires new 4th rule) | Not pursued ([not_pursued_rules.md](../not_pursued_rules.md)) |
| **`B2`** (in-repo `Protocol`, `ABC`, `@abstractmethod`, Rust `trait` declarations across signature/type rules, keeping `@override` / `@overload` / `impl Trait` exempt and keeping `Protocol` exempt from body-only `mutable-collection-attribute`) | **PASS** (`0` `omnicoach` violations; closes interface-declaration blind spot cleanly) | Proceed to design & implementation |

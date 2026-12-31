# Inline Teardown in Python Tests: 03 Validation

> **Status: DECIDED — DROPPED FOR NOW AT G4 (TRACKED FOR FUTURE INVESTIGATION).** Pre-registered on 2026-12-31 on top of `#16` (`e0ff81097cf88b`); offline measurements collected on 2026-12-31 across six previously uninspected Python repositories (`3,821` test files, `11,195` outermost `test_*` functions). Outcome recorded in [not_pursued_rules.md](../not_pursued_rules.md) and tracked in [ROADMAP.md](../../../ROADMAP.md).

This document records the pre-registered offline G2–G5 validation of candidate Python test-teardown rule variants following [validating_a_rule.md](../validating_a_rule.md). Problem framing and calibration observations are in [01_understand.md](01_understand.md); G1 redundancy and primary sources are in [02_references.md](02_references.md).

## 1. Disjoint Evaluation Corpora

To avoid overfitting to the six repositories inspected during `#16` (`pytest`, `trio`, `anyio`, `httpx`, `starlette`, `mcp-python-sdk`, quarantined as the **Calibration Set**), all measurements below use six **previously uninspected** flagship public Python repositories split into two slices:

| Slice | Corpus | Repository | Subtree | Role |
| :--- | :--- | :--- | :--- | :--- |
| **General / Web** | `flask` | `pallets/flask` | `tests/` | Flagship sync web framework (`pytest`) |
| **General / Web** | `requests` | `psf/requests` | `tests/` | Flagship sync HTTP client (`pytest`) |
| **General / Web** | `pydantic` | `pydantic/pydantic` | `tests/` | Flagship modern typed validation library (`pytest`) |
| **Async / Networking** | `fastapi` | `fastapi/fastapi` | `tests/` | Flagship typed async web framework (`pytest`) |
| **Async / Networking** | `urllib3` | `urllib3/urllib3` | `test/` | Flagship low-level HTTP/socket networking library (`pytest`) |
| **Async / Networking** | `aiohttp` | `aio-libs/aiohttp` | `tests/` | Flagship async HTTP client/server (`pytest`, heavy sockets/servers/streams) |

Exact shallow-cloned commit SHAs and file/test counts are recorded in `## 5. Results`. All detectors use Python `ast` mirroring `omnicoach`'s `collect_outer_python_test_functions` traversal (outermost `def test` / `def test_*`, sync and async, skipping nested `def`, `class`, and `lambda` bodies).

## 2. Pre-Registered Candidate Variants

Every variant inspects `Stmt::Try` (and `TryStar`) with empty `handlers` and non-empty `finalbody` inside outermost Python test functions (`RuleTarget::TestsOnly`):

- **V1 (All bare `try`/`finally` in tests):** Flag every bare `try`/`finally` block in an outermost test function (non-cascading on outer bare `try`/`finally`).
- **V2 (Bare `try`/`finally` excluding unwind-assertion blocks):** V1, excluding bare `try`/`finally` whose `finalbody` contains an `assert` statement (testing Python `finally:` unwinding/cancellation semantics directly).
- **V3 (Multi-step or nested bare `try`/`finally`):** V2, restricted to bare `try`/`finally` blocks that either have `len(finalbody) >= 2` top-level statements or contain / sit inside another bare `try`/`finally`—targeting the concrete partial-cleanup leak hazard where an exception in cleanup #1 silently skips cleanups #2..N.
- **V4 (`V3` + single-call `.close()` / `await .aclose()` in `finally:`):** V3, plus single-statement `finally:` blocks whose sole statement is `<expr>.close()` or `await <expr>.aclose()` with zero arguments (where `with <expr>:`, `with contextlib.closing(<expr>):`, or `async with contextlib.aclosing(<expr>):` is a direct standard-library replacement).

## 3. Labeling Rubric and Pre-Registered Thresholds

### Three-Way Transparent Labeling (`validating_a_rule.md` §1)

Every sampled hit is manually inspected with full enclosing test context and classified into one of three mutually exclusive buckets:

- **Clear TP:** The flagged `try`/`finally` exhibits a concrete defect or clear pit-of-success upgrade where a standard Python/`pytest` idiom strictly improves safety or removes boilerplate without hurting DAMP clarity or altering test semantics:
  1. **Multi-step cleanup leak hazard:** `≥ 2` independent cleanup operations in `finally:` where a failure in an earlier cleanup silently skips later cleanups (`ExitStack` / `AsyncExitStack` / nested `with` / composable `yield` fixtures guarantees every cleanup runs LIFO);
  2. **Bypassed context manager or built-in fixture:** the cleaned-up resource already supports `with` / `async with` (files, sockets, HTTP clients/sessions, streams, locks), or the cleanup restores env/cwd/`sys.path`/attributes/tempfiles already covered by `monkeypatch` / `tmp_path` (unless testing that API itself);
  3. **Stdlib `closing` / `aclosing` drop-in:** single `.close()` or `await .aclose()` call on a non-CM resource not explicitly under test for manual closing;
  4. **Repeated inline teardown (`≥ 2×` exact `finally:` in file):** duplicated cleanup pattern that belongs in a composable `@pytest.fixture` (`yield`) or `@contextmanager` helper; or
  5. **Nested bare `try`/`finally`:** Meszaros *Complex Teardown* cleanly flattened by `ExitStack` / `AsyncExitStack`.
- **Borderline (Single-stmt one-off non-CM restore):** A single-statement, non-repeated, non-`monkeypatch`, non-`.close()`/`.aclose()` cleanup (for example, `os.umask(old)`, `path.chmod(0o600)`, `codecs.unregister(...)`, `os.close(fd)`, `signal.signal(...)`, `event.set()`, `scope.cancel()`). `ExitStack.callback` *works* here (so the remedy is valid), but adds an import and wrapper for a single resource without fixing a multi-step leak bug or removing duplication.
- **Hard FP:** Neither a context manager, fixture, nor `ExitStack` preserves the test's intent cleanly:
  1. Testing Python's `finally:` / cancellation-unwinding semantics directly;
  2. Explicitly testing a manual lifecycle API (`close()`, `aclose()`, `acquire()`/`release()`, `monkeypatch.undo()`); or
  3. `try`/`finally` whose `finally:` runs a non-teardown synchronization/assertion step tightly coupled to the exact unwind point.

### Two Reported Effective FP Rates

To keep judgment transparent, `## 5. Results` reports **both**:
- **Strict effective FP rate** = `(Hard FP + Borderline) / n` (counts borderline churn as effective false positives; this is the **primary decision gate** for default-on `ban` rules).
- **Hard FP rate** = `Hard FP / n` (shows the lower bound if a team treats `ExitStack.callback` as strictly preferred even for single-resource non-CM cleanups).

### Sampling Plan

- For any variant with `≤ 50` total hits across the 6 evaluation corpora, label **100%** of hits (census).
- For any variant with `> 50` hits, draw a deterministic stratified sample (`seed = 20261231`, up to `25` from General/Web and `25` from Async/Networking; if one slice has `< 25`, take all of it and fill up to `50` from the other slice). Compute exact Wilson 95% confidence intervals per slice and pooled.

### Decision Gates

| Gate | Threshold for **Default-On (`ban`)** | Threshold for **`require-explanation` or Opt-In** | Drop when |
| :--- | :--- | :--- | :--- |
| **G2 Problem** | `≥ 5` labeled Clear TPs across the 6 evaluation corpora | Same | `< 5` Clear TPs (too rare to justify a rule) |
| **G3 Remedy** | Single canonical pit-of-success remedy (`with` / `closing` / `ExitStack` / composable `yield` fixture) is sound on every Clear TP and aligns with primary SOTA | Same | Remedy contradicts SOTA or introduces a worse hazard |
| **G4 Detection** | Pooled strict effective FP rate **`< 10%`** (checking whether the 95% upper bound stays reasonable and neither slice is systematically noisy) | Hard FP rate `< 10%`, with Borderline cases documented in `when_to_allow` (or `require-explanation` if legitimate cases are common per [rule_design_guide.md](../rule_design_guide.md) §5) | Hard FP rate `≥ 10%`, or strict effective FP rate `≥ 25%` even with `when_to_allow` |
| **G5 Mechanism** | Non-blocking code warning (`RuleTarget::TestsOnly`, `Consensus::Opinionated`) with positive net value per hit over the do-nothing / docs-only baseline | Same (with `EnforcementMode::RequireExplanation` if justified by §5) | Churn exceeds benefit across all variants |
| **G6 Live benchmark** | Not required (deterministic AST code rule with established Python stdlib/pytest remedies; [validating_a_rule.md](../validating_a_rule.md) §4) | Same | — |

## 4. Execution Order

1. Keep the pre-registered corpora, variants, rubric, and thresholds above fixed before inspecting any file in the six evaluation corpora.
2. Shallow-clone the six evaluation repositories and run the offline AST detector across all test files to record exact hit counts and draw deterministic stratified samples (`seed = 20261231`).
3. Manually inspect and label every sampled hit with full enclosing test context under the three-way rubric above, compute exact Wilson 95% confidence intervals, and verify factual claims against CPython and repository source.
4. Record all results, any explicitly labeled post-measurement analytical additions, baseline comparisons, per-hit cost analysis, and post-ship kill criteria in `## 5. Results` below, then decide whether to drop (recording in [not_pursued_rules.md](../not_pursued_rules.md)), validate a narrowed holdout candidate, or proceed to `04_design.md`.

## 5. Results

**TL;DR:** Across `3,821` test files (`11,195` outermost `test_*` functions) in six previously uninspected Python repositories:

- **Under Rubric 1 (pre-registered, factually corrected, with post-measurement Horvitz–Thompson weighting):** Only **`V4`** clears the `< 10%` default-on `ban` ceiling (`8.1%` population-weighted Strict FP, `[5.0%, 11.1%]`; `0.0%` Hard FP; full-corpus `5/59 = 8.5%`). **`V3`** marginally exceeds `10%` (`10.9%` census Strict FP, `5/46`, `[4.7%, 23.0%]`; `0.0%` Hard FP). Broad **`V1`/`V2`** exceed the `≥ 25%` drop threshold for Strict FP (`32.6%`, `[20.4%, 44.8%]`; `30.9%`, `[18.6%, 43.1%]` after excluding `@pytest.fixture` functions named `test_*`), though Hard FP stays low (`5.2%`; `2.7%` fixture-guarded) and General/Web Clear TP precision is `87.5%` (`14/16`) with `100%` General/Web Clear TP recall (`14/14` vs. `3/14` for `V3`/`V4`).
- **Under Rubric 2 (post-measurement strict single-antipattern sensitivity):** Nearly half of `V3` (`22/46 = 47.8%`) is `aiohttp` closing a single `asyncio.StreamWriter` via `writer.close(); [with suppress(...):] await writer.wait_closed()` (CPython's `StreamWriter` has neither `__aenter__` nor `.aclose()`), plus `1` single-resource `subprocess.Popen` (`server.terminate(); server.wait()`). Without crediting file-level repetition that `V3`/`V4` do not detect, **every pre-registered variant exceeds `25%` Strict FP** (`V3`: `50.0%`, `V4`: `38.4%` weighted / `39.0%` full corpus, `V1`/`V2`: `43.0%` weighted / `41.5%` fixture-guarded), while Hard FP remains `0.0%` for `V3`/`V4` and `2.7%` for fixture-guarded `V2`.

### 5.1 Corpus Coverage and Raw Variant Hit Counts

| Slice | Corpus | Commit SHA | Subtree | `.py` files | `test_*` fns | `V1` | `V2` | `V3` | `V4` |
| :--- | :--- | :--- | :--- | ---: | ---: | ---: | ---: | ---: | ---: |
| **General / Web** | `flask` | `49943b5a9441` | `tests/` | 41 | 373 | 10 | 10 | 2 | 2 |
| **General / Web** | `requests` | `c184a0aa7339` | `tests/` | 15 | 347 | 3 | 3 | 1 | 1 |
| **General / Web** | `pydantic` | `46d5cfee040f` | `tests/` | 2,970 | 2,920 | 3 | 3 | 0 | 0 |
| **Async / Networking** | `fastapi` | `0a3e1fb45763` | `tests/` | 671 | 2,914 | 21 | 21 | 6 | 6 |
| **Async / Networking** | `urllib3` | `7323ae37bcb5` | `test/` | 40 | 935 | 33 | 33 | 4 | 15 |
| **Async / Networking** | `aiohttp` | `2413791790e0` | `tests/` | 84 | 3,706 | 66 | 66 | 33 | 35 |
| **Total** | **6 repos** | — | — | **3,821** | **11,195** | **136** | **136** | **46** | **59** |

Zero `assert`-in-`finally` blocks appeared across the `11,195` evaluation tests, so `V1` and `V2` produced identical hit sets on the evaluation set (`V2`'s exclusion remains load-bearing for async-runtime suites like `trio`/`anyio` observed during calibration).

### 5.2 Labeled Precision, Effective FP Rates, and Sensitivity (G2–G5)

All `46` hits of `V3` (`100%` census) and deterministic stratified samples (`seed = 20261231`, `n = 50`) of `V1`, `V2`, and `V4` (`91` unique hits across the union—which covers all `59/59` hits of `V4` because the `1` `V4`-only hit omitted from `V4`'s sample appeared in `V1`/`V2`'s sample) were manually inspected with full enclosing test context.

**Post-measurement analytical additions (labeled explicitly per [validating_a_rule.md](../validating_a_rule.md) §2):**

1. **Population-weighted Horvitz–Thompson stratified estimates (Cochran FPC 95% CIs):** Because the pre-registered stratified cap (`up to 25` per slice) sampled `16/16` General/Web vs. `34/120` Async/Networking in `V1`/`V2` (oversampling General/Web by `3.53×`), naive unweighted pooling biases the pooled FP rate downward. The tables below therefore report population-weighted Horvitz–Thompson estimates with Cochran finite-population-corrected (`(N_h - n_h) / N_h`) 95% CIs alongside per-slice Wilson 95% CIs and raw unweighted counts.
2. **Rubric 2 (strict single-antipattern sensitivity) and fixture-generator Hard FP classification:** Inspection surfaced (a) a `@pytest.fixture async def test_client` wrapping `yield` in `try`/`finally` (classified `Hard FP` under both rubrics; a post-hoc fixture-guarded row shows `V2` without it), and (b) `22/46` (`47.8%`) `V3` hits closing a single `asyncio.StreamWriter` (`writer.close(); [with suppress(...):] await writer.wait_closed()`) plus `1` single-resource `subprocess.Popen` (`server.terminate(); server.wait()`). Because `V3` and `V4` do not detect file-level repetition, Rubric 2 removes criterion #4 repetition credit on those single-resource two-step shutdowns so every variant is judged strictly on the antipattern its detector targets.

#### Rubric 1: Pre-Registered (Factually Corrected)

| Variant | Population `N` (`Gen`/`Async`) | Sample `n` (`Gen`/`Async`) | Sample `TP` / `Bord` / `Hard` | General / Web Strict FP (Wilson 95% CI) | Async / Net Strict FP (Wilson 95% CI) | **Pop-Weighted Strict FP (FPC 95% CI)** | **Pop-Weighted Hard FP (FPC 95% CI)** | Unweighted Strict / Hard | Gate verdict (Rubric 1) |
| :--- | :--- | :--- | :--- | :--- | :--- | :--- | :--- | :--- | :--- |
| **V1 / V2** | `136` (`16`/`120`) | `50` (`16`/`34`) | `36` / `12` / `2` | `12.5%` (`2/16`, `[3.5%, 36.0%]`) | `35.3%` (`12/34`, `[21.5%, 52.1%]`) | **`32.6%`** (`[20.4%, 44.8%]`) | **`5.2%`** (`[0.0%, 11.2%]`) | `28.0%` (`14/50`) / `4.0%` (`2/50`) | **Fails G4** (`32.6% ≥ 25%` drop bar; Hard FP `< 10%`) |
| **V2 + fixture guard** *(post-hoc)* | `135` (`16`/`119`) | `49` (`16`/`33`) | `36` / `12` / `1` | `12.5%` (`2/16`, `[3.5%, 36.0%]`) | `33.3%` (`11/33`, `[19.8%, 50.4%]`) | **`30.9%`** (`[18.6%, 43.1%]`) | **`2.7%`** (`[0.0%, 7.1%]`) | `26.5%` (`13/49`) / `2.0%` (`1/49`) | **Fails `ban` & `25%` Strict FP bar**; Hard FP `2.7%` |
| **V3** (census) | `46` (`3`/`43`) | `46` (`3`/`43`) | `41` / `5` / `0` | `0.0%` (`0/3`, `[0.0%, 56.1%]`) | `11.6%` (`5/43`, `[5.1%, 24.5%]`) | **`10.9%`** (`5/46`, Wilson `[4.7%, 23.0%]`) | **`0.0%`** (`0/46`, Wilson `[0.0%, 7.7%]`) | `10.9%` / `0.0%` | **Marginally fails `< 10%` `ban` bar** (`10.9%`) |
| **V4** | `59` (`3`/`56`) | `50` (`3`/`47`) | `46` / `4` / `0` | `0.0%` (`0/3`, `[0.0%, 56.1%]`) | `8.5%` (`4/47`, `[3.4%, 19.9%]`) | **`8.1%`** (`[5.0%, 11.1%]`) | **`0.0%`** (`[0.0%, 0.0%]`, Wilson `[0.0%, 7.1%]`) | `8.0%` (`4/50`) / `0.0%` (`0/50`) | **Passes `< 10%` `ban` bar under Rubric 1** (full corpus `5/59 = 8.5%`) |

*(For `V1`/`V2`, General/Web Hard FP is `0.0%` (`0/16`, Wilson `[0.0%, 19.4%]`) and Async/Networking Hard FP is `5.9%` (`2/34`, `[1.6%, 19.1%]`), dropping to `3.0%` (`1/33`, `[0.5%, 15.3%]`) with the post-hoc fixture guard. For `V3` and `V4`, Hard FP is `0.0%` in both slices: `0/3` General/Web, `0/43` and `0/47` Async/Networking.)*

#### Rubric 2: Strict Single-Antipattern Sensitivity (Post-Measurement Addition)

| Variant | Sample `TP` / `Bord` / `Hard` | General / Web Strict FP | Async / Net Strict FP (Wilson 95% CI) | **Pop-Weighted Strict FP (FPC 95% CI)** | **Pop-Weighted Hard FP** | Unweighted Strict | Gate verdict (Rubric 2) |
| :--- | :--- | :--- | :--- | :--- | :--- | :--- | :--- |
| **V1 / V2** | `32` / `16` / `2` | `12.5%` (`2/16`) | `47.1%` (`16/34`, `[31.5%, 63.3%]`) | **`43.0%`** (`[30.3%, 55.7%]`) | **`5.2%`** | `36.0%` (`18/50`) | **Fails G4** (`≥ 25%` drop bar) |
| **V2 + fixture guard** *(post-hoc)* | `32` / `16` / `1` | `12.5%` (`2/16`) | `45.5%` (`15/33`, `[29.8%, 62.0%]`) | **`41.5%`** (`[28.6%, 54.5%]`) | **`2.7%`** | `34.7%` (`17/49`) | **Fails G4** (`≥ 25%` drop bar) |
| **V3** (census) | `23` / `23` / `0` | `0.0%` (`0/3`) | `53.5%` (`23/43`, `[38.9%, 67.5%]`) | **`50.0%`** (`23/46`, Wilson `[36.1%, 63.9%]`) | **`0.0%`** | `50.0%` (`23/46`) | **Fails G4** (`≥ 25%` drop bar) |
| **V4** | `31` / `19` / `0` | `0.0%` (`0/3`) | `40.4%` (`19/47`, `[27.6%, 54.7%]`) | **`38.4%`** (`[33.0%, 43.8%]`) | **`0.0%`** | `38.0%` (`19/50`) | **Fails G4** (`≥ 25%` drop bar; full corpus `23/59 = 39.0%`) |

### 5.3 Error Analysis and Engineering Findings

1. **Concrete defects caught on unseen tests (G2 evidence):**
   - **Multi-resource leak hazards (`13` non-nested hits in `V3`):** `aiohttp` (`test_proxy_functional.py:185`, 5 sequential cleanups across `sess`/`conn`/`server`; `test_proxy_functional.py:616,641,669`, `sess` + `conn`; `test_client_ws_functional.py:105`, `writers` loop + `server`; `test_web_functional.py:2090`, `release_handler.set()` + `writer`), `fastapi` (`test_dependency_concurrency.py:696`, `limiter.release_on_behalf_of` + `limiter.total_tokens` restore; `test_telemetry/test_data.py:368`, `tracer.shutdown()` + `logger.shutdown()`; `test_telemetry/test_environment_integrations.py:137`, `_runtime._shutdown()` + `logfire.shutdown()`), `flask` (`test_signals.py:79,130`, two `disconnect` calls bypassing Blinker `.connected_to()`), `requests` (`test_requests.py:738`, `os.environ["NETRC"]` + `os.unlink`), and `urllib3` (`test_connectionpool.py:381`, `conn.close()` + `s.close()`).
   - **Nested bare `try`/`finally` (`8` hits in `V3`, `8/8` Clear TP):** `fastapi` (`test_concurrency.py:171,266`, `test_dependency_concurrency.py:179`), `urllib3` (`test_wait.py:135,166,204`), and `aiohttp` (`test_web_functional.py:2004`, `test_web_websocket_functional.py:154`).
   - **Single `.close()` drop-ins (`13` `V4`-only hits, `13/13` Clear TP across full corpus; `12/12` in `V4`'s sample):** `urllib3` (`11` hits: `hlr.close()`, `conn.close()`, raw `socket.socket` `s.close()` bypassing `with s:`) and `aiohttp` (`2` hits: `proto.close()`).
   - **`UnboundLocalError` hazards from binding inside `try:`:** In `urllib3`, `test_wait.py:204` (`thread`) and `test_connectionpool.py:381` (`s`) assign the resource after earlier setup statements or assertions inside `try:` and tear it down unconditionally in `finally:`, crashing with `UnboundLocalError` if an earlier line raises; `test_response.py:1179` and `:1201` bind `hlr = httplib.HTTPResponse(sock)` as the first statement inside `try:`, crashing with `UnboundLocalError` if the constructor itself raises. `with` / `contextlib.closing` / `ExitStack` eliminate the hazard structurally.
   - **Bypassed context managers and `monkeypatch`:** All `3/3` `pydantic` hits (`sys._getframe`, `BaseModel.model_post_init`, `typing.TYPE_CHECKING`), `9/10` `flask` hits (`7` Blinker `.connected_to()` + `1` `with app.test_request_context():` + `1` `app.config`), `2/3` `requests` hits, `aiohttp` `asyncio.Server` (`test_client_functional.py:5939,5965`, `async with server:`) / `BaseConnector` (`async with conn:`) / `ClientSession` (`async with sess:`), and `urllib3` raw `socket.socket` (`with s:`).
2. **Root cause of the Rubric 1 vs. Rubric 2 gap (`23/46 = 50.0%` of `V3`):**
   - **`22/46` (`47.8%`) of `V3` hits** are `aiohttp` closing a single `asyncio.StreamWriter` (`writer.close(); [with suppress(...):] await writer.wait_closed()`). CPython's `asyncio.StreamWriter` implements neither `__aenter__` nor `.aclose()`; calling `close()` then `await wait_closed()` is Python's documented single-resource close protocol, not two independent resources. `18` of these repeat `2–9×` identically inside one file (credited as Clear TP under Rubric 1 criterion #4), while `4` have exact `repeat = 1` (`test_web_middleware.py:430,461`, `test_web_sendfile_functional.py:1322`, `test_web_server.py:780`) and are Borderline under both rubrics.
   - **`1/46` (`2.2%`) of `V3` hits** is `aiohttp:tests/autobahn/test_autobahn.py:175` (`server.terminate(); server.wait()` on a single `subprocess.Popen`, `repeat = 1`). `Popen.__exit__` closes pipes and calls `wait()` *without* calling `terminate()`, so replacing it with `with subprocess.Popen(...)` would deadlock indefinitely on the long-running server; `terminate()` also catches `ProcessLookupError`. Both statements manage one process, making it Borderline under both rubrics.
   - Conversely, every other `V3` hit (`23/46`: `8` nested + `13` multi-resource + `2` `asyncio.Server` supporting `async with server:`) plus all `13/13` `V4`-only single-`.close()` hits are Clear TPs (`0.0%` FP).
3. **All `Hard FP` and remaining `Borderline` cases explained:**
   - **Only `2` Hard FPs across all `91` labeled hits (`0` in `V3`/`V4`):**
     1. `aiohttp:tests/test_test_utils.py:75` — **`@pytest.fixture async def test_client(...)` wrapping `yield client` in `try`/`finally`.** Any test-function teardown rule *must* exclude functions decorated with `@pytest.fixture` / `@fixture` / `@contextmanager` / `@asynccontextmanager` or containing a direct (non-nested) `yield` / `yield from`. A post-hoc check across all `136` hits confirmed this is the sole fixture/generator hit (`1/136`) and warned against naive recursive `yield` scans (which match `10` hits total—the `1` fixture plus `9` ordinary tests containing nested generator helpers such as `def dependency(): yield`, `@asynccontextmanager` `lifespan`, or `cleanup_ctx` callbacks: `8` in `fastapi` + `aiohttp:tests/test_web_app.py:332`).
     2. `aiohttp:tests/test_web_app.py:332` (`test_cleanup_ctx_cleanup_after_exception`) — explicitly tests `await runner.cleanup()` after `runner.setup()` raises (followed by `assert ctx_state == "CLEAN"`).
   - **Remaining `Borderline` hits in `V1`/`V2` (`12/50` under Rubric 1):** `6` single-statement one-off non-CM cleanups (`gc.enable()` in `flask`, `os.remove(extracted_path)` in `requests`, `provider.shutdown()` in `fastapi`, `autobahn_container.stop()` and `await resolver.close()` in `aiohttp`, `socket.setdefaulttimeout(...)` in `urllib3`), `4` per-test local synchronization `event.set()` unblocks inside closures (`release.set()` in `fastapi`, `repeat = 2`; `3× timed_out.set()` in `urllib3`, `repeat = 8`—kept Borderline because local closure-captured events cannot move to a `@pytest.fixture`), plus `2` single-resource two-step shutdowns (`autobahn:175`, `test_web_server.py:780`). `ExitStack.callback(...)` / `AsyncExitStack.push_async_callback(...)` works mechanically on every Borderline hit (`97.3%` population-weighted fixable share for fixture-guarded `V2`; `48/49 = 98.0%` unweighted), at the cost of `+1` import and `+1` callback line.
4. **Overlap with `logic-in-tests` and detector edge cases:**
   - **`4 / 136` evaluation hits (`2` in `V3`/`V4`) already trigger `logic-in-tests`** because their `finally:` body contains an `if` or `for` statement: `aiohttp:tests/test_client_ws_functional.py:105` (`for`, in `V3`/`V4`), `fastapi:tests/test_telemetry/test_environment_integrations.py:137` (`if`, in `V3`/`V4`), `aiohttp:tests/test_imports.py:65` (`if`, `V1`/`V2` only), and `fastapi:tests/test_dependency_concurrency.py:424` (`if`, `V1`/`V2` only).
   - **Single-statement `await <expr>.close()`:** `11 / 136` hits call `await <expr>.close()`: `8` direct `async with` drop-ins (`6` `BaseConnector`, `2` `ClientSession`), `1` `RawTestServer` (`aiohttp:tests/test_test_utils.py:265-279`, `test_raw_test_server_runner_kwargs`, which explicitly tests `await server.start_server(handle_signals=True, shutdown_timeout=5, keepalive_timeout=1)`—parameters that `BaseTestServer.__aenter__` does not forward), `1` `AsyncResolver` without `__aenter__`, and `1` fixture `test_client`. `V4` excludes `await .close()` because stdlib `contextlib.aclosing` requires `.aclose()`.
   - **Prototype detector notes for design (zero impact on evaluation counts):** `0` evaluation hits had a single `with` statement as the entire `finalbody` (so `len(finalbody) >= 2` matches unambiguous top-level statements; a future rule must decide how to count `finally: with suppress(...): cleanup1(); cleanup2()`). Likewise, non-cascading `continue` on an *exempt* outer bare `try`/`finally` (e.g., outer `assert`-in-`finally` enclosing an inner multi-step bare `try`/`finally`) and walking `ast.ExceptHandler`/`match_case` for outermost tests had `0` impact on the evaluation corpus (`0` `assert`-in-`finally` hits, `0` tests inside `except`/`match`), but any production AST collector should recurse into exempt outer blocks and reuse `collect_outer_python_test_functions`.

### 5.4 Decision Trade-Off, Baseline Comparison, and Post-Ship Kill Criteria

Per [validating_a_rule.md](../validating_a_rule.md) §2–§3, every rule candidate must beat the **do-nothing / docs-only baseline** on net value per hit (`P(remedy followed) × saving − hit cost − P(remedy fails) × recovery cost`). A non-blocking code warning costs one edit-and-rerun iteration per hit; when `38%–50%` of hits are idiomatic single-resource `StreamWriter` closes or local `event.set()` unblocks, per-hit friction can outweigh avoided leaks unless the detector cleanly separates real hazards or the team explicitly wants `ExitStack` uniformity:

| Option | Scope / delivery | Eval Strict FP (Rubric 1 / Rubric 2) | Eval Hard FP | General/Web Clear TPs caught | G5 per-hit value & trade-offs |
| :--- | :--- | :--- | :--- | ---: | :--- |
| **Baseline (Drop / Docs-only)** | No new rule; keep `#16` exemption in `logic-in-tests`, document teardown hierarchy in `AGENTS.md`, record in [not_pursued_rules.md](../not_pursued_rules.md) | `0%` churn | `0%` | `0 / 14` (still catches `4/136` `if`/`for`-in-`finally` via `logic-in-tests` + Ruff `B012`/`SIM115`/`PT021`) | **Recommended under strict Rubric 2** (all pre-registered `V1`–`V4` exceed `25%` Strict FP under Rubric 2); zero noise, relies on reviews/docs for multi-resource leaks and manual `monkeypatch` |
| **Option A (`V4`, `ban`)** | Multi-stmt (`len(finalbody) >= 2`) or nested bare `try`/`finally` + single `.close()` / `await .aclose()`, excluding fixtures/local-`yield` and `assert`-in-`finally` | **`8.1%`** / `38.4%` *(full corpus `8.5%` / `39.0%`)* | **`0.0%`** | `3 / 14` | Only pre-registered variant clearing `< 10%` under Rubric 1; catches all `13/13` `.close()` drop-ins + `8/8` nested + `13/13` multi-resource leaks; high churn on `asyncio.StreamWriter` (`close()+wait_closed()`) and two-clause trigger weakens the Prediction Test |
| **Option B (`V2` + fixture guard, `require-explanation`)** | All bare `try`/`finally` in non-fixture test functions (excl. `assert`-in-`finally`) with `EnforcementMode::RequireExplanation` | `30.9%` / `41.5%` | **`2.7%`** | **`14 / 14`** (`87.5%` Gen precision) | Simplest Prediction Test; catches `100%` of General/Web TPs (`monkeypatch`, Blinker `.connected_to()`, `with app.test_request_context()`) and `97.3%` have a working `with`/`monkeypatch`/`ExitStack` fix; exceeds the pre-registered `≥ 25%` Strict FP drop threshold due to single-statement restores (`gc.enable()`, `event.set()`) |
| **Option C (Post-hoc narrowed holdout)** | Nested bare `try`/`finally` + multi-target `finally:` (excluding same-receiver 2-step shutdowns) + single `.close()` / `await .aclose()` — **requires fresh disjoint holdout before `04_design.md`** | *Post-hoc eval only:* `0.0%` (`0/33`, drops `2` `asyncio.Server` + `1` `limiter` TPs) | *Post-hoc:* `0.0%` | `3 / 14` | Directly removes the `StreamWriter`/`Popen` root cause without overfitting `aiohttp`; however, post-hoc tuning cannot score itself ([validating_a_rule.md](../validating_a_rule.md) §2), requires a fresh holdout evaluation, and adds receiver-identity heuristics that complicate the Prediction Test |

*(Option `V3` alone is strictly dominated: `10.9%` Strict FP under Rubric 1 and `50.0%` under Rubric 2, with lower recall than `V4`.)*

#### Pre-Registered G7 Post-Ship Kill Criteria (`validating_a_rule.md` §5)

If any rule option above is selected and shipped, audit dogfooded repositories and agent transcripts after `≥ 2` weeks or `≥ 30` live hits, and demote to opt-in or remove the rule (recording the outcome in [not_pursued_rules.md](../not_pursued_rules.md)) if **any** criterion triggers:

1. **Effective FP ceiling breached:** Observed effective FP rate (suppressed, worked around via mechanical wrappers, or failed remedy) exceeds **`10%`** for a default-on `ban` rule or **`25%`** for a `require-explanation` rule.
2. **Low remedy compliance:** Fewer than **`50%`** of hits are resolved with the idiomatic pit-of-success replacement (`with` / `closing` / `aclosing` / `monkeypatch` / `ExitStack` / composable `yield` fixture).
3. **Ecosystem idiom clash:** A standard-library or flagship-framework single-resource teardown protocol (analogous to `asyncio.StreamWriter`) accounts for `> 15%` of live hits without a clean stdlib context manager.

## 6. Decision and Triggers to Revisit

- **Decision (Drop for now — Baseline):** Keep `#16`'s bare `try`/`finally` exemption in [`logic-in-tests`](../../../src/code_lint/rules/logic_in_tests.rs) (which continues to catch `if`/`for`/`while`/`try-except` inside `finally:`), rely on Ruff `B012`/`SIM107`/`PLE0116`/`RUF072`/`SIM115`/`PT021` for the covered sub-cases, and do not ship a dedicated inline test-teardown rule now. Under strict single-antipattern evaluation (Rubric 2), every pre-registered variant (`V1`–`V4`) exceeds the `25%` drop threshold (`38.4%`–`50.0%` Strict FP) due to single-resource `asyncio.StreamWriter` two-step closes (`22/46` of `V3`) and single-statement non-CM restores, while bare `try`/`finally` occurs in only `~1.2%` of tests (`136/11,195`). Recorded in [not_pursued_rules.md](../not_pursued_rules.md) and tracked in [ROADMAP.md](../../../ROADMAP.md).
- **Triggers to revisit:**
  1. **Multi-resource leak / `.close()` narrow rule (Option C holdout):** If multi-resource `finally:` leaks or manual `.close()` wrappers become a recurring issue in dogfooded Python suites, pre-register and evaluate Option C (nested bare `try`/`finally` + multi-target `finally:` excluding same-receiver two-step shutdowns + zero-arg `.close()` / `await .aclose()`) on a fresh disjoint holdout corpus before authoring `04_design.md`.
  2. **Broad `require-explanation` coaching rule (Option B):** If agent transcripts show coding agents routinely writing manual `monkeypatch` or bypassed `with` blocks inside bare `try`/`finally` (`14/16` in general web suites, `2.7%` Hard FP once `@pytest.fixture` / local-`yield` functions are excluded), re-evaluate fixture-guarded `V2` under `EnforcementMode::RequireExplanation` with the G7 kill criteria in `## 5.4`.

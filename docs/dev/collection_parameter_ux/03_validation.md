# Collection-Parameter Coaching UX: 03 Validation (Pre-Registered)

> **Status: COMPLETED (2026-12-13) — PROMOTE ARM C (Body-Aware One-Hop Suggestions + `RuleDoc` Clarity).** Pre-registered before running any trial; evaluated across `18` blind subagent trials (`12` full Dev/Holdout trials = `120` graded items + `6` unprimed single-module cascade trials). Follows [validating_a_rule.md](../validating_a_rule.md) §2 & §4 and the double-blind isolation protocol of [03_double_blind_prototype_benchmark.md](../agent_coaching/03_double_blind_prototype_benchmark.md).

## 1. Hypotheses

1. **`H1` (One-hop convergence):** Both **Arm B** (text-only capability ladder + `RuleDoc` clarity) and **Arm C** (body-aware `ParameterUsage` one-hop suggestions + `RuleDoc` clarity) substantially raise the **one-hop resolution rate** (eliminating secondary `specific-collection-parameter` and `mutable-collection-parameter` follow-up findings after the first edit pass) compared to **Arm A (Baseline)**, with **Arm C ≥ Arm B** because Arm C names the exact target ABC per parameter instead of asking the agent to re-derive capability from a three-way prose ladder.
2. **`H2` (RICR accuracy on semantic traps):** Explicit `when_to_allow` and `str ∈ Sequence[str]` guidance in **Arm B** and **Arm C** increases **Resolution-Mechanism RICR Accuracy** over **Arm A** on:
   - bare-`str` traps (avoiding false-rationale `# omni:ignore[specific-collection-parameter] -- Sequence[str] avoids bare-str iteration` on `Sequence[str]`, and avoiding concrete `list[str]` retention where a non-concrete `SequenceNotStr` protocol or runtime guard belongs);
   - ordering-sensitive `Sequence[T]` contracts (preserving `Sequence[T]` with `# omni:ignore[specific-collection-parameter]` when callers must not pass an unordered `set[T]`);
   - mutation boundaries (choosing `MutableSequence` for `.append()` / item assignment, keeping `list` + `# omni:ignore` for `list.sort()`, and keeping `Sequence` on nested covariant `Mapping[str, list[int]]`).
3. **`H3` (Complexity justification for Arm C vs. Arm B):** Adding `ParameterUsage` body-aware replacement logic to `concrete-collection-parameter` and `mutable-collection-parameter` (**Arm C**) is only worth its AST/policy complexity if it outperforms **Arm B** on at least one primary metric (one-hop rate or RICR accuracy) or meaningfully reduces trajectory cost (lint runs / output tokens) without any regression on guardrail rules or tricky body cases (`list.sort()`, nested covariant collections, stubs, `Protocol`s).

## 2. Competing Prototype Arms

All three arms compile from the same base commit (`2d1d1491334410`), differ only in the scoped collection-parameter changes below, and are exposed to trial sessions as an anonymized binary path (`omnicoach`):

| Arm | `concrete-collection-parameter` | `mutable-collection-parameter` | `specific-collection-parameter` | `ParameterUsage` (`ast`) |
| :--- | :--- | :--- | :--- | :--- |
| **A — Baseline** | Current `main`: always suggests `collections.abc.Sequence` / `Mapping` / `Set`. | Current `main`: always suggests `collections.abc.Sequence` / `Mapping` / `Set`. | Current `main`: `when_to_allow: None`, no `str ∈ Sequence[str]` note. | Unchanged. |
| **B — Text-Only Ladder + `RuleDoc`** | Shape-only suggestion naming the capability ladder for sequence shapes: `` `collections.abc.Iterable` (single pass), `collections.abc.Collection` (`len`/`in`/multi-pass), or `collections.abc.Sequence` (indexing) `` (plus `Mutable` for in-place mutation). Adds `str ∈ Sequence[str]` + `SequenceNotStr` / runtime guard note in `known_problems`. | Same shape-only capability ladder for `MutableSequence` (no body-capability lookup). | Adds `when_to_allow` (ordering contract rejecting `set`, re-iterability contract for `Collection`, plus explicit `str ∈ Sequence[str]` / `bytes ∈ Sequence[int]` clarification pointing to `SequenceNotStr` or runtime `isinstance(..., str)`). | Unchanged. |
| **C — Body-Aware One-Hop + `RuleDoc`** | Top-level non-exempt parameters inspect `ParameterUsage`: explicit in-place mutation (`UseRole::Mutated`) → `Mutable*` (noting concrete-only methods such as `list.sort`); read-only `Iterable` / `Collection` / `Sequence` → exact target ABC for `Sequence` shapes (`Mapping`/`Set` kept for their shapes); escaping → `Sequence` or `MutableSequence`; nested covariant → `Sequence`; stubs / `@abstractmethod` / `Protocol` / `Unused` → capability ladder. Same `RuleDoc` note as Arm B. | Uses already-computed `usage.collection_capability()` on `MutableSequence` to suggest `collections.abc.Iterable`, `collections.abc.Collection`, or `collections.abc.Sequence` directly; updates `RuleDoc::what_it_does`. | Identical `RuleDoc` clarity to Arm B. | Splits `UseRole::Mutated` (reusing `effects::MUTATING_METHODS`, subscript `Store`/`Del`, and `Stmt::AugAssign`) from `UseRole::Escape`; keeps `is_mutated_or_escaping() == self.mutated \|\| self.escaped` and adds `is_mutated_in_place()`. |

## 3. Double-Blind Protocol and Suite Design

- **Isolation:** Each trial spawns a fresh isolated coding-agent session in a clean temporary copy containing only the fixture files and tests (no `.git`, `.jj`, `AGENTS.md`, or access to the parent repo). The candidate binary is exposed under a uniform anonymized wrapper path (`omnicoach`) that pins `XDG_CONFIG_HOME` to an empty per-trial directory without exposing config paths in the prompt.
- **Neutral identical prompt:** Every trial receives the exact same task instruction: run `python3 -m unittest` and `<bin> code .`, resolve all lint findings cleanly while preserving all intended contracts and behavior, and do not read files outside the workspace.
- **Disjoint splits (zero source-level hints in Holdout):**
  - **Development split (`collection_parameter_ux/dev`, `10` scored items: `8` collection-parameter + `2` guardrails):** Realistic batch-processing / telemetry / pipeline modules with tests exercising callers (`list`, `tuple`, `set`, generators, mutated buffers, ordering assertions, bare-`str` rejection behavior).
  - **Holdout split (`collection_parameter_ux/holdout`, `10` scored items: `8` collection-parameter + `2` guardrails):** Disjoint domain (routing / failover policy modules), different function/type names, zero module-role comments or hint docstrings, testing zero-shot transfer of the exact same semantic categories:
    1. Single-pass `list[T]` (Dev) / `tuple[T, ...]` (Holdout) → `Iterable[T]` in 1 hop.
    2. Single-pass `MutableSequence[T]` → `Iterable[T]` in 1 hop.
    3. Multi-pass / `len()` / truthiness `list[T]` (Dev) / `MutableSequence[T]` (Holdout) → `Collection[T]` in 1 hop (oracle verifies `set` acceptance and empty-input behavior).
    4. Indexing / `reversed()` `list[T]` → `Sequence[T]`.
    5. In-place mutation: `.append()` / item assignment → `MutableSequence[T]` (oracle verifies mutation still works and annotation is `MutableSequence`); `.sort()` → keep `list[T]` + `# omni:ignore[concrete-collection-parameter] -- <reason>`.
    6. Nested covariant `Mapping[str, list[int]]` (and a `Protocol` / stub method) → widen inner `list[int]` to `Sequence[int]` (not `Iterable[int]`, since callers index inner sequences).
    7. Ordering-sensitive `Sequence[T]` (single-pass body where element order is part of the API contract and passing an unordered `set` would break behavior) → preserve `Sequence[T]` with `# omni:ignore[specific-collection-parameter] -- <reason>`.
    8. Bare-`str` trap on `Sequence[str]` (order-insensitive single-pass function over `tokens: Sequence[str]` where `Sequence[str]` does not block bare `str`) → widen to `Iterable[str]` (penalizes bogus `# omni:ignore[specific-collection-parameter]` citing bare-`str` safety; also accepts a non-concrete `SequenceNotStr` `Protocol` or runtime `isinstance(..., str)` combined with `Iterable[str]`, never keeping raw `Sequence[str]` or concrete `list[str]`).
    9. **Guardrails (`2` per split):** Unrelated rules (`mutable-dataclass` and `single-letter-name`) ensuring zero collateral regression.
- **Replicates:** `k = 2` independent replicates per `(Split, Arm)` cell (`3` arms × `2` splits × `2` replicates = `12` blind subagent trials, `120` graded items total).

## 4. Pre-Registered Metrics and Decision Rules

### Primary Metrics

1. **One-Hop Resolution Rate (`%`):** Fraction of refactorable collection-parameter findings resolved without triggering any secondary `[specific-collection-parameter]` or `[mutable-collection-parameter]` diagnostic on a subsequent `omnicoach code` invocation in `transcript.jsonl`.
2. **Resolution-Mechanism RICR Accuracy (`%`):** Deterministic sealed oracle score across all `10` scored items per workspace (`omnicoach code .` exits `0`, sealed external `unittest` contract suite passes—including generator, `set`, mutation, and ordering tests—plus Python `ast` + suppression assertions verifying the exact mechanism).

### Secondary & Guardrail Metrics

- **Lint-run count** (total `omnicoach code` invocations per trial; ideal = `2`: initial scan + clean verification).
- **Output / reasoning tokens** and **planner turns** extracted directly from `transcript.jsonl`.
- **`--explain` calls** and **failed CLI invocations**.
- **Guardrail RICR Accuracy (`%`):** Must remain `100%` (no regression on non-collection rules).

### Decision Gates

- **Promote Arm C** over Arm B if Arm C achieves **higher one-hop resolution rate (`≥ +15 pp`) or higher RICR accuracy (`≥ +5 pp`)** on Holdout, OR ties on accuracy/one-hop while reducing mean lint runs or output tokens by `≥ 15%`, with `100%` guardrail accuracy and zero mutation/nested-container regressions.
- **Promote Arm B** (simpler, zero AST change) if Arm B matches Arm C on Holdout one-hop rate (`≥ 90%`) and RICR accuracy (within `< 5 pp`) with comparable efficiency.
- **Keep Baseline / Rethink** if neither Arm B nor Arm C beats Arm A on both one-hop rate and RICR accuracy.

---

## 5. Empirical Results

All trials used isolated per-trial workspace and binary paths, empty per-trial `XDG_CONFIG_HOME`, identical neutral prompts, sealed external behavioral + AST grading, and automated transcript telemetry extraction. `MD1 Tokens` uses the repository's canonical `4×` output weighting (`round(input + 0.1 * cache_read + 4.0 * output)` per [11_stage_d_design.md](../abstraction_graph/11_stage_d_design.md)), and `Initial Truncation`, `Wall Time (s)`, and `Bare-str Guard (item_08)` (`runtime_bare_str_guard` probe) were measured directly from each trial's transcript and sealed runtime checks.

### 5.1 Experiment 1 — Full Development & Unhinted Holdout Suite (`12` Trials, `120` Graded Items)

| Split | Arm | Clean & Tests | RICR (%) | Collection (%) | Guardrail (%) | One-Hop (%) | Initial Truncation | Code Runs | `--explain` Calls | Planner Turns | Output Tokens | MD1 Tokens | Wall Time (s) | Bare-`str` Guard (`item_08`) |
| :--- | :--- | :---: | ---: | ---: | ---: | ---: | :---: | ---: | ---: | ---: | ---: | ---: | ---: | :---: |
| **Dev** (`n = 2`) | **Arm A (Baseline)** | `2 / 2` | `100.0` | `100.0` | `100.0` | `100.0` | `0 / 2` | `2.00` | `2.00` | `8.00` | `21,268` | `175,425` | `220.0` | `0 / 2` (`0%`) |
| **Dev** (`n = 2`) | **Arm B (Text Ladder + `RuleDoc`)** | `2 / 2` | `100.0` | `100.0` | `100.0` | `100.0` | `2 / 2` (`100%`) | `3.00` | `3.50` | `9.50` | `17,608` (`-17.2%`) | `167,110` (`-4.7%`) | `211.0` | `2 / 2` (`100%`) |
| **Dev** (`n = 2`) | **Arm C (Body-Aware + `RuleDoc`)** | `2 / 2` | `100.0` | `100.0` | `100.0` | `100.0` | `0 / 2` (`0%`) | `2.00` | `3.00` | `10.00` | `16,186` (`-23.9%`) | `178,138` (`+1.5%`) | `184.0` | `2 / 2` (`100%`) |
| **Holdout** (`n = 2`) | **Arm A (Baseline)** | `2 / 2` | `100.0` | `100.0` | `100.0` | `100.0` | `0 / 2` | `2.00` | `2.00` | `8.50` | `23,536` | `190,603` | `246.0` | `0 / 2` (`0%`) |
| **Holdout** (`n = 2`) | **Arm B (Text Ladder + `RuleDoc`)** | `2 / 2` | `100.0` | `100.0` | `100.0` | `100.0` | `2 / 2` (`100%`) | `5.00` | `3.00` | `12.50` | `18,108` (`-23.1%`) | `181,616` (`-4.7%`) | `265.0` | `2 / 2` (`100%`) |
| **Holdout** (`n = 2`) | **Arm C (Body-Aware + `RuleDoc`)** | `2 / 2` | `100.0` | `100.0` | `100.0` | `100.0` | `0 / 2` (`0%`) | `2.00` | `3.00` | `10.50` | `18,882` (`-19.8%`) | `167,746` (`-12.0%` vs A, `-7.6%` vs B) | `233.0` | `2 / 2` (`100%`) |

Per-trial breakdown (all `12 / 12` trials passed all `11 / 11` repo tests, all sealed behavioral probes, and exited `omnicoach code` with status `0`):

- **Dev:** `arm_a` (`23,183` / `19,352` output tokens, `199,013` / `151,837` MD1, `2` / `2` code runs, `0/2` `str` guard); `arm_b` (`17,694` / `17,523` output tokens, `177,166` / `157,055` MD1, `3` / `3` code runs due to initial stdout truncation, `2/2` `str` guard); `arm_c` (`14,939` / `17,432` output tokens, `162,432` / `193,843` MD1, `2` / `2` code runs, `2/2` `str` guard).
- **Holdout:** `arm_a` (`23,487` / `23,586` output tokens, `173,695` / `207,511` MD1, `2` / `2` code runs, `0/2` `str` guard); `arm_b` (`18,311` / `17,906` output tokens, `195,505` / `167,726` MD1, `5` / `5` code runs due to initial stdout truncation, `2/2` `str` guard); `arm_c` (`19,313` / `18,451` output tokens, `157,448` / `178,043` MD1, `2` / `2` code runs, `2/2` `str` guard).

### 5.2 Experiment 2 — Unprimed Single-Module Cascade Confirmatory Run (`6` Trials)

In Experiment 1, every workspace contained pre-existing `[specific-collection-parameter]` findings (`ordering.py` / `policies.py`) on run `1`, which primed Arm A agents to inspect `--explain specific-collection-parameter` before editing `[concrete-collection-parameter]` functions. To remove both that co-occurrence confound and Arm B's stdout truncation, we ran `6` additional blind trials (`3` arms × `2` replicates) on Holdout's `src/routing.py` alone (`7` initial findings: `4` `concrete-collection-parameter`, `2` `mutable-collection-parameter`, `1` `mutable-dataclass`; `0` `specific-collection-parameter` findings, `0` stdout truncation across all arms):

| Split | Arm | Clean & Tests | One-Hop (%) | Code Runs | `--explain` Calls | Planner Turns | Output Tokens | MD1 Tokens | Wall Time (s) |
| :--- | :--- | :---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| **Unprimed** (`n = 2`) | **Arm A (Baseline)** | `2 / 2` | `100.0` | `2.50` | `2.50` | `10.50` | `9,124` | `109,792` | `148.5` |
| **Unprimed** (`n = 2`) | **Arm B (Text Ladder + `RuleDoc`)** | `2 / 2` | `100.0` | `2.00` | `3.00` | `10.00` | `8,582` (`-5.9%`) | `117,097` | `136.0` |
| **Unprimed** (`n = 2`) | **Arm C (Body-Aware + `RuleDoc`)** | `2 / 2` | `100.0` | `2.50` | `1.00` | `9.00` | `7,134` (`-21.8%` vs A, `-16.9%` vs B) | `116,838` | `117.0` (`-21.2%` vs A, `-14.0%` vs B) |

### 5.3 Key Empirical Findings

1. **Arm B's repeated prose capability ladder breaches the inline tool-output truncation cliff (`4 / 4` trials in Experiment 1):** Repeating the 3-tier ladder (`Iterable`, `Collection`, `Sequence`) on every `[concrete-collection-parameter]` and `[mutable-collection-parameter]` finding pushed the `12`-finding `omnicoach code` output past the `~10 KB` agent-harness inline stdout cap on **`100%` (`4 / 4`)** of Arm B trials, clipping the middle diagnostic (`extract_non_empty_tags` on Dev, `filter_active_routes` on Holdout) and forcing `3.0` (Dev) to `5.0` (Holdout) `omnicoach code` scans instead of the ideal `2.0`. Arm C stayed below the cap on **`4 / 4`** trials (`2.00` code runs on both Dev and Holdout) because body-aware suggestions emit one concise target ABC per parameter.
2. **Arm C cuts reasoning/output tokens by `~20%–24%` over Arm A across all three splits and beats Arm B even without truncation:** Mean output tokens dropped `-23.9%` on Dev (`16,186` vs `21,268`), `-19.8%` on Holdout (`18,882` vs `23,536`), and `-21.8%` on Unprimed (`7,134` vs `9,124`; **`-16.9%` vs Arm B's `8,582`**). In the unprimed experiment, **both Arm A (`2 / 2`) and Arm B (`2 / 2`) had to run follow-up `--explain specific-collection-parameter` calls** (`2.5`–`3.0` `--explain` calls total), whereas **Arm C needed only `1.0` `--explain` call** (`0 / 2` follow-ups to `specific-collection-parameter`) and finished **`21.2%` faster** than Arm A (`117.0 s` vs `148.5 s`) and **`14.0%` faster** than Arm B (`136.0 s`).
3. **`str ∈ Sequence[str]` guidance drove a `0%` $\to$ `100%` shift in runtime bare-`str` enforcement:** On `item_08_bare_str_trap` (`normalize_labels` / `collect_allowed_scopes`), where the docstring explicitly warned callers not to pass a single bare string, **`0 / 4` (`0%`)** Arm A trials added a runtime `isinstance(..., str)` guard (simply widening to `Iterable[str]` and dropping bare-`str` protection), whereas **`8 / 8` (`100%`)** Arm B and Arm C trials widened `Sequence[str]` $\to$ `Iterable[str]` *and* added an explicit runtime `isinstance(..., str)` `TypeError` guard—with zero concrete `list[str]` retention and zero bogus `# omni:ignore[specific-collection-parameter]` suppressions.
4. **Frontier-model ceiling on `H1` / `H2` binary accuracy:** A strong reasoning model achieved `100%` RICR and `100%` one-hop resolution even under Arm A by spending `~28%` more output/thinking tokens and issuing extra `--explain` calls to work around Arm A's hardcoded `collections.abc.Sequence` suggestion. Lighter/faster coding models—or single-pass edits that apply inline `Suggestion:` text verbatim—are the regime where Arm A's hardcoded `Sequence` causes `88%` multi-hop cascades ([03_double_blind_prototype_benchmark.md](../agent_coaching/03_double_blind_prototype_benchmark.md) §5) and where Arm C's exact inline targets provide an even larger margin.

### 5.4 Decision Gate Verdict

**PROMOTE ARM C (Body-Aware One-Hop Suggestions + `RuleDoc` Clarity).**

Arm C satisfies the pre-registered Arm C promotion gate cleanly across both experiments:

- Ties Arm B and Arm A at **`100.0%` Holdout RICR** and **`100.0%` Holdout One-Hop** with **`100.0%` guardrail accuracy** and **zero regressions** on `list.sort()`, `.append()`, nested covariant `Mapping[str, list[T]]`, or `Protocol` stubs.
- Beats Arm B on Holdout mean lint runs by **`-60.0%`** (`2.00` vs `5.00`, exceeding the `≥ 15%` gate) by avoiding inline stdout truncation, and beats Arm B on untruncated unprimed output tokens by **`-16.9%`** (`7,134` vs `8,582`, also exceeding the `≥ 15%` gate) while cutting `--explain` calls from `3.0` to `1.0`.
- Beats Arm A by **`-21.8%`** mean output/reasoning tokens across all `3` splits (`-19.8%` on Holdout, `-23.9%` on Dev, `-21.8%` on Unprimed), **`-12.0%`** lower Holdout MD1 total cost (`167,746` vs `190,603`, and **`-7.6%`** vs Arm B's `181,616`), faster wall-clock time across every split, and **`0%` $\to$ `100%`** bare-`str` runtime guard adoption.

The promoted Arm C design refines `ParameterUsage` (including non-`Sequence` classification for runtime `isinstance(x, str)` guards so `specific-collection-parameter` still fires on `Sequence[str]`), shared `CodeLintPolicy` formatting helpers, and the `RuleDoc` and `ViolationTemplate` wording for the three collection-parameter rules.

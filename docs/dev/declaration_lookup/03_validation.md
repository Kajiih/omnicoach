# Declaration Lookups via Text Search: 03 Validation

> **Status: DECIDED — DROPPED (failed G3, G4, and G5).** Pre-registered on 2026-12-11 (`5ad396af`); offline measurements collected on 2026-12-11. G6 was not run.

This document validates the declaration lookup candidates with the gates in [validating_a_rule.md](../validating_a_rule.md) (G1–G7 below are those gates, not the goals in [01_understand.md](01_understand.md)). The tool option and the rule are separate candidates: `graph find --body` is validated first, and the rule is considered only if the option proceeds. The design they would follow is [04_design.md](04_design.md).

## 1. Candidates and Baselines

| ID | Candidate | Calls for one body read |
| :--- | :--- | ---: |
| **B0** | Status quo: `rg`/`grep -n -A N`, plus the follow-up reads agents actually made | 1 + follow-ups |
| **B1** | Existing tools: `graph find <name> <file>`, then the file-reading tool on the reported span | 2 |
| **F1** | `graph find --body`, printing the span `graph` reports today (declaration line to end of body) | 1 |
| **F2** | F1 widened to leading decorators, attributes, and doc comments | 1 |
| **R** | F plus the `declaration-body-text-search` rule denying `-A N` body reads ([04_design.md](04_design.md) D1, D3, D4) | denied call + 1 |

## 2. Data

- **Calibration (never scores):** the commands from 2026-11-10 to 2026-12-10 that shaped [01_understand.md](01_understand.md) and [04_design.md](04_design.md), including the 19 replayed searches.
- **Development:** the 74,000 recorded agent commands before 2026-11-10, filtered by the recognizer of [04_design.md](04_design.md) D3–D4 to body reads whose declaration still exists in the current code. Drifted instances are excluded and counted.
- **Declaration sample:** 200 declarations drawn uniformly (`seed = 20261211`) from keyword lines (`fn`, `struct`, `enum`, `trait`, `def`, `class`) across four local corpora, 50 per corpus: this repository's `src/` and `tests/`, `target/bench-corpora/ripgrep/crates`, `target/bench-corpora/cpython/Lib`, and `target/bench-corpora/tach/python` (100 Rust, 100 Python, mixing stdlib and modern typed/decorated code). It measures coverage of kinds that transcripts underrepresent: trait impl members, test functions, and nested or conditional definitions.
- **Ground truth:** the full declaration from a parser independent of `omnicoach`: Python `ast` (first decorator through `end_lineno`) and `tree-sitter-rust` (first outer attribute or `///` doc comment through the closing brace or `;`).
- **Holdout (G6 only):** tasks written after this plan, in repositories not used above.

## 3. Pre-Registered Hypotheses and Thresholds

### G3 Remedy: offline screen of F against B0 and B1

| Metric | Definition |
| :--- | :--- |
| **M1** Complete in one call | The output contains every ground-truth line of the declaration. |
| **M2** Calls to the full declaration | Development set B0: the search plus follow-up reads of the same file within the next three calls, capped at 4 when the full declaration is never printed. Declaration sample B0: simulated `rg -A 30` from the declaration line (`1` when all ground-truth lines are covered, `2` otherwise). B1: 2, plus 1 when the span misses ground-truth lines or the declaration is not indexed. F: 1, plus 1 when incomplete or not indexed. |
| **M3** Noise lines | Printed lines outside the declaration. |
| **M4** Latency | Wall time of one call on the file operands, warm cache. |
| **M5** Not indexed | Share of instances where F returns no declaration with the exact name. |

The best F variant proceeds to G6 only when all of these hold on both the Development set and the declaration sample:

- **H1:** M1 ≥ 80%.
- **H2:** mean M2 ≤ 0.75 × B0's mean, and below B1's mean.
- **H3:** median M3 ≤ B0's median.
- **H4:** p90 M4 ≤ 1 s.

F2 is preferred over F1 only if it raises M1 by at least 10 points; otherwise the simpler F1 is kept. These metrics are proxies that only screen F; whether F ships is decided by G6. If H1 or H2 fails, F and R are dropped and recorded in [not_pursued_rules.md](../not_pursued_rules.md).

### G4 Detection: precision of R

Replay R's recognizer over the Development commands and label every hit. A hit is an effective false positive when the search is not a single-declaration body read, or when F's output for the suggested command lacks the declaration (not indexed, a different declaration, or incomplete). R proceeds only when the Wilson 95% upper bound on the effective false-positive rate is below 10%, which needs about 35 hits even with no false positive; fewer hits are insufficient evidence and R is not built.

### G5 Mechanism: value of a denial

```text
value per hit = P(remedy followed) × saving − hit cost − P(remedy fails) × recovery cost
```

- **hit cost:** the median `MD1` of the agent turn after each Development hit, from transcript token counts, standing for one extra turn at that context size.
- **saving:** M3 noise tokens kept in context for the rest of the conversation (noise tokens × (1 + 0.1 × remaining turns), following `MD1`'s cache weight), plus the follow-up turns avoided according to M2, each at the median turn `MD1`.
- **P(remedy fails):** M5 plus the incomplete share from G3; **recovery cost:** one file-read turn.

R enters G6 only when the median hit has positive value with `P(remedy followed) = 1`. Otherwise R is dropped and F competes alone.

### G6 Live benchmark (required: new tool option, blocking rule)

- **Arms:** A, the baseline (current `main` and current agent instructions, which list `graph find`); B, F plus one instruction line documenting `--body`; C, B plus R as `Deny`, only if G5 allows it.
- **Tasks:** 6 Development and 4 Holdout tasks, half Python and half Rust, each requiring the agent to read and then edit or explain specific declarations. Archetypes: a body longer than typical `-A` windows, a short helper in a dense file, a decorator or attribute that changes the answer, one name declared in two places, and a declaration kind F does not index.
- **Protocol:** [agent_coaching/03_double_blind_prototype_benchmark.md](../agent_coaching/03_double_blind_prototype_benchmark.md) §2.1, with 2 replicates per task and arm.
- **Metrics:** primary `MD1` ([abstraction_graph/11_stage_d_design.md](../abstraction_graph/11_stage_d_design.md) §1.3) as a paired geometric-mean ratio with a 95% bootstrap interval over tasks; guardrail task success graded by a sealed oracle; secondary tool calls, wall time, `--body` adoption in B, and denials and recoveries in C.
- **Decisions:**
  - Ship F when B/A `MD1` is at most 0.90 with an upper bound below 1.00, B passes at least as many oracle checks as A, and no task fails in both B replicates while passing in A.
  - Ship R when C/B `MD1` has an upper bound below 1.00, agents in B use `--body` on fewer than 50% of body-read steps, and the same success guardrail holds. Otherwise the rule is unnecessary or harmful.

### G7 Post-ship kill criteria

- **R:** demote or remove when the effective false-positive rate exceeds 10%, or fewer than 70% of hits are followed by `--body`, over the first two weeks of transcripts.
- **F:** remove `--body` when agents call it fewer than 5 times in the two weeks after it is documented.

## 4. Execution Order

1. Extend the calibration study's transcript scripts to extract the Development set and its drift check.
2. Build the declaration sample and the ground-truth parsers, and simulate F1 and F2 from `graph find` spans and the source, without product code.
3. Compute G3, G4, and G5, record them below, and decide whether to proceed.
4. If F proceeds, prototype F (and R if allowed) in a separate workspace, build the G6 fixture and oracle, and run G6.
5. Record the decision, then update [04_design.md](04_design.md) or drop the candidates.

## 5. Results

**Decision: drop both `graph find --body` (F1 and F2) and `declaration-body-text-search` (R) without running G6.** Every offline gate failed under the pre-registered thresholds: F1 and F2 both fail G3 (`H1` and `H2`) on the 200-declaration sample because `graph` leaves 28% of declarations unindexed (60% in `ripgrep`), F1 additionally fails G3 on the Development transcripts because 83% of searched declarations carry leading trivia, R fails G4 on both sample size and precision, and R fails G5 decisively because a denied turn costs `~36k` cost-weighted tokens (`MD1`) while avoiding only `~230 MD1` of noise and `< 0.3` follow-up reads per hit.

- **Method and inputs:** Offline replay script (`validate_declaration_lookup.py`, `omnicoach 0.7.1` release binary, Python 3.13 `ast`, `tree-sitter-rust`) over `133,190` recorded agent commands split into Development (`74,141` commands, `2026-05-03` to `2026-11-09`) and Calibration reference (`59,049` commands, `2026-11-10` to `2026-12-10`, never used for scoring), plus `200` declarations drawn uniformly (`seed = 20261211`, `50` per corpus) from `omnicoach` (`src/`, `tests/`), `ripgrep/crates`, `cpython/Lib`, and `tach/python`.

### 5.1 G3 Remedy (`F1` and `F2` vs. `B0` and `B1`) — Fail

#### 200-declaration four-corpus sample (`n = 200`, `37.5%` with leading trivia, median body `7` lines, `90% ≤ 31` lines)

| Metric | B0 (`rg -A 30`) | B1 (`find` + read) | F1 (current spans) | F2 (+ leading trivia) | Threshold & verdict |
| :--- | ---: | ---: | ---: | ---: | :--- |
| **M1** Complete full decl (1 call) | 56.0% (`90.0%` body) | — | **44.5%** (`72.0%` body) | **72.0%** | `≥ 80%` → **Fail (F1, F2)** |
| **M5** Not indexed | 0.0% | 28.0% | 28.0% (`56 / 200`) | 28.0% (`56 / 200`) | — |
| **M2** Mean calls to full decl | 1.440 | 2.555 | **1.555** (`1.08×` B0) | **1.280** (`0.89×` B0) | `≤ 0.75×` B0 (`≤ 1.08`) & `<` B1 → **Fail (F1, F2)** |
| **M3** Median noise lines (mean) | 22.0 (18.3) | — | **0.0** (4.0) | **0.0** (4.0) | `≤` B0 → **Pass** |
| **M4** p90 warm latency (median) | 6.9 ms (6.1 ms) | — | **164.4 ms** (25.8 ms) | **164.4 ms** | `≤ 1 s` → **Pass** |

Per-corpus and per-kind breakdown explains why `28.0%` (`56 / 200`) were unindexed (and `24.8%` even after excluding test items, `n = 153`, capping F2 at `75.2%`):

| Corpus / slice (`n`) | Leading trivia | Indexed (`F2 M1`) | `F1 M1` | `B0` full (`body`) | `graph` p90 |
| :--- | ---: | ---: | ---: | ---: | ---: |
| `omnicoach` Rust (`50`) | 66.0% | 78.0% | 26.0% | 28.0% (86.0%) | 178.4 ms |
| `ripgrep` Rust (`50`) | 56.0% | **40.0%** | 8.0% | 42.0% (96.0%) | 75.7 ms |
| `cpython` Python (`50`) | 6.0% | 74.0% | 70.0% | 86.0% (90.0%) | 51.1 ms |
| `tach` Python (`50`) | 22.0% | 96.0% | 74.0% | 68.0% (88.0%) | 12.9 ms |

The `56` unindexed declarations concentrate in four kinds that `graph` currently skips: `impl Trait for Type` methods (`0 / 20` indexed), Rust `#[cfg(test)]` / inline `mod` / `#[test]` items (`0 / 19` indexed across `inline_mod`, `inline_mod:test`, `impl_inherent_method:test`, and Rust `top_level:test`), nested `def`/`class`/`struct` (`0 / 15`), `trait` method declarations (`0 / 1`), and Python `def _` (`0 / 1`). By contrast, top-level items (`81 / 82`), inherent `impl` methods (`20 / 20`), and Python class methods (`34 / 34`) are indexed reliably. Indexing `impl Trait` + `trait` items would raise coverage to `82.5%` (`165 / 200`); also indexing inline `mod` and Rust tests would reach `92.0%` (`184 / 200`).

#### Development transcript set (`n = 18` evaluated of `56` hits across `33` conversations; `28` unresolved, `10` drifted)

| Metric | B0 (observed) | B1 (`find` + read) | F1 (current spans) | F2 (+ leading trivia) | Threshold & verdict |
| :--- | ---: | ---: | ---: | ---: | :--- |
| **M1** Complete full decl (1 call) | 16.7% (`83.3%` body) | — | **16.7%** (`94.4%` body) | **94.4%** (`17 / 18`) | `≥ 80%` → **Fail (F1), Pass (F2)** |
| **M5** Not indexed | 0.0% | 5.6% | 5.6% (`1 / 18`) | 5.6% (`1 / 18`) | — |
| **M2** Mean calls (pre-reg / actual) | 2.056 / `1.278` | 2.833 | **1.833** (`0.89×` B0) | **1.056** (`0.51×` B0) | `≤ 0.75×` B0 → **Fail (F1), Pass (F2)** |
| **M3** Median noise lines (mean) | 6.5 (9.2) | — | **0.0** (8.7) | **0.0** (8.7) | `≤` B0 → **Pass** |
| **M4** p90 warm latency (median) | 7.3 ms (6.3 ms) | — | **185.1 ms** (149.8 ms) | **185.1 ms** | `≤ 1 s` → **Pass** |

Leading trivia appeared on **15 of 18 (`83.3%`)** Development declarations (and `47.6%` on Calibration reference, `n = 21`), lifting `F2` over `F1` by **+77.7 points** on Development and **+27.5 points** on the 200-declaration sample (well above the +10-point rule). `F1` is decisively rejected; any future body-retrieval feature must widen spans to leading trivia.

### 5.2 G4 Detection Precision (`R` on Development) — Fail

Over 6 months (`74,141` commands), the D3–D4 recognizer matched only `56` commands (`0.076%`) across `33` conversations; `28` had unresolvable paths and `10` had drifted, leaving **`18` resolvable hits** (below the ~35 required even at 0 errors for a Wilson 95% upper bound `< 10%`):

- **With F1:** `15 / 18` (`83.3%`) effective false positives (missing leading trivia or unindexed), Wilson 95% upper bound **`94.2%`** → **Fail**.
- **With F2:** `1 / 18` (`5.6%`) effective false positive (`fn config_enabling` inside `#[cfg(test)]`, which bypasses the `test_` prefix exclusion), Wilson 95% upper bound **`25.8%`** → **Fail** (insufficient evidence).

### 5.3 G5 Per-Hit Cost Model (`Deny` rule `R`) — Fail

Across the `14` Development hits with transcript token telemetry (`21` on Calibration reference), one denied turn is far more expensive than the noise or re-reads it saves:

| Term (cost-weighted tokens, `MD1`) | Dev + F1 (`n = 14`) | Dev + F2 (`n = 14`) | Dev + F2 (actual follow-ups) | Cal ref + F2 (actual follow-ups, `n = 21`) |
| :--- | ---: | ---: | ---: | ---: |
| Median turn `hit cost` (IQR) | 35,654 (17.7k–60.4k) | 35,654 (17.7k–60.4k) | 35,654 | 41,622 (28.2k–54.6k) |
| Median remaining turns | 177.5 | 177.5 | 177.5 | 249.0 |
| Median noise saving (`noise × (1 + 0.1 × rem)`) | 233 | 233 | 233 | 510 |
| `P(remedy fails)` | 0.833 | 0.056 | 0.056 | 0.000 |
| **Median `value per hit`** | **−59,629** | **−7,336** | **−31,898** | **−26,292** |
| **Mean `value per hit`** | **−60,729** | **−7,531** | **−30,451** | **−35,549** |
| Share of hits with positive value | 0.0% | 42.9% | 14.3% | 19.0% |

Even under the pre-registered formula assuming `P(remedy followed) = 1.0` and crediting `F2` a full saved turn whenever `B0` omitted leading trivia the agent never re-read, median value per hit is **−7,336 `MD1`** (`Fail`). Sensitivity using actual observed follow-up reads (`4 / 18 = 22%` on Development, mean `0.28` reads; `5 / 21 = 24%` on Calibration, mean `0.24` reads) puts the true median loss of a `Deny` at **−31,898 `MD1`** (`−26,292 MD1` on Calibration): paying `1.0` guaranteed denied turn to avoid `~0.25` expected re-read turns and `< 1.5%` of a turn in output noise is structurally net-negative.

### 5.4 Triggers to Revisit

- **`graph find --body` (tool option only, without a rule):** revisit only after `graph` adds (1) leading trivia spans (`DocumentSymbol.range`: decorators, outer attributes, doc comments) and (2) indexing for `impl Trait for Type` methods, trait items, inline `mod` blocks, and Rust tests, then re-run G3 and G6 against B0/B1.
- **`declaration-body-text-search` (command rule):** not pursued as a blocking `Deny` rule. Revisit only if `omnicoach hook` adds a non-blocking advisory command channel (zero denied turns) and `graph find --body` passes G3 and G6 first.

### 5.5 Lessons Learned

- **Blocking `Deny` command rules cannot pay for output-size savings alone:** at `~35k–42k MD1` per denied turn versus `~230–510 MD1` saved on overrun lines, a `Deny` rule breaks even only when each hit prevents a hazard or saves `> 1` expected follow-up turn. Steering read-only lookups toward a better tool requires a non-blocking advisory channel or adoption through tool quality and instructions.
- **Transcript hits under-sample unindexed syntax kinds:** `graph` missed `5.6%` of Development transcript hits (`1 / 18`) versus `28.0%` of uniformly sampled declarations (`60%` in `ripgrep`), because `impl Trait for Type` methods, inline `mod`/test items, and nested definitions were scarce in the small transcript slice. Pairing transcript replay with a uniform corpus sample exposed the gap before any implementation or live trial.
- **Body-retrieval spans must include leading trivia:** `83.3%` of searched Development declarations (`37.5%` of the corpus sample) carried leading decorators, attributes, or doc comments (`DocumentSymbol.range` vs. `selectionRange`). Omitting them dropped 1-call completeness from `94.4%` to `16.7%` on Development.

# Declaration Lookups via Text Search: 03 Validation

> **Status: PLAN.** Pre-registered on 2026-12-11; no data has been collected under this plan yet.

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

Pending. Each result names the script, its inputs, and the date window it used.

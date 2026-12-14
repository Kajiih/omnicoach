# Validating a Rule

> [!NOTE]
> How to decide whether a rule candidate is worth building, before designing or implementing it. How rules are shaped: [rule_design_guide.md](rule_design_guide.md). How to implement one: [adding_a_rule.md](adding_a_rule.md). Building several at once: [rule_batch_playbook.md](rule_batch_playbook.md).

A rule is an intervention on how agents and developers write code or run commands. It ships only when evidence shows that it improves their outcomes at an acceptable cost. A convincing design is not evidence: a candidate passes the gates below in order and stops at the first gate it fails.

## 1. Gates

```mermaid
flowchart TD
    C["Candidate"] --> G1{"G1 Redundancy"}
    G1 --> G2{"G2 Problem"}
    G2 --> G3{"G3 Remedy"}
    G3 --> G4{"G4 Detection"}
    G4 --> G5{"G5 Mechanism"}
    G5 --> G6{"G6 Live benchmark, when required"}
    G6 --> B["Design and build"]
    B --> G7{"G7 Post-ship review"}
    G1 & G2 & G3 & G4 & G5 & G6 -->|fails| X["not_pursued_rules.md"]
    G7 -->|kill criterion met| D["Demote or remove"]
```

| Gate | Question | Evidence | Stop when |
| :--- | :--- | :--- | :--- |
| **G1 Redundancy** | Does an existing tool already catch it? | Ruff, Clippy, type checkers, or harness settings that cover it (procedure: [rule_batch_playbook.md](rule_batch_playbook.md) §0). | Covered: record the replacing configuration instead. |
| **G2 Problem** | Does the anti-pattern occur, and does it cause harm? | Frequency in agent transcripts (command rules) or code corpora (code rules), counted over a stated window and population, plus the concrete harm of one occurrence: a failure, retry, re-read, approval prompt, or review cost. | Rare, or harmless. |
| **G3 Remedy** | Does the suggested replacement beat the construct it replaces, without any rule? | The replacement measured on replayed real instances: correctness, output size, latency, and follow-up calls. | Not better, or unavailable wherever the rule runs. |
| **G4 Detection** | Can the rule recognize the anti-pattern precisely? | A prototype detector replayed over the corpus: hit count, precision on labeled hits, and whether each suggestion works when run. | Effective false-positive rate above the target. |
| **G5 Mechanism** | Which delivery changes behavior at the lowest cost? | The per-hit cost model (§3) compared across a tool or documentation change, a non-blocking warning, `Deny`, and `Deny` → `ForceAsk` ([ADR 017](decisions/017_command_hook_escalation.md)). | No mechanism has positive value per hit. |
| **G6 Live benchmark** | Does the full intervention improve agent outcomes? | Double-blind agent trials against a baseline arm (§4). Required only in the cases §4 lists. | No win on the primary metric, or a guardrail regression. |
| **G7 Post-ship review** | Does the shipped rule perform as validated? | Real-use telemetry (§5). | A pre-registered kill criterion is met. |

- **A new tool is its own feature.** When G3's remedy is a new tool, option, or output format, validate and ship it on its own merits first. It may succeed without any rule, adopted through `AGENTS.md` or skills; the rule is then a separate candidate.
- **Precision before reach.** Target an effective false-positive rate below 10% on labeled hits, the bar for analyzers in Google's code review ([Sadowski et al. 2018](https://doi.org/10.1145/3188720)). A finding is an effective false positive when its recipient does not act on it: the flagged code is fine, the suggestion fails, or the agent works around it. Label every hit, or a uniform random sample large enough that the interval on precision excludes the target.

## 2. Pre-Register Before Measuring

Write the hypotheses, the primary metric, the guardrail metrics, and the decision thresholds in the candidate's validation report before collecting the data that judges them.

- **Measure the outcome, not the candidate's own design choice.** The primary metric is what users care about: task success, cost-weighted tokens, wall time, or approval prompts. A proxy that the candidate optimizes by construction only screens candidates. For example, counting lines printed by a body-reading tool versus `rg -A N` measures the tool's own output policy, not whether agents finish tasks faster.
- **Always include the do-nothing baseline and the simplest alternative**, such as a documentation or tool change without a rule, so the rule must prove that its added cost pays off.
- **Separate tuning data from scoring data.** Instances inspected while designing the detector or the message never score it; keep disjoint calibration, development, and holdout sets ([agent_coaching/02_references_and_corpus_split.md](agent_coaching/02_references_and_corpus_split.md)).
- **Pair transcript hits with a uniform corpus sample** when the remedy can fail on syntax kinds underrepresented in past commands (in [declaration_lookup/03_validation.md](declaration_lookup/03_validation.md) §5.1, transcript hits missed `5.6%` of declarations while a four-corpus sample missed `28%`). For code rules targeting a specific idiom or ecosystem, include flagship libraries from that ecosystem alongside general corpora so G3 and G4 catch conflicts with standard idioms ([service_lifecycle/03_validation.md](service_lifecycle/03_validation.md) §5.4).
- **Keep evidence reproducible.** Record the query or script, the date window, and the corpus behind every count, and record negative results with the same care as positive ones.

## 3. Per-Hit Cost Model

Every hit costs its recipient something: a code warning costs a fix-and-rerun iteration, and a command `Deny` stops the call before it runs, so it costs at least one extra agent turn that re-sends the conversation context. A rule is justified by its value per hit, never by frequency alone:

```text
value per hit = P(remedy followed) × saving − hit cost − P(remedy fails) × recovery cost
```

- **saving**: what the recipient saves by using the remedy (smaller outputs, avoided re-reads, avoided prompts or errors), measured in G3. For hazard-prevention rules (destructive VCS rewrites, unapprovable commands), the saving is the avoided hazard rather than tokens.
- **hit cost**: for a denied command, the cost-weighted tokens of one extra turn at the observed context size (formula `MD1` in [abstraction_graph/11_stage_d_design.md](abstraction_graph/11_stage_d_design.md) §1.3) plus its latency.
- **recovery cost**: the extra calls when the remedy returns nothing or the wrong answer, such as a declaration kind the suggested tool does not index.

Command rules can only deny today; a non-blocking command channel would need its own hook design. In practice, a denied mid-conversation turn costs tens of thousands of `MD1` tokens (`~35k–42k` median in [declaration_lookup/03_validation.md](declaration_lookup/03_validation.md) §5.3), whereas trimming tens of lines of command output saves `< 1k MD1` even over hundreds of remaining turns. A blocking `Deny` rule therefore cannot break even on output-size reduction alone: it needs each hit to prevent a hazard (destructive VCS rewrite, approval prompt, failed command) or save more than one full follow-up turn in expectation. Otherwise, prefer improving the remedy or its documentation over shipping the rule.

## 4. When a Live Benchmark Is Required

Run G6 when the claimed benefit depends on agent behavior that offline evidence cannot settle:

- the remedy is a new or changed tool, option, or output format;
- the rule blocks and its value per hit (§3) is uncertain or close to zero;
- the change targets how agents resolve findings (messages, footers, documentation) rather than detecting a new defect.

Skip G6 when G2–G4 settle the question offline, such as a deterministic defect with an established fix (a global flag placed before its subcommand).

Follow the isolation protocol of [agent_coaching/03_double_blind_prototype_benchmark.md](agent_coaching/03_double_blind_prototype_benchmark.md) §2.1 (fresh workspaces, anonymized binaries, sealed out-of-workspace oracles, an unhinted holdout) and the metric definitions of [abstraction_graph/11_stage_d_design.md](abstraction_graph/11_stage_d_design.md) §1.3. Compare arms on the same tasks with at least two replicates per task and arm, and report paired differences with intervals ([Miller 2024](https://arxiv.org/abs/2411.00640)).

## 5. Post-Ship Review

After the rule has seen real use (about two weeks, or enough hits to estimate the rates below), mine the transcripts again and compare against the G2 and G4 forecasts:

- **Hits**: count and distinct conversations or repositories.
- **Compliance**: the share of hits followed by the suggested remedy.
- **Effective false positives**: hits that were suppressed, escalated, worked around (rephrasing a command to dodge the rule), or whose remedy failed.
- **Retries**: repeated hits of the same rule within one conversation.

For code rules enforced at write time (hooks or CI), near-zero live findings in dogfooded repositories can reflect survivorship bias rather than low friction: mechanical workarounds (such as tautological constants or boilerplate wrappers) are already baked into source. Audit dogfooded repositories for these compliance artifacts alongside live hits and transcript suppressions.

Demote the rule (to opt-in, or from `Deny` to a non-blocking channel once one exists) or remove it when a kill criterion pre-registered in its validation report is met, and record the outcome in the rule's `known_problems` or in [not_pursued_rules.md](not_pursued_rules.md).

## 6. Artifacts

Each candidate keeps its documents in `docs/dev/<slug>/`:

| Document | Contents |
| :--- | :--- |
| `01_understand.md` | Problem, goals and non-goals, G2 evidence. |
| `02_references.md` | G1 and prior art. |
| `03_validation.md` | Pre-registered hypotheses, metrics, and thresholds; G3–G6 results; the decision to proceed or drop. |
| Design and later phases | Written only after a decision to proceed, numbered after the validation report. |

A dropped candidate keeps its documents up to the failing gate and gets an entry in [not_pursued_rules.md](not_pursued_rules.md) naming that gate.

## References

- [Sadowski et al., *Lessons from Building Static Analysis Tools at Google*, CACM 61(4), 2018](https://doi.org/10.1145/3188720): the effective false-positive rate as the trust metric, its 10% ceiling, and removing analyzers that users mark "not useful" (G4, G7).
- [Johnson et al., *Why Don't Software Developers Use Static Analysis Tools to Find Bugs?*, ICSE 2013](https://doi.org/10.1109/ICSE.2013.6606613): false positives and workflow disruption as the main reasons developers abandon analyzers; grounds the per-hit cost model (§3).
- [Nosek et al., *The Preregistration Revolution*, PNAS 115(11), 2018](https://doi.org/10.1073/pnas.1708274114): why hypotheses and analysis plans are fixed before seeing the data that tests them (§2).
- [Kohavi, Tang & Xu, *Trustworthy Online Controlled Experiments*, Cambridge University Press, 2020](https://experimentguide.com/): overall evaluation criteria, guardrail metrics, and avoiding proxies the treatment optimizes directly (§2).
- [Miller, *Adding Error Bars to Evals*, 2024](https://arxiv.org/abs/2411.00640): paired comparisons and repeated rollouts per task for agent benchmarks (§4).

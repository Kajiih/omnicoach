# ADR 017: Two-Step Command Hook Escalation (`Deny` → `ForceAsk`)

## 1. Problem Statement

[ADR 015](015_command_coaching_scope.md) bounds `command_lint` rules to coaching (`PreToolDecision::Deny`), while [ADR 016](016_hook_approval_automation.md) introduces hook-layer `PreToolDecision::ForceAsk` and `AutoApprove` decisions over the same `ParsedCommand` parse.

Most command rules coach an agent toward a strictly better tool or command shape (`shell-file-read` → `read_file`, `global-flag-before-subcommand` → reorder flags, `edit-of-described-commit` → `jj new` + `jj squash`), so hard `Deny` is always right. However, coordination-gated rules such as `shared-workspace-rewrite` protect against a real hazard where a legitimate exception has **no alternative shell command**: intentionally folding fixes into a shared Jujutsu commit stack while sibling workspaces are idle and running `jj workspace update-stale` afterward.

Mapping such rules unconditionally to hard `Deny` deadlocks coordinated workflows unless the user disables the rule globally in `~/.config/omnicoach/config.toml` (weakening protection for every concurrent agent on the host). Conversely, mapping them directly to `ForceAsk` interrupts the user on accidental mistakes before the agent can self-correct, and inline silent suppression (`# omni:ignore` → `NoObjection`) would let agents bypass safety checks without review because shell comments do not persist in code diffs.

## 2. Decision

Introduce a first-class, per-rule **two-step `Deny` → `ForceAsk` escalation** mechanism layered cleanly between `command_lint` and `hook`:

| # | Principle | What it means |
| :--- | :--- | :--- |
| **P1** | **Per-rule declaration on `CommandRule`.** | Every `CommandRule` explicitly declares `hook_escalation: HookEscalation` (`DenyOnly` or `AllowForceAsk`), projected onto `RegisteredRule` (`rule_selection`). Pure coaching rules and unopinionated safety rules remain `DenyOnly` so agents cannot turn coaching feedback into approval spam. |
| **P2** | **Progressive disclosure on Step 1.** | A bare violation of an `AllowForceAsk` rule returns `PreToolDecision::Deny` with the coaching fix and a pointer to `omnicoach --explain <rule>`—never printing `# omni:ask` inline on Step 1—so accidental violations self-correct toward the pit of success and intentional exceptions read `## When to allow` first. |
| **P3** | **Explicit `# omni:ask[<rule>] -- <reason>` upgrades `Deny` to `ForceAsk`, never `NoObjection` or `AutoApprove`.** | On Step 2, top-level POSIX §2.3 Rule 9 shell comments extracted by `command_lint::command` (`ParsedCommand::comments()`) are parsed by `hook::escalation`. When *every* diagnostic on the command is `AllowForceAsk` and explicitly named with a non-empty rationale, the hook returns `PreToolDecision::ForceAsk` displaying both the rule summary and the agent's rationale, without falling through to `hook::approval`. |
| **P4** | **Fail closed on uncertainty or mixed violations.** | Blankets (`# omni:ask -- reason`), empty brackets, missing/whitespace reasons, `# omni:ignore`, syntax errors, comments nested inside quotes/heredocs/`$(...)`, unknown rules, and commands carrying any `DenyOnly` diagnostic alongside an `AllowForceAsk` diagnostic all remain `Deny`. |
| **P5** | **Hook-layer decision only; `omnicoach command` stays pure.** | Standalone `omnicoach command` still reports every violation and exits `1`, appending a footer note when any reported rule allows hook escalation. `omnicoach --explain <rule>` automatically renders a `## Hook escalation` section for `AllowForceAsk` rules. |

## 3. Scope and Excluded Scope

- **`AllowForceAsk` rules**: `shared-workspace-rewrite` and `rm-in-scratch` (where reclaiming space from large obsolete outputs already in `scratch/` has no alternative shell command or file-tool delete; routine small-file cleanup still self-corrects via Step 1 `Deny`). Rules with unconditional local alternatives (`unsandboxed-shell-pipeline`, file-tool coaching rules) remain `DenyOnly`.
- **Excluded**: silent command-level suppression (`Deny` → `NoObjection`), persistent session/batch override files on disk (would weaken ADR 016 P3's trust boundary), and inspecting subprocess calls inside scripts (ADR 015 P1).

## 4. Consequences

- Accidental violations of `shared-workspace-rewrite` and `rm-in-scratch` still self-correct silently via `Deny`.
- Intentional exceptions (coordinated shared-stack rewrites, or reclaiming substantial disk space from large obsolete outputs in `scratch/`) carry both the rule diagnostic and the agent's rationale directly into the user's `ForceAsk` confirmation dialog, with zero edits to `~/.config/omnicoach/config.toml` and without falling through to `[hook.rm]` auto-approval.
- `CommandLintCommand` owns POSIX shell comment extraction (`ShellComment`), `CommandLintContract` owns `HookEscalation`, `RuleCatalog` renders `## Hook escalation` and `command_report_footer` from one source of truth, and `Hook` adds `hook::escalation => [event]`.

## References

- **POSIX.1-2024 Shell Command Language §2.3 Token Recognition** ([pubs.opengroup.org](https://pubs.opengroup.org/onlinepubs/9799919799/utilities/V3_chap02.html#tag_19_03)) — Defines Rule 8 (word-internal `#`) and Rule 9 (`#` comment boundaries) governing top-level comment extraction.
- **Claude Code Hooks Reference — `PreToolUse` Decision Control** ([code.claude.com/docs/en/hooks](https://code.claude.com/docs/en/hooks)) — Separates model-facing `deny` coaching from human-facing `ask` confirmation with explicit reasons.
- **Sadowski et al. (2018), *Lessons from Building Static Analysis Tools at Google*, CACM 61(4)** ([doi:10.1145/3188720](https://doi.org/10.1145/3188720)) — Actionable diagnostics and localized exception handling over coarse global disables.
- **[ADR 015: Command Coaching Scope](015_command_coaching_scope.md)** and **[ADR 016: Opt-In Hook Approval Automation](016_hook_approval_automation.md)** — Coaching boundary, hook-layer separation, and fail-closed verification invariants.

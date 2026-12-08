# ADR 016: Opt-In Hook Approval Automation

## 1. Problem Statement

[ADR 015](015_command_coaching_scope.md) bounds `command_lint` rules to **coaching** (`PreToolDecision::Deny`): steering agents away from anti-patterns toward dedicated tools without acting as a security boundary.

In practice, routine, disposable cleanup inside `/tmp` (such as removing `/tmp/cargo-mutants-*` or ephemeral staging directories inside an OS sandbox) repeatedly interrupts autonomous execution with destructive-command approval prompts that users almost always click through. A blunt harness-level allow rule for `rm` is too broad, while a blunt static `Ask` rule blocks even harmless `/tmp` cleanup.

Mixing positive approval verdicts (`auto_approve` / `force_ask`) into `command_lint` would blur the contract of lint rules (which report violations via diagnostics and run in `omnicoach command` without touching the host filesystem). At the same time, allowing a repository's `.omnicoach.toml` to enable `auto_approve` would let an untrusted cloned repository weaken the user's approval flow.

## 2. Decision

Separate **opt-in hook approval automation** (`hook::approval`) from **command coaching** (`command_lint`), keeping both over a single `ParsedCommand` parse per intercepted tool call:

| # | Principle | What it means |
| :--- | :--- | :--- |
| **P1** | **Hook-layer concern, not a lint rule.** | Approval policy lives in `src/hook/approval.rs` and returns `PreToolDecision` (`AutoApprove`, `ForceAsk`, or `NoObjection`). It never emits `Diagnostic`s and never runs in `omnicoach command`. |
| **P2** | **Coaching always wins.** | `command_lint::runner` runs first on the parsed command. Any diagnostic immediately returns `PreToolDecision::Deny` and is never auto-approved. |
| **P3** | **Off by default; user-global trust boundary.** | All `[hook]` automation keys default to `false`. `omnicoach hook` loads them **only** from user-global configuration (`~/.config/omnicoach/config.toml` / `$XDG_CONFIG_HOME/omnicoach/config.toml`; `omnicoach hook` does not read `--config`). When discovery falls back to a repository-local `.omnicoach.toml`, `rule_selection` resets `config.hook` to its disabled default and records a warning (explicit `ConfigOverrides::config_path` remains un-stripped for CLI/library validation such as `omnicoach command --config`). |
| **P4** | **Convenience automation inside an OS sandbox, not a security boundary.** | Auto-approval activates only under `SandboxMode::Sandboxed` on Unix targets (non-Unix targets resolve no default temporary roots). The OS sandbox and the harness's non-overridable permission guardrails remain the security boundary. |
| **P5** | **Closed-world verification; fail closed on uncertainty.** | Auto-approval requires a single top-level simple command (`ParsedCommand::single_simple_command`), zero NUL bytes, zero env assignments or redirections, a trusted executable name (`rm`, `rmdir`, `unlink`, or their `/bin/` / `/usr/bin/` paths — never `./rm` or arbitrary paths), a closed-world `StrictCliSpec` using `OptionOrder::StopAtFirstPositional` with a pre-`--` positional guard so GNU (permuting) and BSD/macOS (non-permuting) option parsers agree on every operand, and strict containment beneath canonicalized OS-owned temporary roots (`/tmp` and OS-owned `$TMPDIR` inside `/tmp`, `/private/tmp`, or strictly beneath `/private/var/folders`, accepting only un-traversed rooted `$TMPDIR` paths and macOS `/private` mirror aliases). |
| **P6** | **Delegate parsing; settle meaning once.** | `hook::runner` parses `command_line` once into `ParsedCommand` and passes that AST to both `command_lint::runner` and `hook::approval`. Shared parser facts (`WordExpansion`, `ParsedCommand::single_simple_command`, `StrictCliSpec::allow_glob_positionals`) live in `command_lint::command` ([ADR 012](012_module_placement_by_abstraction.md)). |

### Wire Protocol and Precedence (`hook::antigravity`)

- `NoObjection` serializes as empty stdout (delegates to the harness's normal permission flow).
- `AutoApprove` serializes as `{"decision":"auto_approve"}` with `reason` omitted to satisfy strict protobuf-JSON parsing. It only automates default review prompts and cannot override higher-precedence harness gates (such as explicit user `Ask` grants or enterprise unsandboxed review policies).
- `ForceAsk { reason }` serializes as `{"decision":"force_ask","reason":"..."}`, allowing users who opt into `force-ask-others = true` to replace a blunt static `command(rm)` `Ask` grant while still forcing confirmation on every non-auto-approved `rm`, `rmdir`, or `unlink`.
- `Deny { reason }` serializes as `{"decision":"deny","reason":"..."}`.

### Path and Argument Hazards Mitigated vs. Bounded

- **CWE-22 (Path traversal)**: rejects any raw `".."` component in operands, leading POSIX implementation-defined `//` (while allowing `///`), NUL bytes (`\0`), raw `cwd` (and the selected workspace root when `cwd` is relative) containing `..` **before** lexical normalization, static operands whose final non-empty raw component is `"."`, and escaped ANSI-C `$'...'` or locale-translated `$"..."` words (classified `WordExpansion::Dynamic`).
- **CWE-59 (Improper link resolution) & POSIX §4.16**: walks `symlink_metadata` across every component strictly between the canonical temp root and a static target (plus the target itself when the operand ends with `'/'`, because POSIX resolves trailing-slash symlinks), and through the glob parent directory inclusive for `GlobOnly` operands. Non-`NotFound` I/O errors fail closed. `$TMPDIR` rejects relative paths, `..`, and arbitrary symlink aliases outside `/private` mirrors.
- **CWE-88 (Argument injection)**: admits `GlobOnly` operands before `--` only when `static_prefix()` is non-empty and does not start with `'-'`, and rejects trailing `-*` or empty-prefix globs before `--` under `OptionOrder::StopAtFirstPositional`. Uses `CommandArg::static_prefix()` directly (disabling `brush-parser` extended globbing to match default non-interactive Bash) and rejects trailing `'/'` on globs, parent wildcards, `"**"`, `"."` / `".."` dot-glob prefixes, and unprefixed or dotfile globs directly inside a shared temp root (`/tmp/*`, `/tmp/.*`).
- **CWE-367 (TOCTOU race condition)**: pre-execution `symlink_metadata` checks in a hook necessarily run before `execve`; concurrent symlink swaps by another process are bounded by the OS sandbox rather than the hook.

### Configuration Surface

```toml
# ~/.config/omnicoach/config.toml (ignored in repository .omnicoach.toml)
[hook.rm]
auto-approve-in-tmp = false
force-ask-others = false
```

## 3. Excluded and Deferred Scope

- **Non-`/tmp` roots**: `/var/tmp` (often read-only or denied inside sandboxes) and `$XDG_RUNTIME_DIR` are excluded. Arbitrary user-configured path allowlists are deferred unless a concrete workflow justifies expanding the verification surface.
- **Compound commands**: chained commands (`cd /tmp && rm foo`), pipelines, background jobs (`&`), subshells, redirections, and leading env assignments are never auto-approved; keeping approval limited to standalone simple commands keeps the predicate small and auditable.
- **Wrapper unwrapping under `force-ask-others`**: `force-ask-others` matches direct `rm`, `rmdir`, and `unlink` invocations (plus conservative word-token scanning when shell parsing fails with a syntax error), giving parity with a static `command(rm)` rule. Indirect launchers (`command rm`, `env rm`, `xargs rm`, `bash -lc`) and dynamic `$RM` remain out of scope (plain static `bash -c`, `sh -c`, and `eval` are already denied by `redundant-shell-wrapper`).
- **Invalid configuration**: `hook::runner` fails open (`NoObjection`) on malformed TOML, so syntax errors in user config must be caught via `omnicoach command` / `omnicoach code`.

## 4. Consequences

- Users keep zero behavioral change by default (`[hook.rm]` defaults to `false` / `false`).
- Any future `[hook.*]` automation policy automatically inherits the repository-origin strip in `rule_selection::load_domain_config_with`.
- `Hook` depends explicitly on `CommandLintCommand` in `src/architecture.rs` (preserving DAG acyclicity) and owns `hook::approval => [event]`.
- `rm-in-scratch` (coaching) and `[hook.rm]` (approval) compose cleanly: deleting inside `scratch/` is always denied with coaching feedback, even when `scratch/` itself resides under `/tmp`, while standalone sandboxed `/tmp/...` cleanup can be auto-approved without disabling prompts for workspace deletions.

## References

- **Filesystem Hierarchy Standard (FHS) 3.0 §3.18 `/tmp`** ([refspecs.linuxfoundation.org](https://refspecs.linuxfoundation.org/FHS_3.0/fhs/ch03s18.html)) — Defines standard volatile temporary-file directory semantics.
- **POSIX.1-2024 XCU `rm`, `rmdir`, and `unlink`** ([rm](https://pubs.opengroup.org/onlinepubs/9799919799/utilities/rm.html), [rmdir](https://pubs.opengroup.org/onlinepubs/9799919799/utilities/rmdir.html), [unlink](https://pubs.opengroup.org/onlinepubs/9799919799/utilities/unlink.html)) — Specifies option semantics, non-following symlink removal, and single-operand `unlink`.
- **POSIX.1-2024 XBD §4.16 Pathname Resolution** ([pubs.opengroup.org](https://pubs.opengroup.org/onlinepubs/9799919799/basedefs/V1_chap04.html#tag_04_16)) — Establishes that a trailing slash forces resolution of a symlink leaf as a directory.
- **MITRE CWE-22, CWE-59, CWE-88, and CWE-367** ([CWE-22](https://cwe.mitre.org/data/definitions/22.html), [CWE-59](https://cwe.mitre.org/data/definitions/59.html), [CWE-88](https://cwe.mitre.org/data/definitions/88.html), [CWE-367](https://cwe.mitre.org/data/definitions/367.html)) — Formal definitions of path traversal, link resolution, argument injection, and pre-exec TOCTOU boundaries.
- **[ADR 012: Module Placement by Abstraction](012_module_placement_by_abstraction.md)** and **[ADR 015: Command Coaching Scope](015_command_coaching_scope.md)** — Repository layering rules and the coaching boundary.

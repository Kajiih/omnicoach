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
| **P2** | **Coaching always wins.** | `command_lint::runner` runs first on the parsed command. Any diagnostic immediately returns `PreToolDecision::Deny` (or `PreToolDecision::ForceAsk` under [ADR 017](017_command_hook_escalation.md) two-step escalation) and is never auto-approved. |
| **P3** | **Off by default; user-global trust boundary.** | All `[hook]` automation keys default to `false`. `omnicoach hook` loads them **only** from user-global configuration (`~/.config/omnicoach/config.toml` / `$XDG_CONFIG_HOME/omnicoach/config.toml`; `omnicoach hook` does not read `--config`). When discovery falls back to a repository-local `.omnicoach.toml`, `rule_selection` resets `config.hook` to its disabled default and records a warning (explicit `ConfigOverrides::config_path` remains un-stripped for CLI/library validation such as `omnicoach command --config`). |
| **P4** | **Convenience automation inside an OS sandbox, not a security boundary.** | Auto-approval activates only under `SandboxMode::Sandboxed`. The OS sandbox and the harness's non-overridable permission guardrails remain the security boundary. |
| **P5** | **Closed-world verification; fail closed on uncertainty.** | Auto-approval requires a single top-level simple command (`ParsedCommand::single_simple_command`), zero NUL bytes, zero env assignments or redirections, a trusted executable name (`rm`, `rmdir`, `unlink`, or their `/bin/` / `/usr/bin/` paths — never `./rm` or arbitrary paths), a closed-world `StrictCliSpec` using `OptionOrder::StopAtFirstPositional` with a pre-`--` positional guard so GNU (permuting) and BSD/macOS (non-permuting) option parsers agree on every operand, and a per-policy target predicate: strict containment beneath canonicalized OS-owned temporary roots for `/tmp` approval (`/tmp` and OS-owned `$TMPDIR` inside `/tmp`, `/private/tmp`, or strictly beneath `/private/var/folders`, accepting only un-traversed rooted `$TMPDIR` paths and macOS `/private` mirror aliases; non-Unix targets resolve no default temporary roots), or jj-tracked regular files for jj-tracked approval (below). |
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
- **CWE-367 (TOCTOU race condition)**: pre-execution `symlink_metadata` checks in a hook necessarily run before `execve`; concurrent symlink swaps by another process are bounded by the OS sandbox rather than the hook. For `rm -r`, the window also covers files another process creates inside the tree after the walk.

### jj-Tracked Workspace Deletions (`auto-approve-jj-tracked`)

*Status*: implemented.

Agents can already overwrite any workspace file through their file-editing tools without a prompt, yet deleting a file the user would see in review triggers a destructive-command prompt. The policy auto-approves a deletion when it **destroys nothing an unprompted file edit could not, and jj records it the way it records an edit**:

- **Predicate**: when `auto-approve-jj-tracked = true` and `SandboxMode::Sandboxed`, a standalone `rm` or `unlink` (single simple command, no env assignments or redirections, trusted executable, closed-world `StrictCliSpec`, static operands only) is auto-approved when jj records everything it deletes. `rm` may add `-f`, `-v`, and `-r`/`-R`/`--recursive`. Every regular file operand (not a symlink) must be tracked in the working-copy commit `@` of its jj workspace, and every directory operand (not a symlink, trailing `/` allowed) must hold at least one tracked file and have every file and symlink beneath it, found by a walk that does not follow symlinks, tracked. A directory operand without `-r` passes the same check; `rm` then refuses it without deleting anything. Empty subdirectories inside such a tree are allowed because jj tracks directories only through their files, but a tree with no tracked file keeps the prompt, like `rmdir`. Symlinked parent directories are resolved first, so the check sees what `rm` actually deletes. Operands with a `..` component are rejected, because lexical normalization would cancel `link/..` against `link` while the kernel resolves `..` from the symlink's target directory; a final `.` is rejected because `rm` refuses to remove it.
- **Tracked check**: each path's workspace is the nearest ancestor holding a `.jj` directory, as `jj` itself resolves it. One read-only `jj file list --ignore-working-copy -r @ root:"<path>"...` call per workspace lists the tracked files at or beneath the operands; any file the deletion would remove that it does not list, or any operand whose path a fileset string literal cannot hold without escapes, falls back to the normal prompt. The output is NUL-terminated, because a tracked path may contain a newline. The directory walk stops at the first untracked entry, so `rm -rf` on an ignored build tree costs one query and a few directory reads, and it gives up beyond 10,000 walked entries so a huge tree on a slow filesystem keeps the prompt instead of stalling the hook in the walk (the `jj` listing itself is not bounded). A directory holding another workspace's `.jj` (or a colocated `.git`) contains untracked files, and a workspace root has no `.jj` above it, so deleting a workspace never qualifies. `--ignore-working-copy` means the hook never snapshots: a snapshot would append an operation and pull stray untracked files into `@`. When `jj` cannot run (for example, with a read-only home directory, where `jj` fails to create its per-repository configuration), the query fails and the deletion keeps its prompt.
- **Why tracked is the right bar**: a tracked file's last snapshot stays in the operation log, its deletion appears in `jj diff`, and `jj restore <path>` reverts it, exactly like an edit. Edits made since the last snapshot are lost, but an unprompted overwrite would lose them too, so requiring the file to match its snapshot would hold deletion to a stricter bar than editing.
- **Untracked operands keep the prompt**: without a snapshot, `jj file list` cannot tell a file jj never records (ignored, such as `.env`, build output, or local configuration, or excluded by `snapshot.auto-track`) from a file created since the last snapshot. Files jj never records must keep the prompt, so both do. Agents can discard files they added in `@` with `jj restore <path>` instead: it snapshots first, removes paths that `@-` does not contain, and `jj undo` brings them back (it reverts, rather than deletes, files that already exist in `@-`).
- **Precedence**: coaching first (P2, so bare `rm-in-scratch` violations deny and explicit `# omni:ask[rm-in-scratch] -- <reason>` escalations return `ForceAsk`, never `AutoApprove`), then `/tmp` approval, then jj-tracked approval, then `force-ask-others`.
- **Placement**: the free function `command_lint::vcs::tracked_files`, next to the `JjClient` revision-query trait, owns jj workspace discovery and the tracked-file query ([ADR 012](012_module_placement_by_abstraction.md)); `hook::approval` receives it as an injected closure, so policy tests need no `jj` binary. `Hook` declares a direct dependency on `CommandLintVcs` in `src/architecture.rs`, as it does for `CommandLintCommand`.
- **Excluded**: glob operands (their matches are only known at execution), `rmdir` and `rm -d` (they remove only empty directories, which jj does not track), sandbox-bypass commands (P4), and repositories without a `.jj` directory. Latency is one `jj` process per workspace, measured at 0.65 s on a CitC jj-on-Piper workspace, plus a walk of each directory operand; only standalone deletions pay it.

### Configuration Surface

```toml
# ~/.config/omnicoach/config.toml (ignored in repository .omnicoach.toml)
[hook.rm]
auto-approve-in-tmp = false
auto-approve-jj-tracked = false
force-ask-others = false
```

## 3. Excluded and Deferred Scope

- **Non-`/tmp` roots**: `/var/tmp` (often read-only or denied inside sandboxes) and `$XDG_RUNTIME_DIR` are excluded. Arbitrary user-configured path allowlists are deferred unless a concrete workflow justifies expanding the verification surface.
- **Compound commands**: chained commands (`cd /tmp && rm foo`), pipelines, background jobs (`&`), subshells, redirections, and leading env assignments are never auto-approved; keeping approval limited to standalone simple commands keeps the predicate small and auditable.
- **Wrapper unwrapping under `force-ask-others`**: `force-ask-others` matches direct `rm`, `rmdir`, and `unlink` invocations (plus conservative word-token scanning when shell parsing fails with a syntax error), giving parity with a static `command(rm)` rule. Indirect launchers (`command rm`, `env rm`, `xargs rm`, `bash -lc`) and dynamic `$RM` remain out of scope (plain static `bash -c`, `sh -c`, and `eval` are already denied by `redundant-shell-wrapper`).
- **Invalid configuration**: `hook::runner` fails open (`NoObjection`) on malformed TOML, so syntax errors in user config must be caught via `omnicoach command` / `omnicoach code`.

## 4. Consequences

- Users keep zero behavioral change by default (every `[hook.rm]` key defaults to `false`).
- Any future `[hook.*]` automation policy automatically inherits the repository-origin strip in `rule_selection::load_domain_config_with`.
- `Hook` depends explicitly on `CommandLintCommand` and `CommandLintVcs` in `src/architecture.rs` (preserving DAG acyclicity) and owns `hook::approval => [event]`.
- `rm-in-scratch` (coaching) and `[hook.rm]` (approval) compose cleanly: bare deletions inside `scratch/` are denied with coaching feedback and escalated deletions (`# omni:ask[rm-in-scratch] -- <reason>`) require `ForceAsk` confirmation—never auto-approved even when `scratch/` itself resides under `/tmp`—while standalone sandboxed `/tmp/...` cleanup can be auto-approved without disabling prompts for workspace deletions.

## References

- **Filesystem Hierarchy Standard (FHS) 3.0 §3.18 `/tmp`** ([refspecs.linuxfoundation.org](https://refspecs.linuxfoundation.org/FHS_3.0/fhs/ch03s18.html)) — Defines standard volatile temporary-file directory semantics.
- **POSIX.1-2024 XCU `rm`, `rmdir`, and `unlink`** ([rm](https://pubs.opengroup.org/onlinepubs/9799919799/utilities/rm.html), [rmdir](https://pubs.opengroup.org/onlinepubs/9799919799/utilities/rmdir.html), [unlink](https://pubs.opengroup.org/onlinepubs/9799919799/utilities/unlink.html)) — Specifies option semantics, non-following symlink removal, and single-operand `unlink`.
- **POSIX.1-2024 XBD §4.16 Pathname Resolution** ([pubs.opengroup.org](https://pubs.opengroup.org/onlinepubs/9799919799/basedefs/V1_chap04.html#tag_04_16)) — Establishes that a trailing slash forces resolution of a symlink leaf as a directory.
- **MITRE CWE-22, CWE-59, CWE-88, and CWE-367** ([CWE-22](https://cwe.mitre.org/data/definitions/22.html), [CWE-59](https://cwe.mitre.org/data/definitions/59.html), [CWE-88](https://cwe.mitre.org/data/definitions/88.html), [CWE-367](https://cwe.mitre.org/data/definitions/367.html)) — Formal definitions of path traversal, link resolution, argument injection, and pre-exec TOCTOU boundaries.
- **[ADR 012: Module Placement by Abstraction](012_module_placement_by_abstraction.md)** and **[ADR 015: Command Coaching Scope](015_command_coaching_scope.md)** — Repository layering rules and the coaching boundary.
- **Jujutsu working-copy documentation** ([docs.jj-vcs.dev](https://docs.jj-vcs.dev/latest/working-copy/)) — Explains that jj records working-copy files only when a command snapshots them, and that ignored files are never tracked (basis for the tracked check and the untracked fallback).
- **Jujutsu CLI reference: `jj file list`, `jj restore`, `jj undo`** ([docs.jj-vcs.dev](https://docs.jj-vcs.dev/latest/cli-reference/)) — Specifies the read-only tracked-path listing, discarding a revision's changes to paths, and operation-log undo.

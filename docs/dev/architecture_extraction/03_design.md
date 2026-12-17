# Architecture Extraction — Phase 3: Design and Plan

> Phase 3 (Design and Plan) of the architecture-extraction cycle, building on
> [01_understand.md](01_understand.md) and [02_references.md](02_references.md). Locks in the
> validated **Option B2-lite** design (`crates/omnicoach-arch` `0.0.1` with an opt-in `parse`
> feature), records rejected and deferred alternatives (including the staged long-term crate split)
> with explicit revisit triggers, and specifies the atomic implementation plan.

## TL;DR

- **Selected: Option B2-lite — `crates/omnicoach-arch` (`0.0.1`), a single leaf workspace crate
  (no internal dependencies) with default macros and an opt-in `parse` feature.**
  - *Default (`default = []`, `#![no_std]`, 0 transitive deps):* exports `define_architecture!`,
    `architecture_component!` (supporting both `Domain` via `crate::` and `my_pkg::Bin` via
    `::my_pkg::` for `src/bin/*.rs`), and `#[doc(hidden)] __define_submodules!`. Emits
    `ArchitectureComponent` with `Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash`,
    `all() -> &'static [Self]`, `as_str(self) -> &'static str`, `AsRef<str>`, and `Display`
    (eliminating 4 copied ~100-LOC macro blocks, `strum` at 5.34 s / 7 deps, and `#[macro_export]`
    in consumers' `src/lib.rs`).
  - *Opt-in `feature = "parse"` (enabled by `omnicoach`):* exports `DefinedComponent`,
    `DefinedSubmodule`, `ComponentRef` (`Local` / `Crate`), `ParseError`,
    `parse_define_architecture(&str)`, and `parse_component_arg(&str)`. Uses `syn`
    (`default-features = false, features = ["parsing"]`, already locked at `3.0.5`) and `thiserror`
    (`2.0`, already locked at `2.0.20`) rather than hand-rolling a Rust lexer or string unescaper,
    and keeps default consumers free of those dependencies. Fails closed on unknown or duplicate
    `(...)` clauses, out-of-order clauses, and malformed syntax.
  - *Honest pairing & architecture-only usage:* stays named `omnicoach-arch` with a prominent notice
    that `rustc` validates DAG declaration order and variant names while `omnicoach code` / `hook`
    enforces imports. Callers who want only the 8 architecture rules without the remaining code
    rules can set `select = ["architecture"]` in `.omnicoach.toml` today.
- **Not selected (A) and deferred (C, B2-full, D, E) — staged path toward standalone checking:**
  - *Option A (`.omnicoach.toml` only)* stays fully supported for Python and Rust repos needing
    `transitive-dependencies = false`, non-isolated multi-root components, `public-exports`,
    `require-component-coverage = false`, custom `source-roots`, or zero crate dependencies, but is
    not the sole Rust path because colocating the contract directly in code with `rustc`-checked
    markers is the preferred Rust ergonomics.
  - *Long-term vs. near-term split:* in absolute terms, users should eventually be able to check
    architecture without pulling in all lint rules. Today, all architecture users also run
    `omnicoach`, and extracting the checker immediately would pay 19.18 s / 62 deps (plus weekly
    SemVer-incompatible `ra_ap_syntax` `0.0.x`, MSRV `1.98`) and ~3,800 prod LOC across L1–L3a
    ([02_references.md](02_references.md) §2.2) of unresolved internal seams (`SourceSpan`,
    `ArchitectureConfig`, `file_summary.rs`). Follow the staged path:
    `B2-lite` (now) → `CrabForge#12` (catalog completeness) → in-place `SourceSpan` /
    `ArchitectureConfig` splits → `B2-full` (`ArchitectureSpec` when a second consumer exists) →
    separate `omnicoach-arch-check` (`D`, once a non-`omnicoach` checker consumer arrives and the
    `ra_ap_syntax` vs. `syn` trade-off is settled).
- **Orthogonal next-cycle win (`CrabForge#12`, deferred from this cycle):** moving catalog → file
  completeness (and optional `PascalCase` naming) into `omnicoach` removes 85–93 LOC per `CrabForge`
  repo and 70 LOC in `omnicoach`. Separately, downstream `tests/architecture_conformance.rs` files
  can drop custom Rust lexers and TOML scanners by using `syn` 2 (`parsing`, 2.01 s / 3 deps) and
  `toml` in `[dev-dependencies]`.

---

## 1. Why Options C, D, and E Are Not Selected Now

```mermaid
flowchart TD
    Q1{"Are multiple independent\nverifiers or standalone\n(non-omnicoach) users asking?"}
    Q2{"Do we need cargo test\nwithout omnicoach CLI\n(paying 19 s / 62 deps + 0.0.x)?"}
    Q3{"Does the macro DSL need\nmore than 3 clauses where\nfail-closed parsing breaks?"}
    Q4{"Are rustc-checked in-file\nmarkers worth a runtime dep\n+ pub mod architecture + 30 ms hook?"}

    Q1 -->|Yes| E["Option E: Standalone repo/CLI\n(DEFERRED)"]
    Q1 -->|No: 1 verifier, 0-104 star niche| Q2
    Q2 -->|Yes| D["Option D: omnicoach-arch + -check\n(DEFERRED)"]
    Q2 -->|No: all 6 repos run omnicoach CLI| Q3
    Q3 -->|Yes| C["Option C: 3-crate proc-macro2 stack\n(DEFERRED)"]
    Q3 -->|No: 3 clauses today| Q4
    Q4 -->|No| A["Option A: .omnicoach.toml\n(NOT SELECTED AS SOLE PATH)"]
    Q4 -->|Yes| B["Option B2-lite: crates/omnicoach-arch\n(SELECTED — MACROS + OPT-IN PARSE)"]
```

*Figure 1: Four binary gates defer Options E, D, and C based on Phase 2 evidence and select
Option B2-lite over Option A to keep in-code `rustc`-checked macros (while `.omnicoach.toml` stays
supported for Python and TOML-only options).*

| Option | Status | Primary reasons not selected | Concrete revisit trigger |
| :--- | :--- | :--- | :--- |
| **C. Spec + macro + shared `proc-macro2` parser** (3-crate `darling` split, or `build.rs` TOML codegen) | **Deferred** | 3 exact-pinned crates + `proc-macro` dylib (1.44 s / 2 deps) — or `build.rs` + `include!` + `toml` (4.79 s / 7 deps) — to guard a 3-clause DSL (`=>`, `owns_external`, `modules`). Still cannot prevent `Cargo.lock` vs. external `uvx omnicoach` version skew; only prevents in-repo drift, which a fail-closed parser + contract test already covers. | The macro DSL grows beyond 5 clauses (e.g., rich predicates, `exports`, `private_deps`, visibility rules) and maintaining `macro_rules!` + fail-closed parser causes repeated drift bugs or poor compile errors. |
| **D. Full architecture engine crate** (`omnicoach-arch` + separate `omnicoach-arch-check`) | **Deferred** | Pulls 32–62 deps (9.15–19.18 s cold `cargo build`) and weekly SemVer-incompatible `ra_ap_syntax` `0.0.x` (MSRV `1.98`) into every `cargo test` run (since `cargo test` always compiles `[dev-dependencies]`). Requires splitting ~3,800 prod LOC across L1–L3a ([02_references.md](02_references.md) §2.2), while all 6 active repos already run `omnicoach` CLI. | Concrete demand from ≥2 downstream repos that **cannot** run `omnicoach` CLI and require standalone `cargo test` enforcement (and accept either `syn`-based parsing or exact-pinned `ra_ap_syntax` `0.0.x`). *(If triggered, make `omnicoach-arch-check` a **separate crate**, never a `check` feature on `omnicoach-arch`, per [02_references.md](02_references.md) §5.3.)* |
| **E. Standalone architecture project** (separate repo, CLI, crate, PyPI wheel) | **Deferred** | Creates a cross-repo bootstrap loop, duplicates release pipelines (musl, macOS, PyPI wheels) and heavy parsers (`ra_ap_syntax` + `ruff_python_parser`), breaks single-process `ParsedFile` sharing with `omnicoach code` / `hook`, and fragments `omni:ignore` (`unused-suppression`, `missing-suppression-reason`) and `omnicoach graph` Reflexion status. Market adoption for standalone Rust rule tools is 0–104 stars. | A second independent verifier or a dedicated external community emerges wanting architecture enforcement completely decoupled from `omnicoach`'s code/command linter (analogous to `tach` or `jMolecules`). |

*(Note: `omnicoach` keeping the conformance engine while `omnicoach` consumes `omnicoach-arch`
is a strict DAG with zero Cargo cycles. Even in Option D, `omnicoach` would sit above
`omnicoach-arch-check`; the objection is unnecessary `ra_ap_syntax` coupling and boundary split cost,
not a Cargo cycle.)*

---

## 2. Comparing the Two Viable Paths: Option A vs. Option B

```mermaid
flowchart LR
    subgraph OptA["Option A: .omnicoach.toml (No New Crate)"]
        direction TB
        CA["Consumer crate\n(0 arch deps, clean src/lib.rs)"] -. "reads TOML directly\n(no src/ macro scan)" .-> OA["omnicoach CLI / hook\n(single ArchitectureConfig schema)"]
    end

    subgraph OptB["Option B2-lite: crates/omnicoach-arch (Selected)"]
        direction TB
        CB["Consumer crate\n(0 transitive deps,\n#[doc(hidden)] pub mod architecture)"] -->|"default (no_std)"| MB["omnicoach-arch 0.0.1\n(macros + opt-in parse)"]
        OB["omnicoach CLI / hook\n(contract test + 8 arch rules)"] -->|"features = ['parse']"| MB
        CB -. "scans src/ for\narchitecture_component!" .-> OB
    end
```

*Figure 2: Option A eliminates all crate dependencies, `src/lib.rs` exports, and dual-grammar
edges; Option B keeps in-code `rustc`-checked macros inside `omnicoach`'s workspace, bounded by a
fail-closed parser and contract test.*

Comparison on properties that **differ** (both share `ArchitectureSpec`, the 8 `Topic::ARCHITECTURE`
rules, `omnicoach graph` Reflexion status, and `CrabForge#12` catalog-completeness follow-up):

| Dimension | Option A: `.omnicoach.toml` | Option B: `crates/omnicoach-arch` |
| :--- | :--- | :--- |
| **Consumer `[dependencies]`** | None (matches 12/12 surveyed Rust tools) | 1 crate (`omnicoach-arch`, 0 transitive deps, 0.28 s build) |
| **`src/lib.rs` public surface** | Completely clean | Requires `#[doc(hidden)] pub mod architecture;` (removes `#[macro_export]`) |
| **`rustc` compile-time checks** | None (DAG order and root typos checked by `omnicoach code` / `hook`) | Rejects forward/cyclic `define_architecture!` edges (`E0080`), duplicate markers (`E0428`), and typo'd variants (`E0599`) on `cargo check` |
| **In-file awareness & Rustdoc** | None at top of root module (declared in `.omnicoach.toml`) | `omnicoach_arch::architecture_component!(X);` at line 1 + `///` doc comments & IDE hover on `ArchitectureComponent` |
| **Grammar & skew surface** | Single TOML schema (`#[serde(deny_unknown_fields)]`) | `macro_rules!` + `omnicoach-arch`'s opt-in `parse` module (`parse_define_architecture`, fail-closed on unknown/duplicate/out-of-order clauses + workspace contract test) |
| **Macro vs. TOML feature parity** | Full (`transitive-dependencies = false`, non-isolated multi-root, `public-exports`, `require-component-coverage = false`, custom `source-roots`, Python) | Transitive-only, `isolate_children = true` (multiple files may share a component name, but remain isolated siblings), `src/`-only in `v0.0.1` |
| **`omnicoach hook` latency on Rust** | Avoids the ~30 ms `RustIndex::macro_headers_map` scan over `src/` | Keeps the ~30 ms scan (separate optimization in `ROADMAP.md` §2) |
| **Publishing / release overhead** | None | One-time manual `0.0.1` publish + crates.io OIDC setup; thereafter automated via `scripts/publish_crates.py` |
| **Migration effort on existing 4 macro repos** | Convert `src/architecture.rs` → `.omnicoach.toml` and remove ~50 `architecture_component!` lines | Replace ~100-LOC macro block + `strum` + `#[macro_export]` with `omnicoach_arch` dependency |
| **False-confidence risk if `omnicoach` is not run** | Low (no Rust code claims enforcement) | Moderate-low (mitigated by `omnicoach-arch` name + prominent crate-doc notice that `omnicoach code` enforces imports) |
| **Opt-in parser dependencies (B2-lite)** | — | `feature = "parse"` adds `syn` (`3.0`, `parsing` only) and `thiserror` (`2.0`) — both already in `Cargo.lock` — so `omnicoach` reuses one grammar owner without affecting default macro consumers |

**Selected decision:** **Option B2-lite** (a refinement of Option B that places the fail-closed
`syn`-backed parser for the macro DSL behind an opt-in `parse` feature in `crates/omnicoach-arch`
instead of keeping a parallel ad-hoc parser inside `omnicoach`). Option A (`.omnicoach.toml`)
remains supported for Python and for Rust crates needing `transitive-dependencies = false`,
non-isolated multi-root components, `public-exports`, `require-component-coverage = false`, custom
`source-roots`, or zero crate dependencies. Option B1 (macros only, parser left in
`omnicoach`) is superseded by B2-lite so macro grammar and parsed AST live in one crate. Option
B2-full (also extracting `ArchitectureSpec` / `build_architecture_spec`) and Option D (separate
`omnicoach-arch-check` crate) are deferred along the staged split path above.

---

## 3. Definition of Done (Solution-Independent)

| Criterion | Verification |
| :--- | :--- |
| Zero copied `define_architecture!` / `define_submodules!` boilerplate required for new Rust repos | Verified in `omnicoach` and `CrabForge` template docs/migration |
| `README.md` accurately documents the supported Rust declaration path with a complete working example | Direct review of `README.md` + executable `rule_test!` / doctest |
| Unknown parenthesized clauses in `define_architecture!` fail closed instead of being silently ignored | Failing-then-passing unit test in `src/code_lint/ast/rust/file_summary.rs` and `ProjectIndex` |
| All 8 `Topic::ARCHITECTURE` rules and `omnicoach graph` pass on `omnicoach` with zero regressions | `cargo test --workspace` and `omnicoach code .` |
| Workspace lints, docs, wasm32 target, and publish dry-run stay green | Standard verification list (§6) |

---

## 4. Detailed Design — Option A (`.omnicoach.toml` Consolidation, Not Selected as Sole Path)

1. **Documentation & positioning (`omnicoach`):**
   - Update [README.md](../../../README.md#L151-L215) to show `.omnicoach.toml` `[architecture]` as the
     single canonical declaration format for both Python and Rust (including a Rust example with
     `submodules` and `owns-external`).
   - Stop advertising `define_architecture!` as a standalone external feature; document its status
     explicitly (either keep internal support in `omnicoach` as legacy/self-hosted while `CrabForge`
     and existing repos migrate, or deprecate it in a later minor release once all 4 repos migrate).
2. **Self-dogfooding (`omnicoach`):**
   - Keep `omnicoach`'s own `src/architecture.rs` during the first step (or translate it to
     `.omnicoach.toml` `[architecture]` in a dedicated commit, verifying identical
     `ArchitectureSpec` and `omnicoach graph` output before deleting `src/architecture.rs` and
     `#[macro_export] architecture_component!`).
3. **Fail-closed hardening:**
   - An Option A-only change would replace `collect_defined_architecture`'s silent `_ => {}` on
     unknown `(...)` clauses with a reported error in place (under selected B2-lite in §5.3,
     `collect_defined_architecture` is deleted and replaced by `omnicoach_arch::parse_define_architecture`).
4. **In-file awareness (deferred, zero-dep):**
   - Do not add comment markers in this cycle. If contributors miss seeing the component name at the
     top of each root file after migrating, evaluate a lightweight `#![register_attribute_tool]`
     (once RFC 3808 stabilizes) or a checked `//!` / `// omni:component = <Name>` marker.
5. **Downstream (separate PRs in `CrabForge`, `adfontes`, `cohabity`):**
   - Replace `src/architecture.rs` and `#[macro_export] architecture_component!` with
     `.omnicoach.toml` `[architecture]`, and drop `strum` from `CrabForge/template/Cargo.toml.jinja`.
   - Remove the `pub mod architecture;` and `architecture_component` expectations from
     `tests/architecture_conformance.rs`.

---

## 5. Detailed Design — Option B2-lite (`crates/omnicoach-arch`, Selected)

### 5.1 Crate Placement, Naming, and Manifest

- **Path:** `crates/omnicoach-arch/` (workspace member of `omnicoach`, added to `default-members`,
  matching `crates/tagonomy` in [ADR 013](../decisions/013_tagonomy_crate.md)).
- **Name:** `omnicoach-arch` (available on `index.crates.io`; crate identifier `omnicoach_arch`,
  matching `cargo-machete`'s `-` → `_` normalization with zero metadata config). Named
  `omnicoach-arch` rather than `omni-arch` or `arch-dag` so callers immediately know it is paired
  with the `omnicoach` verifier and not a standalone import-enforcement crate.
- **Version:** `0.0.1` (signals pre-1.0 syntax while open grammar items remain).
- **Dependencies:**
  - *Default (`default = []`):* zero external crates (`#![cfg_attr(not(feature = "parse"), no_std)]`,
    using only `::core` items plus `assert!` / `stringify!` / `concat!`; `wasm32-unknown-unknown`
    and `musl` clean).
  - *Opt-in `parse = ["dep:syn", "dep:thiserror"]`:* `syn = { version = "3.0", default-features =
    false, features = ["parsing"], optional = true }` and `thiserror = { version = "2.0", optional
    = true }`. Following the "no zero-dependency dogma" principle, the direct target `syn`
    dependency (`parsing` only—no `proc-macro`, `quote`, or `derive` features) handles Rust
    tokenization, raw/escaped string unescaping, punctuation, and comments without hand-rolling a
    lexer (note `thiserror` still compiles `thiserror-impl` on the host), while staying strictly
    behind `feature = "parse"` so macro-only consumers do not compile either crate.
- **`[lints]`:** `workspace = true` (satisfies `D4`).
- **False-confidence banner:** Top of `crates/omnicoach-arch/README.md` and `lib.rs` crate docs
  states clearly in the first paragraph: `omnicoach-arch` validates DAG declaration order and
  component variant names at compile time (`rustc`); actual module-import enforcement runs via
  `omnicoach code` (or `omnicoach hook`).

### 5.2 Macro Contract & Generated API

Three `macro_rules!` macros (two public, one `#[doc(hidden)]` helper invoked via `$crate::`):

1. **`omnicoach_arch::define_architecture! { ... }`**
   - Keeps the exact existing 3-clause DSL so zero existing catalogs need rewriting:

     ```rust
     omnicoach_arch::define_architecture! {
         /// Component docs (`missing_docs`-checked).
         Domain => [] (owns_external: ["thiserror"]) (modules: {
             error => [],
             model => [error],
         }),
         Cli => [Domain],
         Bin => [Cli],
     }
     ```

   - Emits `pub enum ArchitectureComponent` with:
     - `#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]`
     - `pub const fn all() -> &'static [Self]` (topological order)
     - `pub const fn as_str(self) -> &'static str` (variant identifier)
     - `impl core::convert::AsRef<str> for ArchitectureComponent`
     - `impl core::fmt::Display for ArchitectureComponent`

     *(Supersedes all 3 drifted variants in `omnicoach`, `adfontes`, `cohabity`, and `CrabForge` without `strum`.)*
   - Emits compile-time `const _: () = { ... };` asserting `(dep as usize) < (node as usize)` and
     recursively checking `modules: { ... }` via `$crate::__define_submodules!`.
   - Uses `#[doc]` comments and fully qualified `::core::...` paths inside expansions so it passes
     `missing_docs = "deny"`, `dead_code = "deny"`, `unused_qualifications = "deny"`,
     `clippy::{pedantic,nursery,cargo} = "deny"`, and `no_std`.
2. **`omnicoach_arch::architecture_component!(...)`**
   - Inside the library crate (`src/*.rs`) or a single-binary `src/main.rs`:

     ```rust
     omnicoach_arch::architecture_component!(Domain);
     // expands to:
     // const _ARCHITECTURE_COMPONENT: crate::architecture::ArchitectureComponent =
     //     crate::architecture::ArchitectureComponent::Domain;
     ```

   - Inside a binary target (`src/bin/<pkg>.rs`, separate compilation unit):

     ```rust
     omnicoach_arch::architecture_component!(my_pkg::Bin);
     // expands to:
     // const _ARCHITECTURE_COMPONENT: ::my_pkg::architecture::ArchitectureComponent =
     //     ::my_pkg::architecture::ArchitectureComponent::Bin;
     ```

   - Eliminates `#[macro_export] macro_rules! architecture_component` from `src/lib.rs` and avoids
     the unstable `$$` / `$d crate` trap ([02_references.md](02_references.md) §5.1). Only
     `#[doc(hidden)] pub mod architecture;` remains in `src/lib.rs` (when `src/bin/*.rs` or
     `tests/*.rs` reference it; pure-`lib` crates with inline `#[cfg(test)]` can use `pub(crate)`).
3. **`omnicoach_arch::__define_submodules!`** (`#[doc(hidden)] #[macro_export]`)
   - Internal recursive helper called via `$crate::__define_submodules!` so consumers never import
     it.
4. **Compile-fail doctests / tests:**
   - Forward dependency in `define_architecture!` fails with `E0080`.
   - Forward dependency in nested `modules: { ... }` fails with `E0080`.
   - Unknown component in `architecture_component!` fails with `E0599`.
   - Duplicate `architecture_component!` in one module fails with `E0428`.
   - Integration test (`tests/macros.rs`) exercising crate-qualified invocation (`demo_pkg::Bin`)
     via `extern crate self as demo_pkg;` under workspace lints (plus `omnicoach`'s own
     `src/bin/omnicoach.rs` in the workspace).

### 5.3 Opt-In `parse` Module & `omnicoach` Integration (Single Grammar Owner)

1. **`crates/omnicoach-arch/src/parse.rs` (`#[cfg(feature = "parse")]`):**
   - `DefinedComponent { name, depends_on, owns_external, submodules: Vec<DefinedSubmodule> }` and
     `DefinedSubmodule { name, depends_on, submodules: Vec<Self> }` (`owns_external` is
     unrepresentable on submodules, matching the macro grammar).
   - `ComponentRef::Local(String)` and `ComponentRef::Crate { crate_name: String, component: String }`
     with `pub const fn component(&self) -> &str`.
   - `ParseError` (`Debug, Clone, PartialEq, Eq, thiserror::Error`) with `UnknownClause`,
     `DuplicateClause`, `OutOfOrderClause`, and `Syntax` variants.
   - `parse_define_architecture(input: &str) -> Result<Vec<DefinedComponent>, ParseError>` accepts
     the delimiter-stripped body of `define_architecture! { ... }`, skips outer `#[...]` attributes
     (including `///` doc comments) on top-level components, rejects inner `#![...]` attributes,
     unknown or duplicate clauses, `owns_external` after `modules`, `owns_external` on submodules,
     and trailing tokens, and parses `owns_external` elements with `syn::LitStr::value()`.
   - `parse_component_arg(input: &str) -> Result<ComponentRef, ParseError>` accepts the
     delimiter-stripped argument of `architecture_component!(...)` as `Ident` or `Ident :: Ident`,
     rejecting deeper paths (`a::b::C`), empty input, and trailing tokens.
2. **Wiring in `omnicoach` (`omnicoach-arch = { path = "crates/omnicoach-arch", version = "0.0.1", features = ["parse"] }`):**
   - Replace `DefinedComponentEntry`, both `collect_defined_architecture` call sites, and the
     ad-hoc `ra_ap_syntax` helper functions in
     [file_summary.rs](../../../src/code_lint/ast/rust/file_summary.rs) with a single helper calling
     `omnicoach_arch::parse_define_architecture` on the delimiter-stripped token-tree slice. Store
     the first parse error in `RustFileSummary::architecture_parse_error`.
   - Update `record_architecture_component` to call `omnicoach_arch::parse_component_arg`, storing
     `component_ref.component().to_owned()` on `Ok` and preserving the trimmed raw argument on `Err`
     so `invalid-architecture-component` flags malformed paths (`a::b::C`) or empty arguments. Skip
     `collect_token_tree_paths` on `architecture_component!` calls so `pkg::Bin` is never recorded
     as a code import reference.
   - Add `ArchitectureError::InvalidMacroDeclaration(#[from] omnicoach_arch::ParseError)` in
     [foundation/architecture.rs](../../../src/code_lint/project/foundation/architecture.rs), return
     `Result<Option<ArchitectureConfig>, ArchitectureError>` from
     `RustIndex::macro_architecture_config` so parse errors are never swallowed when
     `defined_architecture` is empty, and propagate them in `ProjectIndex::try_architecture_spec`.
3. **Workspace grammar-contract test:**
   - Verify an invocation exercising every clause of `omnicoach_arch::define_architecture!` compiles
     via the macro, parses identically via `parse_define_architecture` and
     `summarize_rust_module_header`, and that `omnicoach`'s own `src/architecture.rs` parses cleanly.
4. **Rollout ordering (important for unpinned CI):**
   - `CrabForge/rust-ci.yml` invokes `uvx omnicoach code` without a version pin. Release the
     `omnicoach` parser update (`krate::Component` + fail-closed `define_architecture!` parsing)
     **together with or before** publishing `omnicoach-arch 0.0.1` and migrating downstream repos.
   - `omnicoach` dogfoods `omnicoach-arch` via the path + version dependency above and drops `strum`
     from `src/architecture.rs` (`strum` stays in root `Cargo.toml` for `Language::VARIANTS` and
     taxonomy enums). Do **not** list `omnicoach_arch` in `owns_external` so every component root
     module can call `omnicoach_arch::architecture_component!`.
5. **Initial publish:**
   - Per [releasing.md](../releasing.md#L39-L41), publish `omnicoach-arch 0.0.1` once manually,
     register `Kajiih/omnicoach` (`release.yml`, environment `crates-io`) in Trusted Publishing on
     crates.io, and revoke the manual token. Subsequent releases publish automatically via
     `scripts/publish_crates.py`.

---

## 6. Ordered Implementation Plans & Verification

### Plan A (archived, not selected — 2–3 atomic commits in `omnicoach`)

1. **Harden `collect_defined_architecture` fail-closed** (`Audit → RED → GREEN → Verify`):
   - Add failing test for unknown `(clause: [...])` inside `define_architecture!`, propagate
     `ArchitectureError::UnknownMacroClause`, update `try_architecture_spec`.
2. **Update `README.md` and `ROADMAP.md` / `crate_split_roadmap.md` + ADR 018**:
   - Document `.omnicoach.toml` `[architecture]` as canonical for Rust (with example), record the
     decision not to extract `omnicoach-arch` yet (with revisit triggers), and update
     `Kajiih/CrabForge#4`.
3. *(Optional, confirm first)* **Migrate `omnicoach` itself from `src/architecture.rs` to
   `.omnicoach.toml`** (verifying byte-identical `omnicoach graph` output and identical 8-rule
   behavior, plus measuring the `omnicoach hook` latency drop from ~30 ms).

### Selected Plan — B2-lite (5 atomic commits in `omnicoach`)

1. **Record exploration & design docs (`docs/dev/architecture_extraction/`)** (Phases 1–3).
2. **Add `crates/omnicoach-arch` (`0.0.1`)** (`Audit → RED → GREEN → Verify`):
   - Create `crates/omnicoach-arch/{Cargo.toml,LICENSE,README.md,src/lib.rs,src/parse.rs}` plus
     `compile_fail` doctests, strict-lint integration tests (including a `[[test]]` / `[[bin]]`-style
     cross-crate invocation), and asymmetric `parse` unit tests. Register in root `Cargo.toml`
     `members` and `default-members`.
3. **Delegate `omnicoach` macro parsing to `omnicoach-arch`** (`Audit → RED → GREEN → Verify`):
   - Add `omnicoach-arch = { path = "crates/omnicoach-arch", version = "0.0.1", features = ["parse"] }`
     to root `Cargo.toml`; replace `DefinedComponentEntry` and ad-hoc `file_summary.rs` parsers with
     `omnicoach_arch::{DefinedComponent, DefinedSubmodule, parse_define_architecture, parse_component_arg}`;
     skip `collect_token_tree_paths` on `architecture_component!`; add
     `ArchitectureError::InvalidMacroDeclaration` and propagate parse errors through `RustIndex` and
     `ProjectIndex`; add failing-then-passing tests for qualified macros, `pkg::Bin`, malformed
     `a::b::C`, and unknown clauses.
4. **Dogfood `omnicoach-arch` inside `omnicoach`** (`Audit → RED → GREEN → Verify`):
   - Replace inline macros in `src/architecture.rs` and `#[macro_export] architecture_component!` in
     `src/lib.rs`; update production `src/` component roots to
     `omnicoach_arch::architecture_component!(...)` and `src/bin/omnicoach.rs` to
     `omnicoach_arch::architecture_component!(omnicoach::Bin);`; switch
     `tests/architecture_conformance.rs` from `VariantArray` to `ArchitectureComponent::all()`; add
     the workspace grammar-contract test.
5. **Update `README.md`, ADR 018, and roadmaps**:
   - Update `README.md` (complete Rust `omnicoach-arch` example + `select = ["architecture"]` +
     explicit `.omnicoach.toml` comparison), `docs/dev/crate_split_roadmap.md`, `ROADMAP.md`, and
     add `docs/dev/decisions/018_omnicoach_arch_crate.md`.

### Separate Follow-Up Cycle (Both Options)

- **`CrabForge#12` (catalog → file completeness & optional `PascalCase` naming in `omnicoach`):**
  extend `invalid-architecture-component` (or a dedicated check on `src/architecture.rs` /
  `.omnicoach.toml`) so declared components with zero root files are flagged natively.
- **Downstream `CrabForge` / `adfontes` / `cohabity` PRs:** adopt `omnicoach-arch`, pin `omnicoach`
  or upgrade `rust-ci.yml`, and replace hand-rolled Rust lexers / TOML scanners in
  `tests/architecture_conformance.rs` with `syn` 2 (`parsing`, 2.01 s / 3 deps) and `toml` in
  `[dev-dependencies]`.

### Standard Verification List (Implementation Cycle)

- `cargo fmt --all -- --check`
- `cargo clippy --workspace --all-targets -- -D warnings`
- `cargo test --workspace` (including doctests and `tests/architecture_conformance.rs`)
- `cargo test --doc`
- `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps --document-private-items`
- `cargo check -p omnicoach-playground -p omnicoach-arch --target wasm32-unknown-unknown`
- `omnicoach code .` (and `cargo run -- code .`)
- `cargo mutants --cap-lints=true --in-diff -- --lib` (for changed parser/rule code)
- `cargo publish --workspace --dry-run --locked`

---

## 7. Watch List

- **RFC 3808 (`#![register_attribute_tool]`)** — Accepted 2026-06-10; still unstable
  (`rust-lang/rust#66079` open). Once stabilized, revisit whether `#[omnicoach::component(Domain)]`
  replaces `omnicoach_arch::architecture_component!` without a `[dependencies]` crate (noting it
  still will not check variant typos in `rustc` without `omnicoach`).
- **Declarative macros 2.0 (`decl_macro`, `rust-lang/rust#39412`)** — Open as of 2026-12-11; would
  still not eliminate `pub` for `src/bin/*.rs` unless Rust adds `pub(package)` visibility.

## References

- [01_understand.md](01_understand.md) — Empirical survey of 24 active repositories, goals, decisions (`D1`–`D5`), and open questions (`Q1`–`Q7`).
- [02_references.md](02_references.md) — Primary-source SOTA survey (declaration-verifier splits, 12 Rust tools, 5 polyglot tools, Rust macro hygiene, `ra_ap_syntax` stability, Cargo Resolver 3) and compile-time/LOC measurements.
- [ADR 012: Module Placement by Abstraction](../decisions/012_module_placement_by_abstraction.md) — Placement by contract vocabulary and single derivation per fact (P6).
- [ADR 013: Standalone `tagonomy` Crate](../decisions/013_tagonomy_crate.md) — Workspace-incubation pattern and `scripts/publish_crates.py` publishing contract.
- [Releasing a Version](../releasing.md) — One-time crates.io OIDC Trusted Publishing setup for new workspace crates.

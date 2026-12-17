# Architecture Extraction — Phase 1: Understand

> Phase 1 (Understand) of an exploration cycle evaluating whether—and at what boundary—to extract
> `omnicoach`'s architecture declaration and conformance subsystem. This document captures the
> empirical consumer survey, coupling analysis, candidate extraction shapes, user journeys, goals,
> decisions, open questions, and assumptions. Phase 2 (`02_references.md`) and Phase 3
> (`03_design.md`) follow after this scope is validated.

## TL;DR

- **The real duplication is larger than the macros.** Across 24 active non-fork repositories
  (including `omnicoach`), 6 use `omnicoach` architecture conformance: 4 via Rust macros
  (`omnicoach`, `adfontes`, `cohabity`, and the `CrabForge` template) and 2 private repositories via
  `.omnicoach.toml` `[architecture]`. The 4 macro adopters duplicate ~96–108 LOC of
  `define_submodules!` / `define_architecture!` / `architecture_component!` (already drifted into
  3 incompatible `ArchitectureComponent` APIs), **plus** 334–546 LOC each of hand-rolled
  `tests/architecture_conformance.rs` (catalog completeness, `src/lib.rs` surface, and PyO3 bridge
  checks—one repo wrote a custom Rust comment/string lexer to avoid adding `ra_ap_syntax` or `syn`).
- **No Cargo cycle exists, but real couplings do.** Both a macro-only crate and a full conformance
  crate sit cleanly below `omnicoach` (`omnicoach → arch-crate`). However, splitting the macro alone
  creates a **two-way DSL grammar contract**: the macro crate defines the syntax while `omnicoach`
  independently re-parses the unexpanded token tree in
  [file_summary.rs](../../../src/code_lint/ast/rust/file_summary.rs#L618-L659) and silently ignores
  unknown `(...)` clauses (`_ => {}`). Conversely, extracting the full checker couples consumers to
  `ra_ap_syntax` (`0.0.357`, frequent `0.0.x` breaks) and crosses shared `CodeLintProject` seams
  (`SourceSpan`, `ArchitectureSpec`, Python conformance, and `omnicoach graph`).
- **TOML and macros cover different features today.** The 2 TOML-based repositories have zero
  hand-rolled macros or conformance tests, and rely on capabilities `define_architecture!` cannot
  express (`transitive-dependencies = false`, multi-root components, `roots = ["main"]`, selective
  `isolate-children = true`). Macro-based repositories gain compile-time `rustc` checks and in-file
  root markers, at the cost of `#[doc(hidden)] pub mod architecture` and `#[macro_export]` leaks in
  `src/lib.rs`.
- **Goal of this cycle.** Compare five extraction boundaries—from no new crate (TOML + rules) to a
  standalone architecture project—before committing to a crate split. No implementation starts until
  the boundary decision is validated.

---

## 1. Current Architecture Stack and Candidate Cut Lines

The architecture capability spans ~5,000 LOC across five layers that also serve non-architecture
consumers (`omnicoach graph`, cross-file `Protocol` and docstring rules, and single-file Rust
linting).

```mermaid
flowchart TD
    L0["L0: Rust Declaration Macros (~108 LOC)\ndefine_architecture! · define_submodules!\narchitecture_component! (src/architecture.rs, src/lib.rs)"]
    L1["L1: Parsing & Source Primitives (~1,032 LOC + SourceSpan)\nfile_summary.rs · names.rs · ra_ap_syntax 0.0.357"]
    L2["L2: Language-Agnostic Spec & IO (~1,555 LOC)\nArchitectureSpec · ArchitectureConfig · FileSource · Paths"]
    L3R["L3a: Rust Conformance (~1,275 LOC)\nrust/{architecture,paths,layout}.rs"]
    L3P["L3b: Python Conformance (~879 LOC + layout)\npython/architecture.rs · ruff_python_ast"]
    L4["L4: omnicoach Consumers\n8 ProjectCodeRules · ProjectIndex (hook overlay)\nCodeLintGraph (Reflexion status)"]
    L5["L5: Downstream Packaging & Surface Tests\nCatalog -> file completeness · src/lib.rs surface\nPyO3 bridge boundary · workspace crate rules"]

    L4 --> L2
    L4 --> L3R
    L4 --> L3P
    L4 --> L1
    L3R --> L2
    L3R --> L1
    L3P --> L2
    L2 --> L1
    L0 -. "implicit DSL syntax\n(re-parsed, not imported)" .-> L1
    L5 -. "hand-rolled in\ntests/architecture_conformance.rs" .-> L0
```

*Figure 1: Five layers own architecture declaration, parsing, conformance, and packaging checks; the
dashed edge from `L0` to `L1` is an unshared syntactic contract, not a Cargo dependency.*

Relevant module sizes in `omnicoach` (including inline unit tests):

| Layer | Files | LOC | Shared with non-architecture consumers? |
| :--- | :--- | ---: | :--- |
| **L0** Macros | [src/architecture.rs](../../../src/architecture.rs) (macro lines 29–118), [src/lib.rs](../../../src/lib.rs) (lines 13–20) | ~100 (248 total) | No (only consumed by `src/` and `tests/architecture_conformance.rs`) |
| **L1** Rust CST summary | [src/code_lint/ast/rust/file_summary.rs](../../../src/code_lint/ast/rust/file_summary.rs) | 1,032 | Yes (`ParsedFile`, `SourceSpan` from `Diagnostic`, `ra_ap_syntax`, `RustIndex`) |
| **L2** Spec & config | [foundation/architecture.rs](../../../src/code_lint/project/foundation/architecture.rs), [foundation/config.rs](../../../src/code_lint/project/foundation/config.rs) | 1,555 | Yes (`ContextConfig`, `ProjectConfig`, `CodeLintGraph`, `Config`) |
| **L3a** Rust conformance | [rust/architecture.rs](../../../src/code_lint/project/rust/architecture.rs), [rust/paths.rs](../../../src/code_lint/project/rust/paths.rs), [rust/layout.rs](../../../src/code_lint/project/rust/layout.rs) | 1,275 | Yes (`rust/paths.rs` and `rust/layout.rs` are used by `rust/index.rs` and `rust/facts.rs`) |
| **L3b** Python conformance | [python/architecture.rs](../../../src/code_lint/project/python/architecture.rs) | 879 | Partially (shares `python/{paths,layout}.rs` and `PythonIndex` with `Protocol`/docstring rules) |

---

## 2. Empirical Consumer Survey

All 24 active, non-fork repositories owned by the maintainer (including `omnicoach`) were surveyed
on 2026-12-17. Six repositories declare an architecture; 17 other repositories (mostly Python-only,
plus `SnakeForge` and one TypeScript repo) declare none; 1 remaining repository holds tool
configuration only. Private repositories are anonymized below per the repository hygiene policy.

| Repository | Languages | Declaration | Macro LOC / deps | Conformance test LOC | CI invocation | Notable features used |
| :--- | :--- | :--- | :--- | ---: | :--- | :--- |
| `omnicoach` (public) | Rust | Macros | ~100 LOC, `strum` | 422 (calls `omnicoach` lib) | Local/CI | `owns_external`, 2-level `modules`, `src/bin/`, `VARIANTS` + `AsRefStr` |
| `adfontes` (public) | Rust + PyO3 | Macros | ~98 LOC, **no `strum`** | 397 (line-based) | `uvx omnicoach code` (unpinned) | `owns_external`, 2-level `modules`, `src/bin/`, `all()` + `as_str()` + `AsRef<str>` |
| `cohabity` (public) | Rust + PyO3 | Macros | ~96 LOC, **no `strum`** | 546 (custom Rust lexer) | `uvx omnicoach code` (unpinned) | `owns_external` (incl. `Bin`), 1-level `modules`, `src/bin/`, `all()` + `as_str()` |
| `CrabForge` (public) | Jinja template | Macros | ~99 LOC, `strum` | 334 (line-based) | Provides `rust-ci.yml` (`uvx omnicoach code`) | `owns_external`, `all()` wrapper over `VARIANTS` |
| Private repo A | Python + Rust (2 crates) | `.omnicoach.toml` (×3) | 0 | 0 | Locked `omnicoach` via `uv run` per crate | `transitive-dependencies = false` (all 3), multi-root, `roots = ["main"]`, selective `isolate-children`, 2-level `submodules`, `owns-external` |
| Private repo B | Rust (1 crate) | `.omnicoach.toml` (×1) | 0 | 0 | — (open issue to adopt `CrabForge`) | Multi-root, `roots = ["main"]`, selective `isolate-children`, `owns-external` |

Five concrete problems stand out from the survey:

1. **Macro duplication has already drifted into three variants.** All 4 macro repositories duplicate
   ~96–108 LOC across `src/architecture.rs` and `src/lib.rs`. `adfontes` and `cohabity` both
   independently dropped `strum` to eliminate a transitive dependency, producing three different
   `ArchitectureComponent` APIs (`strum` derives in `omnicoach`/`CrabForge`; `all()` + `as_str()` +
   `AsRef<str>` in `adfontes`; `all()` + `as_str()` without `AsRef<str>` in `cohabity`). `CrabForge`
   still pulls `strum` into every generated crate solely for `ArchitectureComponent`.
2. **Every macro crate leaks two `#[doc(hidden)]` items in `src/lib.rs`.** Both `pub mod architecture;`
   and `#[macro_export] macro_rules! architecture_component` must be exported on the library root so
   `src/bin/<pkg>.rs` and `tests/architecture_conformance.rs` (separate compilation units) can
   resolve `ArchitectureComponent`.
3. **Hand-rolled conformance tests are 3–5× larger than the macros.** In `adfontes` (397 LOC),
   `cohabity` (546 LOC), and `CrabForge` (334 LOC), `omnicoach code` checks intra-crate DAG edges in
   CI, while `tests/architecture_conformance.rs` hand-rolls four remaining checks:
   - catalog → file completeness (every variant has a declaring root file, plus `PascalCase` naming);
   - top-level `src/` module parity;
   - `src/lib.rs` public surface (`#[doc(hidden)]`-only exports on CLI crates);
   - `crates/<pkg>-py` PyO3 bridge manifest and import boundary.
   Because `omnicoach` is not a Rust dev-dependency, `cohabity` implemented a ~250-line custom Rust
   comment/string lexer (with its own unit tests) rather than pulling `ra_ap_syntax` or `syn`.
4. **The macro DSL cannot express features the TOML adopters rely on.** `architecture_config_from_rust_headers`
   ([rust/architecture.rs](../../../src/code_lint/project/rust/architecture.rs#L189-L248)) hardcodes
   `transitive_dependencies: true`, `isolate_children: true`, `source_roots: ["src"]`, and
   `public_exports: None`. Private repo A sets `transitive-dependencies = false` in all three configs
   (1 Python, 2 Rust), and both private repos use multi-root components, `roots = ["main"]`, and
   selective `isolate-children`. Meanwhile, `.omnicoach.toml` yields zero hand-rolled macros, zero
   `src/lib.rs` leaks, and zero conformance-test files—at the cost of losing `rustc` compile-time
   checks and in-file root markers.
5. **Existing documentation assumes the macros exist, without providing them.**
   [README.md](../../../README.md#L179) tells Rust crates they can use `define_architecture!` and
   `architecture_component!(...)` without shipping a crate or reference snippet.

### Existing Tracking

- **No issue in `Kajiih/omnicoach`** currently tracks this (only `#7` and `#10`).
- [ROADMAP.md](../../../ROADMAP.md#L63-L69) (*Standalone Rust crate extraction*) and
  [crate_split_roadmap.md](../crate_split_roadmap.md#L44-L60) track `omni-architecture` /
  `omni-arch` as unprioritized investigation work.
- [ROADMAP.md](../../../ROADMAP.md#L74-L75) separately tracks catalog-to-file completeness in
  `invalid-architecture-component` and a typed Python `architecture.py` module.
- [Kajiih/CrabForge#4](https://github.com/Kajiih/CrabForge/issues/4) proposes evaluating a
  zero-dependency macro-only crate once ≥5 active repos hit sync friction (4 exist today, with a
  5th tracking `CrabForge` adoption).
- [Kajiih/CrabForge#12](https://github.com/Kajiih/CrabForge/issues/12) tracks moving catalog → file
  completeness and `PascalCase` naming into `omnicoach` so `tests/architecture_conformance.rs`
  shrinks to thin packaging-policy checks.
- Note on [crate_split_roadmap.md](../crate_split_roadmap.md#L28-L35) §2.1: splitting `SourceSpan`
  out of `Diagnostic` blocks extracting `L1`–`L3` (or `omni-graph`), **not** `L0` (macros only).

---

## 3. Why "Declaration Alone" Feels Awkward: Coupling Analysis

A Cargo dependency cycle does **not** occur in any extraction boundary where the new crate sits
below `omnicoach`, matching the `crates/tagonomy` precedent ([ADR 013](../decisions/013_tagonomy_crate.md)).
The awkwardness comes from four distinct couplings instead:

```mermaid
flowchart LR
    subgraph MacroOnly["Option B: Macro-Only Crate"]
        direction TB
        C1["Consumer crate\n(e.g. adfontes)"] -->|Cargo dep| M1["arch-macros\n(defines DSL syntax)"]
        O1["omnicoach\n(re-parses token tree)"] -->|Cargo dep| M1
        M1 <-. "unshared DSL grammar\n(silent skip on new clauses)" .-> O1
    end

    subgraph Engine["Option D: Shared Engine Crate"]
        direction TB
        C2["Consumer crate"] -->|"Cargo dep (macros)\n[optional dev-dep: check]"| E2["arch-engine\n(macros + parser + spec + check)"]
        O2["omnicoach\n(8 rules + hook + graph)"] -->|Cargo dep| E2
        E2 --> RA["ra_ap_syntax 0.0.357"]
        O2 --> RA
    end
```

*Figure 2: Neither split creates a Cargo cycle; the macro-only split trades parser coupling for an
unshared DSL grammar contract, while the engine split trades grammar drift for `ra_ap_syntax` and
`ParsedFile` coupling.*

1. **Unshared DSL grammar contract (macro-only):** `define_architecture!` and
   `collect_defined_architecture` ([file_summary.rs](../../../src/code_lint/ast/rust/file_summary.rs#L618-L659))
   are two independent parsers of one DSL (tension with [ADR 012](../decisions/012_module_placement_by_abstraction.md)
   P6). Because `collect_defined_architecture` ignores unrecognized parenthesized clauses (`_ => {}`),
   and `CrabForge`'s `rust-ci.yml` invokes unpinned `uvx omnicoach code` while Cargo pins the macro
   crate in `Cargo.lock`, a version skew between the two can **silently drop** a newly added clause
   (such as `exports` or `private_deps`) without failing.
2. **Conceptual incompleteness on crates.io (macro-only):** A crate that only defines an enum and
   checks its declaration order compiles cleanly when a module imports a forbidden sibling or higher
   component. External-verifier declaration crates are an established pattern (to survey in Phase 2:
   `mutants` for `cargo-mutants`, `spring-modulith-api` for `spring-modulith-test`, `jMolecules`,
   `typing_extensions`), so the question is whether `define_architecture!` fits that pattern when
   `omnicoach` is its sole verifier and the DSL is richer than a single attribute.
3. **Cross-repo bootstrap vs. in-workspace lockstep:** Inside the `omnicoach` workspace (like
   `crates/tagonomy`), macro and parser evolve in the same commit and CI catches drift immediately.
   Spinning the crate into a separate repository introduces a standard bootstrap loop (`omnicoach`
   pins a released version of `arch-crate` while `arch-crate` CI runs `omnicoach`), not a Cargo cycle.
4. **Parser, compile-time, and double-parse coupling (engine extraction):** `ra_ap_syntax` ships
   frequent breaking `0.0.x` releases (`0.0.357` today). If an extracted checker owns `ra_ap_syntax`:
   - consumers enabling it in `[dev-dependencies]` compile `ra_ap_syntax` in every `cargo test` run
     (whereas `uvx omnicoach code` downloads a prebuilt binary);
   - if `omnicoach` and the extracted crate drift on `ra_ap_syntax`, Cargo builds two copies and
     cannot share `SyntaxNode` / `SourceFile` across the boundary—forcing `omnicoach code` and
     `omnicoach hook` to either re-export `ra_ap_syntax` or parse `.rs` files twice;
   - `rust/paths.rs`, `rust/layout.rs`, `foundation/config.rs`, `ArchitectureSpec`, and
     `file_summary.rs` are shared with `omnicoach graph` and other cross-file rules, so extracting
     them requires splitting `SourceSpan` from `Diagnostic` and `ProjectConfig` from `ArchitectureConfig`.

---

## 4. Candidate Extraction Shapes

All five shapes are evaluated neutrally in Phase 2–3 on what differs between them.

| Option | What lives in the new crate / project | Consumer `[dependencies]` | How conformance runs | DSL contract ownership | Scope of change |
| :--- | :--- | :--- | :--- | :--- | :--- |
| **A. No new crate** | Nothing; deprecate/avoid macros for new repos and standardize on `.omnicoach.toml` `[architecture]` (or publish a documented snippet) | None | `omnicoach code` / `hook` | Single schema (`ArchitectureConfig` in `omnicoach`) | Small (docs, `CrabForge`, optional `omnicoach` completeness rule) |
| **B. Declaration-only crate** | Lightweight `macro_rules!` crate (`define_architecture!`, `architecture_component!`, internal `define_submodules!`) | 1 tiny crate (minimal/justified deps) | `omnicoach code` / `hook` (`rustc` checks order + variant typos) | Split: macro in new crate, token parser in `omnicoach` (mitigable via workspace lockstep + strict parser) | Small (~150 LOC crate + parser tests + OIDC publish) |
| **C. Spec + macro (+ DSL parser) crate** | Macros + `ArchitectureSpec` + DSL parser (optionally proc-macro or `macro_rules!` + `ra_ap_syntax`-free parser); no import scanner | 1 tiny crate (0 deps by default; optional `spec` / `parse` feature) | `omnicoach code` / `hook` (reads `ArchitectureSpec` from shared parser) | Single crate owns DSL syntax, `ArchitectureSpec`, and validation | Medium (splits `ArchitectureConfig`/`ArchitectureSpec` + `SourceSpan` from `omnicoach`) |
| **D. Full architecture engine crate** | `C` + Rust (and optionally Python) CST/AST conformance checker behind a feature or companion crate | Tiny default crate; optional `[dev-dependencies]` checker pulling `ra_ap_syntax` | Either `omnicoach code` / `hook` (wrapping the crate) **or** `cargo test` without `omnicoach` | Single crate owns declaration, spec, parser, and checks | Large (splits `SourceSpan`, `FileSource`, `RustLayout`, `RustFileSummary` subset, `ra_ap_syntax` seam) |
| **E. Standalone architecture project** | Separate repo, library crate(s), CLI binary (and possibly Python package), like `tach` | Same as B/C/D | Standalone CLI / `cargo test` (and `omnicoach` either wraps it or drops `Topic::ARCHITECTURE`) | Owned by the new project | Very large (new release pipeline, repo, bootstrap loop, duplicate tool install or `omnicoach` integration) |

*(An orthogonal variant to check under A/B/C is whether Rust projects should also be able to
generate `ArchitectureComponent` from `.omnicoach.toml` via `build.rs` or a proc-macro, or use a
Rust-native module-visibility design like `zoning`.)*

---

## 5. Critical User Journeys

| Journey | What the user does | Acceptance criteria (solution-independent) |
| :--- | :--- | :--- |
| **Declare a Rust architecture** | Adds components, dependencies, `owns_external`, and nested `modules` to a Rust crate (with `src/lib.rs`, `src/bin/<pkg>.rs`, or `src/main.rs`). | Zero copied `macro_rules!` boilerplate across repositories; works under `missing_docs = "deny"`, `clippy::{pedantic,nursery,cargo} = "deny"`, `cargo-deny`, and `cargo-machete`. |
| **Declare a Python or polyglot architecture** | Declares independent per-language architectures in a Python-only or mixed Rust + Python repository (including multi-crate Rust workspaces). | One coherent mental model across languages; both `transitive-dependencies = true` and `false`, multi-root components, and selective sibling isolation remain supported without fighting the tool. |
| **Catch boundary & catalog violations** | Introduces a forbidden import, typo'd component name, missing root file, or unmapped module. | Reported accurately with exact source location in CI and (for `omnicoach` users) in `omnicoach hook` without regressing the hook latency budget; no repository needs a hand-rolled Rust lexer in `tests/architecture_conformance.rs`. |
| **Evolve the architecture DSL** | Adds a new clause or syntax option (e.g., non-transitive edges or `exports`). | Updating the grammar happens in one place (or fails loudly on version mismatch); an older checker never silently ignores a newer declaration clause. |
| **Inspect via `omnicoach graph`** | Runs `omnicoach graph` on a repository with declared architecture. | `Convergent` / `Absent` / `Divergent` Reflexion statuses match conformance checks because both read the same `ArchitectureSpec`. |
| **Adopt without `omnicoach` (to evaluate)** | A Rust crate author discovers the crate on crates.io without knowing `omnicoach`. | Clear documentation and behavior—never silently gives the illusion that imports are enforced when no verifier is configured. |

---

## 6. Goals and Non-Goals

### Goals

1. **Eliminate duplicated architecture boilerplate and drift.** Stop copying `define_architecture!`
   macros and catalog-completeness logic across Rust repositories. *Reason:* 4 copies already
   drifted into 3 APIs, and conformance tests are 334–546 LOC each.
2. **Preserve a single source of truth and explicit dependency direction ([ADR 012](../decisions/012_module_placement_by_abstraction.md)).**
   Every chosen boundary must name which component owns the DSL grammar, the validated model, and
   the conformance check, with zero silent version-skew behavior. *Reason:* prevents recreating the
   macro-vs-parser drift across crates.
3. **Keep consumer `[dependencies]` lightweight—without zero-dependency dogma.** Keep any crate added
   to a downstream library or CLI's normal `[dependencies]` proportional to what it does (and
   compatible with `wasm32-unknown-unknown`, `x86_64-unknown-linux-musl`, `cargo-deny`, and
   `cargo-machete`), while freely using well-chosen dependencies whenever they improve robustness,
   idiomaticity, coherence, or readability (RICR) rather than hand-rolling fragile substitutes.
   *Reason:* two of three downstream macro adopters dropped `strum` because it was heavy relative to
   two tiny methods (`all()` / `as_str()`), yet one of those same repos had to write a ~250-line
   custom Rust lexer because it avoided a real parser dependency in tests.
4. **Decide the Rust macro vs. `.omnicoach.toml` relationship explicitly.** Reconcile the feature
   gap (`transitive-dependencies = false`, multi-root, `roots = ["main"]`, selective
   `isolate-children`) and `src/bin/*.rs` ergonomics. *Reason:* today, half of active Rust crates use
   macros and half use `.omnicoach.toml`.
5. **Ground the boundary decision in SOTA precedent and measurements.** Compare how real ecosystems
   split declaration vs. verification, and measure `ra_ap_syntax` compile/parse costs before
   choosing between Options A–E. *Reason:* avoids premature extraction or an awkward standalone
   package.

### Non-Goals (of This Cycle)

1. **Implementing the extraction or publishing to crates.io in Phase 1–2.** *Reason:* this cycle
   decides *whether* and *what* to extract first.
2. **Moving `omnicoach graph` or `code_lint::ast` wholesale.** *Reason:* tracked separately in
   [crate_split_roadmap.md](../crate_split_roadmap.md) §§3.2, 3.4; only consider the minimal
   seams required by architecture.
3. **Designing a typed Python `architecture.py` runtime package unless Phase 2 shows a need.**
   *Reason:* 0 of 17 Python-only repos declare an architecture today, and the one polyglot Python
   adopter already uses `.omnicoach.toml` cleanly.
4. **Enforcing arbitrary repo-specific packaging rules (e.g., `SKILL.md` frontmatter, PyO3
   `Cargo.toml` fields) inside `omnicoach`'s core `ArchitectureSpec`.** *Reason:* those are
   packaging policies, not intra-crate module DAGs; still evaluate in Phase 2 whether
   `CrabForge#12` (catalog completeness) and cross-crate import checks cover enough of the
   334–546 LOC test files to retire the custom lexer.
5. **Supporting `no_std` unless zero-cost.** *Reason:* zero current consumers target `no_std`
   (though a pure `macro_rules!` crate using `const` + `core` is naturally `no_std`).

---

## 7. Decisions

| ID | Decision | Reason |
| :--- | :--- | :--- |
| **D1: Nested exploration cycle** | Run Understand → References → Design to select among Options A–E before writing crate or extraction code. | The boundary choice (no crate vs. macros vs. spec+parser vs. engine vs. standalone repo) determines whether any crate should exist at all. |
| **D2: Keep one `ArchitectureSpec` model** | Do not fork separate Rust-only and Python-only architecture semantics. | Already validated in [project_linting/03_design.md](../project_linting/03_design.md) §3.2; `omnicoach graph` and the 8 rules rely on one model. |
| **D3: Strict public-repo hygiene** | Keep private repository names, paths, and raw code solely in local scratch artifacts; commit only aggregates and public examples (`omnicoach`, `adfontes`, `cohabity`, `CrabForge`). | `omnicoach` is public while two surveyed adopters are private. |
| **D4: Include workspace-lint & tooling constraints as hard gates** | Any extracted Rust crate must satisfy `edition = "2024"`, `clippy::{pedantic,nursery,cargo} = "deny"`, `missing_docs = "deny"`, `unsafe_code = "deny"`, `RUSTDOCFLAGS=-D warnings --document-private-items`, `cargo-deny`, `cargo-machete`, and `musl`/`wasm32` targets where applicable. | Every downstream `CrabForge` repository enforces these in CI. |
| **D5: Evaluate `CrabForge#12` alongside crate extraction** | Track catalog → file completeness and `PascalCase` naming as part of the comparison, even if implemented in a separate PR/commit. | Removing ~100 LOC of macros while leaving 334–546 LOC of hand-rolled conformance tests solves less than a quarter of the boilerplate. |

---

## 8. Open Questions

| ID | Question | Answered in |
| :--- | :--- | :--- |
| **Q1: Standalone audience & value** | Is there a compelling standalone user (outside `omnicoach`) for an architecture declaration or checker crate, or is the real audience strictly `omnicoach` consumers? | Phase 2 (ecosystem survey) & user validation |
| **Q2: Declaration-only vs. paired-verifier precedent** | How do `mutants` (`cargo-mutants`), `spring-modulith-api`, `jMolecules`, `typing_extensions`, `serde_core`, `tracing`, `zoning`, `cargo-pup`, `archaven`, `tach`, and `import-linter` handle package boundaries, versioning, and avoiding false confidence? | Phase 2 (`02_references.md`) |
| **Q3: Eliminating dual-grammar drift** | If Rust macros stay (Options B–D), can one parser serve both compilation and static checking (e.g., proc-macro sharing a syntax crate vs. `macro_rules!` + `ra_ap_syntax`-free parser vs. strict fail-closed token-tree parsing in `omnicoach` + workspace lockstep), and what is the compile-time cost of each? | Phase 2 & Phase 3 |
| **Q4: Binary target (`src/bin/*.rs`) & `$crate` hygiene** | If `architecture_component!` moves out of the consumer's `src/lib.rs`, `$crate` no longer points to the consumer crate. How should `src/bin/<pkg>.rs` reference `ArchitectureComponent` (1-line wrapper macro, explicit crate/path syntax, or `define_architecture!` helper), and can we avoid `#[doc(hidden)] pub mod architecture` in `src/lib.rs`? | Phase 2 & Phase 3 |
| **Q5: `ra_ap_syntax` cost & version coupling** | What is the exact clean-build compile time and dependency count of `ra_ap_syntax` (vs. `syn` or `ra_ap_rustc_lexer`), and how does Cargo resolver 3 behave with `feature = "check"` in `[dev-dependencies]`? | Phase 2 (measurement) |
| **Q6: Unifying macro vs. TOML capabilities** | Should `define_architecture!` gain parity with `.omnicoach.toml` (`transitive_dependencies = false`, multi-root, `main` root, selective `isolate_children`), or should TOML remain canonical for those cases (or should `omnicoach` offer `build.rs` / codegen from TOML)? | Phase 2 & Phase 3 |
| **Q7: Replacing custom lexers in `tests/architecture_conformance.rs`** | How much of the 334–546 LOC in `adfontes`/`cohabity`/`CrabForge` disappears once `CrabForge#12` lands in `omnicoach` vs. if a checker crate is extracted? What remains (`src/lib.rs` surface, `crates/*-py` boundary)? | Phase 2 (line-by-line breakdown) |

---

## 9. Assumptions to Validate

| ID | Assumption | Why it matters | How it is validated |
| :--- | :--- | :--- | :--- |
| **A1** | The 6 active repositories (4 macro + 2 TOML) plus future `CrabForge` repositories represent the core consumers; no external (non-maintainer) crates currently copy `define_architecture!`. | If external users already copy it from `README.md`, stability and crates.io discoverability weigh higher. | Check crates.io / GitHub search and confirm with the maintainer. |
| **A2** | `cargo-machete` will not falsely flag a macro-only dependency if macros are invoked via qualified paths (`omni_arch::define_architecture!`) or `use omni_arch::...;`. | A false positive would require `[package.metadata.cargo-machete]` ignores in every consumer. | Test directly in Phase 2 spike (and check `cargo-machete` docs). |
| **A3** | Adding `ra_ap_syntax` to a consumer's `[dev-dependencies]` adds noticeable cold compile time (`≥10 s`) and dozens of transitive crates compared to a zero-dep macro crate or `uvx omnicoach code`. | Key factor separating Option D (`cargo test` enforcement) from Options B/C (`omnicoach` CLI enforcement). | Measure directly with `cargo tree` and `cargo check --timings` in Phase 2. |
| **A4** | `omnicoach hook` latency on macro-declared crates (`~30 ms` median on `omnicoach`) must not regress if the engine is extracted behind a crate boundary (no double-parsing `.rs` files). | Constrains Option D/E integration with `omnicoach`. | Audit `ParsedFile` / `RustFileSummary` call sites and measure if Option D is prototyped. |
| **A5** | Idempotent multi-crate publishing works via [scripts/publish_crates.py](../../../scripts/publish_crates.py) for another `crates/*` workspace member, requiring only the one-time manual `0.0.1` publish and crates.io OIDC setup. | Keeps workspace-incubated Options B/C/D low-overhead. | Verify against `crates/tagonomy` and [releasing.md](../releasing.md). |

---

## 10. Phase 2 Plan

Once this Phase 1 document is validated, Phase 2 (`docs/dev/architecture_extraction/02_references.md`)
will execute three targeted tracks:

1. **Primary-source SOTA survey (fetched verbatim via `adfontes` where external):**
   - *Declaration-only vs. paired-verifier crates:* `mutants` (`cargo-mutants`),
     `spring-modulith-api` vs. `spring-modulith-test`, `jMolecules`, `serde_core` / `serde_derive`
     / `serde`, `tracing` / `tracing-subscriber`, `typing_extensions` / `mypy_extensions`.
   - *Rust architecture tools:* `zoning`, `cargo-pup`, `archaven`, `rust_arkitect`, `cargo-modules`
     (re-checking current versions, maintenance, and how they declare + verify architectures).
   - *Polyglot / standalone architecture tools:* `tach` (Gauge), `import-linter`, `ArchUnit`,
     `dependency-cruiser`.
   - *Rust macro/hygiene & parser-sharing patterns:* `macro_rules!` `$crate` mechanics, proc-macro
     compile-time tradeoffs, `build.rs` codegen from TOML, and `ra_ap_syntax` vs. `syn` vs.
     `ra_ap_rustc_lexer` vs. `proc-macro2::TokenStream`.
2. **Internal coupling & line-by-line test audit:**
   - Exact line breakdown of `tests/architecture_conformance.rs` across `CrabForge`, `adfontes`, and
     `cohabity` (DAG/catalog vs. `src/lib.rs` surface vs. PyO3 bridge vs. repo-specific tests).
   - Exact dependency set of `L0`, `L1`, `L2`, and `L3a`/`L3b` inside `omnicoach` (including
     `collect_defined_architecture` and `SourceSpan` / `FileSource` / `Paths` seams).
3. **Throwaway measurements (in scratch, deleted afterward):**
   - `ra_ap_syntax` vs. `syn` vs. `ra_ap_rustc_lexer` transitive crate count and build time.
   - Cargo resolver 3 feature unification check for `[dependencies]` vs. `[dev-dependencies]`.
   - `cargo-machete` detection behavior for macro-only crate invocations.

## References

- [ADR 006: Architectural DAG Specification and Conformance Checking](../decisions/006_architectural_dag_and_conformance.md) — Current `define_architecture!` / `architecture_component!` design and 8-rule conformance contract.
- [ADR 012: Module Placement by Abstraction](../decisions/012_module_placement_by_abstraction.md) — Placement by contract vocabulary (P1–P7) and one derivation per fact (P6).
- [ADR 013: Standalone `tagonomy` Crate](../decisions/013_tagonomy_crate.md) — Workspace-incubation precedent and `publish_crates.py` multi-crate release setup.
- [Crate Split & Workspace Extraction Roadmap](../crate_split_roadmap.md) — Pre-split `SourceSpan` seam (§2.1) and initial `omni-arch` / `omni-graph` boundary notes (§3.1–§3.2).
- [Project-Aware Linting — Phase 3 Design](../project_linting/03_design.md) — Rationale for unifying `.omnicoach.toml` `[architecture]` and Rust macros into one `ArchitectureSpec` and hybrid seeded indexing.
- [ROADMAP.md](../../../ROADMAP.md) — Current unprioritized extraction notes and catalog-completeness follow-up.
- [Releasing a Version](../releasing.md) — Multi-crate workspace publishing and initial crates.io OIDC setup.
- [Kajiih/CrabForge#4](https://github.com/Kajiih/CrabForge/issues/4) — Open issue evaluating extracting `define_architecture!` into a zero-dependency macro-only crate.
- [Kajiih/CrabForge#12](https://github.com/Kajiih/CrabForge/issues/12) — Open issue moving DAG and catalog-completeness checks into `omnicoach`.

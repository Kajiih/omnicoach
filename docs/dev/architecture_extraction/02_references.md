# Architecture Extraction — Phase 2: References and Measurements

> Phase 2 (Gather Resources and Reference) of the architecture-extraction exploration cycle.
> Answers [01_understand.md](01_understand.md)'s open questions (`Q1`–`Q7`) and assumptions
> (`A1`–`A5`) using primary-source SOTA surveys (verified 2026-12-17), an internal line-by-line
> coupling and test breakdown, and offline Rust 1.100.1 measurements.
>
> **Provenance labels:** `adfontes-verified` = full primary source fetched and read verbatim;
> `METADATA_ONLY` = DOI bibliographic metadata/abstract only (no legal open-access full text; no
> claims beyond metadata/abstract); `search_web-only` = web-search summary only.

## TL;DR

- **Zero of 12 surveyed Rust architecture tools require a normal `[dependencies]` crate to declare
  architecture.** Every tool uses either a standalone CLI + config/DSL file or a
  `[dev-dependencies]` test builder; `layered-crate` migrated *away* from a proc-macro crate
  (`0.2.0`) to a standalone CLI (`0.3.0`). External demand for Rust architecture-rule crates is
  small (0–104 `docs.rs`-cached GitHub stars across 9 rule tools, vs. 1,297 for `cargo-modules` and
  2,526 for `cargo-deny`, both CLI-only).
- **Single-verifier splits stay in one workspace to isolate heavy internals—and cannot prevent
  false confidence on assertions alone.** `mutants` (`0.0.5`, 48-line proc-macro) splits from
  `cargo-mutants` (`27.1.0`), and `spring-modulith-api` splits from `-core`/`-test`, purely to keep
  analyzers off consumer compile graphs. Unlike `mutants` (suppressions), architecture declarations
  are *invariants*: skipping the verifier looks identical to passing. Rust's `#![register_tool]`
  (RFC 3808, accepted June 2026) remains nightly-only (`rust-lang/rust#66079` open).
- **Extracting a `ra_ap_syntax`-backed checker is expensive and version-hostile for consumers.**
  Cold `cargo build` (Rust 1.100.1) measures **0.28 s** (0 deps) for a plain `macro_rules!` crate,
  **5.34 s** (7 deps) for `strum` derive, **9.15 s** (32 deps) for `ra_ap_syntax`, **19.18 s**
  (62 deps) for the full Rust checker dependency set, and **24.88 s** (76 deps) for
  `ruff_python_parser`. Both `ra_ap_syntax` (weekly `0.0.x`, MSRV `1.98`) and `ra-ap-rustc_lexer`
  (weekly `0.x`) carry **no SemVer stability guarantees**.
- **Rust's visibility and `macro_rules!` rules impose two hard constraints.** First, `src/lib.rs`,
  `src/bin/*.rs`, and `tests/*.rs` are separate crates and Rust has no `pub(package)`, so any
  cross-target macro reference to `ArchitectureComponent` forces `#[doc(hidden)] pub` on
  `src/lib.rs` (stable `decl_macro` remains open). Second, `$$` (`macro_metavar_expr`) is still
  unstable, and `$d crate` in a cross-crate macro-defining macro still resolves to the *defining*
  crate (`rust-lang/rust#99035`, `#151175`), not the consumer crate.
- **Catalog completeness removes only 17–27% of downstream conformance tests.** Exact line counts
  show `CrabForge#12` removes 85–93 LOC per repo; the remaining 240–450 LOC covers `src/lib.rs`
  surface guards, PyO3 bridge checks, repo-specific tests, and (in `cohabity`) a 225-LOC custom
  Rust comment/string lexer—whereas `syn` v2 (`parsing`-only) compiles in 2.01 s (3 deps).

---

## 1. Cold Compile Time vs. Dependency Footprint (Measured)

Figure 1 summarizes cold offline `cargo check --lib` and `cargo build --lib` wall times against
transitive non-dev crate counts (`CARGO_INCREMENTAL=0`, `rustc 1.100.1`, fresh target directory per
case, pinned to `omnicoach`'s `Cargo.lock`).

```mermaid
xychart-beta
    title "Full Rust checker deps add 19.2 s cold build vs. 0.3 s empty (cargo build --lib)"
    x-axis ["empty (0)", "rustc_lexer (4)", "proc-macro2 (2)", "syn2-parse (3)", "syn2-def (4)", "toml (7)", "strum (7)", "spec (22)", "ra_syntax (32)", "rust-chk (62)", "ruff-py (76)"]
    y-axis "Cold build seconds" 0 --> 26
    bar [0.28, 1.00, 1.44, 2.01, 4.22, 4.79, 5.34, 9.16, 9.15, 19.18, 24.88]
```

*Figure 1: Cold `cargo build --lib` (including codegen, matching what `cargo test` builds) grows from
0.28 s for an empty crate to 9.15 s for `ra_ap_syntax`, 19.18 s for the Rust checker set, and
24.88 s for `ruff_python_parser`. Numbers in parentheses are transitive non-dev crate counts.*

Exact measurements (including `cargo check --lib`, which skips codegen for normal libraries but
still compiles proc-macros such as `strum_macros` and `serde_derive` for the host):

| Dependency set | Pinned crate(s) | Transitive non-dev deps | Cold `cargo check` | Cold `cargo build` |
| :--- | :--- | ---: | ---: | ---: |
| `empty` | — | 0 | 0.34 s | 0.28 s |
| `path-clean` | `1.0.1` | 1 | 0.45 s | — |
| `ra-ap-rustc_lexer` | `0.166.0` | 4 | 0.79 s | 1.00 s |
| `proc-macro2` | `1.0.107` | 2 | 1.33 s | 1.44 s |
| `syn2_parsing_only` | `syn 2.0.119` (`parsing`) | 3 | 1.44 s | 2.01 s |
| `syn2_default` | `syn 2.0.119` (default) | 4 | 2.67 s | 4.22 s |
| `serde_core` | `1.0.230` | 1 | 2.86 s | — |
| `toml` | `1.1.6+spec-1.1.0` | 7 | 4.24 s | 4.79 s |
| `strum_derive` | `strum 0.28.0` (`derive`) | 7 | 6.50 s | 5.34 s |
| `spec_set` | `serde[derive]`, `toml`, `globset`, `thiserror` | 22 | 7.98 s | 9.16 s |
| `ra_ap_syntax` | `0.0.357` | 32 | 5.16 s | 9.15 s |
| `rust_checker_set` | `ra_ap_syntax`, `spec_set`, `ignore`, `rayon`, `path-clean`, `line-index` | 62 | 9.00 s | 19.18 s |
| `ruff_python_parser` | `0.0.16` | 76 | 18.80 s | 24.88 s |

*Note:* `syn 3.0.5` also resolves to 4 crates (`syn`, `proc-macro2`, `quote`, `unicode-ident`) in
`omnicoach`'s lockfile. `ra_ap_syntax` appears faster than `strum_derive` under `cargo check`
(5.16 s vs. 6.50 s) because `strum_macros` executes full host codegen during `check`, whereas under
`cargo build` (and `cargo test`), `ra_ap_syntax` climbs to 9.15 s and the full Rust checker set to
19.18 s.

---

## 2. Internal Audit: Test Breakdown & Coupling Footprint

### 2.1 Line-by-Line Breakdown of `tests/architecture_conformance.rs` (`Q7`)

Only public repositories are listed. The two private TOML-based repositories have **0 LOC** of
architecture conformance tests.

| Category | `CrabForge` template | `adfontes` | `cohabity` | `omnicoach` |
| :--- | ---: | ---: | ---: | ---: |
| Catalog → file completeness & naming (`CrabForge#12`) | 91 (27%) | 85 (21%) | 93 (17%) | 70 (17%) |
| `src/lib.rs` public surface & `#[macro_export]` | 96 (29%) | 85 (21%) | 94 (17%) | — |
| PyO3 bridge manifest & import boundary | 121 (36%) | 121 (30%) | 115 (21%) | — |
| Custom Rust comment/string lexer + unit tests | — | — | 225 (41%) | — |
| Running 8 `Topic::ARCHITECTURE` rules + harness | — | — | — | 56 (13%) |
| Repo-specific checks (`SKILL.md`, lang isolation, `pub` liveness) | — | 86 (22%) | — | 261 (62%) |
| Header, imports, tiny helpers, blank/Jinja lines | 26 (8%) | 20 (5%) | 19 (3%) | 35 (8%) |
| **Total LOC** | **334** | **397** | **546** | **422** |

**Takeaways:**

- Moving catalog → file completeness into `omnicoach` (`CrabForge#12`) removes **85–93 LOC**
  (17–27%) from each `CrabForge`-based repo and **70 LOC** (17%) from `omnicoach`, **and** removes
  the last caller of `ArchitectureComponent::all()` / `as_str()` in all four repositories.
- The largest single duplicated block in `cohabity` (225 LOC, 41%) is a hand-rolled Rust
  comment/string lexer written only to avoid adding a parser dependency in `[dev-dependencies]`.
  Similarly, `adfontes` and `CrabForge` duplicate an ~85-LOC line-based TOML scanner while
  `cohabity` replaces it with 15 LOC using the `toml` crate.

### 2.2 Internal Coupling of Layers `L0`–`L3` (`A4`)

- **L0 (`src/architecture.rs`, `src/lib.rs`):** ~100 LOC of macros; depends only on `strum` (4
  derives, of which only `VARIANTS` and `AsRefStr` are called, solely in
  `tests/architecture_conformance.rs`).
- **L1 (`src/code_lint/ast/rust/file_summary.rs`, 801 prod / 231 test LOC):** Imports
  `ra_ap_syntax`, `ParsedFile`, `AstNode`, `SourceSpan` (from `Diagnostic`),
  `ast::imports::{ResolvedName, resolve_name}`, and five sibling `ast::rust` helpers (`attributes`,
  `names`, `test_analysis`, `tree`, `trivia`). `collect_defined_architecture` (lines 618–659)
  silently drops unrecognized parenthesized clauses via `_ => {}`.
  `macro_call_terminal_name` ([names.rs](../../../src/code_lint/ast/rust/names.rs#L19-L25)) and
  `has_rust_architecture_macro_candidate` ([index.rs](../../../src/code_lint/project/rust/index.rs#L362-L365))
  already match qualified paths such as `omnicoach_arch::define_architecture!`. However,
  `record_architecture_component` ([file_summary.rs](../../../src/code_lint/ast/rust/file_summary.rs#L388-L401))
  joins the raw macro argument text verbatim (`app::Bin` would not match `Bin` without taking the
  terminal `::` segment).
- **L2 (`foundation/architecture.rs` 745 prod LOC, `foundation/config.rs` 459 prod LOC,
  `foundation/source.rs` 280+ prod LOC, `paths.rs` 85 prod LOC):** Coupled to `SourceSpan` (from
  `Diagnostic`), `ContextConfig` (shares `foundation/config.rs` with `ArchitectureConfig`),
  `serde`, `toml`, `globset`, `thiserror`, `ignore`, and `path-clean`.
- **L3a (`rust/architecture.rs` 668 prod LOC, `rust/paths.rs` 256 prod LOC, `rust/layout.rs` 129
  prod LOC, `rust/index.rs` 366 prod LOC):** Coupled to `ParsedFile`, `RustFileSummary`,
  `SourceSpan`, `FileSource`, `serde`, `toml`, and `rayon`. `rust/paths.rs`, `rust/layout.rs`, and
  `rust/index.rs` are also used by `rust/facts.rs` (`omnicoach graph`).
- **L3b (`python/architecture.rs` 658 prod LOC):** Shares `ArchitectureSpec` and `FileSource`, plus
  `python/{paths,layout,index}.rs` (used by `uninherited-protocol` and docstring rules) and
  `ruff_python_ast`.
- **L4 (`src/code_lint/rules/`):** The 8 `Topic::ARCHITECTURE` rules are thin adapters (1,137 prod
  LOC / 2,492 total LOC across 8 files) calling `project.file_architecture_findings(file, path)`.
  `CodeLintGraph` reads `ArchitectureSpec` indirectly via `ProjectFacts::build`
  ([foundation/facts.rs](../../../src/code_lint/project/foundation/facts.rs#L42-L116)) and never
  imports `architecture.rs` directly.
- **Double-parse risk (`A4`):** `ProjectIndex::seed_from_parsed` and `RustIndex` reuse the
  `ParsedFile` already built by single-file lint rules. Extracting an opaque checker that parses
  `&str` with its own `ra_ap_syntax` would either double-parse every `.rs` file or force
  re-exporting/exact-matching an unstable `0.0.x` `ra_ap_syntax` type across the crate boundary
  (only avoidable by sharing the same workspace `ra_ap_syntax` version or passing pre-extracted
  `RustFileSummary` structs).

---

## 3. SOTA Survey: Declaration-Only vs. Paired-Verifier Splits (`Q2`)

All entries below are `adfontes-verified` against upstream manifests, source code, and official
docs on 2026-12-17.

| System | Declaration artifact | Verifier artifact(s) | Consumer deps of declaration | Contract mechanism | Skew protection | False-confidence behavior |
| :--- | :--- | :--- | :--- | :--- | :--- | :--- |
| **`mutants` / `cargo-mutants`** | `mutants` `0.0.5` (`proc-macro = true`, 48 LOC no-ops) | `cargo-mutants` `27.1.0` CLI (same workspace) | 0 crates (`proc_macro` stdlib); `[dependencies]` | Syntactic `syn` path match (no shared parser) | None (independent versions; docstrings drifted) | Hard error on bad `exclude_re` only when CLI runs; *suppression*, not invariant |
| **Spring Modulith** | `spring-modulith-api` (`compile`) | `-core` (`runtime`), `-test` (`test`), `-runtime` | `jspecify` (+ 3 optional Spring deps) | Shared `RUNTIME`-retained `@ApplicationModule` bytecode type | Monorepo lockstep `${project.version}` + `spring-modulith-bom` | Requires test calling `.verify()` or opt-in startup verifier (default `false`) |
| **jMolecules** | `jstereotype`, `jmolecules-architecture/*`, `jmolecules-ddd` (repo 1) | `jmolecules-archunit` (repo 2), jQAssistant, Spring Modulith | 0 (or `jstereotype` only); `compile` | Shared `RUNTIME`-retained annotation classes (plus optional generic interfaces) | Separate repo trains paired by CalVer `jmolecules-bom` (repo 3) | Annotations do not self-verify; optional `jmolecules-ddd` interfaces enlist `javac` |
| **Serde (`serde_core`)** | `serde_core` `1.0.230` (traits), `serde` (facade) | `serde_derive` `1.0.230` + format crates | 0 on `serde_core`; `serde` defaults to `std` only | Shared private `serde::__private` contract | Exact `=1.0.230` + inert `[target.'cfg(any())'.dependencies]` | Compile-fails deriving against `serde_core` (`__require_serde_not_serde_core!`) |
| **Tracing** | `tracing-core` `0.1.37`, `tracing` `0.1.45` | `tracing-subscriber` `0.3.24` + many 3P backends | 0 on `tracing-core`; `pin-project-lite` + default `tracing-attributes` | Shared Rust trait/dispatcher ABI | Independent SemVer anchored on stable `tracing-core` `0.1.x` | Silently drops events without a subscriber (visible at runtime) |
| **`typing_extensions` / `mypy_extensions`** | Runtime Python module (no-op shims) | `mypy`, `pyright`, `mypyc` | 0 third-party deps; runtime dep | Dual: runtime no-ops vs. bundled `typeshed` stubs | SemVer + lower-bound pins in `mypy` | Runtime enforces nothing; verifier must run in CI |
| **Rust `tool_attributes` / `register_tool`** | None (built-in prelude or `#![register_tool]`) | `clippy`, `rustfmt`, `diagnostic`, `miri`, `rust_analyzer` | 0 | Syntactic convention (inert path) | None in `rustc`; tool must flag unknowns | `rustc` silently accepts `#[tool::anything]` when tool is absent |

**Key structural lessons:**

1. **Single-verifier vs. multi-verifier motivation:** `tracing-core` and `jMolecules` maintain
   ultra-stable separate declaration artifacts because *many* independent verifiers share them.
   `mutants` and `spring-modulith-api` still split for a *single* verifier purely to keep heavy
   analyzers (`syn`, `archunit`) off consumers' compile graphs—and both keep the pair in **one
   repository/workspace**.
2. **Suppression vs. assertion asymmetry:** In `mutants`, annotations *relax* checks; in `tracing`,
   missing subscribers produce visibly empty logs. Architecture declarations *assert* invariants, so
   an unrun verifier is indistinguishable from a passing check.
3. **External-CLI lockstep gap:** `serde_core`'s `[target.'cfg(any())'.dependencies]` exact-pin
   trick and Spring Modulith's BOM only work when both sides are resolved by the same package
   manager. A Cargo crate paired with an external CLI (`uvx omnicoach`) cannot use Cargo lockstep;
   the verifier must fail closed on unknown clauses instead. (Even `mutants` `0.0.5` added
   `exclude_re` before `cargo-mutants` `27.1.0` recognized it, so older CLIs silently ignored it.)
4. **`#![register_tool]` is not yet available on stable Rust:** RFC 3808
   (`#![register_{attribute,lint}_tool]`) was accepted on 2026-06-10, but tracking issue
   `rust-lang/rust#66079` remains **open** as of 2026-12-17. RFC 3808 explicitly warns against
   `#[cfg_attr(tool, attr)]` workarounds and records the lang team's concern that `register_*_tool`
   can mislead users into thinking `rustc` runs the tool. (It also notes: reserve the primary crate
   name for a library if shipping a CLI alongside it, e.g., `kani-verifier` vs. `kani`.)
5. **`cargo-machete` `0.10.1` detects standard macro-only crates (`A2`):** Verified directly in
   `src/search_unused.rs` (lines 131–158): `foo::bar!`, `#[foo::bar]`, `use foo::bar;`, and
   `#[macro_use] extern crate foo;` are all matched via regex (normalizing `-` → `_` without
   `--with-metadata`). False positives occur only when a dependency is referenced solely inside
   *another* crate's macro expansion or when `[lib] name` diverges from the package name.
   `[dev-dependencies]` are skipped unless `--with-metadata` is passed.

---

## 4. SOTA Survey: Rust & Polyglot Architecture Tools (`Q1`)

### 4.1 Rust Ecosystem (12 Tools, `adfontes-verified`)

| Tool | Version (date) | `docs.rs` stars | Declaration | Parser / engine | Consumer dep | Splits crates? |
| :--- | :--- | ---: | :--- | :--- | :--- | :--- |
| `cargo-deny` | `0.22.3` (2026-12) | 2,526 | `deny.toml` (crate-level only) | `krates` / `cargo_metadata` | CLI-only | No |
| `cargo-modules` | `0.28.0` (2026-10) | 1,297 | CLI flags (`--acyclic`, `orphans`) | Full `ra_ap_* =0.0.358` (MSRV `1.98`) | CLI-only | No |
| `archunit` (ArchUnitRust) | `0.0.9` (2026-12) | 104 | Rust fluent DSL in `tests/` + PlantUML | `syn 2` + `cargo_metadata` (MSRV `1.85`) | `[dev-dependencies]` | No |
| `cargo_pup` | `0.1.9` (2026-10) | 71 | `pup.ron` or Rust builder in `tests/` | `rustc_private` (pinned nightly) | CLI or `[dev-deps]` | Yes (4 crates: config vs. `rustc_private`) |
| `rust_arkitect` | `0.3.7` (2025-01) | 30 | Rust fluent DSL in `tests/` | `syn 2` + `toml` | `[dev-dependencies]` | No |
| `arch_test` (orig. / fork) | `0.1.5` / `0.2.6` | 16 / 1 | `architecture.json` or Rust struct | `ra_ap_syntax` (`^0.0.348` fork) | CLI or `[dev-deps]` | Yes (2 crates: core vs. CLI) |
| `arch-lint` | `0.12.0` (2026-12) | 9 | `arch-lint.toml` + optional `#[allow]` | `syn 2` + Tree-sitter (MSRV `1.88`) | CLI, `[dev-deps]`, or attr macro | Yes (6 crates) |
| `archaven` | `1.1.0` (2026-06) | 4 | Rust fluent DSL in `tests/` | `syn 2` + `walkdir` + `globset` (MSRV `1.76`) | `[dev-dependencies]` | No |
| `cargo-bylaw` / `bylaw` | `0.1.0` / `0.1.1` | 3 | `bylaw.toml` or Rust DSL in `tests/` | Full `ra_ap_* =0.0.347` (MSRV `1.95`) | CLI or `[dev-deps]` | Yes (5 crates: core/cfg vs. `ra_ap_*`) |
| `cargo-strata` | `0.5.2` (2026-12) | 3 | `strata.toml` | `syn 2` + `cargo_metadata` | CLI-only | No |
| `layered-crate` | `0.4.7` (2026-11) | 3 | `Layerfile.toml` | Splits temp crates + `cargo check` | CLI-only (was proc-macro in `0.2.0`) | No |
| `zoning` | `2.0.0` (2026-11) | 0 | `.zone` DSL (Zig, Python, Rust) | `syn 3` + `cargo metadata` (MSRV `1.88`) | CLI-only (+ PyPI wheel, LSP) | No |

**Takeaways:**

- **Universal zero-runtime-dep norm:** None of the 12 tools uses a production `[dependencies]`
  crate for architecture declaration, and none uses a `macro_rules!` declaration like
  `define_architecture!`. `layered-crate` dropped its proc-macro crate in `0.3.0` to become a
  standalone CLI.
- **When Rust tools split, they isolate compiler/analyzer weight—not macros:** `cargo_pup` isolates
  `rustc_private`, `cargo-bylaw` isolates exact-pinned `ra_ap_* =0.0.347`. `syn`-based single-crate
  tools (`archunit`, `archaven`, `rust_arkitect`, `zoning`) do not split because `syn` is small and
  SemVer-stable.
- **Note on `cargo-deny`:** `cargo-deny`'s `deny = [{ crate = "...", wrappers = ["..."] }]` solves
  crate-level external wrapping in workspaces (and already runs in `CrabForge/rust-ci.yml`), though
  it does not inspect intra-crate Rust modules or `use` paths.

### 4.2 Polyglot & Non-Rust Tools (`adfontes-verified`; star counts `search_web-only` except `import-linter`)

- **`tach` `0.35.3`** (now `tach-org/tach`, ~2.9k+ stars): **Python only** (written in Rust with
  `pyo3` + `ruff_python_*`, `maturin` PyPI wheel, `tach.toml`, `exact = true` flags unused declared
  deps). Does not support Rust (`crates.io/crates/tach` is an unrelated system monitor).
- **`import-linter` `2.17`** (`1.3k` stars, `adfontes-verified`): standalone Python CLI over
  `grimp`, config in INI/TOML.
- **`ArchUnit` `1.5.1`** (~4,000+ stars): JVM test library (`<scope>test</scope>`), fluent DSL +
  optional `@AppModule` on `package-info.java` + PlantUML diagrams + auto-shrinking
  `FreezingArchRule`.
- **`dependency-cruiser` `18.9.1`** (~7,500+ stars) and **`Deptrac` `4.7.3`** (~3,100+ stars):
  standalone dev CLIs driven by config files that feed both CI checks and diagram generators.

### 4.3 Name Availability & External Adoption (`A1`)

- **Crates.io sparse index (`index.crates.io`, `adfontes-verified`):** `omni-arch`,
  `omni-architecture`, `omnicoach-arch`, `arch-dag`, and `mod-dag` all returned **HTTP 404** for
  both hyphen and underscore spellings (10/10 lookups; control `omnicoach` returned HTTP 200).
- **External public adoption (`search_web-only`):** 0 non-`Kajiih` public repositories matched
  across 6 targeted queries for `omnicoach` + `define_architecture!`.

---

## 5. Rust Macro Hygiene, Parser Sharing & Cargo Resolver (`Q3`, `Q4`, `Q5`)

### 5.1 `macro_rules!` Hygiene and Cross-Target Visibility (`Q4`)

Verified against the Rust Reference (1.100.1), Rust tracking issues, and our local spike:

- **Separate-crate targets & no `pub(package)`:** `src/lib.rs`, `src/bin/<pkg>.rs`, and
  `tests/*.rs` compile as separate crates. `$crate` resolves to the defining crate's root and does
  **not** bypass visibility. Rust has only `pub`, `pub(crate)`, `pub(self)`, `pub(super)`, and
  `pub(in SimplePath)` (`decl_macro` / `#39412` remains unstable as of 2026-12-11). Therefore, any
  crate whose `src/bin/<pkg>.rs` or `tests/*.rs` references `ArchitectureComponent` **must** expose
  `#[doc(hidden)] pub mod architecture;` in `src/lib.rs` (only pure-`lib` crates using inline
  `#[cfg(test)]` tests can use `pub(crate)`).
- **`$$` is still unstable, and `$d crate` resolves to the wrong crate:** `macro_metavar_expr`
  (`$$`) was reverted in Rust 1.63 (`#99435`) and remains unstable on Rust 1.100.1 (`E0658`,
  confirmed in spike; `#83527` open). Worse, in a cross-crate macro-defining macro, `rustc` attaches
  `kw::DollarCrate` to the span of the `crate` token (`#99035`, `#151175` open), so `$crate`,
  `$$crate`, and `$d crate` all resolve to the macro crate `A`, not consumer `B`.
- **Cleanest cross-target `macro_rules!` call (verified in spike):**
  - Inside `src/lib.rs` / `src/*.rs` (or single-bin `src/main.rs`):
    `omnicoach_arch::architecture_component!(Codec);` (expands using `crate::architecture::ArchitectureComponent`).
  - Inside `src/bin/<pkg>.rs`:
    `omnicoach_arch::architecture_component!(my_pkg::Bin);` (expands using `::my_pkg::architecture::ArchitectureComponent`).
  - This eliminates the `#[macro_export] macro_rules! architecture_component` boilerplate from
    `src/lib.rs` completely (leaving only `#[doc(hidden)] pub mod architecture;`), avoids `$d $krate`
    tricks, and passed `clippy::{pedantic,nursery}`, `missing_docs`, `dead_code`,
    `unused_qualifications`, `unsafe_code`, and `cargo doc --no-deps --document-private-items` with
    `RUSTDOCFLAGS=-D warnings` in our spike. (It requires a small update to
    `record_architecture_component` so `my_pkg::Bin` resolves to `Bin`.)

### 5.2 Single-Grammar Parser Sharing & `ra_ap_*` Stability (`Q3`, `Q5`)

- **`ra_ap_syntax` has no SemVer guarantees (`adfontes-verified`):** `rust-analyzer` publishes
  weekly via `autopublish.yaml` as `0.0.$(($RUN_NUMBER + 133))` with `--exact` inter-crate pins
  (workspace `rust-version = "1.98"`). Cargo treats every `0.0.x` bump as SemVer-incompatible, so
  mismatched versions compile twice and never unify.
- **`ra-ap-rustc_lexer` also has no stability guarantees:** Auto-published weekly as `0.x` from
  `compiler/rustc_lexer`.
- **Single-grammar alternatives (ranked by consumer footprint):**
  1. `macro_rules!` + fail-closed parser + workspace contract test (0 deps, 0.28 s; no host code
     execution; dual syntax in repo, caught by workspace tests + strict parser).
  2. `proc-macro` + shared `foo-syntax` crate over `proc-macro2` (`1.0.107`, 2 deps, 1.44 s, MSRV
     `1.71`, SemVer-stable — the `darling` 3-crate split, or `serde_derive`/`serde_derive_internals`
     `#[path]` sharing; note `venial` panics on invalid input and only parses Rust declarations).
  3. `build.rs` + `include!` from `.omnicoach.toml` sharing `toml` (7 deps, 4.79 s in
     `[build-dependencies]`; `include_str!` alone cannot emit Rust items).

### 5.3 Cargo Resolver 2/3 Feature Unification (`Q5`, Verified in Spike & Cargo Book)

- Resolver 3 (Rust 2024 default) keeps Resolver 2's feature unification and only switches
  `incompatible-rust-versions` to `fallback`. (Virtual workspaces default to Resolver 1 unless
  `resolver = "2"`/`"3"` is set explicitly.)
- Confirmed in our local spike:
  - `cargo build` (normal edges): `[dev-dependencies]` `check` is **not** enabled (`arch [default]`).
  - `cargo test` / `cargo clippy --all-targets`: `check` **is** enabled and unified (`arch [check,default]`), pulling `ra_ap_syntax` into every `cargo test` run (including `--lib` and single-test filters).
  - Multi-member workspace build (`cargo build --workspace`) where peer `X` enables `check` in
    `[dependencies]`: `check` unifies onto `Y` too (separate `cargo build -p Y` stays isolated).
- **Consequence:** If a checker crate were ever shipped, it should be a **separate crate** (e.g.,
  `omnicoach-arch-check`) rather than a `check` feature on `omnicoach-arch`, avoiding `--all-features`
  activation, `cargo build`↔`cargo test` feature-flip rebuilds, and workspace unification surprises.

---

## 6. Academic Context

- **Baabad et al. (2020, `adfontes-verified`, full PDF):** SLR of 74 primary studies distinguishes
  *erosion* (code violates predefined constraints) from *drift* (decisions absent from the intended
  architecture). The top three causes of degradation are rapid evolution (19.77%), frequent changes
  (18.6%), and **lack of developer awareness (12.79%)**; violations recur when rules are not
  explicitly defined and enforced as part of the system's principles.
- **Murphy, Notkin & Sullivan (1995, 2001, `METADATA_ONLY`):** From abstracts, Reflexion Models
  compare a high-level model + mapping against a source model to summarize where design and
  implementation agree and drift apart over time.
- **Pruijt et al. (2016/2017, `METADATA_ONLY`):** From abstract, across 10 static ACC tools, mean
  dependency recall was 77% on a custom Java benchmark (34 dependency types) and 72% on FreeMind—
  highlighting that the parser/extractor itself is a core accuracy bottleneck (reinforcing reusing
  `omnicoach`'s CST extractor rather than naive line/regex scanners).

---

## 7. Summary of Resolved Questions & Assumptions

| ID | Verdict | Key evidence |
| :--- | :--- | :--- |
| **A1** | **Validated** | 0 non-`Kajiih` public mentions; 6 active maintainer repos; 5/5 candidate crate names 404 on `index.crates.io`. |
| **A2** | **Validated** | `cargo-machete` `0.10.1` matches `foo::bar!`, `use foo::bar;`, `#[foo::bar]`, and `#[macro_use] extern crate foo;`. |
| **A3** | **Validated (nuanced)** | `ra_ap_syntax` is 9.15 s / 32 deps; full Rust checker set is 19.18 s / 62 deps (`cargo build`); `strum` is 5.34 s / 7 deps. |
| **A4** | **Confirmed structurally** | `RustFileSummary` couples tightly to `ParsedFile` and `ra_ap_syntax`; opaque cross-crate parsing risks double-parsing. |
| **A5** | **Validated** | `scripts/publish_crates.py` already publishes multiple workspace crates idempotently; one-time manual `0.0.1` + OIDC needed. |
| **Q1** | **No strong standalone demand** | All 9 Rust rule crates have 0–104 stars; 12/12 Rust tools avoid production `[dependencies]`. Real audience is `omnicoach` users. |
| **Q2** | **Monorepo single-verifier split** | `mutants` and `spring-modulith-api` justify in-repo isolation for heavy analyzers; assertions (unlike suppressions) need explicit non-enforcement warnings and fail-closed parsing. |
| **Q3** | **Three viable options** | `macro_rules!` + fail-closed parser + workspace test (0.28 s), `proc-macro2` shared syntax crate (1.44 s, 3 crates), or TOML-only (0 deps). `ra_ap_syntax` & `ra-ap-rustc_lexer` are unstable. |
| **Q4** | **Solved with `pkg::Bin` (pub leak unavoidable if bin calls it)** | `omnicoach_arch::architecture_component!(pkg::Bin)` removes `#[macro_export]` from `src/lib.rs`; `#[doc(hidden)] pub mod architecture;` remains required on stable Rust. |
| **Q5** | **Separate crate if checker ever ships** | Avoids `cargo build`↔`cargo test` feature-flip rebuilds and `--all-features` pulling `ra_ap_syntax`. |
| **Q6** | **Carried to Phase 3** | TOML already supports `transitive-dependencies = false`, multi-root, `main`, selective `isolate-children`, and avoids the ~30 ms hook scan. |
| **Q7** | **Quantified** | `CrabForge#12` removes 85–93 LOC (17–27%); `src/lib.rs` + PyO3 + `cohabity`'s 225-LOC custom lexer make up the rest. |

## References

### Declaration-Verifier Splits & Tooling (`adfontes-verified`)

- `cargo-mutants` & `mutants` (`0.0.5` / `27.1.0`): [mutants_attrs/src/lib.rs](https://github.com/sourcefrog/cargo-mutants/blob/main/mutants_attrs/src/lib.rs), [src/visit.rs](https://github.com/sourcefrog/cargo-mutants/blob/main/src/visit.rs), [book/src/attrs.md](https://github.com/sourcefrog/cargo-mutants/blob/main/book/src/attrs.md) — Workspace-paired, zero-dep proc-macro attribute crate parsed syntactically by an external CLI.
- Spring Modulith (`2.2.0` / `2.3.0-SNAPSHOT`): [Verification Reference](https://docs.spring.io/spring-modulith/reference/verification.html), [spring-modulith-api/pom.xml](https://github.com/spring-projects/spring-modulith/blob/main/spring-modulith-api/pom.xml), [spring-modulith-bom/pom.xml](https://github.com/spring-projects/spring-modulith/blob/main/spring-modulith-bom/pom.xml) — Lockstep monorepo split between `compile`-scope API and `runtime`/`test`-scope verifier.
- jMolecules: [xmolecules/jmolecules](https://github.com/xmolecules/jmolecules/blob/main/readme.adoc), [jmolecules-archunit](https://github.com/xmolecules/jmolecules-integrations/blob/main/jmolecules-archunit/readme.adoc), [jmolecules-bom](https://github.com/xmolecules/jmolecules-bom/blob/main/pom.xml) — Multi-verifier declaration artifacts coordinated by a CalVer BOM.
- Serde (`1.0.230`): [serde_core/README.md](https://github.com/serde-rs/serde/blob/master/serde_core/README.md), [serde_core/Cargo.toml](https://github.com/serde-rs/serde/blob/master/serde_core/Cargo.toml) — `cfg(any())` exact-pin lockstep and trait/derive split.
- Tracing (`0.1.37` / `0.3.24`): [tracing-core/README.md](https://github.com/tokio-rs/tracing/blob/main/tracing-core/README.md), [tracing/README.md](https://github.com/tokio-rs/tracing/blob/main/README.md) — Many-subscriber facade ABI split.
- Python typing extensions: [typing_extensions](https://github.com/python/typing_extensions/blob/main/README.md), [mypy_extensions.py](https://github.com/python/mypy_extensions/blob/master/mypy_extensions.py) — Zero-dep runtime no-ops checked by external static analyzers.
- Rust tool attributes: [RFC 2103](https://github.com/rust-lang/rfcs/blob/master/text/2103-tool-attributes.md), [RFC 3808](https://github.com/rust-lang/rfcs/blob/master/text/3808-register-tool.md), [rust-lang/rust#66079](https://github.com/rust-lang/rust/issues/66079), [Rust Reference — Attributes](https://doc.rust-lang.org/reference/attributes.html) — Current unstable status of `#![register_tool]` and false-confidence caveats.
- `cargo-machete` (`0.10.1`): [src/search_unused.rs](https://github.com/bnjbvr/cargo-machete/blob/main/src/search_unused.rs), [README.md](https://github.com/bnjbvr/cargo-machete/blob/main/README.md) — Exact regex rules for detecting macro-only crate imports.

### Architecture Conformance Tools (`adfontes-verified`)

- Rust: [zoning](https://github.com/The-Billy-Company/zoning) (`2.0.0`), [cargo_pup](https://github.com/DataDog/cargo-pup) (`0.1.9`), [archunit](https://github.com/dragonsec-ai/ArchUnitRust) (`0.0.9`), [archaven](https://github.com/mtanasiewicz/rust-archaven) (`1.1.0`), [rust_arkitect](https://github.com/pfazzi/rust_arkitect) (`0.3.7`), [cargo-modules](https://github.com/regexident/cargo-modules) (`0.28.0`), [cargo-bylaw](https://github.com/danielgerlag/cargo-bylaw) (`0.1.1`), [arch-lint](https://github.com/ynishi/arch-lint) (`0.12.0`), [cargo-strata](https://github.com/uw-syfi/cargo-strata) (`0.5.2`), [layered-crate](https://github.com/Pistonite/layered-crate) (`0.4.7`), [arch_test](https://github.com/magistrser/arch_test) (`0.2.6`), [cargo-deny](https://github.com/EmbarkStudios/cargo-deny) (`0.22.3`).
- Non-Rust: [tach](https://github.com/tach-org/tach) (`0.35.3`), [import-linter](https://github.com/import-linter/import-linter) (`2.17`), [ArchUnit](https://github.com/TNG/ArchUnit) (`1.5.1`), [dependency-cruiser](https://github.com/sverweij/dependency-cruiser) (`18.9.1`), [Deptrac](https://github.com/deptrac/deptrac) (`4.7.3`).

### Rust Language, Cargo & Parser Stability (`adfontes-verified`)

- Rust Reference & Unstable Book: [Macros by example](https://doc.rust-lang.org/reference/macros-by-example.html), [Visibility and privacy](https://doc.rust-lang.org/reference/visibility-and-privacy.html), [Procedural macros](https://doc.rust-lang.org/reference/procedural-macros.html), [rust-lang/rust#83527](https://github.com/rust-lang/rust/issues/83527), [#99035](https://github.com/rust-lang/rust/issues/99035), [#151175](https://github.com/rust-lang/rust/issues/151175), [#39412](https://github.com/rust-lang/rust/issues/39412).
- Cargo Book: [Features](https://doc.rust-lang.org/cargo/reference/features.html), [Dependency Resolution](https://doc.rust-lang.org/cargo/reference/resolver.html), [Cargo Targets](https://doc.rust-lang.org/cargo/reference/cargo-targets.html), [cargo-test(1)](https://doc.rust-lang.org/cargo/commands/cargo-test.html).
- `rust-analyzer` & parser crates: [architecture.md](https://raw.githubusercontent.com/rust-lang/rust-analyzer/master/docs/book/src/contributing/architecture.md), [autopublish.yaml](https://raw.githubusercontent.com/rust-lang/rust-analyzer/master/.github/workflows/autopublish.yaml), [rustc-auto-publish](https://github.com/rust-analyzer/rustc-auto-publish), [proc-macro2](https://raw.githubusercontent.com/dtolnay/proc-macro2/master/Cargo.toml), [darling](https://raw.githubusercontent.com/TedDriggs/darling/master/Cargo.toml), [serde_derive_internals](https://raw.githubusercontent.com/serde-rs/serde/master/serde_derive_internals/lib.rs), [venial](https://raw.githubusercontent.com/PoignardAzur/venial/main/README.md).

### Academic Sources

- Baabad et al. (2020), *Software Architecture Degradation in Open Source Software: A Systematic Literature Review*, IEEE Access 8:173681–173709, [doi:10.1109/ACCESS.2020.3024671](https://doi.org/10.1109/ACCESS.2020.3024671) (`adfontes-verified`) — Degradation causes (evolution 19.77%, frequent changes 18.6%, lack of awareness 12.79%).
- Murphy, Notkin & Sullivan (1995, 2001), *Software Reflexion Models*, [doi:10.1145/222124.222136](https://doi.org/10.1145/222124.222136) / [doi:10.1109/32.917525](https://doi.org/10.1109/32.917525) (`METADATA_ONLY`) — High-level model, mapping, and source model triad.
- Pruijt et al. (2016/2017), *The accuracy of dependency analysis in static architecture compliance checking*, [doi:10.1002/spe.2421](https://doi.org/10.1002/spe.2421) (`METADATA_ONLY`) — 77% benchmark / 72% FreeMind mean recall across 10 static ACC tools.
- Perry & Wolf (1992), [doi:10.1145/141874.141884](https://doi.org/10.1145/141874.141884); Knodel & Popescu (2007), [doi:10.1109/WICSA.2007.1](https://doi.org/10.1109/WICSA.2007.1); Passos et al. (2010), [doi:10.1109/MS.2009.117](https://doi.org/10.1109/MS.2009.117); de Silva & Balasubramaniam (2012), [doi:10.1016/j.jss.2011.07.036](https://doi.org/10.1016/j.jss.2011.07.036) (`METADATA_ONLY`).

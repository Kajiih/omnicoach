# Crate Split & Workspace Extraction Roadmap

This document records the candidate crate boundaries within `omnicoach`, the in-place architectural seams to resolve before extracting them, and the criteria for deciding what stays inside the main crate versus what moves into standalone workspace crates.

Related design documents:

- [ADR 006: Architectural DAG Specification and Conformance Checking](decisions/006_architectural_dag_and_conformance.md)
- [ADR 007: Faceted Rule Taxonomy, Hierarchical Selection, and Tag-Free Rule Execution](decisions/007_rule_taxonomy_and_selection.md)
- [ADR 011: Colocated Top-Down Abstraction Ordering](decisions/011_colocated_abstraction_ordering.md)
- [ADR 012: Module Placement by Abstraction](decisions/012_module_placement_by_abstraction.md)
- [ADR 013: Standalone tagonomy Crate](decisions/013_tagonomy_crate.md)
- [ADR 018: Standalone omnicoach-arch Crate](decisions/018_omnicoach_arch_crate.md)
- [Abstraction Graph 03 Design](abstraction_graph/03_design.md) and [05 Decisions](abstraction_graph/05_decisions.md)

---

## 1. Guiding Principles for Crate Extraction

1. **Extract for cross-project reuse or strict dependency isolation, not internal layering**: Inside `omnicoach`, [ADR 006](decisions/006_architectural_dag_and_conformance.md) (`define_architecture!` in [src/architecture.rs](../../src/architecture.rs) and [tests/architecture_conformance.rs](../../tests/architecture_conformance.rs)) already enforces component DAG reachability, sibling subtree isolation, single public paths, and relative-path boundaries. Splitting an internal component into a crate is warranted only when another repository will consume it directly or when isolating heavy third-party parser dependencies (`ruff_python_parser`, `ra_ap_syntax`, `brush-parser`).
2. **Separate reusable mechanisms from `omnicoach` domain vocabulary ([ADR 012](decisions/012_module_placement_by_abstraction.md) P1, P7)**: A standalone crate owns the domain-independent data structures, algorithms, and verification checks; `omnicoach`-specific rule registries, concrete lint facets, and `.omnicoach.toml` schema wiring stay in `omnicoach`.
3. **One derivation per fact across crate boundaries ([ADR 012](decisions/012_module_placement_by_abstraction.md) P6)**: Before extracting a crate, eliminate duplicate fact derivations between test-time conformance and runtime analysis so the extracted crate exposes a single canonical implementation.

---

## 2. Pre-Split Architectural Seams (In-Place Cleanups)

Two remaining seams inside `src/` couple foundational layers to higher-level `omnicoach` concepts and should be resolved before or during further crate extraction (project-topology configuration has already moved into `CodeLintProject`; see §2.2, noting `ArchitectureConfig` and `ContextConfig` still share `foundation/config.rs`):

### 2.1. Split Source Span Primitives out of `diagnostic` ([ADR 012](decisions/012_module_placement_by_abstraction.md) P1)

- **Current state**: [src/diagnostic.rs](../../src/diagnostic.rs) (`Diagnostic`) bundles two distinct abstractions:
  1. **Source coordinate primitives**: `Language`, `SourceSpan`, `LineColumn`, `LineIndex`, `SourceLocation`.
  2. **Linter violation reporting**: `RuleName`, `LanguageText`, `ViolationTemplate`, `ViolationMessage`, `Diagnostic`, terminal and JSON formatters.
- **Consequence**: In [src/architecture.rs](../../src/architecture.rs), `CodeLintAst => [Diagnostic]`, `CodeLintProject => [CodeLintAst, Diagnostic, Paths]`, `CodeLintGraph => [CodeLintProject, CodeLintAst, Diagnostic]`, and `CommandLintCommand => [Diagnostic, Paths]`, even though none of these layers formats linter diagnostics—they only need `Language`, `SourceSpan`, `LineColumn`, `LineIndex`, and `SourceLocation` (plus lexical path normalization in `Paths`).
- **Target**: Extract the source coordinate primitives into a zero-dependency foundation component (`Source` / `span`) at the bottom of the DAG so `CodeLintAst`, `CodeLintProject`, `CodeLintGraph`, `CommandLintCommand`, and any extracted AST/graph/command crate do not depend on linter diagnostic types.

### 2.2. Completed: `ProjectConfig` in `CodeLintProject` ([ADR 012](decisions/012_module_placement_by_abstraction.md) P1, P7)

- **Resolved state**: Project-topology configuration (`ProjectConfig`, `ContextConfig`, `ArchitectureConfig`, `ArchitectureComponentConfig`, `DEFAULT_TEST_PATTERNS`) lives in [src/code_lint/project/foundation/config.rs](../../src/code_lint/project/foundation/config.rs) inside `CodeLintProject` (`code_lint::project::foundation`), while rule-selection `Config` in [src/config.rs](../../src/config.rs) wraps `pub project: ProjectConfig` alongside `disabled_rules`, `per_file_ignores`, and `rule_overrides`. Rust file-to-module derivation (`rust_module_from_relative`), syntactic reference path normalization (`resolve_rust_reference_path`), and ancestor `architecture_component!` inheritance (`resolve_inherited_component_with_root`) live in [src/code_lint/project/rust/paths.rs](../../src/code_lint/project/rust/paths.rs), `FileSource` ([src/code_lint/project/foundation/source.rs](../../src/code_lint/project/foundation/source.rs)) encapsulates directory walking (`walk_files`, owning `ignore`), and `ProjectIndex` ([src/code_lint/project/context/index.rs](../../src/code_lint/project/context/index.rs)) coordinates cross-module symbol and re-export resolution across [python/index.rs](../../src/code_lint/project/python/index.rs) and [rust/index.rs](../../src/code_lint/project/rust/index.rs). In [src/architecture.rs](../../src/architecture.rs), `CodeLintProject` and `CodeLintGraph => [CodeLintProject, CodeLintAst, Diagnostic]` have zero dependency on `Config` or `RuleDeclaration`.

---

## 3. Candidate Crates

### 3.1. Declarative Architecture & Reflexion Conformance (`omnicoach-arch` extracted; checker deferred)

- **Status**: **Declaration & parser extracted** in [crates/omnicoach-arch](../../crates/omnicoach-arch/src/lib.rs) (`0.0.1`, [ADR 018](decisions/018_omnicoach_arch_crate.md); design in [01_understand.md](architecture_extraction/01_understand.md), [02_references.md](architecture_extraction/02_references.md), and [03_design.md](architecture_extraction/03_design.md)). The validated `ArchitectureSpec` model and conformance runner remain inside `omnicoach` for now.
- **Extracted in `omnicoach-arch`**:
  - **Default (`default = []`, `#![no_std]`, 0 transitive deps)**: `define_architecture!`, `architecture_component!` (supporting both `Domain` and `pkg::Bin` for `src/bin/*`, eliminating `#[macro_export]` in `src/lib.rs`), and `#[doc(hidden)] __define_submodules!`. Emits compile-time topological order assertions (`E0080`) and `ArchitectureComponent` (`all()`, `as_str()`, `AsRef<str>`, `Display`, standard derives) without `strum`.
  - **Opt-in `parse` feature (enabled by `omnicoach`)**: `syn` (`3.0`, `parsing` only) + `proc-macro2` (`1.0.91`, `span-locations`) + `thiserror` fail-closed parser (`DefinedComponent` with `name_span`, `DefinedSubmodule`, `ComponentRef`, `ParseError`, `parse_define_architecture`, `parse_component_arg`). Rejects unknown, duplicate, and out-of-order clauses so an older CLI cannot silently drop newer macro syntax.
- **Staged path for the remaining conformance engine (deferred)**:
  - Callers check architecture independently of code rules via the dedicated, fail-closed `omnicoach arch` subcommand (with `missing-architecture-root` covering catalog-to-file completeness).
  - Before extracting further: split `SourceSpan` / `Language` out of `diagnostic` (§2.1), and separate `ArchitectureConfig` from `ContextConfig`.
  - Extract `ArchitectureSpec` only when a second consumer besides `omnicoach` needs it (for example, the optional nightly `rustc_private` compiler-driver backend `omnicoach-arch-driver` tracked in [ROADMAP.md](../../ROADMAP.md) §1), and extract the conformance runner as a **separate crate** (`omnicoach-arch-check`—never a `check` feature on `omnicoach-arch`, because `cargo test` unifies `[dev-dependencies]` features across every test run and triggers `cargo build` ↔ `cargo test` rebuilds, while `--all-features`, workspace peers, or Resolver 1 pull it into normal builds) once at least two consumers require standalone `cargo test` enforcement without `omnicoach` CLI and the unstable `ra_ap_syntax` `0.0.x` versus `syn` trade-off is settled.

### 3.2. Multi-Level Abstraction Graph (`omni-graph`, per [03_design.md](abstraction_graph/03_design.md))

- **Purpose**: Extract per-file and multi-file declaration hierarchies, entrypoint ownership (`Roots(h)`), [ADR 011](decisions/011_colocated_abstraction_ordering.md) topological abstraction levels, recursion groups (SCCs), and Murphy et al. Reflexion Model component summaries, and render them into compact structural outlines for humans and AI coding agents (`AnnotatedStubs`, `CompactBi`).
- **Contents**:
  - **Fact extractors**: `ScopeFacts`, `ItemFacts`, `RelationFact`, `OrderingEdge` ([src/code_lint/ast/scope_facts.rs](../../src/code_lint/ast/scope_facts.rs) and [src/code_lint/ast/call_clusters.rs](../../src/code_lint/ast/call_clusters.rs)) + multi-file `ProjectFacts` ([src/code_lint/project/foundation/facts.rs](../../src/code_lint/project/foundation/facts.rs), [python/facts.rs](../../src/code_lint/project/python/facts.rs), and [rust/facts.rs](../../src/code_lint/project/rust/facts.rs)).
  - **Validated graph model & index (Layer L1)**: `AbstractionGraph`, `DeclarationNode`, `GroupNode`, `SummaryEdge`, `ReflexionStatus`, `ModelError` ([src/code_lint/graph/model.rs](../../src/code_lint/graph/model.rs)), and `GraphIndex` ([src/code_lint/graph/index.rs](../../src/code_lint/graph/index.rs)).
  - **Graph builder (Layer L2), format renderers & queries (Layer L3)**: `build_file_graph`, `build_project_graph`, `ProjectDepth` ([src/code_lint/graph/builder.rs](../../src/code_lint/graph/builder.rs)), `OutputFormat` renderers ([src/code_lint/graph/render.rs](../../src/code_lint/graph/render.rs)), and `find` / `slice` queries ([src/code_lint/graph/query.rs](../../src/code_lint/graph/query.rs)).
- **Decoupling needed**: Extract `SourceSpan` and `Language` from `Diagnostic` (§2.1).

### 3.3. Completed: Tag Vocabulary, Boolean Query & Override Selection Engine (`tagonomy`)

- **Status**: **Extracted** in [crates/tagonomy](../../crates/tagonomy/src/lib.rs) ([ADR 013](decisions/013_tagonomy_crate.md); design in [01_understand.md](tag_crate/01_understand.md), [02_references.md](tag_crate/02_references.md), and [03_design.md](tag_crate/03_design.md)).
- **Contents**:
  - **Definitions & validation layers**: Plain `const` `Tag`, `TagGroup`, and `Cardinality` (`Any`, `AtMostOne`, `AtLeastOne`, `ExactlyOne`) with `E0391` compile-time cycle rejection; `Vocabulary` (precomputed parent bitsets, aliases, exclusive-group checks, shortest `chain`, `root_chain`, and `chain_through`); standalone `TagSet` (rejects redundant parent tags like `[ebpf, linux]` and enforces group rules); and optional `Catalog<T>` (`Catalog::new` and validate-then-build `Catalog::new_with`, plus `Catalog::unused_tags`).
  - **Boolean queries & override rules**: `Expr` (`All`, `None`, `Tag`, `ExplicitTag`, `Not`, `And`, `Or`, zero-dependency string parser `Expr::parse`, and static query linter `Expr::lint`), `TagSelection<'a>` over `&'a Vocabulary` (narrower tags override broader parents, `Exclude` wins ties across branches, `override_with` layering, exact `to_expr() -> Expr` conversion), and `Selection<'a, T>` over `&'a Catalog<T>` (exact item overrides, `override_with` layering, and `ineffective()` returning `(Selector, Verdict)` pairs without cloning bitsets).
- **What stays in `omnicoach`**:
  - Concrete `omnicoach` facets (`Topic`, `Consensus`, `ImpactedQuality` in [src/rule_declaration/taxonomy.rs](../../src/rule_declaration/taxonomy.rs), plus derived `AnalyzedInput`, `RuleTarget` file scope, and `Language` mappings in [src/rule_selection/taxonomy.rs](../../src/rule_selection/taxonomy.rs); `owns_external: ["tagonomy"]` in [src/architecture.rs](../../src/architecture.rs)).
  - `.omnicoach.toml` `RawConfig` deserialization, edit-distance typo suggestions, `per-file-ignores` glob compilation, and `[rules.<name>]` option override parsing.

### 3.4. Syntax & Fact Layer (`code_lint::ast`) and Shell Command Parser (`command_lint::command`)

- **`code_lint::ast` ([src/code_lint/ast.rs](../../src/code_lint/ast.rs))**:
  - After the [ADR 012](decisions/012_module_placement_by_abstraction.md) refactoring, `code_lint::ast` is a pure language-fact layer over `ruff_python_parser` and `ra_ap_syntax`.
  - However, because new code lint rules frequently add or refine fact extractors (`bindings`, `calls`, `returns`, `test_analysis`, `docstrings`, `annotations`), extracting all of `code_lint::ast` into a separate crate too early would force `pub` visibility on `pub(in crate::code_lint)` items and turn single-rule additions into cross-crate edits.
  - **Strategy**: Keep linter-specific AST extractors in `omnicoach` (or an internal workspace crate if parser compile times ever warrant isolation), and only extract the structural/module-graph subset if required by `omnicoach-arch-check` / `omni-graph`.
- **`command_lint::command` ([src/command_lint/command.rs](../../src/command_lint/command.rs))**:
  - Self-contained shell AST (`brush-parser`) + byte-offset span tracker (`ParsedCommand`, `InterceptedCommand`, `ShellScope`, `CommandRedirect`, `EnvAssignment`) + declarative CLI flag/positional parser (`CliSpec`, `StrictCliSpec`, `ParsedCli`).
  - Once `SourceSpan` is split from `diagnostic` (alongside its lightweight `Paths` dependency), `command_lint::command` has zero other `omnicoach` dependencies and can be extracted whenever another command-guard or agent-hook project needs it.

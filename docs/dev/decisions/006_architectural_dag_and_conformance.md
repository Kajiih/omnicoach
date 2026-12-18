# Architectural DAG Specification and Conformance Checking

## 1. Problem Statement

Previously, architectural layering in `omni` was enforced via a crude 1D slice array in `tests/architecture.rs`:

```rust
const LAYERS: &[&[&str]] = &[
    &["diagnostic", "diff"],
    &["core", "code_lint::ast", "command_lint::vcs"],
    &["code_lint::bindings", "code_lint::calls", "code_lint::comments"],
    &["code_lint::rule", "command_lint::rule", "test_utils"],
    &["code_lint::rules", "code_lint::suppression", "command_lint::rules"],
    &["code_lint::runner", "command_lint::runner"],
];
```

This 1D layering suffered from multiple architectural deficiencies:

1. **Total Order Fallacy**: Slices forced two completely independent domain paths (`code_lint` and `command_lint`) into the same horizontal tiers, creating an artificial total order that permitted cross-domain contamination.
2. **Invisible Intent & Lack of Self-Documentation**: Module files lacked any self-declaring architectural identity; an engineer reading a file in `src/` could not tell which component or boundary it belonged to without cross-referencing an external test file.
3. **Overly Permissive Test Utilities**: Placing `test_utils` in an intermediate layer permitted production rules to import test harness code in production logic.
4. **Maintenance Friction**: Modifying or introducing an abstraction required manual calculations of allowed dependencies and ad-hoc exception lists.

The `define_architecture!` and `architecture_component!` macros and their opt-in fail-closed parser extracted from this design live in [crates/omnicoach-arch](../../../crates/omnicoach-arch/src/lib.rs) ([ADR 018](018_omnicoach_arch_crate.md)).

---

## 2. Decision: The Reflexion Architectural DAG

We model and enforce the architecture as a **strongly-typed Directed Acyclic Graph (DAG)** with **colocated component declarations**:

### 2.1. Canonical Architecture Components

We define a strongly-typed enum `ArchitectureComponent` in [src/architecture.rs](../../../src/architecture.rs) representing the 26 bounded functional units across the repository, named directly after their module path (`code_lint::ast` $\to$ `CodeLintAst`):

- **Shared Foundations**: `Architecture`, `Diagnostic`, `Diff`, `Paths`, `RuleDeclaration`, `Config`
- **Static Code Analysis Domain (`code_lint`)**: `CodeLintAst`, `CodeLintSemantic`, `CodeLintProject`, `CodeLintContract`, `CodeLintSuppression`, `CodeLintPolicy`, `CodeLintRules`, `CodeLintRunner`, `CodeLintGraph`
- **Command Coaching Domain (`command_lint`)**: `CommandLintCommand`, `CommandLintVcs`, `CommandLintContract`, `CommandLintRules`, `CommandLintRunner`
- **Selection, Discovery, Hooks, Test Harness & Entrypoints**: `RuleSelection`, `RuleCatalog`, `Hook`, `TestUtils`, `Cli`, `Bin`

### 2.2. Component-Root Declarations & Subtree Inheritance

Each component root file in `src/` explicitly declares its component identity at the top of the file:

```rust
architecture_component!(CodeLintRules);
```

In [src/lib.rs](../../../src/lib.rs), `#[macro_export] macro_rules! architecture_component` expands to a typed module-scoped constant:

```rust
const _ARCHITECTURE_COMPONENT: $crate::architecture::ArchitectureComponent =
    $crate::architecture::ArchitectureComponent::$component;
```

This gives immediate compile-time validation by `rustc` (catching misspelled variants with `E0599` and duplicate declarations in the same module with `E0428`), IDE hover documentation, and direct support in binary targets (`omnicoach::architecture_component!(Bin);`).

- **Subtree Inheritance**: Descendant leaf modules inside a component's subtree (e.g. `src/rule_declaration/*.rs`, `src/rule_selection/*.rs`, `src/hook/*.rs`, `src/code_lint/rules/*.rs`, `src/code_lint/ast/**/*.rs`, `src/code_lint/semantic/*.rs`, `src/code_lint/project/**/*.rs`, `src/code_lint/graph/*.rs`, `src/command_lint/command/**/*.rs`, `src/command_lint/vcs/*.rs`, `src/command_lint/rules/*.rs`) inherit their component automatically from their nearest declared ancestor and are forbidden from redundantly re-declaring `architecture_component!(...)` (`invalid-architecture-component`).
- **Content-Verified Pure Namespace Routers**: Files outside any component subtree (`src/lib.rs`, `src/code_lint.rs`, `src/command_lint.rs`) require no hardcoded exemption list; instead, `unmapped-architecture-module` in [src/code_lint/project/rust/architecture.rs](../../../src/code_lint/project/rust/architecture.rs) verifies via the Rust CST that they are pure namespace routers containing only external `mod <name>;` declarations (plus `macro_rules!` in `src/lib.rs`) and zero production functions, types, constants, inline `mod { ... }` blocks, or `use` imports.

### 2.3. The `define_architecture!` Macro and Compile-Time Acyclicity by Declaration Order

In [src/architecture.rs](../../../src/architecture.rs) (`Architecture`), `define_architecture!` generates the `strum`-derived `ArchitectureComponent` enum (attaching the `///` doc comments to each variant) and a compile-time `const` assertion block (`const _: () = { ... }`) requiring every dependency in `$node => [ $($dep),* ]` to be declared earlier (`(ArchitectureComponent::$dep as usize) < (ArchitectureComponent::$node as usize)`). When a component or submodule declares an internal `(modules: { ... })` DAG, `define_submodules!` recursively generates a scoped `_SubmoduleOrder` struct whose `usize` field indices enforce topological declaration order across sibling submodules at every nesting depth. This makes any component or submodule cycle or forward edge a `rustc` compile error (`E0080`) during `cargo check`, with zero runtime cycle-detection code and zero runtime graph descriptors (`CodeLintProject` parses the `define_architecture!` macro invocation directly from `src/architecture.rs` via `summarize_rust_module_header`). Only `architecture_component!` is exported from [src/lib.rs](../../../src/lib.rs), because binary crates invoke it as `omnicoach::architecture_component!`.

See `define_architecture!` in [src/architecture.rs](../../../src/architecture.rs) for the authoritative component graph, including external-crate ownership (`owns_external` on `Diagnostic`, `Paths`, `RuleDeclaration`, `CodeLintAst`, `CodeLintProject`, `CommandLintCommand`, and `RuleSelection`), recursive intra-component `modules: { ... }` DAGs (such as `CodeLintProject`'s two-level `foundation` / `python` / `rust` / `context` DAG behind the single `crate::code_lint::project` facade), and the placement of `CodeLintProject` below `Config` so `Config` depends on `CodeLintProject` while `CodeLintProject` and `CodeLintGraph` stay independent of rule-selection `Config`.

### 2.4. Production Conformance Engine & Idiomatic Module Policies

Architectural conformance is implemented as a first-class production subsystem inside `CodeLintProject` across `foundation` ([foundation/architecture.rs](../../../src/code_lint/project/foundation/architecture.rs)), `python` ([python/architecture.rs](../../../src/code_lint/project/python/architecture.rs)), `rust` ([rust/architecture.rs](../../../src/code_lint/project/rust/architecture.rs) and [rust/paths.rs](../../../src/code_lint/project/rust/paths.rs)), and `context` ([context/index.rs](../../../src/code_lint/project/context/index.rs)), and exposed through eight non-selectable `ARCHITECTURE_RULES` (`ArchitectureRule`) plus the `file-level-architecture-suppression` audit (rejecting `omni:disable-file` on architecture checks), enforced by the whole-project, fail-closed `omnicoach arch` subcommand in `src/code_lint/rules/` (while `reexported-public-item` remains in `CODE_RULES` under `Topic::MODULE_EXPORTS` and runs under `omnicoach code`, decoupled via `RustModuleContext` in `rust/query.rs`):

- **Single-Pass `RustFileSummary` Extraction ([src/code_lint/ast/rust/file_summary.rs](../../../src/code_lint/ast/rust/file_summary.rs))**: Each `.rs` file is parsed once via `ParsedFile::rust` and summarized by `summarize_rust_file` into plain `Send + Sync` value structs (`RustFileSummary`) cached in `RustIndex` ([src/code_lint/project/rust/index.rs](../../../src/code_lint/project/rust/index.rs)) under `ProjectIndex` ([src/code_lint/project/context/index.rs](../../../src/code_lint/project/context/index.rs)).
- **Automatic Module, Component & Root Discovery (`unmapped-architecture-module`, `invalid-architecture-component`, `missing-architecture-root`)**: Component roots are discovered from `architecture_component!(...)` declarations in `src/` (or configured via `[architecture]` in `.omnicoach.toml`), every component declared in `define_architecture!` must have at least one matching `architecture_component!` root file, and child modules resolve their component by climbing their module path to the nearest declared ancestor (`resolve_inherited_component_with_root` in [src/code_lint/project/rust/paths.rs](../../../src/code_lint/project/rust/paths.rs)). Unannotated router modules (`src/lib.rs`, `src/code_lint.rs`, `src/command_lint.rs`) are verified both topologically (must be an ancestor of at least one declared component root) and structurally via the CST (may contain only external `mod <name>;` declarations, plus `macro_rules!` in `src/lib.rs`). When a component or submodule scope declares an explicit `modules: { ... }` / `submodules` DAG, every direct child submodule in that scope must also be declared in that DAG.
- **Complete Path Canonicalization & Transitive Reachability (`undeclared-component-dependency`, `unowned-external-dependency`, `private-component-import`)**: Every referenced path in production code—across expanded `use` trees, inline expressions/types (`scoped_identifier` / `scoped_type_identifier`), turbofish type arguments, and macro `token_tree` arguments—is normalized (`crate::`, `omnicoach::`, leading `::`, `self::`, `super::`, and local child `mod` prefixes) via `resolve_rust_reference_path` in [src/code_lint/project/rust/paths.rs](../../../src/code_lint/project/rust/paths.rs) and verified against the transitive reachability, `owns_external` encapsulation, and `exports` surface of `ArchitectureSpec`.
- **Sibling Subtree Isolation & Recursive Intra-Component Submodule DAGs (`sibling-module-dependency`)**: Every multi-unit component enforces internal submodule boundaries at every nesting depth:
  - The component root (`code_lint::ast`, `code_lint::semantic`, `code_lint::project`, `code_lint::graph`, `code_lint::rules`, `command_lint::command`, `command_lint::vcs`, `command_lint::rules`, `rule_declaration`, `rule_selection`, `hook`) owns shared component contracts and re-exports the component's public facade from private child modules (`mod child; pub(crate) use self::child::Item;`).
  - Direct child subtrees under an isolated component root (as well as multi-root siblings in `Bin`) may import from their component root, and—when the enclosing component or submodule scope declares a `modules: { ... }` / `submodules` DAG—from peer submodules reachable in that scope's declared DAG (`SubmoduleSpec::allows_sibling_dependency`). References to facade re-exports on an ancestor root are resolved back to their defining child submodule so lower submodules cannot launder reverse dependencies through the parent facade.
- **Idiomatic Intra-Component Relative Paths (`cross-component-relative-path`)**: Relative paths (`super::` and `self::`) are permitted in production code when their resolved canonical target stays within the enclosing file's component root subtree (e.g. `code_lint::ast::rust` referencing `super::AstNode`). Cross-component references must use canonical `crate::` paths.
- **Idiomatic Private-Child Facade Re-Exports (`reexported-public-item`, `omnicoach code`)**: Every item maintains a single public path. A module may re-export items (`pub use` / `pub(crate) use`) when all targets come from a **private direct child submodule** (`mod child; pub use self::child::Item;`), enabling clean component facades without creating duplicate public paths or smuggling cross-component symbols.
- **Structural Production vs. Test Segregation**: `summarize_rust_file` skips inline `#[cfg(test)]` and `#[test]` CST subtrees (including their preceding attributes) directly during traversal, preserving production items that appear below a `#[cfg(test)]` item and preventing `TestUtils` from leaking into production logic.

---

## 3. Automated Verification

The graph definition is verified at compile time (`const` topological-order assertion in `define_architecture!` and `missing_docs = "deny"` on every `ArchitectureComponent` variant), while unit tests across [foundation/architecture.rs](../../../src/code_lint/project/foundation/architecture.rs), [python/architecture.rs](../../../src/code_lint/project/python/architecture.rs), and [rust/architecture.rs](../../../src/code_lint/project/rust/architecture.rs) alongside [tests/architecture_conformance.rs](../../../tests/architecture_conformance.rs) enforce conformance of the source tree:

1. `test_production_architecture_rules_on_src` ([tests/architecture_conformance.rs](../../../tests/architecture_conformance.rs)): Runs `run_architecture_check` across `src/`, enforcing all eight production `ARCHITECTURE_RULES` (`undeclared-component-dependency`, `sibling-module-dependency`, `cross-component-relative-path`, `unowned-external-dependency`, `private-component-import`, `unmapped-architecture-module`, `invalid-architecture-component`, and `missing-architecture-root`, which covers catalog-to-file root completeness) plus `file-level-architecture-suppression` (rejecting `omni:disable-file` on architecture checks). `reexported-public-item` runs via `omnicoach code`.
2. `test_components_are_named_after_their_modules` ([tests/architecture_conformance.rs](../../../tests/architecture_conformance.rs)): Verifies that every component name is the `PascalCase` of its root module path (or shared parent module for `bin::*` $\to$ `Bin`).
3. `test_code_lint_project_enforces_language_isolation_across_ast_and_bindings` ([tests/architecture_conformance.rs](../../../tests/architecture_conformance.rs)): Verifies that cross-language project layers (`project.rs`, `foundation`, `context`) never reference `code_lint::ast::{python,rust}` and that language- or manifest-specific bindings stay confined to their owning language component.
4. `test_workspace_public_exports_have_live_consumers` ([tests/architecture_conformance.rs](../../../tests/architecture_conformance.rs)): Verifies across all Cargo workspace members and targets (`src/` production code and rustdoc examples, `tests/`, `benches/`, `crates/`, and `playground/`) that every unrestricted `pub` item in `src/` has at least one live non-unit-test consumer.
5. Comprehensive unit tests in [foundation/architecture.rs](../../../src/code_lint/project/foundation/architecture.rs), [python/architecture.rs](../../../src/code_lint/project/python/architecture.rs), [rust/architecture.rs](../../../src/code_lint/project/rust/architecture.rs), [rust/paths.rs](../../../src/code_lint/project/rust/paths.rs) (including `subtree_inheritance_resolves_leaf_modules_and_rejects_namespace_routers`), and `rule_test!` suites in `src/code_lint/rules/*.rs`: Verify upward/cross-domain dependency rejection, sibling subtree isolation, relative-path boundaries, private-child facade re-exports, external-crate ownership (`owns_external`), exported surface checks (`exports`), and pure namespace router validation across Rust and Python.

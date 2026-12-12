# Explicit Protocol Inheritance: 06 Follow-ups Design (`A1-pkg` + `A2`)

> **Status: VALIDATED (user, 2026-12-12).** Covers only the two validated `uninherited-protocol` follow-ups from [05_followups_validation.md](05_followups_validation.md): scoped unimported workspace `Protocol` discovery (`A1-pkg`) and the explicit-base `@override` false-positive guard (`A2`).

## 1. Scope, Goals, and Non-Goals

### Goals

1. **Catch unimported and `TYPE_CHECKING`-imported `Protocol` implementations (`A1-pkg`):** Flag concrete classes that implement a runtime-defined project `Protocol` without inheriting from it even when the `Protocol` is imported only inside `if TYPE_CHECKING:` or omitted from imports altogether, keeping the false-positive rate under `10%` (`0 / 40` FP, Wilson 95% CI `[0.0%, 8.8%]` in [05_followups_validation.md](05_followups_validation.md)).
2. **Respect architectural boundaries:** Never suggest inheriting from a cross-module `Protocol` (unimported or imported, including under `ignore-type-checking-imports = true`) when depending on that import/module violates `.omnicoach.toml` `[architecture]` (matching `evaluate_python_file_architecture` for cross-component facades and same-component sibling/submodule rules).
3. **Eliminate explicit-base `@override` collisions (`A2`):** Exempt matches where the candidate class has at least one non-structural base class and every method required by the matched `Protocol` carries `@override` (`0 / 57` FN in [05_followups_validation.md](05_followups_validation.md)).
4. **Zero overhead when not needed:** Never scan workspace files for `Protocol`s or load `[architecture]` unless the linted file actually contains a checked candidate class with `≥ min-methods` public non-property methods, and never impose config or architecture work on unrelated Python rules calling `ProjectContext::python`.

### Non-Goals

- **`@property` / `AnnAssign` `Protocol` members (`A3`):** Dropped at G2 (`0` net-new TPs across six corpora and `8` strict-matching regressions; see [not_pursued_rules.md](../not_pursued_rules.md)).
- **Per-package lazy directory caches & MRO memoization:** One `OnceLock<Vec<PythonClassId>>` over `layout.source_roots` handles multi-root layouts, PEP 561 `.pyi` precedence, and `OverlayFileSource` in one path; see `D9` for the trigger to specialize.
- **`public-exports` reverse-reexport tracking for unimported `Protocol`s:** Checking `public-exports` directly against a defining private submodule (`pkg.core._internal.Store`) would hide `Protocol`s publicly re-exported at `pkg.core` unless a reverse re-export index were built; see `D9`.
- **Bare `import pkg.sub` cross-package discovery:** Cross-package `Protocol`s are discovered when explicitly imported by symbol (`from other_pkg import Store`, runtime or `TYPE_CHECKING`) or inside test files; scanning `import a.b` attribute references adds complexity for zero observed corpus gain.
- **Single-file `if TYPE_CHECKING:` class filtering:** Tracking `type_checking_only` on `PythonClassSummary` covers cross-module `Protocol`s (`D1`/`D3`); single-file `extract_classes` scoping stays unchanged.

---

## 2. Abstraction Layers and Module Placement

Per [ADR 006](../decisions/006_architectural_dag_and_conformance.md) and [ADR 012](../decisions/012_module_placement_by_abstraction.md), `CodeLintProject` exposes pure, rule-agnostic project facts (module location, top-level package, architectural edge permission, imported protocol bindings, indexed workspace protocol IDs, and on-demand protocol summaries), while `rules::uninherited_protocol` owns all `A1-pkg` scoping policy, diagnostic display-name selection, and the `A2` `@override` guard.

### Figure 1: Pure facts stay in `CodeLintProject`; `A1-pkg` scoping, display naming, and `A2` policy live in `uninherited_protocol`

```mermaid
flowchart TD
    Rule["code_lint::rules::uninherited_protocol<br/>A1-pkg scoping policy, display naming, A2 @override guard"]
    CtxQuery["project::context::query::ProjectContext<br/>python(path), is_test_path(path), configured_architecture_spec()"]
    CtxIndex["project::context::index::ProjectIndex<br/>Sole owner of ProjectConfig (root_dir anchored) &amp; configured_architecture"]
    PyQuery["project::python::query::PythonModuleContext<br/>source_root_module/package, allows_import_dependency,<br/>imported_protocol_bindings, workspace_protocol_ids,<br/>protocol_summary, local_class_name_span"]
    PyIndex["project::python::index::PythonIndex<br/>workspace_protocols: OnceLock&lt;Vec&lt;PythonClassId&gt;&gt;,<br/>file_slots, summary_for_path, resolve_class_in_summary"]
    PyArch["project::python::architecture<br/>python_architecture_allows_import, same_component_sibling_violation"]
    PyLayout["project::python::layout<br/>PythonModuleLocation, owned_module_of_path, fallback_module_file"]
    PyPaths["project::python::paths<br/>top_level_python_package, has_python_extension"]
    AstSummary["ast::python::{imports,file_summary,classes}<br/>type_checking_only, type_checking_defined_names,<br/>classify_if_type_checking_branches, collect_enclosing_scope_imports"]

    Rule --> CtxQuery
    Rule --> PyQuery
    CtxQuery --> CtxIndex
    CtxQuery --> PyQuery
    CtxIndex --> PyIndex
    PyQuery --> PyIndex
    PyQuery --> PyArch
    PyQuery --> PyLayout
    PyQuery --> PyPaths
    PyIndex --> PyLayout
    PyIndex --> PyPaths
    PyIndex --> AstSummary
    PyArch --> PyPaths
    PyLayout --> PyPaths
```

### Module Placement Table

| Item | One-sentence contract | Owner | Why not elsewhere |
| :--- | :--- | :--- | :--- |
| `PythonClassSummary::type_checking_only`, `type_checking_defined_names`, `classify_if_type_checking_branches`, & `collect_enclosing_scope_imports` | Separates runtime vs. `TYPE_CHECKING` top-level classes and defined names (handling multi-branch `if not TYPE_CHECKING: ... elif ...: ... else:`) and collects PEP 227 enclosing-scope imports for nested classes. | `ast::python::{imports,file_summary,classes}` | Shared Python AST scoping semantics reused across import extraction, summary building, and MRO resolution (ADR 012 P6). |
| `top_level_python_package(module_path) -> Option<&str>` | Returns the leading package segment of a dotted Python module path (`None` for empty, `<root>`, or `__init__`). | `project::python::paths` | Pure Python module-path syntax; reused in `facts.rs` (`python_component_name`) and `architecture.rs` (`direct_child_in_python_root`), leaving `is_first_party_python_import` preserving `<root>` (ADR 012 P6). |
| `has_python_extension(path) -> bool` | Reports whether a path has a `.py` or `.pyi` extension. | `project::python::paths` | Pure syntactic path predicate using zero `PythonLayout` state (moved from `layout.rs` per ADR 012 P2). |
| `PythonModuleLocation` (`SourceRoot(String) \| Fallback(String)`), `owned_module_of_path`, & `fallback_module_file` | Classifies a path's Python module location relative to `source_roots`, maps owned source-root modules without crossing nested project/VCS boundaries, and resolves project-root fallback modules (such as `tests.helpers` in `src/`-layout repos). | `project::python::layout` | Single derivation of source-root vs. fallback module paths and nested manifest/VCS boundaries; keeps `has_nested_project_boundary` private so callers cannot pass the wrong root (ADR 012 P2, P6). |
| `python_architecture_allows_import(from, target, reexported, spec) -> bool` | Reports whether `from` may import from `target` (optionally re-exporting from `reexported`) under `spec`, matching `evaluate_python_file_architecture`'s cross-component facade and same-component sibling rules. | `project::python::architecture` | Reuses `resolve_python_component`, `python_sibling_violation`, and `spec.allows_dependency` directly with zero relay on `PythonIndex` (ADR 012 P4). |
| `PythonIndex::workspace_protocols(&self, config: &ProjectConfig) -> &[PythonClassId]`, `resolve_class_index`, & `PythonClassId::top_level_package` | Lazily indexes canonical runtime top-level `Protocol` classes across non-test modules under `layout.source_roots` and aligns `resolve_class` on runtime-first `class_index` resolution. | `project::python::index` | Memoized cross-file summary indexing over `FileSource` + `PythonLayout` without duplicating `ProjectConfig` or pulling C3 MRO into `index`. |
| `ProjectIndex::configured_architecture_spec` & `ProjectContext::{is_test_path, configured_architecture_spec}` | Exposes normalized test-path classification and lazy `.omnicoach.toml` `[architecture]` loading without probing Rust macros or mutating `architecture_error`. | `project::context` | Language-agnostic project metadata owned by `ProjectIndex`; zero `"python"` bindings in `context/` (conformance-clean). |
| `PythonModuleContext` facts (`source_root_module`, `source_root_package`, `allows_import_dependency`, `imported_protocol_bindings`, `workspace_protocol_ids`, `protocol_summary`) | Exposes file-bound Python module facts and on-demand `Protocol` C3 MRO summaries. | `project::python::query` | Pure Python query facts; no rule scoping heuristics or diagnostic wording (ADR 012 P7). |
| `A1-pkg` scoping, display-name selection, and `A2` `@override` guard | Selects in-scope cross-module `Protocol`s, chooses local vs. `qualified_name()` for diagnostics, and exempts explicit-base `@override` matches. | `rules::uninherited_protocol` | Rule-specific precision/recall policy (ADR 012 P7). |

**Submodule DAG update in [src/architecture.rs](../../../src/architecture.rs):**

```rust
python => [foundation] (modules: {
    paths => [],
    layout => [paths],
    architecture => [layout, paths],
    index => [architecture, layout, paths],
    facts => [architecture, index, layout, paths],
    query => [architecture, index, layout, paths],
}),
```

`paths < layout < architecture < index < facts < query` preserves compile-time topological acyclicity with zero new components.

**Visibility & conformance hygiene:** New internal query types (`ImportedProtocolBinding`, `ProtocolSummary`) and methods are `pub(in crate::code_lint)` so `test_workspace_public_exports_have_live_consumers` stays clean (importing any type not named directly in `uninherited_protocol.rs` in `project/context/query.rs`'s existing `#[cfg(test)]` nameability test if re-exported under `#[cfg_attr(not(test), expect(unused_imports, ...))]`, or omitting unnecessary re-exports from `src/code_lint/project.rs`). Removing `ImportedProtocolSummary` from `src/code_lint/project.rs` also removes its stale entry from `ALLOWED_FACADE_DELEGATION_BINDINGS` in [tests/architecture_conformance.rs](../../../tests/architecture_conformance.rs).

---

## 3. Design Decisions (`D1`–`D9`)

### `D1` — Lazy Workspace `Protocol` Index and Runtime-First Class Resolution on `PythonIndex`

Add `workspace_protocols: OnceLock<Vec<PythonClassId>>` to `PythonIndex<'s>`, without storing `ProjectConfig` on `PythonIndex` (`ProjectIndex` remains the sole owner of `project_config`, matching `RustIndex`).

Have `PythonLayout::merge_source_roots` and `PythonLayout::merge_inferred_subpackage_roots` return `bool` (`changed`), and replace raw `PythonIndex::layout_mut(&mut self)` with explicit invalidating methods (`merge_source_roots(&mut self, additional)` and `merge_inferred_subpackage_roots(&mut self, files)` using `self.source` directly). Whenever `changed` is `true`, clear **both** `self.workspace_protocols.take()` and `self.slots.get_mut().unwrap_or_else(PoisonError::into_inner).clear()`, making stale `workspace_protocols` or stale `slots` under changed root precedence impossible.

`PythonIndex::workspace_protocols(&self, config: &ProjectConfig) -> &[PythonClassId]` runs sequentially inside `OnceLock::get_or_init(|| self.collect_workspace_protocols(config))`:

1. **Deadlock-free & single-execution under Rayon:** `collect_workspace_protocols` performs no `rayon::par_iter()` calls (`DiskFileSource::walk_files` uses sequential `WalkBuilder::build()`), so lock ordering is strictly acyclic (`workspace_protocols OnceLock` → leaf `slots Mutex` / per-module `OnceLock`) and concurrent workers share one scan without racing.
2. **Walk `layout.source_roots` with early filtering and nested-subproject isolation:** For each `root` in `&self.layout.source_roots`, call `let Ok(walked) = self.source.walk_files(root) else { continue; };` (no separate `is_dir` call). For each `file_path`:
   - Require `has_python_extension(&file_path)`.
   - Resolve `resolved = self.layout.resolve_query_path(&file_path)` and skip when `config.is_test_path(&resolved)` is `true` **before** calling `module_file` (avoiding `stat()` syscalls on test files and preventing test-defined `Protocol`s from leaking into workspace contracts).
   - Map via `self.layout.owned_module_of_path(&resolved, self.source) -> Option<String>`. Internally, `owned_module_of_path` matches the longest `source_root` (`best_root`), computes the module name under `best_root` first (guaranteeing `resolved` is a strict descendant of `best_root`), and rejects the path when any ancestor directory in the half-open interval `(best_root, resolved.parent()]`—starting at `resolved.parent()` and climbing while `dir != best_root`—contains `.omnicoach.toml`, `pyproject.toml`, or a `.git`/`.jj` boundary. This isolates both flat files (`/repo/subproject/interfaces.py` beside `/repo/subproject/pyproject.toml`) and nested packages inside subprojects while accepting files directly under `best_root` and explicit monorepo roots (`source-roots = ["packages/app/src"]`).
   - Skip if `!seen_modules.insert(module.clone())`.
3. **PEP 561 stub precedence & boundary re-check:** Resolve `canonical_path = self.layout.module_file(&module, self.source)?` (preferring `__init__.pyi` > `__init__.py` > `.pyi` > `.py`). When `canonical_path != resolved`, re-check `!config.is_test_path(&canonical_path)` and `self.layout.owned_module_of_path(&canonical_path, self.source).as_deref() == Some(module.as_str())` (catching cases such as `/repo/pkg.py` shadowed by `/repo/pkg/__init__.py` inside a nested `/repo/pkg/pyproject.toml`).
4. **Zero wasted slot allocations & sound lexical prefilter:**
   - Check `self.peek_cached_summary(&module)` (a read-only `Mutex` lookup returning a private `CachedSummary` enum without inserting an empty slot). If already initialized, reuse that `Arc<PythonFileSummary>` directly with zero disk I/O or re-parsing.
   - Otherwise read `canonical_path` via `self.source.read_to_string(&canonical_path)`. If `!text.contains("Protocol")`, skip without inserting into `self.slots` and without AST parsing.
   - **Soundness:** `PythonClassInfo::is_protocol()` resolves bases against per-file imports into `["Protocol", "typing.Protocol", "typing_extensions.Protocol"]`, so no file can define a recognized `Protocol` without the substring `"Protocol"` in its source text.
   - When `"Protocol"` is present, acquire `slot = self.slot(&module)` and parse **inside** `slot.get_or_init(|| Some(Arc::new(summarize_python_file(&ParsedFile::new(&text, Language::Python)))))` so concurrent `summary()` callers never perform a wasted duplicate parse.
5. **Runtime module-scope last-binding-wins & `resolve_class` alignment:**
   - In `collect_workspace_protocols` and `imported_protocol_bindings`, bind each distinct top-level class name to its **last runtime** entry (`!class_summary.type_checking_only`) in `summary.classes`, emitting a `Protocol` only when that final runtime binding has `is_protocol == true`.
   - In `PythonIndex::resolve_class` (both local slice and cross-module lookup), use `resolve_class_index(classes, name)`:
     `classes.iter().rposition(|c| c.name == name && !c.type_checking_only).or_else(|| classes.iter().rposition(|c| c.name == name))`.
     This guarantees `resolve_class`, `resolve_class_ancestors`, `compute_c3_mro`, `imported_protocol_bindings`, and `workspace_protocols` produce the **exact same `PythonClassId`** for `if not TYPE_CHECKING: class Store(Protocol): ... else: class Store(Protocol): ...` redefinitions, while still allowing `resolve_class` to resolve `TYPE_CHECKING`-only mixins/stubs for MRO and docstring inheritance when no runtime definition exists.
6. **Deterministic order:** Sort the resulting `Vec<PythonClassId>` by `(&id.module, id.class_index)`.

### `D2` — `ProjectIndex` Config Normalization, Isolated TOML Architecture, and `PythonModuleLocation`

1. **Always-anchored `ProjectConfig::root_dir`:** Ensure `ProjectIndex::new` and `ProjectIndex::with_project_config` default `project_config.root_dir` to `Some(layout.project_root.clone())` when `None` (matching `from_layout_and_config`). This guarantees `ProjectConfig::is_test_path` strips `project_root` uniformly across CLI runs, hooks, `MemoryFileSource`, and `rule_test!`, including anchored `test-patterns = ["spec/**"]` and repos nested inside an ancestor `tests/` directory.
2. **Normalized `ProjectContext::is_test_path(&self, path: &Path) -> bool`:** Resolves `path` via `self.index.layout().resolve_query_path(path)` before calling `self.index.project_config().is_test_path(&resolved)` so relative CLI paths under a subproject match the exact same normalization as `collect_workspace_protocols`.
3. **Isolated `ProjectIndex::configured_architecture_spec(&self) -> Option<&ArchitectureSpec>`:** Add `configured_architecture: OnceLock<Option<ArchitectureSpec>>` on `ProjectIndex`, populated purely from `self.project_config.architecture` via `build_architecture_spec(config, false).ok()` when `!config.components.is_empty()`. Exposed via `ProjectContext::configured_architecture_spec(&self)`.
   - Never calls `self.rust.macro_architecture_config()`.
   - Never writes to `self.resolved_architecture` or poisons `index.architecture_error()` when `Topic::ARCHITECTURE` rules are disabled in a repo that also has Rust `define_architecture!`.
   - Zero work on unrelated Python rules calling `ProjectContext::python(path)`.
4. **Single-derivation `PythonModuleLocation`:** Move the `SourceRoot` vs. `Fallback` distinction into `PythonLayout::context_module_of_path`:

   ```rust
   #[derive(Debug, Clone, PartialEq, Eq)]
   pub(super) enum PythonModuleLocation {
       /// File lives under a configured or inferred Python source root (`module_of_path`).
       SourceRoot(String),
       /// File lives inside `project_root` outside source roots (e.g. `tests/`, `scripts/`).
       Fallback(String),
   }
   ```

   `PythonModuleContext<'a>` holds `{ index: &'a PythonIndex<'a>, config: &'a ProjectConfig, resolved_path: PathBuf, location: Option<PythonModuleLocation> }` (a zero-clone borrow of `ProjectIndex::project_config`). `ProjectContext::python(&self, path: &Path)` stays a trivial lazy constructor.

   - **Path-isolated file summaries (`file_slots` + `summary_for_path`):** `PythonIndex` shares canonical `slots[module]` whenever `resolved_path` is the canonical `module_file` for a `SourceRoot` module, and uses path-keyed `file_slots[resolved_path]` for `.py` implementations shadowed by sibling `.pyi` stubs and for `Fallback` files (preventing both `.py`/`.pyi` cross-talk and colliding `Fallback`/`SourceRoot` summary pollution, while loading unseeded files cleanly on demand).
   - **Project-root fallback module loading (`fallback_module_file`):** `PythonIndex::summary(module)` checks `layout.module_file` first and then `layout.fallback_module_file`, preventing Rayon races and single-file `tests/helpers.py` base-resolution misses in `src/`-layout repos without overriding canonical `source_roots` modules.
   - **PEP 227 enclosing-scope imports:** When resolving a nested class's bases in `resolve_local_class_base`, `PythonModuleContext` checks `collect_enclosing_scope_imports` before module-level imports so function-scoped `from pkg.interfaces import Store` + `class InlineStore(Store):` resolves accurately.

### `D3` — Pure Fact Queries on `PythonModuleContext`

Replace `ImportedProtocolSummary` and `PythonModuleContext::imported_protocols()` (sole caller: `uninherited_protocol.rs`) with composable, `pub(in crate::code_lint)` facts:

```rust
/// An explicit `from ... import <name>` binding resolving to a runtime `Protocol` in another module.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::code_lint) struct ImportedProtocolBinding {
    /// Bound local name in the importing module.
    pub local_name: String,
    /// Directly imported module path before following re-exports (e.g. `"pkg.api"` for
    /// `from pkg.api import Store` even when `Store` is defined in `"pkg.internal.store"`).
    pub import_module: String,
    /// Canonical class identity of the resolved `Protocol`.
    pub class_id: PythonClassId,
}

/// Transitive method and ancestor summary of a cross-module `Protocol`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::code_lint) struct ProtocolSummary {
    /// Canonical class identity of the `Protocol`.
    pub class_id: PythonClassId,
    /// Class identifier as declared in its defining module.
    pub name: String,
    /// Public non-property methods required by the `Protocol` and its extended `Protocol`s.
    pub counted_methods: HashSet<String>,
    /// Strict C3 MRO ancestor class identities of this `Protocol` (excluding `class_id` itself).
    pub ancestor_ids: HashSet<PythonClassId>,
}

impl ProtocolSummary {
    /// Canonical dotted path (`"<module>.<name>"`) used to identify an unimported `Protocol`.
    #[must_use]
    pub(in crate::code_lint) fn qualified_name(&self) -> String {
        format!("{}.{}", self.class_id.module, self.name)
    }
}
```

Private helpers on `PythonModuleContext<'a>`:

- `own_summary(&self) -> Option<BoundFileSummary<'_>>`: returns the bound file's own `(module, summary)` via `PythonIndex::summary_for_path(&self.resolved_path, location)` (sharing canonical `slots[module]` when canonical and using path-keyed `file_slots[resolved_path]` for `.pyi`-shadowed `.py` files and `Fallback` files). Used consistently by `imported_protocol_bindings()`, `resolve_local_class_base()`, and `#[cfg(test)] summary()`.
- `is_package_init(&self) -> bool`: checks `is_python_package_init(&self.resolved_path)` directly so relative imports from `Fallback` `__init__.py` files (such as `tests/__init__.py`) resolve within their package.

Methods on `PythonModuleContext<'a>`:

- `source_root_module(&self) -> Option<&str>`: returns `Some(m)` iff `location` is `Some(PythonModuleLocation::SourceRoot(m))`.
- `source_root_package(&self) -> Option<&str>`: `self.source_root_module().and_then(top_level_python_package)`.
- `allows_import_dependency(&self, target_module: &str, reexported_module: Option<&str>, spec: &ArchitectureSpec) -> bool`: returns `python_architecture_allows_import(from, target_module, reexported_module, spec)` for `SourceRoot(from)`, or `true` when outside `source_roots` (matching `evaluate_python_file_architecture`).
- `imported_protocol_bindings(&self) -> Vec<ImportedProtocolBinding>`:
  - Uses `let BoundFileSummary { module, summary } = self.own_summary()?;` and `self.is_package_init()`.
  - Iterates `summary.imports` in sorted `local_name` order without skipping `binding.type_checking_only`; skips `binding.imported_name.is_none()`.
  - Computes `import_module` via `resolve_relative_python_module(module, is_package_init, binding.level, binding.module.as_deref())` and resolves `binding` via runtime-first `resolve_symbol_in_summary` (so `if TYPE_CHECKING: class Store(Protocol): ... else: from .internal import Store` follows the runtime re-export).
  - Skips self-module imports when `target_module == module` (works for both `SourceRoot` and `Fallback` files such as `tests/test_store.py` importing `from .test_store import Store as S`).
  - Looks up the **last runtime** (`!type_checking_only`) class matching `target_name` in `target_summary.classes` and emits `ImportedProtocolBinding { local_name, import_module, class_id }` iff `is_protocol == true`.
- `workspace_protocol_ids(&self) -> &[PythonClassId]`: returns `&[]` when `self.location.is_none()` (preventing out-of-project files such as `/outside/test_standalone.py` from receiving `/repo`'s protocols), else delegates to `self.index.workspace_protocols(self.config)`.
- `protocol_summary(&self, class_id: &PythonClassId) -> Option<ProtocolSummary>`: looks up `class_summary` from `self.index.summary(&class_id.module)`, returns `None` if `!class_summary.is_protocol`, and computes `mro = self.class_mro(class_id)`, `counted_methods`, and `ancestor_ids` on demand—called only *after* the rule filters `PythonClassId`s.
- `local_class_name_span(&self, class_id: &PythonClassId) -> Option<SourceSpan>`: returns `class_summary.name_span` only when `class_id` belongs to the bound canonical source-root file itself (excluding `.pyi`-shadowed `.py` files whose byte offsets differ), so most-derived pruning symmetrically drops a local `Protocol` extended by a matched workspace `Protocol`.

### `D4` — Scope and Architectural Visibility Policy (`A1-pkg`, Owned by `uninherited_protocol`)

In [src/code_lint/rules/uninherited_protocol.rs](../../../src/code_lint/rules/uninherited_protocol.rs), only after `has_candidate_class` is `true`, resolve `is_test_file = project.is_test_path(path)` and `arch_spec = (!is_test_file).then(|| project.configured_architecture_spec()).flatten()`, then collect cross-module candidates into a rule-private struct `{ display_name, imported_local_name, summary }`:

| Bound file kind | Explicitly imported `Protocol`s (runtime + `TYPE_CHECKING`) | Unimported workspace `Protocol`s |
| :--- | :--- | :--- |
| **Test file inside project** (`is_test_file == true`, `location.is_some()`) | All resolved runtime `Protocol`s (excluding self-module). | All non-test workspace `Protocol`s across `source_roots`, excluding `source_root_module()` (never excluding a `SourceRoot` module due to a `Fallback` name collision) and accepted `imported_ids`. |
| **Production file inside `source_roots`** (`!is_test_file`, `SourceRoot(m)`) | Resolved runtime `Protocol`s passing `allows_import_dependency(&binding.import_module, Some(&binding.class_id.module), spec)`. Only accepted bindings enter `imported_ids` (so a rejected `if TYPE_CHECKING: from pkg.forbidden import Store` does not block discovering a legal same-package `pkg.core.store.Store`). | Bind `let Some(current_package) = python_project.source_root_package()`: non-test workspace `Protocol`s with `class_id.module != m`, `!imported_ids.contains(class_id)`, `class_id.top_level_package() == Some(current_package)`, and `allows_import_dependency(&class_id.module, None, spec)`. |
| **Production file outside `source_roots`** (`!is_test_file`, `Fallback(_)`) | Resolved runtime `Protocol`s from the file's own summary (unconstrained by `source_roots` architecture; never reads a colliding `SourceRoot` module's summary). | None (prevents out-of-root scripts like `scripts/tool.py` from colliding with packages under `src/`). |
| **File outside `project_root`** (`location.is_none()`, even if `is_test_file == true`) | None. | None (`workspace_protocol_ids()` returns `&[]`). |

`python_architecture_allows_import(from_module, target_module, reexported_module, spec)` in `src/code_lint/project/python/architecture.rs` shares `same_component_sibling_violation` with `check_python_first_party_edge`:

1. If `spec.from_macro_declarations` → `true`.
2. If `resolve_python_component(from_module, spec)` is `None` → `true`.
3. If `resolve_python_component(target_module, spec)` is `None` → `!spec.require_component_coverage`.
4. If `from_match.component_name == target_match.component_name`:
   - Delegate to `same_component_sibling_violation`: if `reexported_module` maps to the **same** component `from_match.component_name`, check `python_sibling_violation` against `(reexported_module, reexported_root)` (catching same-component re-export laundering through a parent package); otherwise check against `(target_module, target_match.matched_root)`. Return `.is_none()`.
5. Otherwise (`from_match.component_name != target_match.component_name`):
   - Return `spec.allows_dependency(from_match.component_name, target_match.component_name)` (evaluated against `target_module` = `import_module`, preserving legal cross-component facade re-exports under `transitive-dependencies = false` and rejecting forbidden re-exporting intermediaries under `ignore-type-checking-imports = true`).

### `D5` — Diagnostic Naming and Template Reuse

Keep `TEMPLATE` unchanged (`summary`, `rationale`, `suggestion` all take `{class}` and `{name}`):

- Local `Protocol`s pass `classes[protocol.index].name.as_str()` (e.g. `"Store"`).
- Imported `Protocol`s pass `binding.local_name` (e.g. `"Store"` or `"KVStore"`).
- Unimported workspace `Protocol`s pass `summary.qualified_name()` (e.g. `"pkg.interfaces.Store"`), naming the exact module to import without a second lookup and disambiguating homonymous `Protocol`s in sibling submodules.

*(Note: in `omnicoach hook`, adding `from .interfaces import Store` to a file that already has an unedited class matching unimported `pkg.interfaces.Store` changes the summary from `` `pkg.interfaces.Store` `` to `` `Store` ``, surfacing that finding rather than suppressing it as identical baseline debt.)*

### `D6` — Explicit-Base `@override` False-Positive Guard (`A2`)

Inside `uninherited_protocol_names` in [src/code_lint/rules/uninherited_protocol.rs](../../../src/code_lint/rules/uninherited_protocol.rs):

- A candidate class `class_info = &classes[index]` has an explicit non-structural base when `class_info.bases.iter().any(|base| !base.is_structural_marker())`.
  - Reuses `PythonBaseClass::is_structural_marker()` (`object`, `Generic`, `Protocol`, `ABC`). Note: unlike the informal shorthand in `05_followups_validation.md` §2, `typing.Any` is treated as a non-structural base here—matching [PEP 698](https://peps.python.org/pep-0698/), since `mypy` and `pyright` accept `@override` on subclasses of `Any` while rejecting arbitrary `@override` methods on `object`/`Generic`/`Protocol`/`ABC`, and leaving `fake-without-protocol` untouched.
- Lazily compute `overridden: Option<HashSet<String>>` at most once for `class_info`, only when `has_explicit_base` is `true` and a `Protocol` matches `defined`:

  ```rust
  let overridden_methods = overridden.get_or_insert_with(|| {
      class_info
          .methods()
          .into_iter()
          .filter(PythonFunctionSignature::has_override_decorator)
          .map(|method| method.name)
          .collect()
  });
  ```

- **Filter order:** Apply the `A2` check (`!is_all_overridden(protocol_methods)`) **inside `matched_local` before `is_shadowed_locally`** and **inside `matched_cross_module` before most-derived pruning**. Evaluating `A2` before `is_shadowed_locally` guarantees that a later local `Protocol` dropped by `A2` cannot shadow an imported `Protocol` that has additional non-`@override` methods.
- **Properties:**
  - Zero extra AST work on classes with no non-structural base or no matching `Protocol`.
  - Handles `@overload` + `@override` stacks automatically because `overridden` checks whether any definition of `method.name` on the class body carries `@override`.
  - Monotone with respect to most-derived pruning: `BaseProto.methods ⊆ SubProto.methods`, so exempting `SubProto` implies `BaseProto` is also exempt, while adding a non-`@override` method on `SubProto` keeps `SubProto` flagged.

### `D7` — Local Shadowing, Transitive MRO Inheritance, and Most-Derived Pruning

- **Imported-over-workspace deduplication:** Recording `imported_ids` from architecturally accepted `imported_protocol_bindings()` ensures an explicitly imported `Protocol` is never emitted twice (and if locally shadowed by `class Store(Protocol):` in the same file, only the local `Protocol` is reported rather than falling back to a duplicate `"pkg.interfaces.Store"`).
- **Local shadowing (`is_shadowed_locally`)** applies only when `imported_local_name` is `Some(local_name)`, never to unimported workspace candidates (`imported_local_name == None`).
- **Transitive MRO inheritance:** `python_project.resolve_class_ancestors(&classes, index)` walks the full cross-module C3 MRO (with runtime-first `resolve_class_index`), so `CachingStore(BaseStore)` where `BaseStore(Store)` inherits an unimported `Store` already has `Store`'s `PythonClassId` in `ancestors.cross_module` and is exempt.
- **Most-derived pruning:** Both imported and workspace candidates populate `extended_cross_module` from `summary.ancestor_ids`, and workspace candidates whose `ancestor_ids` reference the bound canonical module populate `extended_local_spans` via `local_class_name_span`, so matching both a base `Protocol` (local or imported) and an extended `SubProto` reports only `SubProto`.

### `D8` — `RuleDoc` and Existing Test Updates

- Update `RULE.declaration.doc` (`what_it_does` and `known_problems`) in [src/code_lint/rules/uninherited_protocol.rs](../../../src/code_lint/rules/uninherited_protocol.rs) to describe same-file, imported (including `if TYPE_CHECKING:`), and unimported same-package / test-file `Protocol` discovery, `[architecture]` boundary filtering, the explicit-base `@override` exemption, and remaining known limitations.
- Update the three existing tests affected by `A1-pkg`:
  1. `ignores_unimported_protocol_in_other_module` (`uninherited_protocol.rs`) → split into `ignores_unimported_protocol_in_other_top_level_package` (pass) and `uninherited_unimported_same_package_protocol` (fail).
  2. `type_checking_only_imported_protocol_exempt` (`uninherited_protocol.rs`) → move to fail (`uninherited_type_checking_imported_protocol`), plus add a cross-package `TYPE_CHECKING` import fail case and a forbidden `ignore-type-checking-imports = true` pass case.
  3. `evaluate_pre_tool_use_handles_cross_file_spillover_and_suppresses_legacy_cross_file_debt` (`src/hook/runner.rs:870-941`) → place `Store` in a second top-level package (`other_pkg/interfaces.py`) so the pre-edit baseline is genuinely clean for `MemoryStore` and the test verifies true cross-file spillover rather than summary-text drift.

### `D9` — Deferred Options and Triggers

| Deferred item | Why deferred now | Trigger to build |
| :--- | :--- | :--- |
| Per-package lazy directory walk & workspace `Protocol` MRO cache | One `OnceLock<Vec<PythonClassId>>` over `source_roots` handles multi-root, PEP 561, and overlays cleanly with `< 5 ms` cost on single-package repos (`mcp-python-sdk`, `trio`, `anyio`, `tach`) and ≤ 30 protocols. | Cold single-file `omnicoach hook` latency on a large multi-package Python monorepo exceeds `30 ms`, or MRO recomputation shows up in `omni_bench`. |
| `public-exports` filtering on unimported workspace `Protocol`s | Checking `public-exports` against a defining private submodule without a reverse re-export index would hide publicly re-exported `Protocol`s (`pkg.core.__init__` re-exporting `pkg.core._internal.Store`). | A downstream Python repo using `[architecture]` `public-exports` reports false positives on unexported internal `Protocol`s inside a permitted dependency component. |
| Import-cycle suppression when a downstream submodule extends a local `Protocol` | Rare outside circular module structures; `[architecture]` `submodules` already blocks forbidden reverse edges. | Real-world false positives where a module's class matches an unimported downstream sub-`Protocol` that imports the current module. |

---

## 4. Test Matrix and Acceptance Criteria

### Acceptance Criteria

1. All validated `A1-pkg` patterns (same-package prod, test-file cross-root, `TYPE_CHECKING` imports) are detected; cross-package prod collisions, out-of-project test files, nested subprojects (both flat files and nested packages), `TYPE_CHECKING`-only `Protocol` definitions, `Fallback`/`SourceRoot` collisions, and forbidden `[architecture]` edges (including under `ignore-type-checking-imports = true` and cross-component facades under `transitive-dependencies = false`) behave accurately.
2. `A2` suppresses explicit-base `@override` collisions (including `@overload` + `@override`) while keeping partial `@override`, bare-class `@override`, `Generic[T]`-only classes, and imported protocols unshadowed by an `A2`-dropped local protocol flagged.
3. Calling `ProjectContext::python` or `uninherited-protocol` in a mixed repo with both `.omnicoach.toml` `[architecture]` and Rust `define_architecture!` never triggers a Rust header scan or poisons `index.architecture_error()` when `Topic::ARCHITECTURE` rules are disabled.
4. `omnicoach` self-lint (`cargo run -- code .`), all architecture conformance and registry tests (`tests/architecture_conformance.rs`, `tests/registry.rs`), diff-scoped mutation testing (`cargo mutants --cap-lints=true --in-diff -- --lib`), and branch coverage (`cargo +nightly llvm-cov --lib --branch`) pass cleanly.

### Planned Unit & Rule Tests

- **`ast::python::file_summary`:** `PythonClassSummary::type_checking_only` on `if TYPE_CHECKING:` vs. `if not TYPE_CHECKING: ... else: ...` class definitions.
- **`project::python::paths`:** `top_level_python_package` (`"pkg.sub.mod"` → `Some("pkg")`, `"pkg"` → `Some("pkg")`, `""` / `".pkg"` / `"<root>"` / `"__init__"` → `None`) and `has_python_extension`.
- **`project::python::layout`:** `context_module_of_path` returning `SourceRoot` vs. `Fallback`, and `owned_module_of_path` (rejects both flat `/repo/subproject/interfaces.py` and nested `/repo/subproject/pkg/interfaces.py` under nested `.omnicoach.toml` / `pyproject.toml` / `.git` / `.jj`; preserves files directly under `best_root` and explicit monorepo root `packages/app/src`).
- **`project::python::architecture`:** `python_architecture_allows_import` covering allowed/forbidden cross-component, cross-component facade re-export with `transitive-dependencies = false`, forbidden re-exporting intermediary, same-component sibling re-export laundering, `require-component-coverage`, `isolate-children`, recursive `submodules` DAG, unmapped caller, and `from_macro_declarations = true`; plus regression test verifying `is_first_party_python_import` still handles `<root>`.
- **`project::python::index`:** `workspace_protocols` covering `"Protocol"` prefilter without empty `slots` insertion, PEP 561 `.pyi` precedence (including `.py` shadowed by a nested subproject `pkg/__init__.py`), test-file exclusion (default and custom anchored `test-patterns`), nested subproject isolation, `TYPE_CHECKING`-only `Protocol` exclusion, runtime last-binding-wins (`if not TYPE_CHECKING: class Store(Protocol): ... else: class Store(Protocol): ...` aligned with `resolve_class`), nested `source_roots` deduplication, `merge_source_roots` invalidating both `workspace_protocols` and `slots`, and `OverlayFileSource` unsaved buffers.
- **`project::context`:** `ProjectContext::is_test_path` with relative subproject paths and `ProjectIndex::new` default `root_dir`; `configured_architecture_spec()` leaving `architecture_error()` `None` in a conflicting TOML + Rust macro repo.
- **`project::python::query`:** `imported_protocol_bindings` (runtime + `TYPE_CHECKING`, `import_module` before re-export, self-import skip for both `SourceRoot` and `Fallback`, `Fallback`/`SourceRoot` name-collision isolation, `TYPE_CHECKING`-only target skip), `workspace_protocol_ids` returning `&[]` outside `project_root`, `protocol_summary` (including `None` for non-`Protocol` `PythonClassId` and `qualified_name()`).
- **`rules::uninherited_protocol` (`rule_test!` — respecting `tests/registry.rs` naming and no standalone `#[test]` inside rule files):**
  - **Pass:** `ignores_unimported_protocol_in_other_top_level_package`, `ignores_unimported_protocol_in_forbidden_architecture_component`, `ignores_type_checking_imported_protocol_when_architecture_forbids_edge`, `ignores_unimported_protocol_in_isolated_sibling_submodule`, `ignores_protocol_defined_only_in_other_test_file`, `ignores_type_checking_only_protocol_definition`, `ignores_protocol_in_nested_subproject`, `inherits_unimported_protocol_through_imported_base`, `inherits_runtime_protocol_redefined_under_not_type_checking`, `exempts_external_base_when_all_protocol_methods_override`, `exempts_external_base_with_overloaded_override`, `shadowed_imported_protocol_does_not_duplicate_as_workspace`.
  - **Fail:** `uninherited_unimported_same_package_protocol`, `uninherited_unimported_protocol_in_test_file_outside_src`, `uninherited_type_checking_imported_protocol`, `uninherited_cross_package_type_checking_imported_protocol`, `uninherited_unimported_protocol_in_allowed_architecture_component`, `uninherited_facade_reexported_protocol_with_nontransitive_architecture`, `most_derived_unimported_subprotocol_supersedes_imported_base_protocol`, `flags_external_base_when_only_subset_of_methods_override`, `flags_generic_only_base_even_when_all_methods_override`, `flags_no_base_class_even_when_all_methods_override`, `local_protocol_exempted_by_override_does_not_shadow_imported_protocol` (scoped inside `def build() -> None:` so `RepeatCheck::SameCode` isolates copies).
- **`code_lint::runner` (integration test):** Assert end-to-end diagnostic summary formats an unimported match as `` `pkg.interfaces.Store` `` and an aliased imported match as `` `KVStore` ``.

---

## 5. Atomic Commit Plan

1. **Commit 1 — `feat(uninherited-protocol): discover unimported same-package and TYPE_CHECKING Protocols`:**
   - `src/architecture.rs` (`query => [architecture, index, layout, paths]`).
   - `src/code_lint/ast/python/file_summary.rs` (`PythonClassSummary::type_checking_only`).
   - `src/code_lint/project/python/paths.rs` (`top_level_python_package`, moved `has_python_extension`; reused in `facts.rs` & `architecture.rs::direct_child_in_python_root`).
   - `src/code_lint/project/python/layout.rs` (`PythonModuleLocation`, `owned_module_of_path`, `bool`-returning root merges).
   - `src/code_lint/project/python/architecture.rs` (`python_architecture_allows_import`).
   - `src/code_lint/project/python/index.rs` (`workspace_protocols`, `peek_cached_summary`, `resolve_class_index`, invalidating root-merge methods clearing both `workspace_protocols` and `slots`, `PythonClassId::top_level_package`).
   - `src/code_lint/project/context/{index,query,discovery}.rs` (`root_dir` default, `configured_architecture_spec`, `is_test_path`, drop unused `source` parameter on `merge_inferred_source_roots`).
   - `src/code_lint/project/python/query.rs` and `src/code_lint/project/{python,}.rs` (`ImportedProtocolBinding`, `ProtocolSummary`, `bound_module_for_summary`, fact queries).
   - `tests/architecture_conformance.rs` (remove stale `"ImportedProtocolSummary"` from `ALLOWED_FACADE_DELEGATION_BINDINGS`).
   - `src/code_lint/rules/uninherited_protocol.rs` (`A1-pkg` policy, `RuleDoc`, tests), `src/code_lint/runner.rs` (message-format test), and `src/hook/runner.rs` (spillover fixture moved to cross-package `other_pkg/interfaces.py`).
2. **Commit 2 — `feat(uninherited-protocol): exempt explicit-base classes overriding all Protocol methods`:**
   - `src/code_lint/rules/uninherited_protocol.rs` (`A2` guard, `RuleDoc` note, and `A2` pass/fail tests).

### Verification Gate

- `cargo test`
- `cargo clippy --all-targets`
- `cargo run -- code .`
- `cargo mutants --cap-lints=true --in-diff -- --lib`
- `cargo +nightly llvm-cov --lib --branch`

## References

- [PEP 544 — Protocols: Structural subtyping (static duck typing)](https://peps.python.org/pep-0544/): explicit protocol inheritance, sub-protocol merging, and read-only attribute rules.
- [PEP 561 — Distributing and Packaging Type Information](https://peps.python.org/pep-0561/): `.pyi` stub precedence over `.py` implementation modules.
- [PEP 698 — Override Decorator for Static Typing](https://peps.python.org/pep-0698/): `@typing.override` semantics proving a method overrides a base-class method.
- [ADR 006: Architectural DAG Specification and Conformance Checking](../decisions/006_architectural_dag_and_conformance.md) and [ADR 012: Module Placement by Abstraction](../decisions/012_module_placement_by_abstraction.md).
- [05_followups_validation.md](05_followups_validation.md): pre-registered G2–G4 empirical evidence behind `A1-pkg`, `A2`, and dropping `A3`.

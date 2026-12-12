//! Memoized Python cross-file module summary index and symbol/re-export resolution.

use super::architecture::evaluate_python_file_architecture;
use super::layout::{PythonLayout, PythonModuleLocation};
use super::paths::{
    has_python_extension, is_python_package_init, resolve_relative_python_module,
    top_level_python_package,
};
use crate::code_lint::ast::ParsedFile;
use crate::code_lint::ast::python::{
    ExportedAll, PythonClassSummary, PythonFileSummary, PythonImportBinding, PythonLocalImports,
    summarize_python_file,
};
use crate::code_lint::project::foundation::{
    ArchitectureSpec, FileArchitectureFindings, FileSource, KnownModulePrefix, ProjectConfig,
    ProjectSourceFile, ResolvedModuleTarget, longest_known_module_prefix,
};
use crate::diagnostic::Language;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

const MAX_REEXPORT_HOPS: usize = 8;
const MAX_STAR_IMPORTS_PER_QUERY: usize = 32;
const PROTOCOL_PREFILTER: &str = "Protocol";

/// Unique identity of a top-level Python class within a project (`module` + source-order `class_index`).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct PythonClassId {
    /// Canonical dotted module path (`"pkg.interfaces"`).
    pub module: String,
    /// 0-based index in [`PythonFileSummary::classes`].
    pub class_index: usize,
}

impl PythonClassId {
    /// Leading top-level Python package segment of [`Self::module`], if valid.
    #[must_use]
    pub(in crate::code_lint) fn top_level_package(&self) -> Option<&str> {
        top_level_python_package(&self.module)
    }
}

/// Outcome of resolving a symbol or module reference in a Python module.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum ResolvedPythonTarget {
    Symbol { module: String, name: String },
    Module(String),
    Unknown,
}

type PythonSlot = Arc<OnceLock<Option<Arc<PythonFileSummary>>>>;

/// Memoized Python module summary index for a single project.
pub(in crate::code_lint::project) struct PythonIndex<'s> {
    layout: PythonLayout,
    source: &'s dyn FileSource,
    slots: Mutex<HashMap<String, PythonSlot>>,
    file_slots: Mutex<HashMap<PathBuf, PythonSlot>>,
    workspace_protocols: OnceLock<Vec<PythonClassId>>,
}

impl<'s> PythonIndex<'s> {
    /// Constructs a memoized [`PythonIndex`] for `layout` and `source`.
    #[must_use]
    pub(in crate::code_lint::project) fn new(
        layout: PythonLayout,
        source: &'s dyn FileSource,
    ) -> Self {
        Self {
            layout,
            source,
            slots: Mutex::new(HashMap::new()),
            file_slots: Mutex::new(HashMap::new()),
            workspace_protocols: OnceLock::new(),
        }
    }

    /// Python layout used by this index.
    #[must_use]
    pub(in crate::code_lint::project) const fn layout(&self) -> &PythonLayout {
        &self.layout
    }

    /// Clears memoized summaries and workspace `Protocol` entries (for example when project
    /// source roots or test-path configuration change).
    pub(in crate::code_lint::project) fn invalidate_cached_summaries(&mut self) {
        let _ = self.workspace_protocols.take();
        self.slots
            .get_mut()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
        self.file_slots
            .get_mut()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
    }

    /// Merges additional discovered Python source roots into this index, invalidating memoized
    /// summaries and workspace `Protocol` entries whenever `source_roots` change.
    pub(in crate::code_lint::project) fn merge_source_roots(&mut self, additional: &[PathBuf]) {
        if self.layout.merge_source_roots(additional) {
            self.invalidate_cached_summaries();
        }
    }

    /// Scans `files` for nested Python subpackages under `project_root` and merges their inferred
    /// source roots, invalidating memoized summaries and workspace `Protocol` entries when roots change.
    pub(in crate::code_lint::project) fn merge_inferred_subpackage_roots(
        &mut self,
        files: &[ProjectSourceFile],
    ) {
        if self
            .layout
            .merge_inferred_subpackage_roots(files, self.source)
        {
            self.invalidate_cached_summaries();
        }
    }

    /// Evaluates Python architectural conformance findings for `file` (`path`).
    #[must_use]
    pub(in crate::code_lint::project) fn evaluate_file_architecture(
        &self,
        file: &ParsedFile,
        path: &Path,
        spec: &ArchitectureSpec,
    ) -> FileArchitectureFindings {
        evaluate_python_file_architecture(
            file,
            path,
            &self.layout,
            self.source,
            spec,
            |module, symbol| match self.resolve_written_name(module, symbol) {
                ResolvedPythonTarget::Symbol { module, .. }
                | ResolvedPythonTarget::Module(module) => Some(module),
                ResolvedPythonTarget::Unknown => None,
            },
        )
    }

    /// Seeds the memoized summary for `path` from an already-parsed Python [`ParsedFile`].
    pub(in crate::code_lint::project) fn seed_from_parsed(&self, path: &Path, parsed: &ParsedFile) {
        if let Some(location) = self.layout.context_module_of_path(path) {
            self.seed_summary_slots(path, location.as_str(), || {
                Arc::new(summarize_python_file(parsed))
            });
        }
    }

    /// Seeds and returns the memoized [`PythonFileSummary`] for a parsed Python module
    /// (`full_path` with resolved `module_path`), preserving PEP 561 `.pyi` stub precedence.
    pub(super) fn seed_module(
        &self,
        full_path: &Path,
        module_path: &str,
        parsed: &ParsedFile,
    ) -> Arc<PythonFileSummary> {
        let summary = Arc::new(summarize_python_file(parsed));
        self.seed_summary_slots(full_path, module_path, || Arc::clone(&summary));
        summary
    }

    /// Resolves a normalized dotted Python reference path (`"pkg.build_plan"`, `"pkg.core.Parser.parse"`)
    /// across `known_modules`, their `module_symbols`, and package/submodule re-exports.
    #[must_use]
    pub(super) fn resolve_module_target(
        &self,
        normalized: &str,
        known_modules: &HashSet<&str>,
        module_symbols: &HashMap<&str, HashSet<String>>,
    ) -> Option<ResolvedModuleTarget> {
        if known_modules.contains(normalized) {
            return Some(ResolvedModuleTarget {
                module: normalized.to_owned(),
                symbol: None,
            });
        }
        let KnownModulePrefix {
            module: base_module,
            remainder,
        } = longest_known_module_prefix(normalized, ".", known_modules)?;
        if let Some(resolved) =
            self.resolve_symbol_or_module(base_module, remainder, known_modules, module_symbols)
        {
            return Some(resolved);
        }
        if let Some((symbol_prefix, member)) = remainder.rsplit_once('.')
            && let Some(prefix_target) = self.resolve_symbol_or_module(
                base_module,
                symbol_prefix,
                known_modules,
                module_symbols,
            )
            && let Some(first_symbol) = prefix_target.symbol
        {
            let method_candidate = format!("{first_symbol}::{member}");
            let resolved_symbol = if module_symbols
                .get(prefix_target.module.as_str())
                .is_some_and(|set| set.contains(&method_candidate))
            {
                method_candidate
            } else {
                first_symbol
            };
            return Some(ResolvedModuleTarget {
                module: prefix_target.module,
                symbol: Some(resolved_symbol),
            });
        }
        let mut segments = remainder.split('.').filter(|segment| !segment.is_empty());
        let first = segments.next().map(str::to_owned)?;
        if let Some(member) = segments.next() {
            let method_candidate = format!("{first}::{member}");
            if module_symbols
                .get(base_module)
                .is_some_and(|set| set.contains(&method_candidate))
            {
                return Some(ResolvedModuleTarget {
                    module: base_module.to_owned(),
                    symbol: Some(method_candidate),
                });
            }
        }
        Some(ResolvedModuleTarget {
            module: base_module.to_owned(),
            symbol: Some(first),
        })
    }

    /// Returns the memoized [`PythonFileSummary`] for `module`, loading it on demand from
    /// source roots first and then from project-root fallback modules (for example `tests.helpers`
    /// in a `src/`-layout repository).
    #[must_use]
    pub(in crate::code_lint::project) fn summary(
        &self,
        module: &str,
    ) -> Option<Arc<PythonFileSummary>> {
        let slot = self.slot(module);
        slot.get_or_init(|| {
            let file_path = self
                .layout
                .module_file(module, self.source)
                .or_else(|| self.layout.fallback_module_file(module, self.source))?;
            let text = self.source.read_to_string(&file_path).ok()?;
            let parsed = ParsedFile::new(&text, Language::Python);
            Some(Arc::new(summarize_python_file(&parsed)))
        })
        .clone()
    }

    /// Returns true if `resolved_path` is the canonical PEP 561 source-root file for `module`.
    #[must_use]
    pub(super) fn is_canonical_module_file(&self, resolved_path: &Path, module: &str) -> bool {
        self.layout.module_file(module, self.source).as_deref() == Some(resolved_path)
    }

    /// Returns true if `module` resolves to a file under [`PythonLayout::source_roots`].
    #[must_use]
    pub(super) fn has_source_root_module(&self, module: &str) -> bool {
        self.layout.module_file(module, self.source).is_some()
    }

    /// Returns the memoized [`PythonFileSummary`] for a specific resolved file `resolved_path` at
    /// `location`, sharing the canonical module slot when `resolved_path` is the canonical
    /// `module_file` and isolating `.py` files shadowed by `.pyi` stubs or colliding fallback
    /// files in path-keyed slots.
    #[must_use]
    pub(super) fn summary_for_path(
        &self,
        resolved_path: &Path,
        location: &PythonModuleLocation,
    ) -> Option<Arc<PythonFileSummary>> {
        if let PythonModuleLocation::SourceRoot(module) = location
            && self.is_canonical_module_file(resolved_path, module)
        {
            return self.summary(module);
        }
        let slot = self.file_slot(resolved_path);
        slot.get_or_init(|| {
            let text = self.source.read_to_string(resolved_path).ok()?;
            let parsed = ParsedFile::new(&text, Language::Python);
            Some(Arc::new(summarize_python_file(&parsed)))
        })
        .clone()
    }

    /// Returns the lazily indexed, deterministically sorted runtime top-level `Protocol` classes
    /// declared across non-test modules under [`PythonLayout::source_roots`].
    #[must_use]
    pub(super) fn workspace_protocols(&self, config: &ProjectConfig) -> &[PythonClassId] {
        self.workspace_protocols
            .get_or_init(|| self.collect_workspace_protocols(config))
    }

    /// Resolves a base-class expression of `from_module` (occurring at `before_class_index`, or `None`
    /// for top-level lookup) to a concrete [`PythonClassId`].
    #[must_use]
    pub(super) fn resolve_class(
        &self,
        from_module: &str,
        written_base: &str,
        before_class_index: Option<usize>,
    ) -> Option<PythonClassId> {
        let summary = self.summary(from_module)?;
        let is_package_init = self.is_module_package_init(from_module);
        self.resolve_class_in_summary(
            from_module,
            &summary,
            is_package_init,
            written_base,
            before_class_index,
        )
    }

    /// Resolves a base-class expression using an explicit [`PythonFileSummary`] and package-init
    /// flag (so `.py` implementations shadowed by `.pyi` stubs and colliding fallback files resolve
    /// bases against their own imports rather than the canonical module slot).
    #[must_use]
    pub(super) fn resolve_class_in_summary(
        &self,
        from_module: &str,
        summary: &PythonFileSummary,
        is_package_init: bool,
        written_base: &str,
        before_class_index: Option<usize>,
    ) -> Option<PythonClassId> {
        if !written_base.contains('.') {
            let limit = before_class_index.unwrap_or(summary.classes.len());
            let clamped = limit.min(summary.classes.len());
            if let Some(position) =
                resolve_runtime_class_index(&summary.classes[..clamped], written_base)
            {
                return Some(PythonClassId {
                    module: from_module.to_owned(),
                    class_index: position,
                });
            }
            if before_class_index.is_some()
                && summary.defined_names.contains(written_base)
                && !summary.imports.contains_key(written_base)
            {
                return None;
            }
        }
        let resolved_target = if written_base.contains('.') {
            self.resolve_written_name_in_summary(
                from_module,
                summary,
                is_package_init,
                written_base,
            )
        } else {
            let mut visited = HashSet::new();
            if let Some(binding) = summary.imports.get(written_base)
                && !binding.type_checking_only
            {
                self.resolve_import_binding(from_module, is_package_init, binding, 0, &mut visited)
            } else {
                let via_star = self.resolve_via_star_imports(
                    from_module,
                    summary,
                    is_package_init,
                    written_base,
                    0,
                    &mut visited,
                );
                if via_star == ResolvedPythonTarget::Unknown {
                    let limit = before_class_index.unwrap_or(summary.classes.len());
                    let clamped = limit.min(summary.classes.len());
                    if let Some(position) =
                        resolve_class_index(&summary.classes[..clamped], written_base)
                    {
                        return Some(PythonClassId {
                            module: from_module.to_owned(),
                            class_index: position,
                        });
                    }
                    summary.imports.get(written_base).map_or(
                        ResolvedPythonTarget::Unknown,
                        |binding| {
                            self.resolve_import_binding(
                                from_module,
                                is_package_init,
                                binding,
                                0,
                                &mut visited,
                            )
                        },
                    )
                } else {
                    via_star
                }
            }
        };
        self.resolve_target_class(resolved_target)
    }

    /// Resolves a base-class expression against enclosing non-module lexical imports (`def` or
    /// direct `class` body imports preceding a nested class).
    #[must_use]
    pub(super) fn resolve_class_via_local_imports(
        &self,
        from_module: &str,
        is_package_init: bool,
        local_imports: &PythonLocalImports,
        written_base: &str,
    ) -> Option<PythonClassId> {
        let mut parts = written_base.split('.');
        let head = parts.next()?;
        let binding = local_imports.imports.get(head)?;
        let rest: Vec<&str> = parts.collect();
        let mut visited = HashSet::new();
        let head_target =
            self.resolve_import_binding(from_module, is_package_init, binding, 0, &mut visited);
        let target = if rest.is_empty() {
            head_target
        } else if let ResolvedPythonTarget::Module(base_module) = head_target {
            self.resolve_dotted_from_module(
                &local_imports.imported_submodules,
                &base_module,
                &rest,
                1,
                &mut visited,
            )
        } else {
            ResolvedPythonTarget::Unknown
        };
        self.resolve_target_class(target)
    }

    #[must_use]
    pub(super) fn resolve_import_binding(
        &self,
        from_module: &str,
        is_package_init: bool,
        binding: &PythonImportBinding,
        depth: usize,
        visited: &mut HashSet<(String, String)>,
    ) -> ResolvedPythonTarget {
        if depth > MAX_REEXPORT_HOPS {
            return ResolvedPythonTarget::Unknown;
        }
        let Some(target_module) = resolve_relative_python_module(
            from_module,
            is_package_init,
            binding.level,
            binding.module.as_deref(),
        ) else {
            return ResolvedPythonTarget::Unknown;
        };

        let Some(imported_name) = &binding.imported_name else {
            if self.summary(&target_module).is_some()
                || self.layout.is_namespace_dir(&target_module, self.source)
            {
                return ResolvedPythonTarget::Module(target_module);
            }
            return ResolvedPythonTarget::Unknown;
        };

        let candidate_submodule = if target_module.is_empty() {
            imported_name.clone()
        } else {
            format!("{target_module}.{imported_name}")
        };
        if let Some(module_summary) = self.summary(&target_module) {
            let target_is_init = self.is_module_package_init(&target_module);
            let resolved = self.resolve_symbol_in_summary(
                &target_module,
                &module_summary,
                target_is_init,
                imported_name,
                depth,
                visited,
            );
            if resolved != ResolvedPythonTarget::Unknown {
                return resolved;
            }
        }
        if self.summary(&candidate_submodule).is_some()
            || self
                .layout
                .is_namespace_dir(&candidate_submodule, self.source)
        {
            return ResolvedPythonTarget::Module(candidate_submodule);
        }
        ResolvedPythonTarget::Unknown
    }

    fn seed_summary_slots(
        &self,
        full_path: &Path,
        module_path: &str,
        build_summary: impl Fn() -> Arc<PythonFileSummary>,
    ) {
        let mut cached = None;
        let mut get_summary = || Arc::clone(cached.get_or_insert_with(&build_summary));
        let resolved = self.layout.resolve_query_path(full_path);
        if let Some(module) = self.layout.module_of_path(&resolved)
            && self.layout.module_file(&module, self.source).as_deref() == Some(resolved.as_path())
        {
            let slot = self.slot(&module);
            let _ = slot.get_or_init(|| Some(get_summary()));
            return;
        }
        let file_slot = self.file_slot(&resolved);
        let _ = file_slot.get_or_init(|| Some(get_summary()));
        if self.layout.module_file(module_path, self.source).is_none() {
            let fallback_matches = self
                .layout
                .fallback_module_file(module_path, self.source)
                .is_none_or(|fallback| fallback == resolved);
            if fallback_matches {
                let slot = self.slot(module_path);
                let _ = slot.get_or_init(|| Some(get_summary()));
            }
        }
    }

    fn resolve_symbol_or_module(
        &self,
        base_module: &str,
        path: &str,
        known_modules: &HashSet<&str>,
        module_symbols: &HashMap<&str, HashSet<String>>,
    ) -> Option<ResolvedModuleTarget> {
        if !path.contains('.')
            && module_symbols
                .get(base_module)
                .is_some_and(|set| set.contains(path))
        {
            return Some(ResolvedModuleTarget {
                module: base_module.to_owned(),
                symbol: Some(path.to_owned()),
            });
        }
        match self.resolve_written_name(base_module, path) {
            ResolvedPythonTarget::Symbol { module, name }
                if known_modules.contains(module.as_str()) =>
            {
                Some(ResolvedModuleTarget {
                    module,
                    symbol: Some(name),
                })
            }
            ResolvedPythonTarget::Module(module) if known_modules.contains(module.as_str()) => {
                Some(ResolvedModuleTarget {
                    module,
                    symbol: None,
                })
            }
            ResolvedPythonTarget::Symbol { .. }
            | ResolvedPythonTarget::Module(_)
            | ResolvedPythonTarget::Unknown => None,
        }
    }

    fn resolve_written_name(&self, from_module: &str, written: &str) -> ResolvedPythonTarget {
        let mut visited = HashSet::new();
        self.resolve_name_bounded(from_module, written, 0, &mut visited)
    }

    fn resolve_written_name_in_summary(
        &self,
        from_module: &str,
        summary: &PythonFileSummary,
        is_package_init: bool,
        written: &str,
    ) -> ResolvedPythonTarget {
        let mut visited = HashSet::new();
        self.resolve_name_in_summary_bounded(
            from_module,
            summary,
            is_package_init,
            written,
            0,
            &mut visited,
        )
    }

    fn resolve_name_bounded(
        &self,
        from_module: &str,
        written: &str,
        depth: usize,
        visited: &mut HashSet<(String, String)>,
    ) -> ResolvedPythonTarget {
        let Some(summary) = self.summary(from_module) else {
            return ResolvedPythonTarget::Unknown;
        };
        let is_package_init = self.is_module_package_init(from_module);
        self.resolve_name_in_summary_bounded(
            from_module,
            &summary,
            is_package_init,
            written,
            depth,
            visited,
        )
    }

    fn resolve_name_in_summary_bounded(
        &self,
        from_module: &str,
        summary: &PythonFileSummary,
        is_package_init: bool,
        written: &str,
        depth: usize,
        visited: &mut HashSet<(String, String)>,
    ) -> ResolvedPythonTarget {
        if depth > MAX_REEXPORT_HOPS
            || !visited.insert((from_module.to_owned(), written.to_owned()))
        {
            return ResolvedPythonTarget::Unknown;
        }
        let mut parts = written.split('.');
        let Some(head) = parts.next() else {
            return ResolvedPythonTarget::Unknown;
        };
        let rest: Vec<&str> = parts.collect();

        if rest.is_empty() {
            return self.resolve_symbol_in_summary(
                from_module,
                summary,
                is_package_init,
                head,
                depth,
                visited,
            );
        }

        let head_target = if let Some(binding) = summary.imports.get(head) {
            self.resolve_import_binding(from_module, is_package_init, binding, depth + 1, visited)
        } else {
            self.resolve_via_star_imports(
                from_module,
                summary,
                is_package_init,
                head,
                depth + 1,
                visited,
            )
        };
        let ResolvedPythonTarget::Module(base_module) = head_target else {
            return ResolvedPythonTarget::Unknown;
        };
        self.resolve_dotted_from_module(
            &summary.imported_submodules,
            &base_module,
            &rest,
            depth + 1,
            visited,
        )
    }

    fn resolve_dotted_from_module(
        &self,
        from_imported_submodules: &HashSet<String>,
        base_module: &str,
        segments: &[&str],
        depth: usize,
        visited: &mut HashSet<(String, String)>,
    ) -> ResolvedPythonTarget {
        if segments.is_empty() {
            return ResolvedPythonTarget::Module(base_module.to_owned());
        }
        let mut cursor = base_module.to_owned();
        for (index, segment) in segments.iter().enumerate() {
            let next_module = format!("{cursor}.{segment}");
            let is_last = index + 1 == segments.len();
            let cursor_summary = self.summary(&cursor);
            let submodule_imported = from_imported_submodules.contains(&next_module)
                || cursor_summary
                    .as_ref()
                    .is_some_and(|summary| summary.imported_submodules.contains(&next_module));
            let next_is_module = self.summary(&next_module).is_some()
                || self.layout.is_namespace_dir(&next_module, self.source);
            if !is_last {
                if let Some(ref module_summary) = cursor_summary {
                    let cursor_is_init = self.is_module_package_init(&cursor);
                    if let Some(reexport) = module_summary.imports.get(*segment)
                        && let ResolvedPythonTarget::Module(target_mod) = self
                            .resolve_import_binding(
                                &cursor,
                                cursor_is_init,
                                reexport,
                                depth + 1,
                                visited,
                            )
                    {
                        cursor = target_mod;
                        continue;
                    }
                    if let ResolvedPythonTarget::Module(target_mod) = self.resolve_via_star_imports(
                        &cursor,
                        module_summary,
                        cursor_is_init,
                        segment,
                        depth + 1,
                        visited,
                    ) {
                        cursor = target_mod;
                        continue;
                    }
                }
                if submodule_imported && next_is_module {
                    cursor = next_module;
                    continue;
                }
                return ResolvedPythonTarget::Unknown;
            }
            if let Some(module_summary) = cursor_summary {
                let cursor_is_init = self.is_module_package_init(&cursor);
                let resolved = self.resolve_symbol_in_summary(
                    &cursor,
                    &module_summary,
                    cursor_is_init,
                    segment,
                    depth,
                    visited,
                );
                if resolved != ResolvedPythonTarget::Unknown {
                    return resolved;
                }
            }
            if submodule_imported && next_is_module {
                return ResolvedPythonTarget::Module(next_module);
            }
            return ResolvedPythonTarget::Unknown;
        }
        ResolvedPythonTarget::Unknown
    }

    fn resolve_symbol_in_summary(
        &self,
        module: &str,
        summary: &PythonFileSummary,
        is_package_init: bool,
        symbol: &str,
        depth: usize,
        visited: &mut HashSet<(String, String)>,
    ) -> ResolvedPythonTarget {
        if summary.defined_names.contains(symbol) {
            return ResolvedPythonTarget::Symbol {
                module: module.to_owned(),
                name: symbol.to_owned(),
            };
        }
        if let Some(binding) = summary.imports.get(symbol)
            && !binding.type_checking_only
        {
            return self.resolve_import_binding(
                module,
                is_package_init,
                binding,
                depth + 1,
                visited,
            );
        }
        let via_star = self.resolve_via_star_imports(
            module,
            summary,
            is_package_init,
            symbol,
            depth + 1,
            visited,
        );
        if via_star != ResolvedPythonTarget::Unknown {
            return via_star;
        }
        if summary.type_checking_defined_names.contains(symbol) {
            return ResolvedPythonTarget::Symbol {
                module: module.to_owned(),
                name: symbol.to_owned(),
            };
        }
        if let Some(binding) = summary.imports.get(symbol)
            && binding.type_checking_only
        {
            return self.resolve_import_binding(
                module,
                is_package_init,
                binding,
                depth + 1,
                visited,
            );
        }
        ResolvedPythonTarget::Unknown
    }

    fn resolve_via_star_imports(
        &self,
        from_module: &str,
        summary: &PythonFileSummary,
        is_package_init: bool,
        symbol: &str,
        depth: usize,
        visited: &mut HashSet<(String, String)>,
    ) -> ResolvedPythonTarget {
        if depth > MAX_REEXPORT_HOPS || symbol.starts_with('_') {
            return ResolvedPythonTarget::Unknown;
        }
        for star in summary
            .star_imports
            .iter()
            .take(MAX_STAR_IMPORTS_PER_QUERY)
            .rev()
        {
            let Some(star_module) = resolve_relative_python_module(
                from_module,
                is_package_init,
                star.level,
                star.module.as_deref(),
            ) else {
                continue;
            };
            let Some(star_summary) = self.summary(&star_module) else {
                continue;
            };
            if let ExportedAll::Explicit(allowed) = &star_summary.exported_all
                && !allowed.iter().any(|item| item == symbol)
            {
                continue;
            }
            let resolved = self.resolve_name_bounded(&star_module, symbol, depth + 1, visited);
            if resolved != ResolvedPythonTarget::Unknown {
                return resolved;
            }
        }
        ResolvedPythonTarget::Unknown
    }

    fn resolve_target_class(&self, target: ResolvedPythonTarget) -> Option<PythonClassId> {
        match target {
            ResolvedPythonTarget::Symbol { module, name } => {
                let target_summary = self.summary(&module)?;
                let class_index = resolve_class_index(&target_summary.classes, &name)?;
                Some(PythonClassId {
                    module,
                    class_index,
                })
            }
            ResolvedPythonTarget::Module(_) | ResolvedPythonTarget::Unknown => None,
        }
    }

    fn is_module_package_init(&self, module: &str) -> bool {
        self.layout
            .module_file(module, self.source)
            .or_else(|| self.layout.fallback_module_file(module, self.source))
            .is_some_and(|file_path| is_python_package_init(&file_path))
    }

    fn collect_workspace_protocols(&self, config: &ProjectConfig) -> Vec<PythonClassId> {
        let mut seen_modules = HashSet::new();
        let mut protocols = Vec::new();
        for root in &self.layout.source_roots {
            let Ok(walked_paths) = self.source.walk_files(root) else {
                continue;
            };
            for file_path in walked_paths {
                if !has_python_extension(&file_path) {
                    continue;
                }
                let resolved = self.layout.resolve_query_path(&file_path);
                if config.is_test_path(&resolved) {
                    continue;
                }
                let Some(module) = self.layout.owned_module_of_path(&resolved, self.source) else {
                    continue;
                };
                if !seen_modules.insert(module.clone()) {
                    continue;
                }
                let Some(canonical_path) = self.layout.module_file(&module, self.source) else {
                    continue;
                };
                if canonical_path != resolved
                    && (config.is_test_path(&canonical_path)
                        || self
                            .layout
                            .owned_module_of_path(&canonical_path, self.source)
                            .as_deref()
                            != Some(module.as_str()))
                {
                    continue;
                }
                let Some(summary) = self.workspace_protocol_summary(&module, &canonical_path)
                else {
                    continue;
                };
                for class_index in runtime_protocol_indices(&summary.classes) {
                    protocols.push(PythonClassId {
                        module: module.clone(),
                        class_index,
                    });
                }
            }
        }
        protocols.sort_by(|left, right| {
            left.module
                .cmp(&right.module)
                .then_with(|| left.class_index.cmp(&right.class_index))
        });
        protocols
    }

    fn workspace_protocol_summary(
        &self,
        module: &str,
        canonical_path: &Path,
    ) -> Option<Arc<PythonFileSummary>> {
        if let CachedSummary::Hit(cached) = self.peek_cached_summary(module) {
            return cached;
        }
        let text = self.source.read_to_string(canonical_path).ok()?;
        if !text.contains(PROTOCOL_PREFILTER) {
            return None;
        }
        let slot = self.slot(module);
        slot.get_or_init(|| {
            let parsed = ParsedFile::new(&text, Language::Python);
            Some(Arc::new(summarize_python_file(&parsed)))
        })
        .clone()
    }

    fn peek_cached_summary(&self, module: &str) -> CachedSummary {
        let Some(slot) = self
            .slots
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(module)
            .cloned()
        else {
            return CachedSummary::Miss;
        };
        slot.get().map_or(CachedSummary::Miss, |cached| {
            CachedSummary::Hit(cached.clone())
        })
    }

    fn slot(&self, module: &str) -> PythonSlot {
        let mut guard = self
            .slots
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(existing) = guard.get(module) {
            return Arc::clone(existing);
        }
        let slot = Arc::new(OnceLock::new());
        guard.insert(module.to_owned(), Arc::clone(&slot));
        slot
    }

    fn file_slot(&self, resolved_path: &Path) -> PythonSlot {
        let mut guard = self
            .file_slots
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(existing) = guard.get(resolved_path) {
            return Arc::clone(existing);
        }
        let slot = Arc::new(OnceLock::new());
        guard.insert(resolved_path.to_path_buf(), Arc::clone(&slot));
        slot
    }
}

/// Returns the last top-level runtime (`!type_checking_only`) class index matching `name`.
#[must_use]
pub(super) fn resolve_runtime_class_index(
    classes: &[PythonClassSummary],
    name: &str,
) -> Option<usize> {
    classes
        .iter()
        .rposition(|class_summary| class_summary.name == name && !class_summary.type_checking_only)
}

enum CachedSummary {
    Hit(Option<Arc<PythonFileSummary>>),
    Miss,
}

fn resolve_class_index(classes: &[PythonClassSummary], name: &str) -> Option<usize> {
    resolve_runtime_class_index(classes, name).or_else(|| {
        classes
            .iter()
            .rposition(|class_summary| class_summary.name == name)
    })
}

fn runtime_protocol_indices(classes: &[PythonClassSummary]) -> Vec<usize> {
    let mut last_runtime_by_name: HashMap<&str, usize> = HashMap::new();
    for (class_index, class_summary) in classes.iter().enumerate() {
        if !class_summary.type_checking_only {
            last_runtime_by_name.insert(class_summary.name.as_str(), class_index);
        }
    }
    last_runtime_by_name
        .into_values()
        .filter(|&class_index| classes[class_index].is_protocol)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::code_lint::project::foundation::{
        MemoryFileSource, OverlayFileSource, WorkspaceAnchor,
    };

    #[test]
    fn dotted_submodule_resolution_requires_explicit_submodule_import() {
        let root = Path::new("/repo");
        let source = MemoryFileSource::from_relative_files(
            root,
            &[
                (".omnicoach.toml", ""),
                ("pkg/__init__.py", ""),
                ("pkg/sub.py", "class Store:\n    pass\n"),
                (
                    "pkg/with_sub_import.py",
                    indoc::indoc! {"
                        import pkg.sub
                        class Impl(pkg.sub.Store):
                            pass
                    "},
                ),
                (
                    "pkg/bare_pkg_import.py",
                    indoc::indoc! {"
                        import pkg
                        class Impl(pkg.sub.Store):
                            pass
                    "},
                ),
            ],
        );
        let layout = PythonLayout::discover(
            WorkspaceAnchor::new(root.to_path_buf(), None),
            root,
            None,
            &source,
            &[],
        );
        let index = PythonIndex::new(layout, &source);
        let resolved_with_sub =
            index.resolve_class("pkg.with_sub_import", "pkg.sub.Store", Some(0));
        let resolved_bare_pkg =
            index.resolve_class("pkg.bare_pkg_import", "pkg.sub.Store", Some(0));

        assert_eq!(
            resolved_with_sub,
            Some(PythonClassId {
                module: "pkg.sub".to_owned(),
                class_index: 0,
            })
        );
        assert_eq!(resolved_bare_pkg, None);
    }

    #[test]
    fn resolve_module_target_resolves_module_alias_and_reexported_class_methods() {
        let root = Path::new("/repo");
        let source = MemoryFileSource::from_relative_files(
            root,
            &[
                (
                    "pyproject.toml",
                    indoc::indoc! {r#"
                        [project]
                        name = "demo"
                    "#},
                ),
                (
                    "pkg/__init__.py",
                    indoc::indoc! {r"
                        from . import _core as core
                        from ._core import Parser
                    "},
                ),
                (
                    "pkg/_core.py",
                    indoc::indoc! {r"
                        class Parser:
                            def parse(self) -> None: ...
                    "},
                ),
            ],
        );
        let layout = PythonLayout::discover(
            WorkspaceAnchor::new(root.to_path_buf(), None),
            root,
            None,
            &source,
            &[],
        );
        let index = PythonIndex::new(layout, &source);
        let known_modules = HashSet::from(["pkg", "pkg._core"]);
        let module_symbols = HashMap::from([(
            "pkg._core",
            HashSet::from(["Parser".to_owned(), "Parser::parse".to_owned()]),
        )]);

        let via_module_alias =
            index.resolve_module_target("pkg.core.Parser.parse", &known_modules, &module_symbols);
        let via_reexported_class_without_symbols =
            index.resolve_module_target("pkg.Parser.parse", &known_modules, &HashMap::new());

        assert_eq!(
            via_module_alias,
            Some(ResolvedModuleTarget {
                module: "pkg._core".to_owned(),
                symbol: Some("Parser::parse".to_owned()),
            })
        );
        assert_eq!(
            via_reexported_class_without_symbols,
            Some(ResolvedModuleTarget {
                module: "pkg._core".to_owned(),
                symbol: Some("Parser".to_owned()),
            })
        );
    }

    #[test]
    fn workspace_protocols_prefilters_and_applies_stub_precedence_and_runtime_binding() {
        let root = Path::new("/repo");
        let source = MemoryFileSource::from_relative_files(
            root,
            &[
                ("pyproject.toml", "[project]\nname = \"demo\"\n"),
                ("pkg/__init__.py", ""),
                ("pkg/plain.py", "def helper() -> int:\n    return 1\n"),
                (
                    "pkg/stubbed.py",
                    indoc::indoc! {r"
                        from typing import Protocol

                        class FromPy(Protocol):
                            def a(self) -> None: ...
                    "},
                ),
                (
                    "pkg/stubbed.pyi",
                    indoc::indoc! {r"
                        from typing import Protocol

                        class StubConcrete:
                            pass

                        class FromStub(Protocol):
                            def a(self) -> None: ...
                    "},
                ),
                (
                    "pkg/conditional.py",
                    indoc::indoc! {r"
                        from typing import TYPE_CHECKING, Protocol

                        if TYPE_CHECKING:
                            class TypingOnly(Protocol):
                                def a(self) -> None: ...

                        if not TYPE_CHECKING:
                            class Store(Protocol):
                                def load(self) -> str: ...
                        else:
                            class Store(Protocol):
                                def load(self) -> str: ...

                        class Shadowed(Protocol):
                            def run(self) -> None: ...

                        class Shadowed:
                            def run(self) -> None:
                                pass
                    "},
                ),
                (
                    "pkg/test_doubles.py",
                    indoc::indoc! {r"
                        from typing import Protocol

                        class TestProto(Protocol):
                            def a(self) -> None: ...
                    "},
                ),
            ],
        );
        let layout = PythonLayout::discover(
            WorkspaceAnchor::new(root.to_path_buf(), None),
            root,
            None,
            &source,
            &[],
        );
        let index = PythonIndex::new(layout, &source);
        let config = ProjectConfig {
            root_dir: Some(root.to_path_buf()),
            ..ProjectConfig::default()
        };

        let protocols = index.workspace_protocols(&config);

        assert_eq!(
            protocols,
            &[
                PythonClassId {
                    module: "pkg.conditional".to_owned(),
                    class_index: 1,
                },
                PythonClassId {
                    module: "pkg.stubbed".to_owned(),
                    class_index: 1,
                },
            ]
        );
        assert!(matches!(
            index.peek_cached_summary("pkg.plain"),
            CachedSummary::Miss
        ));
        assert!(matches!(
            index.peek_cached_summary("pkg.stubbed"),
            CachedSummary::Hit(Some(_))
        ));
        assert_eq!(
            index.resolve_class("pkg.conditional", "Store", None),
            Some(PythonClassId {
                module: "pkg.conditional".to_owned(),
                class_index: 1,
            })
        );
    }

    #[test]
    fn workspace_protocols_invalidates_protocols_and_slots_when_source_roots_merge() {
        let root = Path::new("/repo");
        let source = MemoryFileSource::from_relative_files(
            root,
            &[
                (".omnicoach.toml", ""),
                (
                    "pkg/mod.py",
                    indoc::indoc! {r"
                        from typing import Protocol

                        class OuterProto(Protocol):
                            def a(self) -> None: ...
                    "},
                ),
                (
                    "sub/pkg/mod.py",
                    indoc::indoc! {r"
                        from typing import Protocol

                        class Concrete:
                            pass

                        class InnerProto(Protocol):
                            def b(self) -> None: ...
                    "},
                ),
            ],
        );
        let layout = PythonLayout::discover(
            WorkspaceAnchor::new(root.to_path_buf(), None),
            root,
            None,
            &source,
            &[],
        );
        let mut index = PythonIndex::new(layout, &source);
        let config = ProjectConfig {
            root_dir: Some(root.to_path_buf()),
            ..ProjectConfig::default()
        };
        let _ = index.workspace_protocols(&config);

        index.merge_source_roots(&[root.join("sub")]);
        let after = index.workspace_protocols(&config);

        assert_eq!(
            after,
            &[PythonClassId {
                module: "pkg.mod".to_owned(),
                class_index: 1,
            }]
        );
    }

    #[test]
    fn workspace_protocols_rechecks_nested_subproject_on_canonical_package_init() {
        let root = Path::new("/repo");
        let source = MemoryFileSource::from_relative_files(
            root,
            &[
                (".omnicoach.toml", ""),
                (
                    "pkg.py",
                    indoc::indoc! {r"
                        from typing import Protocol

                        class RootProto(Protocol):
                            def a(self) -> None: ...
                    "},
                ),
                ("pkg/pyproject.toml", "[project]\nname = \"nested\"\n"),
                (
                    "pkg/__init__.py",
                    indoc::indoc! {r"
                        from typing import Protocol

                        class NestedProto(Protocol):
                            def a(self) -> None: ...
                    "},
                ),
            ],
        );
        let layout = PythonLayout::discover(
            WorkspaceAnchor::new(root.to_path_buf(), None),
            root,
            None,
            &source,
            &[],
        );
        let index = PythonIndex::new(layout, &source);
        let config = ProjectConfig {
            root_dir: Some(root.to_path_buf()),
            ..ProjectConfig::default()
        };

        assert_eq!(index.workspace_protocols(&config), &[]);
    }

    #[test]
    fn workspace_protocols_reads_overlay_buffers_and_respects_custom_test_patterns() {
        let root = Path::new("/repo");
        let base = MemoryFileSource::from_relative_files(
            root,
            &[
                (
                    ".omnicoach.toml",
                    "[context]\ntest-patterns = [\"spec/**\"]\n",
                ),
                ("pkg/__init__.py", ""),
                ("pkg/interfaces.py", "pass\n"),
                (
                    "spec/interfaces.py",
                    indoc::indoc! {r"
                        from typing import Protocol

                        class SpecProto(Protocol):
                            def a(self) -> None: ...
                    "},
                ),
            ],
        );
        let overlays = HashMap::from([(
            root.join("pkg/interfaces.py"),
            indoc::indoc! {r"
                from typing import Protocol

                class UnsavedStore(Protocol):
                    def load(self) -> str: ...
            "}
            .to_owned(),
        )]);
        let source = OverlayFileSource::new(base, overlays);
        let layout = PythonLayout::discover(
            WorkspaceAnchor::new(root.to_path_buf(), None),
            root,
            None,
            &source,
            &[],
        );
        let index = PythonIndex::new(layout, &source);
        let mut config = ProjectConfig::from_toml_str("[context]\ntest-patterns = [\"spec/**\"]\n")
            .expect("valid project config");
        config.root_dir = Some(root.to_path_buf());

        assert_eq!(
            index.workspace_protocols(&config),
            &[PythonClassId {
                module: "pkg.interfaces".to_owned(),
                class_index: 0,
            }]
        );
    }

    #[test]
    fn workspace_protocols_skips_when_canonical_stub_matches_test_pattern() {
        let root = Path::new("/repo");
        let source = MemoryFileSource::from_relative_files(
            root,
            &[
                (
                    ".omnicoach.toml",
                    "[context]\ntest-patterns = [\"**/*.pyi\"]\n",
                ),
                (
                    "pkg/mod.py",
                    indoc::indoc! {r"
                        from typing import Protocol

                        class FromPy(Protocol):
                            def a(self) -> None: ...
                    "},
                ),
                (
                    "pkg/mod.pyi",
                    indoc::indoc! {r"
                        from typing import Protocol

                        class FromStub(Protocol):
                            def a(self) -> None: ...
                    "},
                ),
            ],
        );
        let layout = PythonLayout::discover(
            WorkspaceAnchor::new(root.to_path_buf(), None),
            root,
            None,
            &source,
            &[],
        );
        let index = PythonIndex::new(layout, &source);
        let mut config =
            ProjectConfig::from_toml_str("[context]\ntest-patterns = [\"**/*.pyi\"]\n")
                .expect("valid project config");
        config.root_dir = Some(root.to_path_buf());

        assert_eq!(index.workspace_protocols(&config), &[]);
    }

    #[test]
    fn workspace_protocols_invalidates_when_inferred_subpackage_roots_merge() {
        let root = Path::new("/repo");
        let source = MemoryFileSource::from_relative_files(
            root,
            &[
                (".omnicoach.toml", ""),
                ("packages/app/pkg/__init__.py", ""),
                (
                    "packages/app/pkg/interfaces.py",
                    indoc::indoc! {r"
                        from typing import Protocol

                        class Store(Protocol):
                            def load(self) -> str: ...
                    "},
                ),
            ],
        );
        let layout = PythonLayout::discover(
            WorkspaceAnchor::new(root.to_path_buf(), None),
            root,
            None,
            &source,
            &[],
        );
        let mut index = PythonIndex::new(layout, &source);
        let config = ProjectConfig {
            root_dir: Some(root.to_path_buf()),
            ..ProjectConfig::default()
        };
        let _ = index.workspace_protocols(&config);

        index.merge_inferred_subpackage_roots(&[ProjectSourceFile {
            full_path: root.join("packages/app/pkg/interfaces.py"),
            relative_path: "packages/app/pkg/interfaces.py".to_owned(),
            lang: Language::Python,
            source: String::new(),
        }]);

        assert_eq!(
            index.workspace_protocols(&config),
            &[PythonClassId {
                module: "pkg.interfaces".to_owned(),
                class_index: 0,
            }]
        );
    }

    #[test]
    fn resolve_class_follows_runtime_reexport_over_type_checking_class_definition() {
        let root = Path::new("/repo");
        let source = MemoryFileSource::from_relative_files(
            root,
            &[
                ("pyproject.toml", "[project]\nname = \"demo\"\n"),
                ("pkg/__init__.py", ""),
                (
                    "pkg/internal.py",
                    indoc::indoc! {r"
                        from typing import Protocol

                        class Store(Protocol):
                            def load(self) -> str: ...
                    "},
                ),
                (
                    "pkg/api.py",
                    indoc::indoc! {r"
                        from typing import TYPE_CHECKING, Protocol

                        if TYPE_CHECKING:
                            class Store(Protocol):
                                def load(self) -> str: ...
                        else:
                            from .internal import Store
                    "},
                ),
                ("pkg/service.py", "from pkg.api import Store\n"),
            ],
        );
        let layout = PythonLayout::discover(
            WorkspaceAnchor::new(root.to_path_buf(), None),
            root,
            None,
            &source,
            &[],
        );
        let index = PythonIndex::new(layout, &source);

        assert_eq!(
            index.resolve_class("pkg.service", "Store", None),
            Some(PythonClassId {
                module: "pkg.internal".to_owned(),
                class_index: 0,
            })
        );
    }
}

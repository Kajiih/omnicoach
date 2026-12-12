//! File-bound Python cross-module query handle (`PythonModuleContext`), C3 MRO resolution,
//! inherited `@override` docstrings, and cross-module `Protocol` queries.

use super::architecture::python_architecture_allows_import;
use super::index::{PythonClassId, PythonIndex, ResolvedPythonTarget, resolve_runtime_class_index};
use super::layout::PythonModuleLocation;
use super::paths::{
    is_python_package_init, resolve_relative_python_module, top_level_python_package,
};
use crate::code_lint::ast::ParsedFile;
use crate::code_lint::ast::python::{
    OwnedDocstring, PythonClassInfo, PythonDocstring, PythonFileSummary,
    collect_enclosing_scope_imports, extract_classes,
};
use crate::code_lint::project::foundation::{ArchitectureSpec, ProjectConfig};
use crate::diagnostic::SourceSpan;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Deduplicated in-file and cross-module ancestor class identifiers resolved across the project MRO.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ResolvedClassAncestors {
    /// Indices of ancestor classes within the current file (`classes[..index]`), in MRO order.
    pub in_file: Vec<usize>,
    /// Cross-module ancestor class identifiers (`PythonClassId`) reached in the MRO.
    pub cross_module: HashSet<PythonClassId>,
    /// Union of public non-property method names declared on cross-module ancestor classes.
    pub cross_module_public_methods: HashSet<String>,
}

/// An explicit `from ... import <name>` binding resolving to a runtime `Protocol` in another module.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::code_lint) struct ImportedProtocolBinding {
    /// Bound local name in the importing module.
    pub local_name: String,
    /// Directly imported module path before following re-exports.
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

/// A documented `@override` method paired with the docstring it inherits in Python C3 MRO order.
#[derive(Clone)]
pub struct DocumentedOverrideMethod<'a> {
    /// Name of the `@override` method.
    pub method_name: String,
    /// The `@override` method's own docstring.
    pub docstring: PythonDocstring<'a>,
    /// Name of the first ancestor class in C3 MRO order whose method of the same name has a docstring.
    pub ancestor_name: String,
    /// Inherited docstring from `ancestor_name`.
    pub inherited_docstring: OwnedDocstring,
}

/// Read-only Python cross-module query handle bound to a target file's module path.
pub struct PythonModuleContext<'a> {
    index: &'a PythonIndex<'a>,
    config: &'a ProjectConfig,
    resolved_path: PathBuf,
    location: Option<PythonModuleLocation>,
}

impl<'a> PythonModuleContext<'a> {
    /// Constructs a [`PythonModuleContext`] bound to `path` within `index`.
    #[must_use]
    pub(in crate::code_lint::project) fn new(
        index: &'a PythonIndex<'a>,
        config: &'a ProjectConfig,
        path: &Path,
    ) -> Self {
        let resolved_path = index.layout().resolve_query_path(path);
        let location = index.layout().context_module_of_path(&resolved_path);
        Self {
            index,
            config,
            resolved_path,
            location,
        }
    }

    /// Returns the memoized [`PythonFileSummary`] of the bound file, or `None` when the file lies
    /// outside the project root.
    #[cfg(test)]
    #[must_use]
    pub fn summary(&self) -> Option<Arc<PythonFileSummary>> {
        self.own_summary().map(|bound| bound.summary)
    }

    /// Canonical dotted module path when the bound file lives under a configured or inferred Python
    /// source root (`None` for out-of-root fallback files and files outside the project root).
    #[must_use]
    pub(in crate::code_lint) fn source_root_module(&self) -> Option<&str> {
        self.location
            .as_ref()
            .and_then(PythonModuleLocation::source_root_module)
    }

    /// Leading top-level package segment of [`Self::source_root_module`], if the bound file lives
    /// under a Python source root.
    #[must_use]
    pub(in crate::code_lint) fn source_root_package(&self) -> Option<&str> {
        self.source_root_module().and_then(top_level_python_package)
    }

    /// Returns true if the bound module may import from `target_module` (optionally re-exporting
    /// from `reexported_module`) under `spec` (always `true` for files outside Python source roots).
    #[must_use]
    pub(in crate::code_lint) fn allows_import_dependency(
        &self,
        target_module: &str,
        reexported_module: Option<&str>,
        spec: &ArchitectureSpec,
    ) -> bool {
        self.source_root_module().is_none_or(|from_module| {
            python_architecture_allows_import(from_module, target_module, reexported_module, spec)
        })
    }

    /// Extracts every `@override` method in `file` that has both its own docstring and an
    /// inherited docstring in Python C3 MRO order across in-file and imported project classes.
    #[must_use]
    pub fn documented_override_methods<'f>(
        &self,
        file: &'f ParsedFile,
    ) -> Vec<DocumentedOverrideMethod<'f>> {
        if !file.source_text().contains("override") {
            return Vec::new();
        }
        let classes = extract_classes(file);
        let mut overrides = Vec::new();
        for (index, class) in classes.iter().enumerate() {
            for method in class.methods() {
                if !method.has_override_decorator() {
                    continue;
                }
                let Some(docstring) = method.docstring() else {
                    continue;
                };
                let Some(InheritedDocstringMatch {
                    ancestor_name,
                    docstring: inherited_docstring,
                }) = self.resolve_inherited_method_docstring(&classes, index, &method.name)
                else {
                    continue;
                };
                overrides.push(DocumentedOverrideMethod {
                    method_name: method.name,
                    docstring,
                    ancestor_name,
                    inherited_docstring,
                });
            }
        }
        overrides
    }

    /// Resolves the ancestor class names of `classes[index]` in C3 MRO order across in-file
    /// classes (`classes[..index]`) and cross-module classes resolved from the bound module.
    #[must_use]
    pub fn resolve_ancestor_class_names(
        &self,
        classes: &[PythonClassInfo<'_>],
        index: usize,
    ) -> Vec<String> {
        self.class_mro_entries(classes, index)
            .into_iter()
            .skip(1)
            .filter_map(|entry| match entry {
                ClassMroEntry::Local(ancestor_index) => Some(classes[ancestor_index].name.clone()),
                ClassMroEntry::Imported(ancestor_id) => {
                    self.index.summary(&ancestor_id.module).and_then(|summary| {
                        summary
                            .classes
                            .get(ancestor_id.class_index)
                            .map(|class_summary| class_summary.name.clone())
                    })
                }
            })
            .collect()
    }

    /// Resolves the strict C3 MRO ancestors of `classes[index]` across in-file classes
    /// (`classes[..index]`) and cross-module classes resolved from the bound module.
    #[must_use]
    pub fn resolve_class_ancestors(
        &self,
        classes: &[PythonClassInfo<'_>],
        index: usize,
    ) -> ResolvedClassAncestors {
        let mut ancestors = ResolvedClassAncestors::default();
        for entry in self.class_mro_entries(classes, index).into_iter().skip(1) {
            match entry {
                ClassMroEntry::Local(ancestor_index) => ancestors.in_file.push(ancestor_index),
                ClassMroEntry::Imported(ancestor_id) => {
                    if let Some(summary) = self.index.summary(&ancestor_id.module)
                        && let Some(class_summary) = summary.classes.get(ancestor_id.class_index)
                    {
                        ancestors
                            .cross_module_public_methods
                            .extend(class_summary.public_non_property_methods.iter().cloned());
                    }
                    ancestors.cross_module.insert(ancestor_id);
                }
            }
        }
        ancestors
    }

    /// Returns true if `classes[index]` or any of its C3 MRO ancestors (in-file or imported from
    /// another project module) has a direct base class whose import-resolved path is one of
    /// `candidates`.
    #[must_use]
    pub fn class_mro_has_base_in(
        &self,
        classes: &[PythonClassInfo<'_>],
        index: usize,
        candidates: &[&str],
    ) -> bool {
        self.class_mro_entries(classes, index)
            .into_iter()
            .any(|entry| match entry {
                ClassMroEntry::Local(local_index) => {
                    self.local_class_has_external_base_in(classes, local_index, candidates)
                }
                ClassMroEntry::Imported(ancestor_id) => {
                    self.imported_class_has_external_base_in(&ancestor_id, candidates)
                }
            })
    }

    /// Returns all explicit `from ... import <name>` bindings (runtime and `if TYPE_CHECKING:`)
    /// in the bound file that resolve to runtime `Protocol` classes in other modules, in
    /// deterministic local-name order.
    #[must_use]
    pub(in crate::code_lint) fn imported_protocol_bindings(&self) -> Vec<ImportedProtocolBinding> {
        let Some(BoundFileSummary { module, summary }) = self.own_summary() else {
            return Vec::new();
        };
        let is_package_init = self.is_package_init();
        let mut local_names: Vec<&String> = summary.imports.keys().collect();
        local_names.sort();
        let mut bindings = Vec::new();
        for local_name in local_names {
            let Some(binding) = summary.imports.get(local_name) else {
                continue;
            };
            if binding.imported_name.is_none() {
                continue;
            }
            let Some(import_module) = resolve_relative_python_module(
                module,
                is_package_init,
                binding.level,
                binding.module.as_deref(),
            ) else {
                continue;
            };
            if let ResolvedPythonTarget::Symbol {
                module: target_module,
                name: target_name,
            } = self.index.resolve_import_binding(
                module,
                is_package_init,
                binding,
                0,
                &mut HashSet::new(),
            ) && !self.is_self_module(&target_module)
                && let Some(target_summary) = self.index.summary(&target_module)
                && let Some(class_index) =
                    resolve_runtime_class_index(&target_summary.classes, &target_name)
                && target_summary.classes[class_index].is_protocol
            {
                bindings.push(ImportedProtocolBinding {
                    local_name: local_name.clone(),
                    import_module,
                    class_id: PythonClassId {
                        module: target_module,
                        class_index,
                    },
                });
            }
        }
        bindings
    }

    /// Returns all runtime top-level `Protocol` class identities indexed across non-test modules
    /// under project source roots, or `&[]` when the bound file lies outside the project root.
    #[must_use]
    pub(in crate::code_lint) fn workspace_protocol_ids(&self) -> &[PythonClassId] {
        if self.location.is_none() {
            return &[];
        }
        self.index.workspace_protocols(self.config)
    }

    /// Builds the transitive method and C3 MRO ancestor summary for `class_id`, returning `None`
    /// if `class_id` does not resolve to a `Protocol` class.
    #[must_use]
    pub(in crate::code_lint) fn protocol_summary(
        &self,
        class_id: &PythonClassId,
    ) -> Option<ProtocolSummary> {
        let summary = self.index.summary(&class_id.module)?;
        let class_summary = summary.classes.get(class_id.class_index)?;
        if !class_summary.is_protocol {
            return None;
        }
        let mro = self.class_mro(class_id);
        let counted_methods = self.protocol_counted_methods(&mro);
        let ancestor_ids = mro.into_iter().skip(1).collect();
        Some(ProtocolSummary {
            class_id: class_id.clone(),
            name: class_summary.name.clone(),
            counted_methods,
            ancestor_ids,
        })
    }

    /// Returns the declaration name span of `class_id` when it belongs to the bound canonical
    /// source-root file itself (`None` for other modules or `.py` files shadowed by a `.pyi` stub,
    /// where canonical spans belong to the `.pyi` file).
    #[must_use]
    pub(in crate::code_lint) fn local_class_name_span(
        &self,
        class_id: &PythonClassId,
    ) -> Option<SourceSpan> {
        let current_module = self.source_root_module()?;
        if current_module != class_id.module
            || !self
                .index
                .is_canonical_module_file(&self.resolved_path, current_module)
        {
            return None;
        }
        self.index
            .summary(&class_id.module)?
            .classes
            .get(class_id.class_index)
            .map(|class_summary| class_summary.name_span)
    }

    fn resolve_inherited_method_docstring(
        &self,
        classes: &[PythonClassInfo<'_>],
        index: usize,
        method_name: &str,
    ) -> Option<InheritedDocstringMatch> {
        for entry in self.class_mro_entries(classes, index).into_iter().skip(1) {
            match entry {
                ClassMroEntry::Local(ancestor_index) => {
                    let class_info = &classes[ancestor_index];
                    if let Some(docstring) = class_info.documented_method_docstring(method_name) {
                        return Some(InheritedDocstringMatch {
                            ancestor_name: class_info.name.clone(),
                            docstring: docstring.as_owned().clone(),
                        });
                    }
                }
                ClassMroEntry::Imported(ancestor_id) => {
                    if let Some(summary) = self.index.summary(&ancestor_id.module)
                        && let Some(class_summary) = summary.classes.get(ancestor_id.class_index)
                        && let Some(docstring) = class_summary.documented_methods.get(method_name)
                    {
                        return Some(InheritedDocstringMatch {
                            ancestor_name: class_summary.name.clone(),
                            docstring: docstring.clone(),
                        });
                    }
                }
            }
        }
        None
    }

    fn protocol_counted_methods(&self, mro: &[PythonClassId]) -> HashSet<String> {
        let mut methods = HashSet::new();
        for ancestor_id in mro {
            if let Some(summary) = self.index.summary(&ancestor_id.module)
                && let Some(class_summary) = summary.classes.get(ancestor_id.class_index)
            {
                methods.extend(class_summary.public_non_property_methods.iter().cloned());
            }
        }
        methods
    }

    fn class_mro_entries(
        &self,
        classes: &[PythonClassInfo<'_>],
        index: usize,
    ) -> Vec<ClassMroEntry> {
        let mut active = HashSet::new();
        self.compute_local_class_mro(classes, index, &mut active)
    }

    /// Computes the C3 MRO of `classes[index]`. As at runtime, a simple base name refers to the
    /// last lexically visible class of that name bound before the subclass.
    fn compute_local_class_mro(
        &self,
        classes: &[PythonClassInfo<'_>],
        index: usize,
        active: &mut HashSet<usize>,
    ) -> Vec<ClassMroEntry> {
        let self_entry = ClassMroEntry::Local(index);
        if index >= classes.len() || !active.insert(index) {
            return Vec::new();
        }
        let module_level_classes_before = classes[..index]
            .iter()
            .filter(|class| class.is_module_level())
            .count();
        let mut direct_bases = Vec::new();
        for base in &classes[index].bases {
            if base.is_structural_marker() {
                continue;
            }
            if let Some(entry) = self.resolve_local_class_base(
                classes,
                index,
                module_level_classes_before,
                base.unsubscripted_name(),
            ) {
                direct_bases.push(entry);
            }
        }
        if direct_bases.is_empty() {
            active.remove(&index);
            return vec![self_entry];
        }
        let mut sequences: Vec<Vec<ClassMroEntry>> = direct_bases
            .iter()
            .map(|base_entry| {
                let mut mro = match base_entry {
                    ClassMroEntry::Local(base_index) => {
                        self.compute_local_class_mro(classes, *base_index, active)
                    }
                    ClassMroEntry::Imported(base_id) => self
                        .class_mro(base_id)
                        .into_iter()
                        .map(ClassMroEntry::Imported)
                        .collect(),
                };
                mro.retain(|entry| entry != &self_entry);
                mro
            })
            .filter(|sequence| !sequence.is_empty())
            .collect();
        let filtered_direct: Vec<ClassMroEntry> = direct_bases
            .into_iter()
            .filter(|entry| entry != &self_entry)
            .collect();
        if !filtered_direct.is_empty() {
            sequences.push(filtered_direct);
        }
        active.remove(&index);

        c3_merge(self_entry, sequences)
    }

    fn local_class_has_external_base_in(
        &self,
        classes: &[PythonClassInfo<'_>],
        index: usize,
        candidates: &[&str],
    ) -> bool {
        let module_level_classes_before = classes[..index]
            .iter()
            .filter(|class| class.is_module_level())
            .count();
        classes[index].bases.iter().any(|base| {
            self.resolve_local_class_base(
                classes,
                index,
                module_level_classes_before,
                base.unsubscripted_name(),
            )
            .is_none()
                && base
                    .resolved_path
                    .as_deref()
                    .is_some_and(|path| candidates.contains(&path))
        })
    }

    fn imported_class_has_external_base_in(
        &self,
        class_id: &PythonClassId,
        candidates: &[&str],
    ) -> bool {
        let Some(summary) = self.index.summary(&class_id.module) else {
            return false;
        };
        let Some(class_summary) = summary.classes.get(class_id.class_index) else {
            return false;
        };
        class_summary.bases.iter().any(|base| {
            self.index
                .resolve_class(
                    &class_id.module,
                    &base.unsubscripted_name,
                    Some(class_id.class_index),
                )
                .is_none()
                && base
                    .resolved_path
                    .as_deref()
                    .is_some_and(|path| candidates.contains(&path))
        })
    }

    fn resolve_local_class_base(
        &self,
        classes: &[PythonClassInfo<'_>],
        index: usize,
        module_level_classes_before: usize,
        base_name: &str,
    ) -> Option<ClassMroEntry> {
        if !base_name.contains('.')
            && let Some(local_index) = (0..index).rev().find(|&candidate| {
                classes[candidate].name == base_name
                    && classes[candidate].is_visible_at(&classes[index])
            })
        {
            return Some(ClassMroEntry::Local(local_index));
        }
        let BoundFileSummary { module, summary } = self.own_summary()?;
        let is_package_init = self.is_package_init();
        if !classes[index].is_module_level() {
            let local_imports = collect_enclosing_scope_imports(
                classes[index].parsed_file(),
                classes[index].definition_span(),
            );
            let head = base_name.split('.').next().unwrap_or(base_name);
            if local_imports.imports.contains_key(head) {
                return self
                    .index
                    .resolve_class_via_local_imports(
                        module,
                        is_package_init,
                        &local_imports,
                        base_name,
                    )
                    .filter(|target_id| {
                        base_name.contains('.') || !self.is_self_module(&target_id.module)
                    })
                    .map(ClassMroEntry::Imported);
            }
        }
        if let Some(target_id) = self.index.resolve_class_in_summary(
            module,
            &summary,
            is_package_init,
            base_name,
            Some(module_level_classes_before),
        ) && (base_name.contains('.') || !self.is_self_module(&target_id.module))
        {
            return Some(ClassMroEntry::Imported(target_id));
        }
        None
    }

    fn is_self_module(&self, target_module: &str) -> bool {
        match self.location.as_ref() {
            Some(PythonModuleLocation::SourceRoot(module)) => module == target_module,
            Some(PythonModuleLocation::Fallback(module)) => {
                module == target_module && !self.index.has_source_root_module(module)
            }
            None => false,
        }
    }

    fn own_summary(&self) -> Option<BoundFileSummary<'_>> {
        let location = self.location.as_ref()?;
        let summary = self.index.summary_for_path(&self.resolved_path, location)?;
        Some(BoundFileSummary {
            module: location.as_str(),
            summary,
        })
    }

    fn is_package_init(&self) -> bool {
        is_python_package_init(&self.resolved_path)
    }

    fn class_mro(&self, class_id: &PythonClassId) -> Vec<PythonClassId> {
        let mut active = HashSet::new();
        self.compute_c3_mro(class_id, &mut active)
    }

    fn compute_c3_mro(
        &self,
        class_id: &PythonClassId,
        active: &mut HashSet<PythonClassId>,
    ) -> Vec<PythonClassId> {
        if !active.insert(class_id.clone()) {
            return Vec::new();
        }
        let Some(summary) = self.index.summary(&class_id.module) else {
            active.remove(class_id);
            return vec![class_id.clone()];
        };
        let Some(class_summary) = summary.classes.get(class_id.class_index) else {
            active.remove(class_id);
            return vec![class_id.clone()];
        };
        let direct_bases: Vec<PythonClassId> = class_summary
            .bases
            .iter()
            .filter(|base| !base.is_structural_marker)
            .filter_map(|base| {
                self.index.resolve_class(
                    &class_id.module,
                    &base.unsubscripted_name,
                    Some(class_id.class_index),
                )
            })
            .collect();
        if direct_bases.is_empty() {
            active.remove(class_id);
            return vec![class_id.clone()];
        }
        let mut sequences: Vec<Vec<PythonClassId>> = direct_bases
            .iter()
            .map(|base_id| {
                let mut mro = self.compute_c3_mro(base_id, active);
                mro.retain(|candidate| candidate != class_id);
                mro
            })
            .filter(|sequence| !sequence.is_empty())
            .collect();
        let filtered_direct: Vec<PythonClassId> = direct_bases
            .into_iter()
            .filter(|candidate| candidate != class_id)
            .collect();
        if !filtered_direct.is_empty() {
            sequences.push(filtered_direct);
        }
        active.remove(class_id);

        c3_merge(class_id.clone(), sequences)
    }
}

struct InheritedDocstringMatch {
    ancestor_name: String,
    docstring: OwnedDocstring,
}

struct BoundFileSummary<'a> {
    module: &'a str,
    summary: Arc<PythonFileSummary>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum ClassMroEntry {
    Local(usize),
    Imported(PythonClassId),
}

/// Linearizes `head` followed by the C3 merge of `sequences` (the MROs of the direct bases, then
/// the direct bases themselves). When no consistent order exists, Python raises `TypeError` and
/// the class cannot exist, so the result is `head` alone: no ancestor, hence no inherited claim.
fn c3_merge<T: Clone + PartialEq>(head: T, mut sequences: Vec<Vec<T>>) -> Vec<T> {
    let mut out = vec![head];
    loop {
        sequences.retain(|sequence| !sequence.is_empty());
        if sequences.is_empty() {
            return out;
        }
        let Some(chosen) = sequences.iter().find_map(|sequence| {
            let head = &sequence[0];
            let in_any_tail = sequences.iter().any(|other| other[1..].contains(head));
            (!in_any_tail).then(|| head.clone())
        }) else {
            out.truncate(1);
            return out;
        };
        for sequence in &mut sequences {
            if sequence.first() == Some(&chosen) {
                sequence.remove(0);
            }
        }
        out.push(chosen);
    }
}

#[cfg(test)]
mod tests {
    use super::super::layout::PythonLayout;
    use super::*;
    use crate::code_lint::project::foundation::{
        FileSource as _, MemoryFileSource, WorkspaceAnchor,
    };
    use crate::diagnostic::Language;
    use rstest::rstest;

    fn ancestors_of_child_class(child_module_source: &str) -> ResolvedClassAncestors {
        let root = Path::new("/repo");
        let source = MemoryFileSource::from_relative_files(
            root,
            &[
                ("pyproject.toml", "[project]\nname = \"demo\"\n"),
                ("pkg/__init__.py", ""),
                (
                    "pkg/base.py",
                    "class Base:\n    def run(self) -> None: ...\n",
                ),
                ("pkg/child.py", child_module_source),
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
        let file = ParsedFile::new(child_module_source, Language::Python);
        let classes = extract_classes(&file);
        let child = classes
            .iter()
            .rposition(|class| class.name == "Child")
            .expect("fixture defines `Child`");
        let config = ProjectConfig::default();
        let context = PythonModuleContext::new(&index, &config, &root.join("pkg/child.py"));
        context.resolve_class_ancestors(&classes, child)
    }

    #[rstest]
    #[case::function_local_class_shadowing_the_imported_base(indoc::indoc! {r"
        from pkg.base import Base

        def build():
            class Base: ...
            return Base

        class Child(Base): ...
    "})]
    #[case::nested_classes_before_the_subclass_and_a_later_same_named_class(indoc::indoc! {r"
        from pkg.base import Base

        class Outer:
            class InnerA: ...
            class InnerB: ...

        class Child(Base): ...

        class Base: ...
    "})]
    fn module_level_class_resolves_its_base_from_module_scope_bindings_before_it(
        #[case] child_module_source: &str,
    ) {
        let ancestors = ancestors_of_child_class(child_module_source);

        assert_eq!(ancestors.in_file, Vec::<usize>::new());
        assert_eq!(
            ancestors.cross_module,
            HashSet::from([PythonClassId {
                module: "pkg.base".to_owned(),
                class_index: 0,
            }])
        );
    }

    #[test]
    fn inconsistent_hierarchy_has_no_ancestors() {
        let ancestors = ancestors_of_child_class(indoc::indoc! {r"
            class Z: ...
            class A: ...
            class B(A): ...
            class Child(Z, A, B): ...
        "});

        assert_eq!(ancestors, ResolvedClassAncestors::default());
    }

    #[test]
    fn resolves_c3_mro_and_docstrings_across_python_modules() {
        let root = Path::new("/repo");
        let child_code = indoc::indoc! {"
            from pkg.base import Left, Right

            class Leaf(Left, Right):
                def execute(self) -> None:
                    pass
        "};
        let source = MemoryFileSource::from_relative_files(
            root,
            &[
                (".omnicoach.toml", ""),
                (
                    "pkg/base.py",
                    indoc::indoc! {r#"
                        class Root:
                            def execute(self) -> None:
                                """Execute from Root."""

                        class Left(Root):
                            pass

                        class Right(Root):
                            def execute(self) -> None:
                                """Execute from Right."""
                    "#},
                ),
                ("pkg/child.py", child_code),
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
        let config = ProjectConfig::default();
        let context = PythonModuleContext::new(&index, &config, &root.join("pkg/child.py"));
        let parsed = ParsedFile::new(child_code, Language::Python);
        let classes = extract_classes(&parsed);
        let inherited = context
            .resolve_inherited_method_docstring(&classes, 0, "execute")
            .expect("should resolve diamond MRO docstring from Right before Root");
        assert_eq!(inherited.ancestor_name, "Right");
        assert_eq!(inherited.docstring.text(), "Execute from Right.");
    }

    #[test]
    fn terminates_and_resolves_docstrings_across_cyclic_python_bases() {
        let root = Path::new("/repo");
        let second_code = indoc::indoc! {r"
            from pkg.first import First

            class Second(First):
                def run(self) -> None:
                    pass
        "};
        let source = MemoryFileSource::from_relative_files(
            root,
            &[
                (".omnicoach.toml", ""),
                (
                    "pkg/first.py",
                    indoc::indoc! {r#"
                        from pkg.second import Second

                        class First(Second):
                            def run(self) -> None:
                                """Docstring on cyclic First."""
                    "#},
                ),
                ("pkg/second.py", second_code),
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
        let config = ProjectConfig::default();
        let context = PythonModuleContext::new(&index, &config, &root.join("pkg/second.py"));
        let parsed = ParsedFile::new(second_code, Language::Python);
        let classes = extract_classes(&parsed);
        let inherited = context
            .resolve_inherited_method_docstring(&classes, 0, "run")
            .expect("cyclic cross-module bases must terminate and still resolve First.run");
        assert_eq!(inherited.ancestor_name, "First");
        assert_eq!(inherited.docstring.text(), "Docstring on cyclic First.");
    }

    #[rstest]
    #[case::diamond_cross_module(
        &[
            ("pkg/__init__.py", ""),
            ("pkg/root.py", "from pydantic import BaseModel\nclass Root(BaseModel): pass\n"),
            ("pkg/left.py", "from pkg.root import Root\nclass Left(Root): pass\n"),
            ("pkg/right.py", "from pkg.root import Root\nclass Right(Root): pass\n"),
            (
                "pkg/leaf.py",
                indoc::indoc! {r"
                    from pkg.left import Left
                    from pkg.right import Right
                    class Leaf(Left, Right): pass
                "},
            ),
        ],
        "pkg/leaf.py",
        true
    )]
    #[case::cyclic_cross_module(
        &[
            ("pkg/__init__.py", ""),
            ("pkg/first.py", "from pkg.second import Second\nclass First(Second): pass\n"),
            ("pkg/second.py", "from pkg.first import First\nclass Second(First): pass\n"),
        ],
        "pkg/first.py",
        false
    )]
    #[case::package_init_reexport(
        &[
            ("pkg/__init__.py", "from .base import FrozenModel\n"),
            ("pkg/base.py", "from pydantic import BaseModel\nclass FrozenModel(BaseModel): pass\n"),
            ("pkg/models.py", "from pkg import FrozenModel\nclass OrderConfig(FrozenModel): pass\n"),
        ],
        "pkg/models.py",
        true
    )]
    #[case::aliased_import(
        &[
            ("pkg/__init__.py", ""),
            ("pkg/base.py", "from pydantic import BaseModel\nclass FrozenModel(BaseModel): pass\n"),
            ("pkg/models.py", "from pkg.base import FrozenModel as Base\nclass OrderConfig(Base): pass\n"),
        ],
        "pkg/models.py",
        true
    )]
    #[case::module_qualified_base(
        &[
            ("pkg/__init__.py", ""),
            ("pkg/base.py", "from pydantic import BaseModel\nclass FrozenModel(BaseModel): pass\n"),
            ("pkg/models.py", "import pkg.base\nclass OrderConfig(pkg.base.FrozenModel): pass\n"),
        ],
        "pkg/models.py",
        true
    )]
    #[case::function_local_base_model_shadowing(
        &[
            ("pkg/__init__.py", ""),
            (
                "pkg/models.py",
                indoc::indoc! {r"
                    def build() -> None:
                        class BaseModel: pass
                        class OrderConfig(BaseModel): pass
                "},
            ),
        ],
        "pkg/models.py",
        false
    )]
    #[case::wildcard_imported_non_pydantic_base_model(
        &[
            ("pkg/__init__.py", ""),
            ("pkg/base.py", "class BaseModel: pass\n"),
            ("pkg/models.py", "from pkg.base import *\nclass OrderConfig(BaseModel): pass\n"),
        ],
        "pkg/models.py",
        false
    )]
    fn class_mro_has_base_in_resolves_cross_module_and_shadowed_bases(
        #[case] files: &[(&str, &str)],
        #[case] target_rel: &str,
        #[case] expected: bool,
    ) {
        let root = Path::new("/repo");
        let source = MemoryFileSource::from_relative_files(root, files);
        let layout = PythonLayout::discover(
            WorkspaceAnchor::new(root.to_path_buf(), None),
            root,
            None,
            &source,
            &[],
        );
        let index = PythonIndex::new(layout, &source);
        let target_path = root.join(target_rel);
        let text = source.read_to_string(&target_path).unwrap();
        let parsed = ParsedFile::new(&text, Language::Python);
        index.seed_from_parsed(&target_path, &parsed);
        let classes = extract_classes(&parsed);
        let config = ProjectConfig::default();
        let context = PythonModuleContext::new(&index, &config, &target_path);
        let target_index = classes.len() - 1;
        assert_eq!(
            context.class_mro_has_base_in(
                &classes,
                target_index,
                &["BaseModel", "pydantic.BaseModel", "pydantic.main.BaseModel"],
            ),
            expected
        );
    }

    #[test]
    fn out_of_root_path_has_no_module_summary_or_imported_protocols() {
        let root = Path::new("/repo");
        let source = MemoryFileSource::from_relative_files(
            root,
            &[
                ("pyproject.toml", "[project]\nname = \"demo\"\n"),
                ("pkg/__init__.py", ""),
                (
                    "pkg/interfaces.py",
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
        let index = PythonIndex::new(layout, &source);
        let config = ProjectConfig {
            root_dir: Some(root.to_path_buf()),
            ..ProjectConfig::default()
        };
        let in_root = PythonModuleContext::new(&index, &config, &root.join("pkg/service.py"));
        let outside =
            PythonModuleContext::new(&index, &config, Path::new("/outside/standalone.py"));

        assert_eq!(in_root.workspace_protocol_ids().len(), 1);
        assert!(outside.summary().is_none());
        assert_eq!(outside.imported_protocol_bindings(), Vec::new());
        assert_eq!(outside.workspace_protocol_ids(), &[]);
    }

    #[test]
    fn out_of_root_path_still_resolves_in_file_mro_and_docstrings() {
        let root = Path::new("/repo");
        let source = MemoryFileSource::from_relative_files(
            root,
            &[("pyproject.toml", "[project]\nname = \"demo\"\n")],
        );
        let standalone_code = indoc::indoc! {r#"
            from typing import override
            from pydantic import BaseModel

            class Base(BaseModel):
                def run(self) -> None:
                    """Run from Base."""

            class Child(Base):
                @override
                def run(self) -> None:
                    """Run from Child."""
        "#};
        let layout = PythonLayout::discover(
            WorkspaceAnchor::new(root.to_path_buf(), None),
            root,
            None,
            &source,
            &[],
        );
        let index = PythonIndex::new(layout, &source);
        let config = ProjectConfig::default();
        let context =
            PythonModuleContext::new(&index, &config, Path::new("/outside/standalone.py"));
        let parsed = ParsedFile::new(standalone_code, Language::Python);
        let classes = extract_classes(&parsed);
        let override_ancestors: Vec<_> = context
            .documented_override_methods(&parsed)
            .into_iter()
            .map(|entry| (entry.method_name, entry.ancestor_name))
            .collect();

        assert_eq!(
            context.resolve_ancestor_class_names(&classes, 1),
            vec!["Base".to_owned()]
        );
        assert_eq!(
            context.resolve_class_ancestors(&classes, 1),
            ResolvedClassAncestors {
                in_file: vec![0],
                cross_module: HashSet::new(),
                cross_module_public_methods: HashSet::new(),
            }
        );
        assert!(context.class_mro_has_base_in(&classes, 1, &["pydantic.BaseModel"]));
        assert_eq!(
            override_ancestors,
            vec![("run".to_owned(), "Base".to_owned())]
        );
    }

    #[test]
    fn imported_protocol_bindings_skips_self_and_type_checking_only_targets_and_tracks_facade() {
        let root = Path::new("/repo");
        let test_code = indoc::indoc! {r"
            from typing import TYPE_CHECKING, Protocol
            from .test_store import LocalStore as SelfAlias
            if TYPE_CHECKING:
                from pkg.api import Store as FacadeStore
                from pkg.internal import TypingOnlyStore

            class LocalStore(Protocol):
                def load(self) -> str: ...
                def save(self) -> None: ...
        "};
        let source = MemoryFileSource::from_relative_files(
            root,
            &[
                ("pyproject.toml", "[project]\nname = \"demo\"\n"),
                ("src/pkg/__init__.py", ""),
                ("src/pkg/api.py", "from .internal import Store\n"),
                (
                    "src/pkg/internal.py",
                    indoc::indoc! {r"
                        from typing import TYPE_CHECKING, Protocol

                        class Store(Protocol):
                            def load(self) -> str: ...
                            def save(self) -> None: ...

                        if TYPE_CHECKING:
                            class TypingOnlyStore(Protocol):
                                def load(self) -> str: ...
                                def save(self) -> None: ...
                    "},
                ),
                ("tests/test_store.py", test_code),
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
        let test_path = root.join("tests/test_store.py");
        index.seed_from_parsed(&test_path, &ParsedFile::new(test_code, Language::Python));
        let config = ProjectConfig {
            root_dir: Some(root.to_path_buf()),
            ..ProjectConfig::default()
        };
        let context = PythonModuleContext::new(&index, &config, &test_path);

        let bindings = context.imported_protocol_bindings();

        assert_eq!(
            bindings,
            vec![ImportedProtocolBinding {
                local_name: "FacadeStore".to_owned(),
                import_module: "pkg.api".to_owned(),
                class_id: PythonClassId {
                    module: "pkg.internal".to_owned(),
                    class_index: 0,
                },
            }]
        );
    }

    #[test]
    fn fallback_file_colliding_with_source_root_reads_own_summary_not_source_root() {
        let root = Path::new("/repo");
        let script_code = indoc::indoc! {r"
            class LocalRunner:
                def load(self) -> str:
                    return ''
        "};
        let source = MemoryFileSource::from_relative_files(
            root,
            &[
                ("pyproject.toml", "[project]\nname = \"demo\"\n"),
                (
                    "src/interfaces.py",
                    indoc::indoc! {r"
                        from typing import Protocol

                        class Store(Protocol):
                            def load(self) -> str: ...
                    "},
                ),
                ("src/app.py", "from interfaces import Store\n"),
                ("app.py", script_code),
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
        let script_path = root.join("app.py");
        let config = ProjectConfig {
            root_dir: Some(root.to_path_buf()),
            ..ProjectConfig::default()
        };
        let context = PythonModuleContext::new(&index, &config, &script_path);
        let summary = context.summary().expect("fallback file reads own summary");

        assert!(summary.defined_names.contains("LocalRunner"));
        assert_eq!(context.imported_protocol_bindings(), Vec::new());
    }

    #[test]
    fn fallback_package_init_resolves_relative_imports_within_package() {
        let root = Path::new("/repo");
        let init_code = "from .doubles import FakeProto\n";
        let source = MemoryFileSource::from_relative_files(
            root,
            &[
                ("pyproject.toml", "[project]\nname = \"demo\"\n"),
                ("src/pkg/__init__.py", ""),
                ("tests/__init__.py", init_code),
                (
                    "tests/doubles.py",
                    indoc::indoc! {r"
                        from typing import Protocol

                        class FakeProto(Protocol):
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
        let index = PythonIndex::new(layout, &source);
        let config = ProjectConfig {
            root_dir: Some(root.to_path_buf()),
            ..ProjectConfig::default()
        };
        let context = PythonModuleContext::new(&index, &config, &root.join("tests/__init__.py"));

        assert_eq!(
            context.imported_protocol_bindings(),
            vec![ImportedProtocolBinding {
                local_name: "FakeProto".to_owned(),
                import_module: "tests.doubles".to_owned(),
                class_id: PythonClassId {
                    module: "tests.doubles".to_owned(),
                    class_index: 0,
                },
            }]
        );
    }

    #[test]
    fn implementation_file_shadowed_by_stub_resolves_own_bases_without_polluting_stub() {
        let root = Path::new("/repo");
        let service_code = indoc::indoc! {r"
            from pkg.interfaces import Store

            class MemoryStore(Store):
                def load(self) -> str:
                    return ''
        "};
        let source = MemoryFileSource::from_relative_files(
            root,
            &[
                ("pyproject.toml", "[project]\nname = \"demo\"\n"),
                ("pkg/__init__.py", ""),
                (
                    "pkg/interfaces.py",
                    indoc::indoc! {r"
                        from typing import Protocol

                        class Store(Protocol):
                            def load(self) -> str: ...
                    "},
                ),
                (
                    "pkg/service.pyi",
                    indoc::indoc! {r"
                        class MemoryStore:
                            def load(self) -> str: ...
                    "},
                ),
                ("pkg/service.py", service_code),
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
        let service_path = root.join("pkg/service.py");
        let parsed = ParsedFile::new(service_code, Language::Python);
        index.seed_from_parsed(&service_path, &parsed);
        let config = ProjectConfig {
            root_dir: Some(root.to_path_buf()),
            ..ProjectConfig::default()
        };
        let context = PythonModuleContext::new(&index, &config, &service_path);
        let classes = extract_classes(&parsed);
        let ancestors = context.resolve_class_ancestors(&classes, 0);

        assert_eq!(
            ancestors.cross_module,
            HashSet::from([PythonClassId {
                module: "pkg.interfaces".to_owned(),
                class_index: 0,
            }])
        );
        assert!(
            !index
                .summary("pkg.service")
                .expect("canonical stub summary")
                .imports
                .contains_key("Store")
        );
        assert_eq!(
            context.local_class_name_span(&PythonClassId {
                module: "pkg.service".to_owned(),
                class_index: 0,
            }),
            None
        );
    }

    #[test]
    fn protocol_summary_formats_qualified_name_and_returns_none_for_non_protocol() {
        let root = Path::new("/repo");
        let source = MemoryFileSource::from_relative_files(
            root,
            &[
                ("pyproject.toml", "[project]\nname = \"demo\"\n"),
                (
                    "pkg/models.py",
                    indoc::indoc! {r"
                        from typing import Protocol

                        class Concrete:
                            def load(self) -> str:
                                return ''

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
        let index = PythonIndex::new(layout, &source);
        let config = ProjectConfig {
            root_dir: Some(root.to_path_buf()),
            ..ProjectConfig::default()
        };
        let context = PythonModuleContext::new(&index, &config, &root.join("pkg/service.py"));
        let non_protocol = PythonClassId {
            module: "pkg.models".to_owned(),
            class_index: 0,
        };
        let protocol = PythonClassId {
            module: "pkg.models".to_owned(),
            class_index: 1,
        };

        let summary = context
            .protocol_summary(&protocol)
            .expect("Store should build a ProtocolSummary");

        assert!(context.protocol_summary(&non_protocol).is_none());
        assert_eq!(summary.qualified_name(), "pkg.models.Store");
    }
}

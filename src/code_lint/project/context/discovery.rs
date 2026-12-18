//! Project source discovery and multi-file `ProjectFacts` dispatch.

use super::index::{ArchitectureSpecSummary, ProjectIndex, SpecOrigin, inherits_config_root};
use super::layout::ProjectLayout;
use crate::code_lint::project::foundation::{
    ArchitectureError, DiskFileSource, FileSource, ProjectConfig, ProjectFacts, ProjectGraphScope,
    ProjectSourceFile, ProjectTomlError, normalize_relative_path,
};
use crate::code_lint::project::python::collect_python_project_facts;
use crate::code_lint::project::rust::collect_rust_project_facts;
use crate::diagnostic::Language;
use crate::paths::{
    canonicalize_paths_against_cwd, resolve_against_cwd, resolve_canonical_against_cwd,
};
use std::borrow::Cow;
use std::collections::hash_map::Entry;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};

/// Discovered source files paired with the shared [`ProjectIndex`] governing their repository.
pub(in crate::code_lint) struct DiscoveredProjectSources<'s> {
    index: ProjectIndex<'s>,
    /// Deterministic, deduplicated source files under the requested paths.
    pub(in crate::code_lint) files: Vec<ProjectSourceFile>,
    scope: ProjectGraphScope,
}

impl DiscoveredProjectSources<'_> {
    /// Extracts multi-file [`ProjectFacts`] for `lang` from these discovered sources, seeding the
    /// shared [`ProjectIndex`] from each file's single AST parse and resolving architecture and
    /// cross-module re-exports against [`ProjectIndex`].
    ///
    /// # Errors
    ///
    /// Returns [`ArchitectureError`] when project architecture declarations conflict or fail
    /// validation.
    pub(in crate::code_lint) fn collect_project_facts(
        &self,
        title: &str,
        lang: Language,
    ) -> Result<ProjectFacts, ArchitectureError> {
        match lang {
            Language::Rust => {
                collect_rust_project_facts(title, &self.files, &self.index.rust, self.scope, || {
                    self.index.try_architecture_spec()
                })
            }
            Language::Python => {
                let spec = self.index.try_architecture_spec()?;
                Ok(collect_python_project_facts(
                    title,
                    &self.files,
                    &self.index.python,
                    spec,
                    self.scope,
                ))
            }
        }
    }
}

/// Discovers non-excluded `.rs` and `.py` files under `paths` alongside a shared [`ProjectIndex`]
/// backed by [`DiskFileSource`].
///
/// # Errors
///
/// Returns an error if an explicitly passed file path cannot be read or if an external
/// `.omnicoach.toml` fails validation.
pub(in crate::code_lint) fn discover_project_sources(
    paths: &[PathBuf],
    config: &ProjectConfig,
) -> anyhow::Result<DiscoveredProjectSources<'static>> {
    let working_dir = DiskFileSource.current_dir();
    let canonical_paths = canonicalize_paths_against_cwd(paths, working_dir.as_deref());
    let canonical_config = canonicalize_project_config(config, working_dir.as_deref());
    discover_project_sources_in(&canonical_paths, &DiskFileSource, &canonical_config)
}

/// Discovers non-excluded `.rs` and `.py` files under `paths` in `source` alongside a shared
/// [`ProjectIndex`].
///
/// # Errors
///
/// Returns an error if an explicitly passed file path cannot be read from `source` or if an
/// external `.omnicoach.toml` in `source` fails validation.
pub(in crate::code_lint) fn discover_project_sources_in<'s>(
    paths: &[PathBuf],
    source: &'s dyn FileSource,
    config: &ProjectConfig,
) -> anyhow::Result<DiscoveredProjectSources<'s>> {
    let anchor = paths
        .first()
        .map_or_else(|| Path::new("."), PathBuf::as_path);
    let mut index = ProjectIndex::discover_with_config(anchor, source, config)?;
    let configured_roots = index.project_config().configured_source_roots();
    for extra_path in paths.iter().skip(1) {
        let extra_layout = ProjectLayout::discover(extra_path, source, &configured_roots);
        if extra_layout.project_root == index.layout().project_root {
            index.merge_discovered_layout(&extra_layout);
        }
    }

    let mut files = Vec::new();
    for path in paths {
        if source.is_file(path) {
            if let Some(collected) = collect_single_file_source(path, source, index.layout())? {
                files.push(collected);
            }
        } else if source.is_dir(path) {
            collect_directory_source_files(
                path,
                source,
                index.layout(),
                index.project_config(),
                &mut files,
            );
        }
    }
    files.sort_by(|left, right| left.relative_path.cmp(&right.relative_path));
    files.dedup_by(|left, right| left.relative_path == right.relative_path);

    index.merge_inferred_source_roots(&files);
    let scope = determine_graph_scope(paths, source, &index);

    Ok(DiscoveredProjectSources {
        index,
        files,
        scope,
    })
}

/// Resolves `paths` (defaulting to `"."` when empty) and verifies that each path exists on disk.
///
/// # Errors
///
/// Returns an error if any resolved path does not exist.
pub(in crate::code_lint) fn resolve_effective_paths(
    paths: &[PathBuf],
) -> anyhow::Result<Vec<PathBuf>> {
    resolve_effective_paths_in(paths, &DiskFileSource)
}

/// Memoized per-directory project discovery shared across multi-file `code` and `arch` runs.
///
/// Always discovers base layouts without the caller's `source-roots` so nested or unrelated
/// projects omitting `source-roots` keep inferred roots; [`ProjectIndex::from_layout_and_config`]
/// applies configured `source-roots` only when the governing config specifies them.
pub(in crate::code_lint) struct ProjectDiscovery<'s> {
    source: &'s dyn FileSource,
    working_dir: Option<PathBuf>,
    indices: Vec<ProjectIndex<'s>>,
    directory_to_root: HashMap<PathBuf, CachedDirectory>,
    root_to_index: HashMap<PathBuf, usize>,
}

impl<'s> ProjectDiscovery<'s> {
    /// Creates an empty discovery cache backed by `source`.
    #[must_use]
    pub(in crate::code_lint) fn new(source: &'s dyn FileSource) -> Self {
        Self {
            working_dir: source.current_dir(),
            source,
            indices: Vec::new(),
            directory_to_root: HashMap::new(),
            root_to_index: HashMap::new(),
        }
    }

    /// Resolves `anchor`'s enclosing project, inserting a new [`ProjectIndex`] or merging the
    /// newly discovered layout into the existing one, and returns its index in [`Self::indices`].
    ///
    /// # Errors
    ///
    /// Returns [`ProjectTomlError`] if an external `.omnicoach.toml` cannot be read or parsed.
    pub(in crate::code_lint) fn insert_or_merge(
        &mut self,
        anchor: &Path,
        config: &ProjectConfig,
    ) -> Result<usize, ProjectTomlError> {
        let is_directory = self.source.is_dir(anchor);
        self.insert_or_merge_with_kind(anchor, is_directory, config)
    }

    /// Consumes the discovery cache and returns the resolved [`ProjectIndex`] entries in insertion
    /// order.
    #[must_use]
    pub(in crate::code_lint) fn into_indices(self) -> Vec<ProjectIndex<'s>> {
        self.indices
    }

    fn insert_or_merge_with_kind(
        &mut self,
        anchor: &Path,
        is_directory: bool,
        config: &ProjectConfig,
    ) -> Result<usize, ProjectTomlError> {
        let resolved = self.resolve_and_merge_root_with_layout(anchor, is_directory);
        self.ensure_indexed(anchor, resolved, config)
    }

    fn insert_if_inherits(
        &mut self,
        file_path: &Path,
        shared_root: &Path,
        config: &ProjectConfig,
        rejected_roots: &mut HashSet<PathBuf>,
    ) -> Result<(), ProjectTomlError> {
        let resolved = self.resolve_and_merge_root_with_layout(file_path, false);
        if self.root_to_index.contains_key(&resolved.project_root)
            || rejected_roots.contains(&resolved.project_root)
        {
            return Ok(());
        }
        if !inherits_config_root(&resolved.project_root, shared_root, self.source) {
            rejected_roots.insert(resolved.project_root);
            return Ok(());
        }
        let _ = self.ensure_indexed(file_path, resolved, config)?;
        Ok(())
    }

    fn ensure_indexed(
        &mut self,
        anchor: &Path,
        resolved: ResolvedRoot,
        config: &ProjectConfig,
    ) -> Result<usize, ProjectTomlError> {
        if let Some(&existing_pos) = self.root_to_index.get(&resolved.project_root) {
            return Ok(existing_pos);
        }
        let layout = resolved
            .unindexed_layout
            .unwrap_or_else(|| ProjectLayout::discover(anchor, self.source, &[]));
        let new_pos = self.push_index(resolved.project_root.clone(), layout, config)?;
        self.directory_to_root.insert(
            resolved.cache_key,
            CachedDirectory {
                project_root: resolved.project_root,
                merged: true,
            },
        );
        Ok(new_pos)
    }

    fn resolve_and_merge_root_with_layout(
        &mut self,
        anchor: &Path,
        is_directory: bool,
    ) -> ResolvedRoot {
        let directory = if is_directory {
            anchor
        } else {
            anchor
                .parent()
                .filter(|parent| !parent.as_os_str().is_empty())
                .unwrap_or_else(|| Path::new("."))
        };
        let cache_key = resolve_against_cwd(directory, self.working_dir.as_deref());
        if let Some(cached) = self.directory_to_root.get(&cache_key)
            && (cached.merged || !self.root_to_index.contains_key(&cached.project_root))
        {
            return ResolvedRoot {
                cache_key,
                project_root: cached.project_root.clone(),
                unindexed_layout: None,
            };
        }
        let base_layout = ProjectLayout::discover(anchor, self.source, &[]);
        let project_root = base_layout.project_root.clone();
        let (merged, unindexed_layout) =
            if let Some(&existing_pos) = self.root_to_index.get(&project_root) {
                self.indices[existing_pos].merge_discovered_layout(&base_layout);
                (true, None)
            } else {
                (false, Some(base_layout))
            };
        self.directory_to_root.insert(
            cache_key.clone(),
            CachedDirectory {
                project_root: project_root.clone(),
                merged,
            },
        );
        ResolvedRoot {
            cache_key,
            project_root,
            unindexed_layout,
        }
    }

    fn push_index(
        &mut self,
        project_root: PathBuf,
        layout: ProjectLayout,
        config: &ProjectConfig,
    ) -> Result<usize, ProjectTomlError> {
        let new_pos = self.indices.len();
        self.indices.push(ProjectIndex::from_layout_and_config(
            layout,
            self.source,
            config,
        )?);
        self.root_to_index.insert(project_root, new_pos);
        Ok(new_pos)
    }
}

/// A single production source file scheduled for architectural conformance checking.
#[derive(Debug, Clone)]
pub(in crate::code_lint) struct ArchitectureSourceFile {
    /// Source file path as returned by the underlying [`FileSource`].
    pub path: PathBuf,
    /// Detected source language.
    pub language: Language,
    /// Position of the owning [`ProjectIndex`] inside [`ArchitectureTargets::indices`].
    pub index_position: usize,
}

/// All projects and disjoint production source files resolved for a whole-project `arch` check.
pub(in crate::code_lint) struct ArchitectureTargets<'s> {
    /// Frozen project indices (one per distinct discovered project root).
    pub indices: Vec<ProjectIndex<'s>>,
    /// Disjoint production source files owned by configured projects, with layouts already merged.
    pub files: Vec<ArchitectureSourceFile>,
    /// Number of distinct architecture specifications discovered (shared TOMLs counted once).
    pub project_count: usize,
    /// Sum of declared components across those distinct specifications.
    pub component_count: usize,
    /// Sorted roots directly owning at least one source file (or explicit file target) with no
    /// architecture specification.
    pub unconfigured_roots: Vec<PathBuf>,
}

/// Resolves every project enclosing or nested beneath `paths` (defaulting to `"."` when empty),
/// expands sibling sub-packages inheriting any discovered `.omnicoach.toml`, and collects disjoint
/// production source files using [`DiskFileSource`].
///
/// # Errors
///
/// Returns an error if a path does not exist, a directory traversal fails, an external
/// `.omnicoach.toml` cannot be read or parsed, or an architecture declaration conflicts or fails
/// validation/I/O.
pub(in crate::code_lint) fn discover_architecture_targets(
    paths: &[PathBuf],
    config: &ProjectConfig,
) -> anyhow::Result<ArchitectureTargets<'static>> {
    let effective_paths = resolve_effective_paths_in(paths, &DiskFileSource)?;
    let working_dir = DiskFileSource.current_dir();
    let canonical_paths = canonicalize_paths_against_cwd(&effective_paths, working_dir.as_deref());
    let canonical_config = canonicalize_project_config(config, working_dir.as_deref());
    discover_architecture_targets_in(&canonical_paths, &DiskFileSource, &canonical_config)
}

/// Derives a human-readable project title from `paths` (falling back to the current directory name).
#[must_use]
pub(in crate::code_lint) fn derive_project_title(paths: &[PathBuf]) -> String {
    derive_project_title_with_cwd(paths, DiskFileSource.current_dir().as_deref())
}

fn canonicalize_project_config<'a>(
    config: &'a ProjectConfig,
    cwd: Option<&Path>,
) -> Cow<'a, ProjectConfig> {
    let Some(root) = config.root_dir.as_deref() else {
        return Cow::Borrowed(config);
    };
    let canonical = resolve_canonical_against_cwd(root, cwd);
    if canonical == root {
        return Cow::Borrowed(config);
    }
    let mut updated = config.clone();
    updated.root_dir = Some(canonical);
    Cow::Owned(updated)
}

struct CachedDirectory {
    project_root: PathBuf,
    merged: bool,
}

struct ResolvedRoot {
    cache_key: PathBuf,
    project_root: PathBuf,
    unindexed_layout: Option<ProjectLayout>,
}

fn discover_architecture_targets_in<'s>(
    effective_paths: &[PathBuf],
    source: &'s dyn FileSource,
    config: &ProjectConfig,
) -> anyhow::Result<ArchitectureTargets<'s>> {
    let mut discovery = ProjectDiscovery::new(source);
    let working_dir = discovery.working_dir.clone();
    let mut walked_cache: HashMap<PathBuf, Vec<SourceEntry>> = HashMap::new();
    let mut reportable_roots: HashSet<PathBuf> = HashSet::new();

    for path in effective_paths {
        let is_directory = source.is_dir(path);
        let index_pos = discovery.insert_or_merge_with_kind(path, is_directory, config)?;
        if !is_directory {
            reportable_roots.insert(discovery.indices[index_pos].layout().project_root.clone());
            continue;
        }
        let entries =
            walk_source_files_cached(path, source, working_dir.as_deref(), &mut walked_cache)?;
        for entry in entries {
            let file_index = discovery.insert_or_merge_with_kind(&entry.path, false, config)?;
            reportable_roots.insert(discovery.indices[file_index].layout().project_root.clone());
        }
    }

    let discovered_toml_roots: BTreeSet<PathBuf> =
        collect_discovered_toml_roots(&discovery.indices)?;
    for shared_root in &discovered_toml_roots {
        let resolved_shared = resolve_against_cwd(shared_root, working_dir.as_deref());
        if walked_cache.contains_key(&resolved_shared) {
            continue;
        }
        let entries = walk_source_files_cached(
            shared_root,
            source,
            working_dir.as_deref(),
            &mut walked_cache,
        )?;
        let mut rejected_roots: HashSet<PathBuf> = HashSet::new();
        for entry in entries {
            discovery.insert_if_inherits(&entry.path, shared_root, config, &mut rejected_roots)?;
        }
    }

    let mut configured_projects: Vec<ConfiguredProject> = Vec::new();
    let mut unconfigured_roots: Vec<PathBuf> = Vec::new();
    let (project_count, component_count) = {
        let mut spec_counts: BTreeMap<SpecOrigin<'_>, usize> = BTreeMap::new();
        for (index_position, index) in discovery.indices.iter().enumerate() {
            if let Some(ArchitectureSpecSummary {
                origin,
                component_count,
            }) = index.architecture_spec_summary()?
            {
                configured_projects.push(ConfiguredProject {
                    index_position,
                    is_macro: matches!(origin, SpecOrigin::Macro(_)),
                });
                spec_counts.insert(origin, component_count);
            } else {
                let root = &index.layout().project_root;
                if reportable_roots.contains(root) {
                    unconfigured_roots.push(root.clone());
                }
            }
        }
        (spec_counts.len(), spec_counts.values().sum())
    };

    let files = collect_configured_architecture_files(
        &configured_projects,
        source,
        working_dir.as_deref(),
        &mut discovery,
        &mut walked_cache,
    )?;
    unconfigured_roots.sort();
    Ok(ArchitectureTargets {
        indices: discovery.into_indices(),
        files,
        project_count,
        component_count,
        unconfigured_roots,
    })
}

fn resolve_effective_paths_in(
    paths: &[PathBuf],
    source: &dyn FileSource,
) -> anyhow::Result<Vec<PathBuf>> {
    let effective = if paths.is_empty() {
        vec![PathBuf::from(".")]
    } else {
        paths.to_vec()
    };
    for path in &effective {
        if !source.is_file(path) && !source.is_dir(path) {
            anyhow::bail!("Path does not exist: {}", path.display());
        }
    }
    Ok(effective)
}

#[derive(Clone)]
struct SourceEntry {
    path: PathBuf,
    language: Language,
}

struct ConfiguredProject {
    index_position: usize,
    is_macro: bool,
}

fn collect_discovered_toml_roots(
    indices: &[ProjectIndex<'_>],
) -> Result<BTreeSet<PathBuf>, ArchitectureError> {
    let mut roots = BTreeSet::new();
    for index in indices {
        if let Some(ArchitectureSpecSummary {
            origin: SpecOrigin::DiscoveredToml(spec_root),
            ..
        }) = index.architecture_spec_summary()?
        {
            roots.insert(spec_root.to_path_buf());
        }
    }
    Ok(roots)
}

fn collect_configured_architecture_files(
    configured_projects: &[ConfiguredProject],
    source: &dyn FileSource,
    working_dir: Option<&Path>,
    discovery: &mut ProjectDiscovery<'_>,
    walked_cache: &mut HashMap<PathBuf, Vec<SourceEntry>>,
) -> io::Result<Vec<ArchitectureSourceFile>> {
    let mut files = Vec::new();
    for project in configured_projects {
        let root = discovery.indices[project.index_position]
            .layout()
            .project_root
            .clone();
        let entries = walk_source_files_cached(&root, source, working_dir, walked_cache)?;
        for entry in entries {
            if project.is_macro && entry.language != Language::Rust {
                continue;
            }
            let owning_root = discovery
                .resolve_and_merge_root_with_layout(&entry.path, false)
                .project_root;
            let index = &discovery.indices[project.index_position];
            let full_path = index.layout().resolve_query_path(&entry.path);
            if owning_root == root
                && index.is_architecture_source_file(&full_path, entry.language, project.is_macro)
            {
                files.push(ArchitectureSourceFile {
                    path: entry.path.clone(),
                    language: entry.language,
                    index_position: project.index_position,
                });
            }
        }
    }
    Ok(files)
}

fn walk_source_files_cached<'c>(
    directory: &Path,
    source: &dyn FileSource,
    working_dir: Option<&Path>,
    cache: &'c mut HashMap<PathBuf, Vec<SourceEntry>>,
) -> io::Result<&'c [SourceEntry]> {
    let key = resolve_against_cwd(directory, working_dir);
    match cache.entry(key) {
        Entry::Occupied(entry) => Ok(entry.into_mut().as_slice()),
        Entry::Vacant(entry) => {
            let entries: Vec<SourceEntry> = source
                .walk_files_strict(directory)?
                .into_iter()
                .filter_map(|path| {
                    let language = Language::from_path(&path)?;
                    Some(SourceEntry { path, language })
                })
                .collect();
            Ok(entry.insert(entries).as_slice())
        }
    }
}

fn derive_project_title_with_cwd(paths: &[PathBuf], current_dir: Option<&Path>) -> String {
    if let [only] = paths {
        let resolved = resolve_against_cwd(only, current_dir);
        if let Some(name) = resolved.file_name().and_then(|os| os.to_str())
            && !name.is_empty()
        {
            return name.to_owned();
        }
    }
    "project".to_owned()
}

fn determine_graph_scope(
    paths: &[PathBuf],
    source: &dyn FileSource,
    index: &ProjectIndex<'_>,
) -> ProjectGraphScope {
    let layout = index.layout();
    let resolved_dirs: Vec<PathBuf> = paths
        .iter()
        .filter(|path| source.is_dir(path))
        .map(|path| layout.resolve_query_path(path))
        .collect();
    if layout.covers_source_roots(&resolved_dirs) {
        ProjectGraphScope::FullProject
    } else {
        ProjectGraphScope::Subset
    }
}

fn collect_single_file_source(
    path: &Path,
    source: &dyn FileSource,
    layout: &ProjectLayout,
) -> anyhow::Result<Option<ProjectSourceFile>> {
    let Some(lang) = Language::from_path(path) else {
        return Ok(None);
    };
    let file_source = source.read_to_string(path)?;
    let full_path = layout.resolve_query_path(path);
    let relative_path =
        normalize_relative_path(full_path.strip_prefix(&layout.project_root).unwrap_or(path));
    Ok(Some(ProjectSourceFile {
        full_path,
        relative_path,
        lang,
        source: file_source,
    }))
}

fn collect_directory_source_files(
    dir: &Path,
    source: &dyn FileSource,
    layout: &ProjectLayout,
    config: &ProjectConfig,
    out: &mut Vec<ProjectSourceFile>,
) {
    let resolved_dir = layout.resolve_query_path(dir);
    let allow_test_files = config.is_test_directory(&resolved_dir);
    let Ok(walked_files) = source.walk_files(dir) else {
        return;
    };
    for entry_path in walked_files {
        let Some(lang) = Language::from_path(&entry_path) else {
            continue;
        };
        let full_path = layout.resolve_query_path(&entry_path);
        if !allow_test_files && config.is_test_path(&full_path) {
            continue;
        }
        if layout.is_outside_primary_source_root(&resolved_dir, &full_path, lang) {
            continue;
        }
        let Ok(file_source) = source.read_to_string(&entry_path) else {
            continue;
        };
        let relative_path = normalize_relative_path(
            full_path
                .strip_prefix(&layout.project_root)
                .or_else(|_| full_path.strip_prefix(&resolved_dir))
                .unwrap_or(&entry_path),
        );
        out.push(ProjectSourceFile {
            full_path,
            relative_path,
            lang,
            source: file_source,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::code_lint::project::foundation::{
        ArchitectureConfig, ComponentFact, CrossModuleRefFact, MemoryFileSource,
    };

    #[test]
    fn project_facts_resolve_components_reexports_and_skip_pure_routers() {
        let files = [
            (
                "src/lib.rs",
                indoc::indoc! {r"
                    mod architecture;
                    mod core;
                    mod router;
                    mod runner;
                "},
            ),
            ("src/router.rs", "pub mod nested;\n"),
            (
                "src/architecture.rs",
                indoc::indoc! {r"
                    architecture_component!(Architecture);
                    define_architecture! {
                        Architecture => [],
                        Core => [],
                        Runner => [Core, Architecture],
                    }
                "},
            ),
            (
                "src/core.rs",
                indoc::indoc! {r"
                    architecture_component!(Core);
                    mod detail;
                    pub use self::detail::Config;

                    pub fn parse_input() -> Config {
                        Config
                    }
                "},
            ),
            (
                "src/core/detail.rs",
                indoc::indoc! {r"
                    pub struct Config;
                "},
            ),
            (
                "src/runner.rs",
                indoc::indoc! {r"
                    architecture_component!(Runner);
                    use crate::core::{Config, parse_input};
                    use crate::router;

                    pub fn execute() -> Config {
                        parse_input()
                    }
                "},
            ),
        ];

        let project = collect_virtual_facts(
            "sample_rs",
            Language::Rust,
            &files,
            &ProjectConfig::default(),
        );

        assert_eq!(project.components.len(), 3);
        assert!(
            project
                .modules
                .iter()
                .all(|module| module.module_path != "lib" && module.module_path != "router")
        );
        assert_eq!(
            cross_module_edges(&project),
            vec![
                ("core", None, "core::detail", Some("Config"), 3),
                (
                    "core",
                    Some("parse_input"),
                    "core::detail",
                    Some("Config"),
                    5
                ),
                (
                    "core",
                    Some("parse_input"),
                    "core::detail",
                    Some("Config"),
                    6
                ),
                ("runner", None, "core", Some("parse_input"), 2),
                ("runner", None, "core::detail", Some("Config"), 2),
                ("runner", Some("execute"), "core", Some("parse_input"), 6),
                ("runner", Some("execute"), "core::detail", Some("Config"), 5),
            ]
        );
    }

    #[test]
    fn project_facts_resolve_package_and_relative_imports() {
        let files = [
            (
                "pkg/__init__.py",
                indoc::indoc! {r"
                    from ._core import build_plan
                "},
            ),
            (
                "pkg/_core.py",
                indoc::indoc! {r"
                    from . import _util

                    def build_plan() -> int:
                        return _util.compute_step()
                "},
            ),
            (
                "pkg/_util.py",
                indoc::indoc! {r"
                    def compute_step() -> int:
                        return 1
                "},
            ),
        ];

        let project = collect_virtual_facts(
            "sample_py",
            Language::Python,
            &files,
            &ProjectConfig::default(),
        );

        assert!(!project.has_declared_architecture);
        assert_eq!(project.modules.len(), 3);
        assert!(project.cross_module_refs.iter().any(|reference| {
            reference.source_module == "pkg._core"
                && reference.target_module == "pkg._util"
                && reference.target_symbol.as_deref() == Some("compute_step")
        }));
    }

    #[test]
    fn cross_module_refs_attribute_method_sources_and_associated_fn_targets() {
        let files = [
            (
                "src/core.rs",
                indoc::indoc! {r"
                    pub struct Parser;

                    impl Parser {
                        pub fn parse() -> Self {
                            Self
                        }
                    }
                "},
            ),
            (
                "src/runner.rs",
                indoc::indoc! {r"
                    use crate::core::Parser;

                    pub struct Runner;

                    impl Runner {
                        pub fn execute(&self) -> Parser {
                            Parser::parse()
                        }
                    }
                "},
            ),
        ];

        let project = collect_virtual_facts(
            "sample_methods",
            Language::Rust,
            &files,
            &ProjectConfig::default(),
        );

        assert!(project.cross_module_refs.iter().any(|reference| {
            reference.source_module == "runner"
                && reference.source_symbol.as_deref() == Some("Runner::execute")
                && reference.target_module == "core"
                && reference.target_symbol.as_deref() == Some("Parser::parse")
        }));
    }

    #[test]
    fn project_facts_honor_declared_toml_architecture_and_non_transitive_mode() {
        let files = [
            ("pkg/__init__.py", "from .core import low\n"),
            ("pkg/core.py", "def low() -> int:\n    return 1\n"),
            ("pkg/domain.py", "def compute() -> int:\n    return 1\n"),
            (
                "pkg/api.py",
                indoc::indoc! {"
                    import pkg
                    from pkg.domain import compute

                    def serve() -> int:
                        return compute()
                "},
            ),
            ("pkg/orphan.py", "def stray() -> int:\n    return 0\n"),
        ];
        let architecture_config: ArchitectureConfig = toml::from_str(indoc::indoc! {r#"
            transitive-dependencies = false
            require-component-coverage = false

            [[components]]
            name = "Core"
            roots = ["pkg.core"]

            [[components]]
            name = "Domain"
            roots = ["pkg.domain"]
            depends-on = ["Core"]

            [[components]]
            name = "Api"
            roots = ["pkg.api"]
            depends-on = ["Domain"]
        "#})
        .expect("parse architecture config");
        let config = ProjectConfig {
            architecture: Some(architecture_config),
            ..ProjectConfig::default()
        };

        let project = collect_virtual_facts("sample_py", Language::Python, &files, &config);

        assert!(project.has_declared_architecture);
        assert!(
            project
                .cross_module_refs
                .iter()
                .all(|reference| reference.source_module != "pkg"
                    && reference.target_module != "pkg")
        );
        assert_eq!(
            project.components,
            vec![
                ComponentFact {
                    name: "Core".to_owned(),
                    declared_dependencies: Some(Vec::new()),
                    allowed_dependencies: Vec::new(),
                    submodules: Vec::new(),
                },
                ComponentFact {
                    name: "Domain".to_owned(),
                    declared_dependencies: Some(vec!["Core".to_owned()]),
                    allowed_dependencies: vec!["Core".to_owned()],
                    submodules: Vec::new(),
                },
                ComponentFact {
                    name: "Api".to_owned(),
                    declared_dependencies: Some(vec!["Domain".to_owned()]),
                    allowed_dependencies: vec!["Domain".to_owned()],
                    submodules: Vec::new(),
                },
                ComponentFact {
                    name: "pkg".to_owned(),
                    declared_dependencies: None,
                    allowed_dependencies: Vec::new(),
                    submodules: Vec::new(),
                },
            ]
        );
    }

    #[test]
    fn project_facts_follow_reexports_and_reexported_submodules_via_project_index() {
        let files = [
            (
                "pkg/__init__.py",
                indoc::indoc! {"
                    from ._core import build_plan
                    from . import _core as core
                "},
            ),
            (
                "pkg/_core.py",
                indoc::indoc! {"
                    def build_plan() -> int:
                        return 1

                    class Parser:
                        @staticmethod
                        def parse() -> int:
                            return 2
                "},
            ),
            (
                "pkg/api.py",
                indoc::indoc! {"
                    import pkg
                    from pkg import build_plan

                    def handle() -> int:
                        return build_plan() + pkg.core.Parser.parse()
                "},
            ),
        ];

        let project = collect_virtual_facts(
            "sample_reexport",
            Language::Python,
            &files,
            &ProjectConfig::default(),
        );

        assert!(project.cross_module_refs.iter().any(|reference| {
            reference.source_module == "pkg.api"
                && reference.source_symbol.as_deref() == Some("handle")
                && reference.target_module == "pkg._core"
                && reference.target_symbol.as_deref() == Some("build_plan")
        }));
        assert!(project.cross_module_refs.iter().any(|reference| {
            reference.source_module == "pkg.api"
                && reference.source_symbol.as_deref() == Some("handle")
                && reference.target_module == "pkg._core"
                && reference.target_symbol.as_deref() == Some("Parser::parse")
        }));
    }

    #[test]
    fn subset_scope_separates_direct_declared_dependencies_from_transitive_allowed_dependencies() {
        let all_files = [
            (
                "src/architecture.rs",
                indoc::indoc! {r"
                    architecture_component!(Architecture);
                    define_architecture! {
                        Architecture => [],
                        Unused => [],
                        Core => [],
                        Runner => [Core],
                        Cli => [Runner],
                    }
                "},
            ),
            (
                "src/unused.rs",
                "architecture_component!(Unused);\npub fn idle() {}\n",
            ),
            (
                "src/core.rs",
                "architecture_component!(Core);\npub fn compute() -> usize { 1 }\n",
            ),
            (
                "src/runner.rs",
                "architecture_component!(Runner);\npub fn run() -> usize { crate::core::compute() }\n",
            ),
            (
                "src/cli.rs",
                "architecture_component!(Cli);\npub fn entry() -> usize { crate::core::compute() }\n",
            ),
        ];
        let root = Path::new(MemoryFileSource::VIRTUAL_ROOT);
        let memory = MemoryFileSource::from_relative_files(root, &all_files);
        let subset_paths = [root.join("src/core.rs"), root.join("src/cli.rs")];
        let discovered =
            discover_project_sources_in(&subset_paths, &memory, &ProjectConfig::default())
                .expect("discover subset sources");

        let project = discovered
            .collect_project_facts("subset_rs", Language::Rust)
            .expect("collect subset project facts");

        assert_eq!(
            project.components,
            vec![
                ComponentFact {
                    name: "Core".to_owned(),
                    declared_dependencies: Some(Vec::new()),
                    allowed_dependencies: Vec::new(),
                    submodules: Vec::new(),
                },
                ComponentFact {
                    name: "Cli".to_owned(),
                    declared_dependencies: Some(Vec::new()),
                    allowed_dependencies: vec!["Core".to_owned()],
                    submodules: Vec::new(),
                },
            ]
        );
    }

    #[test]
    fn project_facts_normalize_self_crate_paths_from_cargo_toml() {
        let files = [
            (
                "Cargo.toml",
                indoc::indoc! {r#"
                    [package]
                    name = "my-sample"
                    version = "0.1.0"
                "#},
            ),
            ("src/lib.rs", "pub mod core;\npub mod api;\n"),
            ("src/core.rs", "pub fn compute() -> usize { 1 }\n"),
            (
                "src/api.rs",
                "pub fn serve() -> usize { my_sample::core::compute() }\n",
            ),
        ];

        let project = collect_virtual_facts(
            "my_sample",
            Language::Rust,
            &files,
            &ProjectConfig::default(),
        );

        assert_eq!(
            project.cross_module_refs,
            vec![CrossModuleRefFact {
                source_module: "api".to_owned(),
                source_symbol: Some("serve".to_owned()),
                target_module: "core".to_owned(),
                target_symbol: Some("compute".to_owned()),
                line: 1,
            }]
        );
    }

    #[test]
    fn project_facts_honor_source_roots_and_keep_distinct_out_of_root_scripts() {
        let files = [
            (
                ".omnicoach.toml",
                indoc::indoc! {r#"
                    [context]
                    source-roots = ["python"]
                "#},
            ),
            (
                "python/pkg/core.py",
                "def compute() -> int:\n    return 1\n",
            ),
            (
                "python/pkg/api.py",
                indoc::indoc! {"
                    from pkg.core import compute

                    def serve() -> int:
                        return compute()
                "},
            ),
            ("setup.py", "def build() -> int:\n    return 0\n"),
            (
                "scripts/noxfile.py",
                "def session() -> int:\n    return 0\n",
            ),
        ];

        let project = collect_virtual_facts(
            "custom_root_py",
            Language::Python,
            &files,
            &ProjectConfig::default(),
        );
        let module_paths: Vec<&str> = project
            .modules
            .iter()
            .map(|module| module.module_path.as_str())
            .collect();

        assert_eq!(
            module_paths,
            ["pkg.api", "pkg.core", "scripts.noxfile", "setup"]
        );
        assert_eq!(
            project.cross_module_refs,
            vec![
                CrossModuleRefFact {
                    source_module: "pkg.api".to_owned(),
                    source_symbol: None,
                    target_module: "pkg.core".to_owned(),
                    target_symbol: Some("compute".to_owned()),
                    line: 1,
                },
                CrossModuleRefFact {
                    source_module: "pkg.api".to_owned(),
                    source_symbol: Some("serve".to_owned()),
                    target_module: "pkg.core".to_owned(),
                    target_symbol: Some("compute".to_owned()),
                    line: 4,
                },
            ]
        );
    }

    #[test]
    fn collect_project_facts_propagates_conflicting_architecture_error() {
        let files = [
            (
                ".omnicoach.toml",
                indoc::indoc! {r#"
                    [[architecture.components]]
                    name = "Core"
                    roots = ["core"]
                "#},
            ),
            (
                "src/architecture.rs",
                indoc::indoc! {r"
                    architecture_component!(Architecture);
                    define_architecture! {
                        Architecture => [],
                        Core => [],
                    }
                "},
            ),
            (
                "src/core.rs",
                "architecture_component!(Core);\npub fn compute() -> usize { 1 }\n",
            ),
        ];
        let root = PathBuf::from(MemoryFileSource::VIRTUAL_ROOT);
        let memory = MemoryFileSource::from_relative_files(&root, &files);
        let discovered = discover_project_sources_in(
            std::slice::from_ref(&root),
            &memory,
            &ProjectConfig::default(),
        )
        .expect("discover sources without eager architecture evaluation");

        let error = discovered
            .collect_project_facts("conflict", Language::Rust)
            .expect_err("conflicting architecture should fail");

        assert!(
            error
                .to_string()
                .contains("conflicting architecture declarations")
        );
    }

    #[test]
    fn discover_project_sources_merges_nested_subpackage_roots() {
        let files = [
            (".omnicoach.toml", ""),
            (
                "services/auth/auth_svc/__init__.py",
                "from .tokens import issue_token\n",
            ),
            (
                "services/auth/auth_svc/tokens.py",
                "def issue_token() -> str:\n    return 'ok'\n",
            ),
        ];

        let project = collect_virtual_facts(
            "multi_pkg",
            Language::Python,
            &files,
            &ProjectConfig::default(),
        );
        let module_paths: Vec<&str> = project
            .modules
            .iter()
            .map(|module| module.module_path.as_str())
            .collect();

        assert_eq!(module_paths, ["auth_svc", "auth_svc.tokens"]);
    }

    #[test]
    fn discover_project_sources_includes_explicitly_targeted_test_directory() {
        let files = [
            (
                "Cargo.toml",
                indoc::indoc! {r#"
                    [package]
                    name = "demo"
                    version = "0.1.0"
                "#},
            ),
            ("src/lib.rs", "pub fn prod() -> usize { 1 }\n"),
            (
                "tests/integration_helper.rs",
                "pub fn helper() -> usize { 2 }\n",
            ),
        ];
        let root = PathBuf::from(MemoryFileSource::VIRTUAL_ROOT);
        let tests_dir = root.join("tests");
        let memory = MemoryFileSource::from_relative_files(&root, &files);
        let config = ProjectConfig::default();

        let root_discovered =
            discover_project_sources_in(std::slice::from_ref(&root), &memory, &config)
                .expect("discover root");
        let tests_discovered =
            discover_project_sources_in(std::slice::from_ref(&tests_dir), &memory, &config)
                .expect("discover explicit tests dir");
        let root_paths: Vec<&str> = root_discovered
            .files
            .iter()
            .map(|file| file.relative_path.as_str())
            .collect();
        let test_paths: Vec<&str> = tests_discovered
            .files
            .iter()
            .map(|file| file.relative_path.as_str())
            .collect();

        assert_eq!(root_paths, ["src/lib.rs"]);
        assert_eq!(test_paths, ["tests/integration_helper.rs"]);
    }

    #[test]
    fn derive_project_title_normalizes_parent_dir_components() {
        let nested_parent = [PathBuf::from("services/auth/..")];
        let absolute_parent = [PathBuf::from("/workspace/crates/engine/..")];
        let bare_parent = [PathBuf::from("..")];

        assert_eq!(derive_project_title(&nested_parent), "services");
        assert_eq!(derive_project_title(&absolute_parent), "crates");
        assert_eq!(
            derive_project_title_with_cwd(
                &bare_parent,
                Some(Path::new("/workspace/omnicoach/src"))
            ),
            "omnicoach"
        );
    }

    #[test]
    fn project_facts_skip_pure_package_routers_and_out_of_root_scripts_under_architecture() {
        let files = [
            (
                "pyproject.toml",
                indoc::indoc! {r#"
                    [project]
                    name = "polybot"
                "#},
            ),
            (
                ".omnicoach.toml",
                indoc::indoc! {r#"
                    [[architecture.components]]
                    name = "Core"
                    roots = ["polybot.core"]

                    [[architecture.components]]
                    name = "Api"
                    roots = ["polybot.api"]
                    depends-on = ["Core"]
                "#},
            ),
            ("src/polybot/__init__.py", "from .core import compute\n"),
            (
                "src/polybot/core.py",
                "def compute() -> int:\n    return 1\n",
            ),
            (
                "src/polybot/api.py",
                indoc::indoc! {"
                    from polybot import compute

                    def serve() -> int:
                        return compute()
                "},
            ),
            ("dev/scripts/__init__.py", ""),
            (
                "dev/scripts/check.py",
                indoc::indoc! {"
                    from polybot.core import compute

                    def main() -> int:
                        return compute()
                "},
            ),
        ];

        let project = collect_virtual_facts(
            "polybot",
            Language::Python,
            &files,
            &ProjectConfig::default(),
        );
        let module_paths: Vec<&str> = project
            .modules
            .iter()
            .map(|module| module.module_path.as_str())
            .collect();
        let component_names: Vec<&str> = project
            .components
            .iter()
            .map(|component| component.name.as_str())
            .collect();

        assert_eq!(module_paths, ["polybot.api", "polybot.core"]);
        assert_eq!(component_names, ["Core", "Api"]);
        assert_eq!(
            project.cross_module_refs,
            vec![
                CrossModuleRefFact {
                    source_module: "polybot.api".to_owned(),
                    source_symbol: None,
                    target_module: "polybot.core".to_owned(),
                    target_symbol: Some("compute".to_owned()),
                    line: 1,
                },
                CrossModuleRefFact {
                    source_module: "polybot.api".to_owned(),
                    source_symbol: Some("serve".to_owned()),
                    target_module: "polybot.core".to_owned(),
                    target_symbol: Some("compute".to_owned()),
                    line: 4,
                },
            ]
        );
    }

    #[test]
    fn collect_rust_project_facts_preseeds_index_without_rereading_files() {
        struct CountingFileSource {
            inner: MemoryFileSource,
            reads: std::sync::Mutex<HashMap<PathBuf, usize>>,
        }

        impl FileSource for CountingFileSource {
            fn read_to_string(&self, path: &Path) -> io::Result<String> {
                let result = self.inner.read_to_string(path);
                if result.is_ok() {
                    *self
                        .reads
                        .lock()
                        .unwrap()
                        .entry(path.to_path_buf())
                        .or_insert(0) += 1;
                }
                result
            }

            fn is_file(&self, path: &Path) -> bool {
                self.inner.is_file(path)
            }

            fn is_dir(&self, path: &Path) -> bool {
                self.inner.is_dir(path)
            }

            fn read_dir(&self, directory: &Path) -> io::Result<Vec<PathBuf>> {
                self.inner.read_dir(directory)
            }

            fn current_dir(&self) -> Option<PathBuf> {
                self.inner.current_dir()
            }
        }

        let root = PathBuf::from(MemoryFileSource::VIRTUAL_ROOT);
        let source = CountingFileSource {
            inner: MemoryFileSource::from_relative_files(
                &root,
                &[
                    ("Cargo.toml", "[package]\nname = \"demo\"\n"),
                    (
                        "src/lib.rs",
                        indoc::indoc! {r"
                            mod architecture;
                            mod core;
                            mod runner;
                        "},
                    ),
                    (
                        "src/architecture.rs",
                        indoc::indoc! {r"
                            architecture_component!(Architecture);
                            define_architecture! {
                                Architecture => [],
                                Core => [],
                                Runner => [Core],
                            }
                        "},
                    ),
                    (
                        "src/core.rs",
                        "architecture_component!(Core);\npub fn helper() -> usize { 1 }\n",
                    ),
                    (
                        "src/runner.rs",
                        indoc::indoc! {r"
                            architecture_component!(Runner);
                            use crate::core::helper;
                            pub fn run() -> usize { helper() }
                        "},
                    ),
                ],
            ),
            reads: std::sync::Mutex::new(HashMap::new()),
        };

        let discovered = discover_project_sources_in(
            std::slice::from_ref(&root),
            &source,
            &ProjectConfig::default(),
        )
        .expect("discover virtual project sources");
        let facts = discovered
            .collect_project_facts("demo", Language::Rust)
            .expect("collect rust project facts");
        let rs_reads: Vec<(PathBuf, usize)> = source
            .reads
            .lock()
            .unwrap()
            .iter()
            .filter(|(path, _)| {
                path.extension().and_then(|extension| extension.to_str()) == Some("rs")
            })
            .map(|(path, &count)| (path.clone(), count))
            .collect();

        assert_eq!(facts.components.len(), 3);
        assert!(
            rs_reads.iter().all(|(_, count)| *count == 1),
            "expected every `.rs` file to be read once via RustIndex pre-seeding, got: {rs_reads:?}"
        );
    }

    fn collect_virtual_facts(
        title: &str,
        lang: Language,
        files: &[(&str, &str)],
        config: &ProjectConfig,
    ) -> ProjectFacts {
        let root = PathBuf::from(MemoryFileSource::VIRTUAL_ROOT);
        let memory = MemoryFileSource::from_relative_files(&root, files);
        let discovered = discover_project_sources_in(std::slice::from_ref(&root), &memory, config)
            .expect("discover virtual project sources");
        discovered
            .collect_project_facts(title, lang)
            .expect("collect virtual project facts")
    }

    type CrossModuleEdge<'a> = (&'a str, Option<&'a str>, &'a str, Option<&'a str>, usize);

    fn cross_module_edges(project: &ProjectFacts) -> Vec<CrossModuleEdge<'_>> {
        project
            .cross_module_refs
            .iter()
            .map(|reference| {
                (
                    reference.source_module.as_str(),
                    reference.source_symbol.as_deref(),
                    reference.target_module.as_str(),
                    reference.target_symbol.as_deref(),
                    reference.line,
                )
            })
            .collect()
    }

    #[test]
    fn rejected_outer_shared_root_still_merges_inferred_python_source_roots_for_inner_root() {
        let root = PathBuf::from(MemoryFileSource::VIRTUAL_ROOT);
        let source = MemoryFileSource::from_relative_files(
            &root,
            &[
                (
                    ".omnicoach.toml",
                    indoc::indoc! {r#"
                        [[architecture.components]]
                        name = "Root"
                        roots = ["root_pkg"]
                    "#},
                ),
                ("root_pkg/__init__.py", "value = 1\n"),
                (
                    "nested/.omnicoach.toml",
                    indoc::indoc! {r#"
                        [[architecture.components]]
                        name = "Other"
                        roots = ["other_pkg"]

                        [[architecture.components]]
                        name = "Alpha"
                        roots = ["alpha_pkg"]

                        [[architecture.components]]
                        name = "Beta"
                        roots = ["beta_pkg"]
                    "#},
                ),
                (
                    "nested/other/pyproject.toml",
                    "[project]\nname = \"other\"\n",
                ),
                ("nested/other/src/other_pkg/__init__.py", "value = 1\n"),
                ("nested/sub/pyproject.toml", "[project]\nname = \"sub\"\n"),
                ("nested/sub/alpha/src/alpha_pkg/__init__.py", "value = 1\n"),
                (
                    "nested/sub/beta/src/beta_pkg/__init__.py",
                    "from alpha_pkg import value\n",
                ),
            ],
        );

        let targets = discover_architecture_targets_in(
            &[
                root.join("root_pkg/__init__.py"),
                root.join("nested/other/src/other_pkg/__init__.py"),
            ],
            &source,
            &ProjectConfig::default(),
        )
        .expect("discover nested architecture targets");
        let sub_root = root.join("nested/sub");
        let sub_index = targets
            .indices
            .iter()
            .find(|index| index.layout().project_root == sub_root)
            .expect("nested/sub should be indexed under inner shared root");
        let source_roots = &sub_index.layout().python.source_roots;

        assert!(source_roots.contains(&root.join("nested/sub/alpha/src")));
        assert!(source_roots.contains(&root.join("nested/sub/beta/src")));
        assert_eq!(targets.project_count, 2);
    }

    #[cfg(unix)]
    #[test]
    fn discover_project_sources_deduplicates_and_applies_globs_across_symlink_aliases() {
        use crate::code_lint::project::foundation::ProjectConfigScope;
        use std::os::unix::fs::symlink;

        let temp = tempfile::tempdir().expect("tempdir");
        let real_ws = temp.path().join("real_ws");
        let link_ws = temp.path().join("link_ws");
        let pkg = real_ws.join("pkg");
        std::fs::create_dir_all(pkg.join("src")).expect("mkdir src");
        std::fs::create_dir_all(pkg.join("fixtures")).expect("mkdir fixtures");
        std::fs::write(pkg.join("pyproject.toml"), "[project]\nname = \"demo\"\n")
            .expect("write pyproject");
        std::fs::write(pkg.join("src/app.py"), "value = 1\n").expect("write app.py");
        std::fs::write(pkg.join("fixtures/sample.py"), "value = 2\n").expect("write fixture");
        symlink(&real_ws, &link_ws).expect("symlink workspace");

        // `root_dir` sits on a strict ancestor (`link_ws != real_ws/pkg`), so `Explicit` keeps
        // `root_dir` at `link_ws` rather than re-anchoring to `pkg` — a relative `test-patterns`
        // only skips `pkg/fixtures` when `config.root_dir` is canonicalized alongside targets.
        let mut config =
            ProjectConfig::from_toml_str("[context]\ntest-patterns = [\"pkg/fixtures/**\"]\n")
                .expect("parse config");
        config.root_dir = Some(link_ws.clone());
        config.scope = ProjectConfigScope::Explicit;

        let filtered =
            discover_project_sources(&[pkg.clone(), link_ws.join("pkg/src/app.py")], &config)
                .expect("discover filtered across aliases");
        let unfiltered = discover_project_sources(
            &[pkg, link_ws.join("pkg/src/app.py")],
            &ProjectConfig::default(),
        )
        .expect("discover unfiltered across aliases");

        let filtered_paths: Vec<&str> = filtered
            .files
            .iter()
            .map(|file| file.relative_path.as_str())
            .collect();
        let unfiltered_paths: Vec<&str> = unfiltered
            .files
            .iter()
            .map(|file| file.relative_path.as_str())
            .collect();
        assert_eq!(filtered_paths, vec!["src/app.py"]);
        assert_eq!(unfiltered_paths, vec!["fixtures/sample.py", "src/app.py"]);
    }
}

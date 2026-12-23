//! Memoized cross-file module summary index.

use super::layout::ProjectLayout;
use crate::code_lint::ast::ParsedFile;
use crate::code_lint::project::foundation::{
    ArchitectureConfig, ArchitectureError, ArchitectureSpec, CONFIG_FILE_NAME,
    FileArchitectureFindings, FileSource, ProjectConfig, ProjectConfigScope, ProjectSourceFile,
    ProjectTomlError, build_architecture_spec, is_vcs_boundary,
};
use crate::code_lint::project::python::PythonIndex;
use crate::code_lint::project::rust::RustIndex;
use crate::diagnostic::Language;
use crate::paths::path_is_within;
use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash as _, Hasher as _};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

/// Identity of the architecture declaration governing a [`ProjectIndex`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum SpecOrigin<'a> {
    /// Supplied via an explicit [`ProjectConfigScope::Explicit`] TOML configuration.
    Explicit,
    /// Discovered from in-source Rust `define_architecture!` macros at this crate root.
    Macro(&'a Path),
    /// Discovered from a repository `.omnicoach.toml` in this directory.
    DiscoveredToml(&'a Path),
}

/// Borrowed identity and component count of a resolved project architecture specification.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct ArchitectureSpecSummary<'a> {
    /// Origin used to deduplicate shared TOML specifications across sub-packages.
    pub origin: SpecOrigin<'a>,
    /// Number of declared top-level components in the specification.
    pub component_count: usize,
}

type CachedArchitectureFindings = (SourceFingerprint, Arc<FileArchitectureFindings>);

/// Memoized cross-file summary index for a single CLI, hook, or test invocation.
pub struct ProjectIndex<'s> {
    layout: ProjectLayout,
    project_config: ProjectConfig,
    /// Per-language Python module summary index.
    pub(super) python: PythonIndex<'s>,
    /// Per-language Rust module header index.
    pub(super) rust: RustIndex<'s>,
    configured_architecture: OnceLock<Option<ArchitectureSpec>>,
    resolved_architecture: OnceLock<Result<Option<ArchitectureSpec>, ArchitectureError>>,
    architecture_findings_cache: Mutex<HashMap<PathBuf, CachedArchitectureFindings>>,
}

impl<'s> ProjectIndex<'s> {
    /// Constructs an on-demand memoized [`ProjectIndex`] for `layout` and `source`.
    #[must_use]
    pub fn new(layout: ProjectLayout, source: &'s dyn FileSource) -> Self {
        let project_config = ProjectConfig {
            root_dir: Some(layout.project_root.clone()),
            ..ProjectConfig::default()
        };
        let python = PythonIndex::new(layout.python.clone(), source);
        let rust = RustIndex::new(layout.rust.clone(), source);
        Self {
            layout,
            project_config,
            python,
            rust,
            configured_architecture: OnceLock::new(),
            resolved_architecture: OnceLock::new(),
            architecture_findings_cache: Mutex::new(HashMap::new()),
        }
    }

    /// Attaches a [`ProjectConfig`] resolved for this project.
    #[must_use]
    pub(super) fn with_project_config(mut self, mut project_config: ProjectConfig) -> Self {
        if project_config.root_dir.is_none() {
            project_config.root_dir = Some(self.layout.project_root.clone());
        }
        self.project_config = project_config;
        self.python.invalidate_cached_summaries();
        let _ = self.configured_architecture.take();
        let _ = self.resolved_architecture.take();
        self
    }

    /// Discovers [`ProjectLayout`] from `anchor` on `source` and constructs a [`ProjectIndex`]
    /// configured from `config` when `config` governs the discovered project root, or from
    /// the nearest ancestor `.omnicoach.toml` when present on `source`.
    ///
    /// Containment checks stay purely lexical within `source`'s path namespace; callers querying
    /// the real filesystem must canonicalize `anchor` and `config.root_dir` at the OS ingress
    /// boundary.
    ///
    /// # Errors
    ///
    /// Returns [`ProjectTomlError`] if an external `.omnicoach.toml` cannot be read, fails TOML
    /// deserialization, or fails `[architecture]` validation.
    pub(crate) fn discover_with_config(
        anchor: &Path,
        source: &'s dyn FileSource,
        config: &ProjectConfig,
    ) -> Result<Self, ProjectTomlError> {
        // Discover without passing the caller's `source-roots` so nested or unrelated projects
        // that omit `source-roots` keep inferred roots instead of inheriting the caller's.
        let base_layout = ProjectLayout::discover(anchor, source, &[]);
        Self::from_layout_and_config(base_layout, source, config)
    }

    /// Constructs a [`ProjectIndex`] from an already-discovered `base_layout`, applying `config`
    /// when it governs `base_layout.project_root` or loading the nearest ancestor `.omnicoach.toml`
    /// from `source`.
    ///
    /// # Errors
    ///
    /// Returns [`ProjectTomlError`] if an external `.omnicoach.toml` cannot be read, fails TOML
    /// deserialization, or fails `[architecture]` validation.
    pub(super) fn from_layout_and_config(
        base_layout: ProjectLayout,
        source: &'s dyn FileSource,
        config: &ProjectConfig,
    ) -> Result<Self, ProjectTomlError> {
        let is_explicit = config.scope == ProjectConfigScope::Explicit;
        let external_config_lookup = if is_explicit {
            ExternalConfigLookup::NotFound
        } else {
            find_external_config_file(&base_layout.project_root, source)
        };
        let applies_to_project = is_explicit
            || config.root_dir.as_deref().map_or_else(
                || {
                    config.architecture.is_some()
                        || !config.context.source_roots.is_empty()
                        || !matches!(external_config_lookup, ExternalConfigLookup::Found(_))
                },
                |config_root| {
                    let resolved_config_root = base_layout.resolve_query_path(config_root);
                    base_layout.project_root == resolved_config_root
                        || (path_is_within(&base_layout.project_root, &resolved_config_root)
                            && match &external_config_lookup {
                                ExternalConfigLookup::Found(external_path) => {
                                    external_path.parent() == Some(resolved_config_root.as_path())
                                }
                                ExternalConfigLookup::VcsBoundary(boundary) => {
                                    path_is_within(&resolved_config_root, boundary)
                                }
                                ExternalConfigLookup::NotFound => true,
                            })
                },
            );
        if applies_to_project {
            let mut effective_config = config.clone();
            let resolved_root = effective_config.root_dir.as_deref().map_or_else(
                || base_layout.project_root.clone(),
                |root| base_layout.resolve_query_path(root),
            );
            let anchored_root =
                if is_explicit && !path_is_within(&base_layout.project_root, &resolved_root) {
                    base_layout.project_root.clone()
                } else {
                    resolved_root
                };
            effective_config.root_dir = Some(anchored_root);
            let configured_roots = effective_config.configured_source_roots();
            let layout = base_layout.with_configured_roots(&configured_roots);
            return Ok(Self::new(layout, source).with_project_config(effective_config));
        }
        let ExternalConfigLookup::Found(external_config_path) = external_config_lookup else {
            return Ok(Self::new(base_layout, source));
        };
        let content = match source.read_to_string(&external_config_path) {
            Ok(content) => content,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Self::new(base_layout, source));
            }
            Err(error) => {
                return Err(ProjectTomlError::Io {
                    path: external_config_path,
                    message: error.to_string(),
                });
            }
        };
        let mut external = ProjectConfig::from_toml_str(&content)?;
        external.root_dir = external_config_path
            .parent()
            .map(Path::to_path_buf)
            .or_else(|| Some(base_layout.project_root.clone()));
        let external_roots = external.configured_source_roots();
        let final_layout = base_layout.with_configured_roots(&external_roots);
        Ok(Self::new(final_layout, source).with_project_config(external))
    }

    /// Project layout used by this index.
    #[must_use]
    pub(super) const fn layout(&self) -> &ProjectLayout {
        &self.layout
    }

    /// Rule-registry-independent project configuration resolved for this index.
    #[must_use]
    pub(super) const fn project_config(&self) -> &ProjectConfig {
        &self.project_config
    }

    /// Merges additional inferred source roots from `other` discovered inside the same
    /// `project_root` when source roots were not explicitly configured.
    pub(super) fn merge_discovered_layout(&mut self, other: &ProjectLayout) {
        if !self.project_config.has_configured_source_roots() {
            self.python.merge_source_roots(&other.python.source_roots);
            self.layout.python.clone_from(self.python.layout());
        }
    }

    /// Scans `files` for nested subpackages under `project_root` and merges their inferred source
    /// roots when source roots were not explicitly configured.
    pub(super) fn merge_inferred_source_roots(&mut self, files: &[ProjectSourceFile]) {
        if !self.project_config.has_configured_source_roots() {
            self.python.merge_inferred_subpackage_roots(files);
            self.layout.python.clone_from(self.python.layout());
        }
    }

    /// Seeds the memoized summary for `path` from an already-parsed [`ParsedFile`], avoiding a
    /// second parse of linted target files when they are also imported by another module.
    pub fn seed_from_parsed(&self, path: &Path, parsed: &ParsedFile) {
        match parsed.lang() {
            Language::Python => self.python.seed_from_parsed(path, parsed),
            Language::Rust => self.rust.seed_from_parsed(path, parsed),
        }
    }

    /// Lazily resolves and caches the `.omnicoach.toml` `[architecture]` specification without
    /// probing macro declarations or recording an architecture error.
    #[must_use]
    pub(super) fn configured_architecture_spec(&self) -> Option<&ArchitectureSpec> {
        self.configured_architecture
            .get_or_init(|| {
                let config = self.project_config.architecture.as_ref()?;
                build_architecture_spec(config, false).ok()
            })
            .as_ref()
    }

    /// Lazily resolves and caches the project's [`ArchitectureSpec`] (from `.omnicoach.toml`
    /// `[architecture]` or Rust `define_architecture!` / `architecture_component!` headers).
    #[must_use]
    pub fn architecture_spec(&self) -> Option<&ArchitectureSpec> {
        self.try_architecture_spec().ok().flatten()
    }

    /// Lazily resolves and caches the project's [`ArchitectureSpec`], returning any validation or
    /// declaration-conflict [`ArchitectureError`].
    ///
    /// # Errors
    ///
    /// Returns [`ArchitectureError`] if both `.omnicoach.toml` `[[architecture.components]]` and
    /// Rust `define_architecture!` exist, if `define_architecture!` fails to parse, if a
    /// declaration or Rust source file cannot be read, or if DAG validation fails.
    pub(super) fn try_architecture_spec(
        &self,
    ) -> Result<Option<&ArchitectureSpec>, ArchitectureError> {
        if let Some(resolved) = self.resolved_architecture.get() {
            return resolved.as_ref().map(Option::as_ref).map_err(Clone::clone);
        }
        let resolved = self
            .rust
            .macro_architecture_config()
            .and_then(|macro_config| {
                resolve_workspace_architecture_spec(
                    self.project_config.architecture.as_ref(),
                    macro_config.as_ref(),
                )
            });
        self.resolved_architecture
            .get_or_init(|| resolved)
            .as_ref()
            .map(Option::as_ref)
            .map_err(Clone::clone)
    }

    /// Cheap pre-parse check for whether `path` with `lang` could be governed by an architecture
    /// specification in this project, skipping test files, Rust files outside the primary source
    /// root, and non-Rust files when no TOML `[architecture]` block is configured.
    #[must_use]
    pub(in crate::code_lint) fn may_apply_architecture_to_file(
        &self,
        path: &Path,
        lang: Language,
    ) -> bool {
        let full_path = self.layout.resolve_query_path(path);
        let has_toml_architecture = self.project_config.architecture.is_some();
        self.is_architecture_source_file(&full_path, lang, !has_toml_architecture)
    }

    /// Returns whether this project declares an active architecture specification.
    ///
    /// Callers evaluating a single file should check [`Self::may_apply_architecture_to_file`]
    /// first to avoid scanning `src/` for files outside the architecture scope.
    ///
    /// # Errors
    ///
    /// Returns [`ArchitectureError`] if architecture declarations conflict or fail validation/I/O.
    pub(in crate::code_lint) fn has_architecture_spec(&self) -> Result<bool, ArchitectureError> {
        self.try_architecture_spec().map(|spec| spec.is_some())
    }

    /// Returns whether `full_path` (already resolved against [`Self::layout`]) is a production
    /// file in the language- and source-root scope governed by an architecture specification.
    #[must_use]
    pub(super) fn is_architecture_source_file(
        &self,
        full_path: &Path,
        lang: Language,
        is_macro: bool,
    ) -> bool {
        if is_macro && lang != Language::Rust {
            return false;
        }
        !(self.project_config.is_test_path(full_path)
            || self.layout.is_outside_primary_source_root(
                &self.layout.project_root,
                full_path,
                lang,
            ))
    }

    /// Returns the borrowed origin and component count of this project's resolved
    /// [`ArchitectureSpec`], or `None` when the project declares no architecture.
    ///
    /// Macro-declared specifications always report [`SpecOrigin::Macro`] at `layout.project_root`
    /// even when an explicit `--config` without `[architecture]` is passed.
    ///
    /// # Errors
    ///
    /// Returns [`ArchitectureError`] if architecture declarations conflict or fail validation/I/O.
    pub(super) fn architecture_spec_summary(
        &self,
    ) -> Result<Option<ArchitectureSpecSummary<'_>>, ArchitectureError> {
        let Some(spec) = self.try_architecture_spec()? else {
            return Ok(None);
        };
        let origin = if spec.from_macro_declarations {
            SpecOrigin::Macro(&self.layout.project_root)
        } else if self.project_config.scope == ProjectConfigScope::Explicit {
            SpecOrigin::Explicit
        } else {
            SpecOrigin::DiscoveredToml(
                self.project_config
                    .root_dir
                    .as_deref()
                    .unwrap_or(&self.layout.project_root),
            )
        };
        Ok(Some(ArchitectureSpecSummary {
            origin,
            component_count: spec.components.len(),
        }))
    }

    /// Returns the [`ArchitectureError`] encountered while resolving this project's
    /// [`ArchitectureSpec`], if an architecture evaluation was attempted and failed.
    #[cfg(test)]
    #[must_use]
    pub(crate) fn architecture_error(&self) -> Option<&ArchitectureError> {
        match self.resolved_architecture.get() {
            Some(Err(error)) => Some(error),
            _ => None,
        }
    }

    /// Evaluates (or returns cached) architectural conformance findings for `file` at `path`.
    #[must_use]
    pub(super) fn file_architecture_findings(
        &self,
        file: &ParsedFile,
        path: &Path,
    ) -> Option<Arc<FileArchitectureFindings>> {
        let spec = self.try_architecture_spec().ok()??;
        let source_text = file.source_text();
        let fingerprint = source_fingerprint(&source_text);
        let normalized_path = self.layout.resolve_query_path(path);
        {
            let guard = self
                .architecture_findings_cache
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some((cached_fingerprint, cached)) = guard.get(&normalized_path)
                && *cached_fingerprint == fingerprint
            {
                return Some(Arc::clone(cached));
            }
        }
        let evaluated = Arc::new(match file.lang() {
            Language::Python => {
                self.python
                    .evaluate_file_architecture(file, &normalized_path, spec)
            }
            Language::Rust => self
                .rust
                .evaluate_file_architecture(file, &normalized_path, spec),
        });
        {
            let mut guard = self
                .architecture_findings_cache
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.insert(normalized_path, (fingerprint, Arc::clone(&evaluated)));
        }
        Some(evaluated)
    }
}

/// Returns true when the nearest `.omnicoach.toml` governing `project_root` (stopping at VCS
/// boundaries) is `config_root/.omnicoach.toml`.
///
/// Synthetic in-memory configurations without a backing `.omnicoach.toml` file in `source`
/// intentionally return `false`.
#[must_use]
pub(super) fn inherits_config_root(
    project_root: &Path,
    config_root: &Path,
    source: &dyn FileSource,
) -> bool {
    let expected = config_root.join(CONFIG_FILE_NAME);
    matches!(
        find_external_config_file(project_root, source),
        ExternalConfigLookup::Found(path) if path == expected
    )
}

fn resolve_workspace_architecture_spec(
    toml_config: Option<&ArchitectureConfig>,
    macro_config: Option<&ArchitectureConfig>,
) -> Result<Option<ArchitectureSpec>, ArchitectureError> {
    match (toml_config, macro_config) {
        (Some(_), Some(_)) => Err(ArchitectureError::ConflictingDeclarations),
        (None, Some(synthesized)) => build_architecture_spec(synthesized, true).map(Some),
        (Some(config), None) => build_architecture_spec(config, false).map(Some),
        (None, None) => Ok(None),
    }
}

#[derive(Debug, PartialEq, Eq)]
enum ExternalConfigLookup {
    Found(PathBuf),
    VcsBoundary(PathBuf),
    NotFound,
}

fn find_external_config_file(start_dir: &Path, source: &dyn FileSource) -> ExternalConfigLookup {
    let mut current = Some(start_dir);
    while let Some(directory) = current {
        let candidate = directory.join(CONFIG_FILE_NAME);
        if source.is_file(&candidate) {
            return ExternalConfigLookup::Found(candidate);
        }
        if is_vcs_boundary(directory, source) {
            return ExternalConfigLookup::VcsBoundary(directory.to_path_buf());
        }
        current = directory.parent();
    }
    ExternalConfigLookup::NotFound
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SourceFingerprint {
    hash: u64,
    byte_len: usize,
}

fn source_fingerprint(source: &str) -> SourceFingerprint {
    let mut hasher = DefaultHasher::new();
    source.hash(&mut hasher);
    SourceFingerprint {
        hash: hasher.finish(),
        byte_len: source.len(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::code_lint::project::foundation::{
        InvalidArchitectureComponentKind, MemoryFileSource,
    };
    use rayon::prelude::*;

    #[test]
    fn architecture_spec_finds_component_declared_after_a_test_gated_item() {
        let root = Path::new("/repo");
        let source = MemoryFileSource::from_relative_files(
            root,
            &[
                ("Cargo.toml", "[package]\nname = \"demo\"\n"),
                ("src/lib.rs", "mod architecture;\nmod core;\n"),
                (
                    "src/architecture.rs",
                    indoc::indoc! {r"
                        define_architecture! {
                            Core => [],
                        }
                    "},
                ),
                (
                    "src/core.rs",
                    indoc::indoc! {r"
                        #[cfg(test)]
                        mod tests;

                        architecture_component!(Core);
                    "},
                ),
            ],
        );
        let index = ProjectIndex::new(ProjectLayout::discover(root, &source, &[]), &source);

        let spec = index
            .architecture_spec()
            .expect("define_architecture! should yield a spec");

        assert_eq!(
            spec.components
                .iter()
                .map(|component| (component.name.as_str(), component.roots.clone()))
                .collect::<Vec<_>>(),
            [("Core", vec!["core".to_owned()])]
        );
    }

    #[rstest::rstest]
    #[case::component_macros_without_define_architecture(
        "mod core;\n",
        &[("src/core.rs", "architecture_component!(Core);\n")]
    )]
    #[case::define_architecture_in_crate_root_lib_rs(
        indoc::indoc! {r"
            define_architecture! {
                Core => [],
            }
            mod core;
        "},
        &[("src/core.rs", "architecture_component!(Core);\n")]
    )]
    #[case::define_architecture_in_non_architecture_child_module(
        "mod layers;\n",
        &[(
            "src/layers.rs",
            indoc::indoc! {r"
                define_architecture! {
                    Core => [],
                }
            "},
        )]
    )]
    #[case::define_architecture_below_nested_submodule(
        "mod app;\n",
        &[
            ("src/app.rs", "mod architecture;\n"),
            (
                "src/app/architecture.rs",
                indoc::indoc! {r"
                    define_architecture! {
                        Core => [],
                    }
                "},
            ),
        ]
    )]
    fn architecture_spec_reads_define_architecture_only_from_architecture_module(
        #[case] lib_rs: &str,
        #[case] modules: &[(&str, &str)],
    ) {
        let root = Path::new("/repo");
        let mut files = vec![
            ("Cargo.toml", "[package]\nname = \"demo\"\n"),
            ("src/lib.rs", lib_rs),
        ];
        files.extend_from_slice(modules);
        let source = MemoryFileSource::from_relative_files(root, &files);
        let index = ProjectIndex::new(ProjectLayout::discover(root, &source, &[]), &source);

        assert!(index.architecture_spec().is_none());
    }

    #[test]
    fn architecture_spec_accepts_directory_style_architecture_mod_rs() {
        let root = Path::new("/repo");
        let source = MemoryFileSource::from_relative_files(
            root,
            &[
                ("Cargo.toml", "[package]\nname = \"demo\"\n"),
                ("src/lib.rs", "mod architecture;\nmod core;\n"),
                (
                    "src/architecture/mod.rs",
                    indoc::indoc! {r"
                        define_architecture! {
                            Core => [],
                        }
                    "},
                ),
                ("src/core.rs", "architecture_component!(Core);\n"),
            ],
        );
        let index = ProjectIndex::new(ProjectLayout::discover(root, &source, &[]), &source);

        let spec = index
            .architecture_spec()
            .expect("src/architecture/mod.rs should yield a spec");
        assert_eq!(spec.components.len(), 1);
        assert_eq!(spec.components[0].roots, vec!["core".to_owned()]);
    }

    #[test]
    fn duplicate_component_macro_keeps_first_root_and_flags_duplicate_without_unmapped_cascade() {
        let root = Path::new("/repo");
        let core_src = indoc::indoc! {r"
            architecture_component!(Core);
            architecture_component!(App);

            pub fn run() {}
        "};
        let source = MemoryFileSource::from_relative_files(
            root,
            &[
                ("Cargo.toml", "[package]\nname = \"demo\"\n"),
                ("src/lib.rs", "mod architecture;\npub mod core;\n"),
                (
                    "src/architecture.rs",
                    indoc::indoc! {r"
                        define_architecture! {
                            Core => [],
                            App => [Core],
                        }
                    "},
                ),
                ("src/core.rs", core_src),
            ],
        );
        let index = ProjectIndex::new(ProjectLayout::discover(root, &source, &[]), &source);
        let spec = index
            .architecture_spec()
            .expect("src/architecture.rs should yield a spec");
        let parsed = ParsedFile::rust(core_src);
        let findings = index
            .file_architecture_findings(&parsed, &root.join("src/core.rs"))
            .expect("Rust file with architecture spec should produce findings");

        assert_eq!(
            spec.component_roots().get("core").map(String::as_str),
            Some("Core")
        );
        assert_eq!(findings.unmapped_architecture_modules, Vec::new());
        assert_eq!(findings.invalid_architecture_components.len(), 1);
        assert_eq!(
            findings.invalid_architecture_components[0].kind,
            InvalidArchitectureComponentKind::DuplicateInModule {
                first_component: "Core".to_owned(),
            }
        );
    }

    #[test]
    fn unconfigured_crate_returns_no_architecture_findings() {
        let root = Path::new("/repo");
        let core_src = "architecture_component!(Core);\npub fn run() {}\n";
        let source = MemoryFileSource::from_relative_files(
            root,
            &[
                ("Cargo.toml", "[package]\nname = \"demo\"\n"),
                ("src/lib.rs", "pub mod core;\n"),
                ("src/core.rs", core_src),
            ],
        );
        let index = ProjectIndex::new(ProjectLayout::discover(root, &source, &[]), &source);
        let parsed_core = ParsedFile::rust(core_src);

        assert!(index.architecture_spec().is_none());
        assert!(
            index
                .file_architecture_findings(&parsed_core, &root.join("src/core.rs"))
                .is_none()
        );
    }

    #[test]
    fn explicit_config_preserves_enclosing_root_and_reanchors_outside_root() {
        let root = Path::new("/repo");
        let source = MemoryFileSource::from_relative_files(
            root,
            &[
                ("packages/app/pyproject.toml", "[project]\nname = \"app\"\n"),
                ("packages/app/src/app/__init__.py", ""),
            ],
        );
        let enclosing = ProjectConfig {
            root_dir: Some(root.to_path_buf()),
            scope: ProjectConfigScope::Explicit,
            ..ProjectConfig::default()
        };
        let outside = ProjectConfig {
            root_dir: Some(PathBuf::from("/tmp/cfg")),
            scope: ProjectConfigScope::Explicit,
            ..ProjectConfig::default()
        };
        let enclosing_index =
            ProjectIndex::discover_with_config(&root.join("packages/app"), &source, &enclosing)
                .expect("enclosing explicit config");
        let outside_index =
            ProjectIndex::discover_with_config(&root.join("packages/app"), &source, &outside)
                .expect("outside explicit config");

        assert_eq!(
            enclosing_index.project_config().root_dir.as_deref(),
            Some(root)
        );
        assert_eq!(
            outside_index.project_config().root_dir.as_deref(),
            Some(root.join("packages/app").as_path())
        );
    }

    fn architecture_stress_source(root: &Path) -> MemoryFileSource {
        use std::fmt::Write as _;

        let mut owned_files = vec![
            (
                "Cargo.toml".to_owned(),
                "[package]\nname = \"demo\"\n".to_owned(),
            ),
            (
                "src/architecture.rs".to_owned(),
                indoc::indoc! {r"
                    architecture_component!(Architecture);
                    define_architecture! {
                        Architecture => [],
                        Core => [],
                    }
                "}
                .to_owned(),
            ),
            (
                "src/core.rs".to_owned(),
                "architecture_component!(Core);\n".to_owned(),
            ),
        ];
        let mut mod_decls = String::from("mod architecture;\npub mod core;\n");
        for item_index in 0..48 {
            let mod_name = format!("unit_{item_index}");
            let _ = writeln!(mod_decls, "pub mod {mod_name};");
            owned_files.push((
                format!("src/{mod_name}.rs"),
                format!(
                    "// Mentions architecture_component! in comment {item_index}\npub fn run() {{}}\n"
                ),
            ));
        }
        owned_files.push(("src/lib.rs".to_owned(), mod_decls));
        let refs: Vec<(&str, &str)> = owned_files
            .iter()
            .map(|(path, content)| (path.as_str(), content.as_str()))
            .collect();
        MemoryFileSource::from_relative_files(root, &refs)
    }

    #[test]
    fn concurrent_rayon_and_external_thread_architecture_spec_queries_do_not_deadlock() {
        let root = Path::new("/repo");
        let source = architecture_stress_source(root);
        let layout = ProjectLayout::discover(root, &source, &[]);
        let indices: Vec<ProjectIndex<'_>> = (0..16)
            .map(|_| ProjectIndex::new(layout.clone(), &source))
            .collect();

        let (external_counts, rayon_counts) = std::thread::scope(|scope| {
            let external = scope.spawn(|| {
                indices
                    .iter()
                    .map(|index| {
                        index
                            .architecture_spec()
                            .map_or(0, |spec| spec.components.len())
                    })
                    .collect::<Vec<_>>()
            });
            let pool_counts: Vec<usize> = (0..256)
                .into_par_iter()
                .map(|slot| {
                    indices[slot % indices.len()]
                        .architecture_spec()
                        .map_or(0, |spec| spec.components.len())
                })
                .collect();
            (
                external.join().expect("external thread must not panic"),
                pool_counts,
            )
        });

        assert_eq!(external_counts, vec![2; 16]);
        assert_eq!(rayon_counts, vec![2; 256]);
    }

    #[test]
    fn discover_with_config_rejects_invalid_external_project_toml() {
        let root = Path::new("/external");
        let source = MemoryFileSource::from_relative_files(
            root,
            &[(".omnicoach.toml", "[[architecture.components\n")],
        );
        let caller_config = ProjectConfig {
            root_dir: Some(PathBuf::from("/caller")),
            ..ProjectConfig::default()
        };

        let result = ProjectIndex::discover_with_config(root, &source, &caller_config);

        assert!(matches!(result, Err(ProjectTomlError::Toml(_))));
    }

    #[test]
    fn merge_discovered_layout_preserves_explicit_configured_roots() {
        let root = Path::new("/repo");
        let source = MemoryFileSource::from_relative_files(
            root,
            &[
                (
                    ".omnicoach.toml",
                    "[context]\nsource-roots = [\"python\"]\n",
                ),
                ("python/pkg/__init__.py", ""),
            ],
        );
        let caller_config = ProjectConfig {
            root_dir: Some(PathBuf::from("/other")),
            ..ProjectConfig::default()
        };
        let mut index = ProjectIndex::discover_with_config(root, &source, &caller_config)
            .expect("valid external TOML");
        let extra_layout = ProjectLayout::discover(root, &source, &[PathBuf::from("/repo/extra")]);

        index.merge_discovered_layout(&extra_layout);

        assert_eq!(
            index.layout().python.source_roots,
            vec![PathBuf::from("/repo/python")]
        );
    }

    #[test]
    fn file_architecture_findings_do_not_reuse_stub_spans_for_implementation_file() {
        let root = Path::new("/repo");
        let impl_source = "def stray() -> int:\n    return 1\n";
        let stub_source = "# long header padding so stub spans exceed impl file length\n".repeat(4)
            + "def stub_only() -> int: ...\n";
        let source = MemoryFileSource::from_relative_files(
            root,
            &[
                (
                    ".omnicoach.toml",
                    indoc::indoc! {r#"
                        [architecture]
                        require-component-coverage = true

                        [[architecture.components]]
                        name = "Core"
                        roots = ["pkg.core"]
                    "#},
                ),
                ("pkg/__init__.py", ""),
                ("pkg/core.py", "def ok() -> int:\n    return 1\n"),
                ("pkg/orphan.py", impl_source),
                ("pkg/orphan.pyi", &stub_source),
            ],
        );
        let caller_config = ProjectConfig {
            root_dir: Some(PathBuf::from("/other")),
            ..ProjectConfig::default()
        };
        let index = ProjectIndex::discover_with_config(root, &source, &caller_config)
            .expect("valid external TOML");
        let _ = index.python.summary("pkg.orphan");
        let parsed_impl = ParsedFile::new(impl_source, Language::Python);

        let findings = index
            .file_architecture_findings(&parsed_impl, Path::new("/repo/pkg/orphan.py"))
            .expect("findings should resolve");

        assert_eq!(findings.unmapped_architecture_modules.len(), 1);
        assert_eq!(findings.unmapped_architecture_modules[0].name, "stray");
        assert!(findings.unmapped_architecture_modules[0].span.end <= impl_source.len());
    }

    #[test]
    fn discover_with_config_finds_ancestor_omnicoach_toml_from_subpackage_and_preserves_context() {
        let root = Path::new("/monorepo");
        let source = MemoryFileSource::from_relative_files(
            root,
            &[
                (".jj/repo", ""),
                (
                    ".omnicoach.toml",
                    indoc::indoc! {r#"
                        [context]
                        source-roots = ["packages/app/src"]
                    "#},
                ),
                (
                    "packages/app/pyproject.toml",
                    indoc::indoc! {r#"
                        [project]
                        name = "app"
                    "#},
                ),
                ("packages/app/src/app/__init__.py", ""),
            ],
        );
        let caller_config = ProjectConfig {
            root_dir: Some(PathBuf::from("/unrelated")),
            ..ProjectConfig::default()
        };
        let index = ProjectIndex::discover_with_config(
            &root.join("packages/app/src/app/__init__.py"),
            &source,
            &caller_config,
        )
        .expect("should load ancestor .omnicoach.toml");

        assert_eq!(
            index.layout().python.source_roots,
            vec![root.join("packages/app/src")]
        );
    }

    #[test]
    fn find_external_config_file_stops_at_git_worktree_file_boundary() {
        let outer = Path::new("/outer");
        let source = MemoryFileSource::from_relative_files(
            outer,
            &[
                (".omnicoach.toml", "[context]\nsource-roots = [\"wrong\"]\n"),
                ("worktree/.git", "gitdir: /outer/.git/worktrees/wt\n"),
                ("worktree/pkg/__init__.py", ""),
            ],
        );

        assert_eq!(
            find_external_config_file(&outer.join("worktree/pkg"), &source),
            ExternalConfigLookup::VcsBoundary(outer.join("worktree"))
        );
    }

    #[test]
    fn file_architecture_findings_recomputes_when_buffer_changes_at_same_path() {
        let root = Path::new("/repo");
        let source = MemoryFileSource::from_relative_files(
            root,
            &[
                (
                    ".omnicoach.toml",
                    indoc::indoc! {r#"
                        [[architecture.components]]
                        name = "Core"
                        roots = ["pkg.core"]

                        [[architecture.components]]
                        name = "Api"
                        roots = ["pkg.api"]
                    "#},
                ),
                ("pkg/__init__.py", ""),
                ("pkg/core.py", "def run() -> None: pass\n"),
                ("pkg/api.py", ""),
            ],
        );
        let index =
            ProjectIndex::discover_with_config(root, &source, &ProjectConfig::default()).unwrap();
        let api_path = root.join("pkg/api.py");
        let clean = ParsedFile::new("x = 1\n", Language::Python);
        let violating = ParsedFile::new("from pkg.core import run\n", Language::Python);

        let clean_findings = index.file_architecture_findings(&clean, &api_path).unwrap();
        let fresh_findings = index
            .file_architecture_findings(&violating, &api_path)
            .unwrap();

        assert_eq!(clean_findings.undeclared_component_dependencies.len(), 0);
        assert_eq!(fresh_findings.undeclared_component_dependencies.len(), 1);
    }

    #[test]
    fn try_architecture_spec_resolves_qualified_macros_and_bin_crate_qualifier() {
        let root = Path::new("/repo");
        let source = MemoryFileSource::from_relative_files(
            root,
            &[
                ("Cargo.toml", "[package]\nname = \"demo\"\n"),
                ("src/lib.rs", "pub mod architecture;\npub mod core;\n"),
                (
                    "src/architecture.rs",
                    indoc::indoc! {r"
                        omnicoach_arch::architecture_component!(Architecture);
                        omnicoach_arch::define_architecture! {
                            Architecture => [],
                            Core => [],
                            Bin => [Core],
                        }
                    "},
                ),
                (
                    "src/core.rs",
                    "omnicoach_arch::architecture_component!(Core);\n",
                ),
                (
                    "src/bin/demo.rs",
                    "omnicoach_arch::architecture_component!(demo::Bin);\nfn main() {}\n",
                ),
            ],
        );
        let index = ProjectIndex::new(ProjectLayout::discover(root, &source, &[]), &source);

        let spec = index
            .try_architecture_spec()
            .expect("qualified macros should resolve")
            .expect("spec should exist");
        let roots: Vec<(&str, Vec<&str>)> = spec
            .components
            .iter()
            .map(|component| {
                (
                    component.name.as_str(),
                    component.roots.iter().map(String::as_str).collect(),
                )
            })
            .collect();

        assert_eq!(
            roots,
            vec![
                ("Architecture", vec!["architecture"]),
                ("Core", vec!["core"]),
                ("Bin", vec!["bin::demo"]),
            ]
        );
    }

    #[test]
    fn try_architecture_spec_fails_closed_on_unknown_macro_clause() {
        let root = Path::new("/repo");
        let source = MemoryFileSource::from_relative_files(
            root,
            &[
                ("Cargo.toml", "[package]\nname = \"demo\"\n"),
                ("src/lib.rs", "pub mod architecture;\n"),
                (
                    "src/architecture.rs",
                    indoc::indoc! {r#"
                        omnicoach_arch::define_architecture! {
                            Core => [] (exports: ["Order"]),
                        }
                    "#},
                ),
            ],
        );
        let index = ProjectIndex::new(ProjectLayout::discover(root, &source, &[]), &source);
        let expected =
            ArchitectureError::InvalidMacroDeclaration(omnicoach_arch::ParseError::UnknownClause {
                target: "Core".to_owned(),
                clause: "exports".to_owned(),
            });

        let error = index
            .try_architecture_spec()
            .expect_err("unknown macro clause must fail closed");

        assert_eq!(error, expected);
        assert_eq!(index.architecture_error(), Some(&expected));
    }

    #[rstest::rstest]
    #[case::empty_macro_only(None, "omnicoach_arch::define_architecture! {}\n")]
    #[case::comment_only_macro(None, "omnicoach_arch::define_architecture! { /* empty */ }\n")]
    #[case::empty_macro_with_toml_components(
        Some(indoc::indoc! {r#"
            [[architecture.components]]
            name = "Core"
            roots = ["core"]
        "#}),
        "omnicoach_arch::define_architecture! {}\n"
    )]
    fn try_architecture_spec_fails_closed_on_empty_macro_declaration(
        #[case] toml_content: Option<&str>,
        #[case] architecture_source: &str,
    ) {
        let root = Path::new("/repo");
        let mut files = vec![
            ("Cargo.toml", "[package]\nname = \"demo\"\n"),
            ("src/lib.rs", "pub mod architecture;\n"),
            ("src/architecture.rs", architecture_source),
        ];
        files.extend(toml_content.map(|content| (".omnicoach.toml", content)));
        let source = MemoryFileSource::from_relative_files(root, &files);
        let config = toml_content.map_or_else(ProjectConfig::default, |content| {
            ProjectConfig::from_toml_str(content).expect("valid TOML config")
        });
        let index = ProjectIndex::discover_with_config(root, &source, &config)
            .expect("index discovery should succeed");
        let expected = ArchitectureError::InvalidMacroDeclaration(
            omnicoach_arch::ParseError::EmptyDeclaration,
        );

        let error = index
            .try_architecture_spec()
            .expect_err("empty define_architecture! must fail closed");

        assert_eq!(error, expected);
        assert_eq!(index.architecture_error(), Some(&expected));
    }

    #[test]
    fn try_architecture_spec_ignores_doc_comment_mentioning_define_architecture() {
        let root = Path::new("/repo");
        let source = MemoryFileSource::from_relative_files(
            root,
            &[
                ("Cargo.toml", "[package]\nname = \"demo\"\n"),
                ("src/lib.rs", "pub mod architecture;\n"),
                (
                    "src/architecture.rs",
                    "//! Notes mentioning define_architecture! without invoking it.\npub fn info() {}\n",
                ),
            ],
        );
        let index = ProjectIndex::new(ProjectLayout::discover(root, &source, &[]), &source);

        assert!(
            index
                .try_architecture_spec()
                .expect("no macro call")
                .is_none()
        );
    }

    #[test]
    fn explicit_config_overrides_closer_omnicoach_toml() {
        let root = Path::new(MemoryFileSource::VIRTUAL_ROOT);
        let source = MemoryFileSource::from_relative_files(
            root,
            &[
                ("pyproject.toml", "[project]\nname = \"root\"\n"),
                ("packages/sub/pyproject.toml", "[project]\nname = \"sub\"\n"),
                (
                    "packages/sub/.omnicoach.toml",
                    indoc::indoc! {r#"
                        [[architecture.components]]
                        name = "SubOnly"
                        roots = ["sub"]
                    "#},
                ),
            ],
        );
        let mut explicit = ProjectConfig::from_toml_str(indoc::indoc! {r#"
            [[architecture.components]]
            name = "RootOverride"
            roots = ["sub"]
        "#})
        .unwrap();
        explicit.root_dir = Some(root.to_path_buf());
        explicit.scope = ProjectConfigScope::Explicit;

        let index =
            ProjectIndex::discover_with_config(&root.join("packages/sub"), &source, &explicit)
                .expect("explicit config should ignore closer file");
        let spec = index.architecture_spec().expect("active spec");
        assert_eq!(spec.components.len(), 1);
        assert_eq!(spec.components[0].name, "RootOverride");
        assert_eq!(index.project_config().root_dir.as_deref(), Some(root),);
    }

    #[test]
    fn unreadable_external_omnicoach_toml_returns_project_toml_io_error() {
        use crate::code_lint::project::foundation::DiskFileSource;

        let temp = tempfile::tempdir().unwrap();
        let nested = temp.path().join("nested");
        std::fs::create_dir_all(&nested).unwrap();
        let config_path = nested.join(".omnicoach.toml");
        std::fs::write(&config_path, [0xff_u8, 0xfe_u8]).unwrap();
        let outer = ProjectConfig {
            root_dir: Some(temp.path().to_path_buf()),
            ..ProjectConfig::default()
        };

        let error = ProjectIndex::discover_with_config(&nested, &DiskFileSource, &outer).err();
        assert!(matches!(error, Some(ProjectTomlError::Io { path, .. }) if path == config_path));
    }

    #[test]
    fn outer_discovered_config_does_not_cross_nested_vcs_boundary() {
        let outer = Path::new("/outer");
        let source = MemoryFileSource::from_relative_files(
            outer,
            &[
                (".git/HEAD", "ref: refs/heads/main\n"),
                (
                    ".omnicoach.toml",
                    indoc::indoc! {r#"
                        [[architecture.components]]
                        name = "Outer"
                        roots = ["outer_pkg"]
                    "#},
                ),
                ("sub/.git/HEAD", "ref: refs/heads/main\n"),
                ("sub/app.py", "value = 1\n"),
                ("same_repo/app.py", "value = 1\n"),
            ],
        );
        let mut outer_config = ProjectConfig::from_toml_str(indoc::indoc! {r#"
            [[architecture.components]]
            name = "Outer"
            roots = ["outer_pkg"]
        "#})
        .unwrap();
        outer_config.root_dir = Some(outer.to_path_buf());

        let nested_repo_index =
            ProjectIndex::discover_with_config(&outer.join("sub"), &source, &outer_config).unwrap();
        let same_repo_index =
            ProjectIndex::discover_with_config(&outer.join("same_repo"), &source, &outer_config)
                .unwrap();

        assert!(nested_repo_index.architecture_spec().is_none());
        assert!(same_repo_index.architecture_spec().is_some());
    }

    #[test]
    fn has_architecture_for_file_skips_outside_primary_root_and_non_rust_on_macro_crate() {
        let root = Path::new(MemoryFileSource::VIRTUAL_ROOT);
        let source = MemoryFileSource::from_relative_files(
            root,
            &[
                ("Cargo.toml", "[package]\nname = \"demo\"\n"),
                ("src/lib.rs", "pub mod architecture;\n"),
                (
                    "src/architecture.rs",
                    indoc::indoc! {r"
                        architecture_component!(Architecture);
                        define_architecture! {
                            Architecture => [],
                        }
                    "},
                ),
                ("build.rs", "fn main() {}\n"),
                ("scripts/helper.py", "value = 1\n"),
            ],
        );
        let index =
            ProjectIndex::discover_with_config(root, &source, &ProjectConfig::default()).unwrap();

        assert!(!index.may_apply_architecture_to_file(&root.join("build.rs"), Language::Rust));
        assert!(
            !index
                .may_apply_architecture_to_file(&root.join("scripts/helper.py"), Language::Python)
        );
        assert!(index.may_apply_architecture_to_file(&root.join("src/lib.rs"), Language::Rust));
        assert!(index.has_architecture_spec().unwrap());
    }
}

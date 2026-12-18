//! Filesystem abstraction for disk, hermetic in-memory tests, and unsaved hook buffer overlays.

use crate::paths::{lexical_normalize, resolve_against_cwd};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::ffi::OsStr;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// Filesystem abstraction covering file reads, existence checks, directory listings, and recursive
/// source-tree walks.
pub trait FileSource: Send + Sync {
    /// Reads UTF-8 text of `path`.
    ///
    /// # Errors
    ///
    /// Returns an I/O error if `path` does not exist or is not valid UTF-8.
    fn read_to_string(&self, path: &Path) -> io::Result<String>;

    /// Returns true if `path` exists as a regular file.
    fn is_file(&self, path: &Path) -> bool;

    /// Returns true if `path` exists as a directory.
    fn is_dir(&self, path: &Path) -> bool;

    /// Lists direct child paths inside `directory` in deterministic sorted order.
    ///
    /// # Errors
    ///
    /// Returns an I/O error if `directory` cannot be listed.
    fn read_dir(&self, directory: &Path) -> io::Result<Vec<PathBuf>>;

    /// Recursively lists all non-ignored regular files under `directory` in deterministic sorted
    /// order, skipping hidden entries (`.git`, `.jj`, etc.) and common build/virtualenv
    /// directories (`target`, `__pycache__`, `node_modules`, `venv`).
    ///
    /// # Errors
    ///
    /// Returns an I/O error if `directory` does not exist or cannot be traversed.
    fn walk_files(&self, directory: &Path) -> io::Result<Vec<PathBuf>> {
        walk_file_source(self, directory, WalkErrorMode::Skip)
    }

    /// Recursively lists all non-ignored regular files under `directory`, propagating any
    /// directory-traversal error rather than skipping unreadable subdirectories.
    ///
    /// # Errors
    ///
    /// Returns an I/O error if `directory` does not exist or any entry cannot be traversed.
    fn walk_files_strict(&self, directory: &Path) -> io::Result<Vec<PathBuf>> {
        walk_file_source(self, directory, WalkErrorMode::Propagate)
    }

    /// Returns the working directory used to resolve relative paths against this source, if any.
    fn current_dir(&self) -> Option<PathBuf>;

    /// Returns the canonicalized filesystem path for `path` when the backing source supports
    /// symlink resolution, or `None` for purely virtual sources or missing paths.
    fn canonical_path(&self, _path: &Path) -> Option<PathBuf> {
        None
    }
}

/// Real OS filesystem implementation of [`FileSource`].
#[derive(Debug, Default, Clone, Copy)]
pub struct DiskFileSource;

impl FileSource for DiskFileSource {
    fn read_to_string(&self, path: &Path) -> io::Result<String> {
        fs::read_to_string(path)
    }

    fn is_file(&self, path: &Path) -> bool {
        path.is_file()
    }

    fn is_dir(&self, path: &Path) -> bool {
        path.is_dir()
    }

    fn read_dir(&self, directory: &Path) -> io::Result<Vec<PathBuf>> {
        let mut entries: Vec<PathBuf> = fs::read_dir(directory)?
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .collect();
        entries.sort();
        Ok(entries)
    }

    fn walk_files(&self, directory: &Path) -> io::Result<Vec<PathBuf>> {
        walk_disk_files(directory, WalkErrorMode::Skip)
    }

    fn walk_files_strict(&self, directory: &Path) -> io::Result<Vec<PathBuf>> {
        walk_disk_files(directory, WalkErrorMode::Propagate)
    }

    fn current_dir(&self) -> Option<PathBuf> {
        std::env::current_dir().ok()
    }

    fn canonical_path(&self, path: &Path) -> Option<PathBuf> {
        fs::canonicalize(path).ok()
    }
}

/// Hermetic in-memory implementation of [`FileSource`] for `rule_test!` and unit tests.
#[derive(Debug, Clone)]
pub struct MemoryFileSource {
    root: PathBuf,
    files: HashMap<PathBuf, String>,
    directories: HashSet<PathBuf>,
}

impl MemoryFileSource {
    /// Canonical virtual root path for hermetic in-memory projects.
    #[cfg(test)]
    pub(crate) const VIRTUAL_ROOT: &'static str = "/proj";

    /// Builds an in-memory filesystem rooted at `root` from `(relative_path, content)` pairs.
    #[must_use]
    pub fn from_relative_files(root: &Path, entries: &[(&str, &str)]) -> Self {
        let norm_root = lexical_normalize(root);
        let mut files = HashMap::with_capacity(entries.len());
        let mut directories = HashSet::new();
        directories.insert(norm_root.clone());
        for &(relative, content) in entries {
            let full = lexical_normalize(&norm_root.join(relative));
            let mut ancestor = full.parent();
            while let Some(directory) = ancestor {
                directories.insert(directory.to_path_buf());
                if directory == norm_root {
                    break;
                }
                ancestor = directory.parent();
            }
            files.insert(full, content.to_owned());
        }
        Self {
            root: norm_root,
            files,
            directories,
        }
    }

    fn resolve_path(&self, path: &Path) -> PathBuf {
        resolve_against_cwd(path, Some(&self.root))
    }
}

impl FileSource for MemoryFileSource {
    fn read_to_string(&self, path: &Path) -> io::Result<String> {
        let norm = self.resolve_path(path);
        self.files
            .get(&norm)
            .cloned()
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, path.display().to_string()))
    }

    fn is_file(&self, path: &Path) -> bool {
        self.files.contains_key(&self.resolve_path(path))
    }

    fn is_dir(&self, path: &Path) -> bool {
        self.directories.contains(&self.resolve_path(path))
    }

    fn read_dir(&self, directory: &Path) -> io::Result<Vec<PathBuf>> {
        let norm_dir = self.resolve_path(directory);
        if !self.directories.contains(&norm_dir) {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                directory.display().to_string(),
            ));
        }
        let mut children = BTreeSet::new();
        for file_path in self.files.keys() {
            if let Ok(relative) = file_path.strip_prefix(&norm_dir)
                && let Some(first) = relative.components().next()
            {
                children.insert(norm_dir.join(first.as_os_str()));
            }
        }
        Ok(children.into_iter().collect())
    }

    fn current_dir(&self) -> Option<PathBuf> {
        Some(self.root.clone())
    }
}

/// Overlay [`FileSource`] serving unsaved file buffers on top of a backing [`FileSource`].
#[derive(Debug, Clone)]
pub(in crate::code_lint) struct OverlayFileSource<B> {
    base: B,
    overlays: HashMap<PathBuf, String>,
    overlay_directories: HashSet<PathBuf>,
}

impl<B: FileSource> OverlayFileSource<B> {
    /// Wraps `base` with in-memory `overlays` keyed by path.
    #[must_use]
    pub(in crate::code_lint) fn new(base: B, raw_overlays: HashMap<PathBuf, String>) -> Self {
        let cwd = base.current_dir();
        let mut overlays = HashMap::with_capacity(raw_overlays.len());
        let mut overlay_directories = HashSet::new();
        for (path, content) in raw_overlays {
            let norm = resolve_against_cwd(&path, cwd.as_deref());
            let mut parent = norm.parent();
            while let Some(directory) = parent {
                overlay_directories.insert(directory.to_path_buf());
                parent = directory.parent();
            }
            overlays.insert(norm, content);
        }
        Self {
            base,
            overlays,
            overlay_directories,
        }
    }

    fn walk_files_with_mode(
        &self,
        directory: &Path,
        mode: WalkErrorMode,
    ) -> io::Result<Vec<PathBuf>> {
        let norm_dir = self.resolve_path(directory);
        let base_result = match mode {
            WalkErrorMode::Skip => self.base.walk_files(&norm_dir),
            WalkErrorMode::Propagate => self.base.walk_files_strict(&norm_dir),
        };
        let mut files: BTreeSet<PathBuf> = match base_result {
            Ok(entries) => entries
                .into_iter()
                .map(|entry| self.resolve_path(&entry))
                .collect(),
            Err(io_error)
                if io_error.kind() == io::ErrorKind::NotFound
                    && self.overlay_directories.contains(&norm_dir)
                    && !self.base.is_dir(&norm_dir) =>
            {
                BTreeSet::new()
            }
            Err(io_error) => return Err(io_error),
        };
        for path in self.overlays.keys() {
            if let Ok(relative) = path.strip_prefix(&norm_dir)
                && !relative.as_os_str().is_empty()
                && !should_skip_overlay_path(&norm_dir, relative, self)
            {
                files.insert(path.clone());
            }
        }
        Ok(files.into_iter().collect())
    }

    fn resolve_path(&self, path: &Path) -> PathBuf {
        let cwd = self.base.current_dir();
        resolve_against_cwd(path, cwd.as_deref())
    }
}

impl<B: FileSource> FileSource for OverlayFileSource<B> {
    fn read_to_string(&self, path: &Path) -> io::Result<String> {
        let norm = self.resolve_path(path);
        if let Some(content) = self.overlays.get(&norm) {
            return Ok(content.clone());
        }
        self.base.read_to_string(&norm)
    }

    fn is_file(&self, path: &Path) -> bool {
        let norm = self.resolve_path(path);
        self.overlays.contains_key(&norm) || self.base.is_file(&norm)
    }

    fn is_dir(&self, path: &Path) -> bool {
        let norm = self.resolve_path(path);
        self.overlay_directories.contains(&norm) || self.base.is_dir(&norm)
    }

    fn read_dir(&self, directory: &Path) -> io::Result<Vec<PathBuf>> {
        let norm_dir = self.resolve_path(directory);
        let mut children: BTreeSet<PathBuf> = match self.base.read_dir(&norm_dir) {
            Ok(entries) => entries
                .into_iter()
                .map(|entry| self.resolve_path(&entry))
                .collect(),
            Err(_) if self.overlay_directories.contains(&norm_dir) => BTreeSet::new(),
            Err(io_error) => return Err(io_error),
        };
        for path in self.overlays.keys() {
            if let Ok(relative) = path.strip_prefix(&norm_dir)
                && let Some(first) = relative.components().next()
            {
                children.insert(norm_dir.join(first.as_os_str()));
            }
        }
        Ok(children.into_iter().collect())
    }

    fn walk_files(&self, directory: &Path) -> io::Result<Vec<PathBuf>> {
        self.walk_files_with_mode(directory, WalkErrorMode::Skip)
    }

    fn walk_files_strict(&self, directory: &Path) -> io::Result<Vec<PathBuf>> {
        self.walk_files_with_mode(directory, WalkErrorMode::Propagate)
    }

    fn current_dir(&self) -> Option<PathBuf> {
        self.base.current_dir()
    }

    fn canonical_path(&self, path: &Path) -> Option<PathBuf> {
        self.base.canonical_path(&self.resolve_path(path))
    }
}

/// Returns true if `directory` contains a `.jj` or `.git` repository/worktree boundary.
#[must_use]
pub(in crate::code_lint::project) fn is_vcs_boundary(
    directory: &Path,
    source: &dyn FileSource,
) -> bool {
    let git_marker = directory.join(".git");
    source.is_dir(&directory.join(".jj"))
        || source.is_dir(&git_marker)
        || source.is_file(&git_marker)
}

fn should_skip_overlay_path<S: FileSource + ?Sized>(
    base_dir: &Path,
    relative: &Path,
    source: &S,
) -> bool {
    if should_skip_entry(relative, false, source) {
        return true;
    }
    let mut cursor = base_dir.to_path_buf();
    if let Some(parent) = relative.parent() {
        for component in parent.components() {
            cursor.push(component.as_os_str());
            if should_skip_entry(&cursor, true, source) {
                return true;
            }
        }
    }
    false
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum WalkErrorMode {
    Skip,
    Propagate,
}

fn walk_disk_files(directory: &Path, mode: WalkErrorMode) -> io::Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    for entry in build_disk_walker(directory)? {
        let path = match entry {
            Ok(dir_entry) => dir_entry.into_path(),
            Err(_) if mode == WalkErrorMode::Skip => continue,
            Err(error) => {
                let kind = error
                    .io_error()
                    .map_or(io::ErrorKind::Other, io::Error::kind);
                return Err(io::Error::new(kind, error.to_string()));
            }
        };
        if path.is_file() {
            files.push(path);
        }
    }
    files.sort();
    files.dedup();
    Ok(files)
}

fn build_disk_walker(directory: &Path) -> io::Result<ignore::Walk> {
    if !DiskFileSource.is_dir(directory) {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            directory.display().to_string(),
        ));
    }
    // Disable host global gitignore (`~/.config/git/ignore`) so developer-machine patterns
    // (such as ignoring `/tmp` or scratch prefixes) never hide target project source files.
    Ok(ignore::WalkBuilder::new(directory)
        .require_git(false)
        .git_global(false)
        .filter_entry(|entry| {
            entry.depth() == 0
                || !should_skip_entry(
                    entry.path(),
                    entry
                        .file_type()
                        .is_some_and(|file_type| file_type.is_dir()),
                    &DiskFileSource,
                )
        })
        .build())
}

fn walk_file_source<S: FileSource + ?Sized>(
    source: &S,
    directory: &Path,
    mode: WalkErrorMode,
) -> io::Result<Vec<PathBuf>> {
    if !source.is_dir(directory) {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            directory.display().to_string(),
        ));
    }
    let mut files = Vec::new();
    walk_file_source_recursive(source, directory, mode, &mut files)?;
    files.sort();
    files.dedup();
    Ok(files)
}

fn walk_file_source_recursive<S: FileSource + ?Sized>(
    source: &S,
    directory: &Path,
    mode: WalkErrorMode,
    out: &mut Vec<PathBuf>,
) -> io::Result<()> {
    let entries = match source.read_dir(directory) {
        Ok(entries) => entries,
        Err(_) if mode == WalkErrorMode::Skip => return Ok(()),
        Err(error) => return Err(error),
    };
    for entry in entries {
        let is_dir = source.is_dir(&entry);
        if should_skip_entry(&entry, is_dir, source) {
            continue;
        }
        if is_dir {
            walk_file_source_recursive(source, &entry, mode, out)?;
        } else if source.is_file(&entry) {
            out.push(entry);
        }
    }
    Ok(())
}

fn should_skip_entry<S: FileSource + ?Sized>(path: &Path, is_dir: bool, source: &S) -> bool {
    let Some(name) = path.file_name().and_then(OsStr::to_str) else {
        return false;
    };
    if name.starts_with('.') && name != "." && name != ".." {
        return true;
    }
    is_dir
        && (matches!(name, "__pycache__" | "node_modules" | "venv")
            || (name == "target" && is_cargo_target_dir(path, source)))
}

fn is_cargo_target_dir<S: FileSource + ?Sized>(directory: &Path, source: &S) -> bool {
    source.is_file(&directory.join("CACHEDIR.TAG"))
        || directory
            .parent()
            .is_some_and(|parent| source.is_file(&parent.join("Cargo.toml")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_and_overlay_file_sources_merge_files_and_directories() {
        let root = Path::new("/virtual/repo");
        let base = MemoryFileSource::from_relative_files(
            root,
            &[("pkg/__init__.py", "X = 1"), ("pkg/a.py", "A = 1")],
        );
        let overlay = OverlayFileSource::new(
            base,
            HashMap::from([
                (PathBuf::from("pkg/a.py"), "A = 2".to_owned()),
                (root.join("pkg/sub/b.py"), "B = 3".to_owned()),
            ]),
        );

        assert_eq!(overlay.current_dir(), Some(lexical_normalize(root)));
        assert_eq!(
            overlay.read_to_string(Path::new("pkg/a.py")).unwrap(),
            "A = 2"
        );
        assert!(overlay.is_dir(Path::new("pkg/sub")));
        assert_eq!(
            overlay.read_dir(Path::new("pkg")).unwrap(),
            vec![
                root.join("pkg/__init__.py"),
                root.join("pkg/a.py"),
                root.join("pkg/sub"),
            ]
        );
    }

    #[test]
    fn overlay_file_source_checks_file_existence() {
        let root = Path::new("/virtual/repo");
        let base = MemoryFileSource::from_relative_files(root, &[("pkg/a.py", "A = 1")]);
        let overlay = OverlayFileSource::new(
            base,
            HashMap::from([(root.join("pkg/sub/b.py"), "B = 3".to_owned())]),
        );

        assert!(overlay.is_file(Path::new("pkg/a.py")));
        assert!(overlay.is_file(Path::new("pkg/sub/b.py")));
        assert!(!overlay.is_file(Path::new("pkg/missing.py")));
    }

    #[test]
    fn overlay_file_source_reads_overlay_only_directories() {
        let root = Path::new("/virtual/repo");
        let base = MemoryFileSource::from_relative_files(root, &[("pkg/a.py", "A = 1")]);
        let overlay = OverlayFileSource::new(
            base,
            HashMap::from([(root.join("pkg/sub/b.py"), "B = 3".to_owned())]),
        );

        assert_eq!(
            overlay.read_dir(Path::new("pkg/sub")).unwrap(),
            vec![root.join("pkg/sub/b.py")]
        );
        assert!(overlay.read_dir(Path::new("pkg/nonexistent")).is_err());
    }

    #[test]
    fn walk_files_skips_ignored_directories_and_includes_overlays() {
        let root = Path::new("/virtual/repo");
        let base = MemoryFileSource::from_relative_files(
            root,
            &[
                (".git/config", "ignored"),
                ("target/CACHEDIR.TAG", "Signature: 8a477f59"),
                ("target/debug/out.rs", "ignored"),
                ("pkg/__init__.py", "X = 1"),
                ("pkg/a.py", "A = 1"),
            ],
        );
        let overlay = OverlayFileSource::new(
            base,
            HashMap::from([
                (PathBuf::from("pkg/sub/b.py"), "B = 3".to_owned()),
                (PathBuf::from("pkg/.hidden.py"), "H = 1".to_owned()),
                (PathBuf::from(".jj/repo"), "ignored".to_owned()),
                (
                    PathBuf::from("target/debug/overlay.rs"),
                    "ignored".to_owned(),
                ),
            ]),
        );

        assert_eq!(
            overlay.walk_files(Path::new(".")).unwrap(),
            vec![
                root.join("pkg/__init__.py"),
                root.join("pkg/a.py"),
                root.join("pkg/sub/b.py"),
            ]
        );
        assert_eq!(
            overlay.walk_files(Path::new("pkg/sub")).unwrap(),
            vec![root.join("pkg/sub/b.py")]
        );
        assert!(overlay.walk_files(Path::new("nonexistent")).is_err());
    }

    #[test]
    fn walk_files_keeps_source_target_modules_while_skipping_cargo_target_dir() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        fs::create_dir_all(root.join("target/debug")).unwrap();
        fs::create_dir_all(root.join("src/target")).unwrap();
        fs::create_dir_all(root.join("pkg/target")).unwrap();
        fs::write(root.join("Cargo.toml"), "[package]\nname = \"demo\"\n").unwrap();
        fs::write(root.join("target/debug/generated.rs"), "pub fn gen() {}\n").unwrap();
        fs::write(root.join("src/target/mod.rs"), "pub fn compile() {}\n").unwrap();
        fs::write(root.join("pkg/target/deploy.py"), "def deploy(): pass\n").unwrap();

        let disk_walked = DiskFileSource.walk_files(root).unwrap();
        assert_eq!(
            disk_walked,
            vec![
                root.join("Cargo.toml"),
                root.join("pkg/target/deploy.py"),
                root.join("src/target/mod.rs"),
            ]
        );
    }

    struct FailingDirSource {
        inner: MemoryFileSource,
        denied_dir: PathBuf,
    }

    impl FileSource for FailingDirSource {
        fn read_to_string(&self, path: &Path) -> io::Result<String> {
            self.inner.read_to_string(path)
        }

        fn is_file(&self, path: &Path) -> bool {
            self.inner.is_file(path)
        }

        fn is_dir(&self, path: &Path) -> bool {
            path == self.denied_dir || self.inner.is_dir(path)
        }

        fn read_dir(&self, directory: &Path) -> io::Result<Vec<PathBuf>> {
            if directory == self.denied_dir {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    directory.display().to_string(),
                ));
            }
            self.inner.read_dir(directory)
        }

        fn current_dir(&self) -> Option<PathBuf> {
            self.inner.current_dir()
        }
    }

    #[test]
    fn walk_files_strict_propagates_errors_through_default_and_overlay() {
        let root = PathBuf::from(MemoryFileSource::VIRTUAL_ROOT);
        let denied_dir = root.join("src/secret");
        let base = FailingDirSource {
            inner: MemoryFileSource::from_relative_files(
                &root,
                &[("src/lib.rs", ""), ("src/secret/mod.rs", "")],
            ),
            denied_dir,
        };
        let overlay = OverlayFileSource::new(
            base,
            HashMap::from([
                (root.join("src/core.rs"), String::new()),
                (root.join("src/virtual_only/mod.rs"), String::new()),
            ]),
        );

        let default_skipped = overlay.walk_files(&root.join("src")).unwrap();
        let strict_error = overlay.walk_files_strict(&root.join("src")).unwrap_err();
        let virtual_only = overlay
            .walk_files_strict(&root.join("src/virtual_only"))
            .unwrap();
        let missing_error = DiskFileSource
            .walk_files_strict(&root.join("does_not_exist"))
            .unwrap_err();

        assert_eq!(
            default_skipped,
            vec![
                root.join("src/core.rs"),
                root.join("src/lib.rs"),
                root.join("src/virtual_only/mod.rs"),
            ]
        );
        assert_eq!(strict_error.kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(virtual_only, vec![root.join("src/virtual_only/mod.rs")]);
        assert_eq!(missing_error.kind(), io::ErrorKind::NotFound);
    }

    #[cfg(unix)]
    #[test]
    fn disk_walk_files_strict_propagates_unreadable_subdir_while_default_skips() {
        use std::os::unix::fs::PermissionsExt as _;

        struct RestoreMode(PathBuf);
        impl Drop for RestoreMode {
            fn drop(&mut self) {
                let _ = fs::set_permissions(&self.0, fs::Permissions::from_mode(0o755));
            }
        }

        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let secret = root.join("src/secret");
        fs::create_dir_all(&secret).unwrap();
        fs::write(root.join("src/lib.rs"), "").unwrap();
        fs::write(secret.join("mod.rs"), "").unwrap();
        fs::set_permissions(&secret, fs::Permissions::from_mode(0o000)).unwrap();
        let _restore = RestoreMode(secret);

        let skipped = DiskFileSource.walk_files(root).unwrap();
        let strict_error = DiskFileSource.walk_files_strict(root).unwrap_err();

        assert_eq!(skipped, vec![root.join("src/lib.rs")]);
        assert_eq!(strict_error.kind(), io::ErrorKind::PermissionDenied);
    }
}

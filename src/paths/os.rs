//! OS-filesystem boundary path canonicalization into [`std::env::current_dir`]'s namespace.

use std::fs;
use std::path::{Path, PathBuf};

use super::lexical::{is_rooted_path, lexical_normalize};

/// Canonicalizes every path in `paths` against `cwd` when relative, preserving non-existent tails.
#[must_use]
pub fn canonicalize_paths_against_cwd(paths: &[PathBuf], cwd: Option<&Path>) -> Vec<PathBuf> {
    paths
        .iter()
        .map(|path| resolve_canonical_against_cwd(path, cwd))
        .collect()
}

/// Anchors relative `path` against `cwd` without collapsing `..` first, then canonicalizes its
/// deepest existing prefix so symlinked ancestors match [`std::env::current_dir`].
#[must_use]
pub fn resolve_canonical_against_cwd(path: &Path, cwd: Option<&Path>) -> PathBuf {
    cwd.filter(|_| !is_rooted_path(path)).map_or_else(
        || canonicalize_existing_prefix(path),
        |base| canonicalize_existing_prefix(&base.join(path)),
    )
}

/// Canonicalizes `path` when it exists, or canonicalizes its deepest existing ancestor and
/// lexically normalizes the remaining non-existent tail.
///
/// Probing `path` before peeling preserves kernel `..` resolution across existing symlinks.
/// Dangling symlink leaves stay anchored under their canonical parent rather than chasing missing
/// targets. Falls back to [`lexical_normalize`] when no ancestor can be canonicalized (such as on
/// `wasm32-unknown-unknown` or a bare relative path whose first segment does not exist).
#[must_use]
pub fn canonicalize_existing_prefix(path: &Path) -> PathBuf {
    if let Ok(canonical) = fs::canonicalize(path) {
        return canonical;
    }
    for ancestor in path.ancestors().skip(1) {
        if !ancestor.as_os_str().is_empty()
            && let Ok(canonical) = fs::canonicalize(ancestor)
            && let Ok(tail) = path.strip_prefix(ancestor)
        {
            return lexical_normalize(&canonical.join(tail));
        }
    }
    lexical_normalize(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonicalize_existing_prefix_falls_back_when_no_ancestor_exists() {
        assert_eq!(
            canonicalize_existing_prefix(Path::new("no_such_dir_omnicoach/sub/../file.rs")),
            PathBuf::from("no_such_dir_omnicoach/file.rs")
        );
        assert_eq!(
            canonicalize_existing_prefix(Path::new("")),
            PathBuf::from(".")
        );
    }

    #[cfg(unix)]
    #[rstest::rstest]
    #[case::leaf_symlink("link", "a/b/c")]
    #[case::existing_through_symlink("link/mod.rs", "a/b/c/mod.rs")]
    #[case::nonexistent_nested_tail("link/new_dir/new_file.rs", "a/b/c/new_dir/new_file.rs")]
    #[case::parent_dir_across_symlink("link/../sibling.rs", "a/b/sibling.rs")]
    #[case::parent_dir_after_missing("link/missing/../kept.rs", "a/b/c/kept.rs")]
    #[case::dangling_symlink_leaf("a/b/c/dangling.rs", "a/b/c/dangling.rs")]
    fn canonicalize_existing_prefix_resolves_symlinks_and_nonexistent_tails(
        #[case] relative_input: &str,
        #[case] expected_relative: &str,
    ) {
        let (temp, canonical_base) = create_symlink_fixture();
        assert_eq!(
            canonicalize_existing_prefix(&temp.path().join(relative_input)),
            canonical_base.join(expected_relative)
        );
    }

    #[cfg(unix)]
    #[test]
    fn resolve_canonical_against_cwd_anchors_relative_and_ignores_cwd_for_rooted() {
        let (temp, canonical_base) = create_symlink_fixture();
        let inputs = vec![
            PathBuf::from("link/../from_cwd.rs"),
            temp.path().join("link/mod.rs"),
        ];
        let batch = canonicalize_paths_against_cwd(&inputs, Some(temp.path()));
        let without_cwd =
            resolve_canonical_against_cwd(Path::new("no_such_omnicoach/file.rs"), None);

        assert_eq!(
            batch,
            vec![
                canonical_base.join("a/b/from_cwd.rs"),
                canonical_base.join("a/b/c/mod.rs"),
            ]
        );
        assert_eq!(without_cwd, PathBuf::from("no_such_omnicoach/file.rs"));
    }

    #[cfg(unix)]
    fn create_symlink_fixture() -> (tempfile::TempDir, PathBuf) {
        use std::os::unix::fs::symlink;

        let temp = tempfile::tempdir().unwrap();
        let canonical_base = fs::canonicalize(temp.path()).unwrap();
        let deep_target = temp.path().join("a/b/c");
        fs::create_dir_all(&deep_target).unwrap();
        fs::write(deep_target.join("mod.rs"), "").unwrap();
        symlink(&deep_target, temp.path().join("link")).unwrap();
        symlink(
            "/no_such_omnicoach_target/outside.rs",
            deep_target.join("dangling.rs"),
        )
        .unwrap();
        (temp, canonical_base)
    }
}

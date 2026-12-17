//! Read-only Rust module layout facts exposed to project-aware code rules.

use super::layout::RustLayout;
use super::paths::is_rust_crate_root;
use std::path::Path;

/// Read-only Rust module facts resolved from the enclosing crate layout.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::code_lint) struct RustModuleContext {
    module_path: String,
    is_crate_root: bool,
}

impl RustModuleContext {
    /// Resolves module facts for `path` within `layout`, returning `None` outside the crate's
    /// Rust source root.
    #[must_use]
    pub(in crate::code_lint::project) fn from_layout(
        layout: &RustLayout,
        path: &Path,
    ) -> Option<Self> {
        let module_path = layout.module_of_path(path)?;
        let is_crate_root = is_rust_crate_root(&module_path);
        Some(Self {
            module_path,
            is_crate_root,
        })
    }

    /// Crate-relative Rust module path (for example `"code_lint::ast"` or `"lib"`).
    #[must_use]
    pub(in crate::code_lint) fn module_path(&self) -> &str {
        &self.module_path
    }

    /// Returns true when the module is a crate root (`"lib"`, `"main"`, or `""`).
    #[must_use]
    pub(in crate::code_lint) const fn is_crate_root(&self) -> bool {
        self.is_crate_root
    }
}

#[cfg(test)]
mod tests {
    use super::RustModuleContext;
    use crate::code_lint::project::foundation::{MemoryFileSource, WorkspaceAnchor};
    use crate::code_lint::project::rust::layout::RustLayout;
    use rstest::rstest;
    use std::path::Path;

    #[rstest]
    #[case::nested_module("src/code_lint/ast.rs", Some(("code_lint::ast", false)))]
    #[case::crate_root("src/lib.rs", Some(("lib", true)))]
    #[case::outside_source_root("benches/bench.rs", None)]
    fn from_layout_resolves_module_path_and_root_flag(
        #[case] relative_path: &str,
        #[case] expected: Option<(&str, bool)>,
    ) {
        let root = Path::new(MemoryFileSource::VIRTUAL_ROOT);
        let memory = MemoryFileSource::from_relative_files(
            root,
            &[
                ("Cargo.toml", "[package]\nname = \"demo\"\n"),
                ("src/lib.rs", ""),
                ("src/code_lint/ast.rs", ""),
                ("benches/bench.rs", ""),
            ],
        );
        let layout = RustLayout::discover(WorkspaceAnchor::new(root.to_path_buf(), None), &memory);
        let context = RustModuleContext::from_layout(&layout, &root.join(relative_path));
        let actual = context
            .as_ref()
            .map(|module| (module.module_path(), module.is_crate_root()));
        assert_eq!(actual, expected);
    }
}

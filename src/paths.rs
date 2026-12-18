//! Host-independent lexical path math and OS-boundary canonicalization utilities.

omnicoach_arch::architecture_component!(Paths);

mod lexical;
mod os;

pub use self::lexical::{
    has_parent_dir_component, is_rooted_path, lexical_normalize, path_is_within,
    resolve_against_cwd, try_resolve_against_cwd,
};
pub use self::os::{
    canonicalize_existing_prefix, canonicalize_paths_against_cwd, resolve_canonical_against_cwd,
};

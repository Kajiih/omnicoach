//! Opt-in hook approval automation for standalone, sandboxed deletions inside `/tmp` or of
//! jj-tracked files (see `docs/dev/decisions/016_hook_approval_automation.md`).
//!
//! This module automates routine approval prompts inside an OS sandbox; it is not a standalone
//! security boundary (pre-exec `symlink_metadata` checks are inherently subject to CWE-367 TOCTOU
//! races bounded by the OS sandbox).

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use super::event::PreToolDecision;
use crate::command_lint::command::{
    CommandArg, OptionOrder, ParsedCli, ParsedCommand, StrictCliSpec, WordExpansion,
};
use crate::command_lint::contract::SandboxMode;
use crate::command_lint::vcs::tracked_files;
use crate::config::HookRmConfig;
#[cfg(any(unix, test))]
use crate::paths::has_parent_dir_component;
use crate::paths::{is_rooted_path, lexical_normalize, try_resolve_against_cwd};

#[cfg(any(unix, test))]
const POSIX_TMP_ROOT: &str = "/tmp";
#[cfg(any(unix, test))]
const MACOS_TMP_ROOT: &str = "/private/tmp";
#[cfg(any(unix, test))]
const MACOS_PRIVATE_PREFIX: &str = "/private";
#[cfg(any(unix, test))]
const MACOS_USER_TEMP_PARENT: &str = "/private/var/folders";

const TRUSTED_BIN_PREFIXES: [&str; 2] = ["/bin/", "/usr/bin/"];

const FORCE_ASK_REASON: &str = "Confirm this file deletion: no enabled approval policy covers it.";

const RM_SPEC: StrictCliSpec = StrictCliSpec {
    order: OptionOrder::StopAtFirstPositional,
    short_flags: "fdrRv",
    long_flags: &["force", "dir", "recursive", "verbose", "one-file-system"],
    allow_glob_positionals: true,
    ..StrictCliSpec::DEFAULT
};

/// `rm` options admitted when approving deletions of jj-tracked files and directory trees. A
/// directory operand without `-r` makes `rm` fail without deleting anything, so one spec serves
/// both shapes.
const RM_TRACKED_SPEC: StrictCliSpec = StrictCliSpec {
    order: OptionOrder::StopAtFirstPositional,
    short_flags: "frRv",
    long_flags: &["force", "recursive", "verbose"],
    ..StrictCliSpec::DEFAULT
};

/// Directory entries a recursive tracked-file deletion may walk before it keeps the prompt, so a
/// huge tree on a slow network filesystem cannot stall the hook in the walk. The `jj` listing that
/// precedes the walk is not bounded.
const MAX_WALKED_TREE_ENTRIES: usize = 10_000;

const RMDIR_SPEC: StrictCliSpec = StrictCliSpec {
    order: OptionOrder::StopAtFirstPositional,
    short_flags: "v",
    long_flags: &["ignore-fail-on-non-empty", "verbose"],
    allow_glob_positionals: true,
    ..StrictCliSpec::DEFAULT
};

const UNLINK_SPEC: StrictCliSpec = StrictCliSpec {
    order: OptionOrder::StopAtFirstPositional,
    ..StrictCliSpec::DEFAULT
};

/// Evaluates the opt-in `[hook.rm]` approval policy after `command_lint` reports zero diagnostics.
///
/// Pass `relative_base_dir = None` when the raw working directory (or fallback workspace root)
/// contained a `..` component before lexical normalization so relative operands fail closed while
/// rooted operands are still evaluated.
pub(super) fn evaluate_rm_policy(
    parsed: &ParsedCommand,
    relative_base_dir: Option<&Path>,
    sandbox_mode: SandboxMode,
    policy: HookRmConfig,
) -> PreToolDecision {
    evaluate_rm_policy_with(
        parsed,
        relative_base_dir,
        sandbox_mode,
        policy,
        default_tmp_roots,
        tracked_files,
    )
}

/// A canonicalized temporary root paired with its trusted uncanonicalized alias prefixes
/// (for example `/tmp` -> `/private/tmp` on macOS, or a symlinked temp root in tests).
#[derive(Debug, Clone, PartialEq, Eq)]
struct AllowedTmpRoot {
    canonical: PathBuf,
    aliases: Vec<PathBuf>,
}

fn evaluate_rm_policy_with(
    parsed: &ParsedCommand,
    relative_base_dir: Option<&Path>,
    sandbox_mode: SandboxMode,
    policy: HookRmConfig,
    load_tmp_roots: impl FnOnce() -> Vec<AllowedTmpRoot>,
    query_tracked_files: impl FnOnce(&[PathBuf]) -> Result<HashSet<PathBuf>, String>,
) -> PreToolDecision {
    if sandbox_mode == SandboxMode::Sandboxed {
        if policy.auto_approve_in_tmp
            && can_auto_approve_tmp_delete(parsed, relative_base_dir, load_tmp_roots)
        {
            return PreToolDecision::AutoApprove;
        }
        if policy.auto_approve_jj_tracked
            && can_auto_approve_tracked_delete(parsed, relative_base_dir, query_tracked_files)
        {
            return PreToolDecision::AutoApprove;
        }
    }

    if policy.force_ask_others && invokes_delete_command(parsed) {
        return PreToolDecision::ForceAsk {
            reason: FORCE_ASK_REASON.to_owned(),
        };
    }

    PreToolDecision::NoObjection
}

fn can_auto_approve_tmp_delete(
    parsed: &ParsedCommand,
    relative_base_dir: Option<&Path>,
    load_tmp_roots: impl FnOnce() -> Vec<AllowedTmpRoot>,
) -> bool {
    let Some(delete) = StandaloneDelete::from_parsed(parsed) else {
        return false;
    };
    let Some(parsed_cli) = delete.program.parse_strict(delete.arguments) else {
        return false;
    };
    if has_unsafe_pre_double_dash_positional(&parsed_cli) {
        return false;
    }
    let allowed_tmp_roots = load_tmp_roots();
    let clean_working_dir = relative_base_dir
        .filter(|dir| is_rooted_path(dir))
        .map(lexical_normalize);
    parsed_cli.positionals().iter().all(|arg| {
        operand_strictly_within_tmp_roots(arg, clean_working_dir.as_deref(), &allowed_tmp_roots)
    })
}

/// Approves deleting files whose loss an unprompted file edit could equally cause: every file the
/// deletion removes (each file operand, and with `rm -r` everything beneath each directory operand)
/// is tracked in its jj workspace's working-copy commit, so the deletion shows up in `jj diff` and
/// `jj restore <path>` reverts it.
fn can_auto_approve_tracked_delete(
    parsed: &ParsedCommand,
    relative_base_dir: Option<&Path>,
    query_tracked_files: impl FnOnce(&[PathBuf]) -> Result<HashSet<PathBuf>, String>,
) -> bool {
    let Some(delete) = StandaloneDelete::from_parsed(parsed) else {
        return false;
    };
    let Some(parsed_cli) = delete.program.parse_tracked(delete.arguments) else {
        return false;
    };
    if has_unsafe_pre_double_dash_positional(&parsed_cli) {
        return false;
    }
    let clean_working_dir = relative_base_dir
        .filter(|dir| is_rooted_path(dir))
        .map(lexical_normalize);
    let Some(targets) = parsed_cli
        .positionals()
        .iter()
        .map(|arg| deletion_target(arg, clean_working_dir.as_deref()))
        .collect::<Option<Vec<DeletionTarget>>>()
    else {
        return false;
    };
    let paths: Vec<PathBuf> = targets
        .iter()
        .map(|target| target.path().to_path_buf())
        .collect();
    query_tracked_files(&paths).is_ok_and(|tracked| {
        targets
            .iter()
            .all(|target| target.is_fully_tracked(&tracked))
    })
}

/// An existing operand of a tracked-file deletion, with symlinked parent directories resolved.
enum DeletionTarget {
    File(PathBuf),
    Tree(PathBuf),
}

impl DeletionTarget {
    fn path(&self) -> &Path {
        match self {
            Self::File(path) | Self::Tree(path) => path,
        }
    }

    /// Returns `true` when jj records everything the deletion removes: the file itself, or every
    /// file and symlink beneath the directory. Directories are implicit in jj, so empty
    /// subdirectories lose nothing, but a tree must hold at least one tracked file: jj records no
    /// empty directory, so deleting one is left to the prompt, like `rmdir`.
    fn is_fully_tracked(&self, tracked: &HashSet<PathBuf>) -> bool {
        match self {
            Self::File(file) => tracked.contains(file),
            Self::Tree(dir) => {
                tracked.iter().any(|path| path.starts_with(dir))
                    && tree_is_fully_tracked(dir, tracked, MAX_WALKED_TREE_ENTRIES)
            }
        }
    }
}

/// Resolves a static operand naming an existing regular file or directory (neither a symlink),
/// with symlinked parent directories resolved, so the tracked check sees what `rm` deletes.
///
/// Operands with a `..` component are rejected: lexical normalization would cancel `link/..`
/// against `link` while the kernel resolves `..` from the symlink's target directory. A final `.`
/// is rejected because `rm` refuses to remove it; inner `.` components are harmless. A trailing
/// `/` is accepted only on a directory.
fn deletion_target(arg: &CommandArg, clean_working_dir: Option<&Path>) -> Option<DeletionTarget> {
    let trimmed = arg.text.trim_end_matches('/');
    if arg.expansion != WordExpansion::Static
        || trimmed.is_empty()
        || trimmed.rsplit('/').next() == Some(".")
        || trimmed.split('/').any(|component| component == "..")
    {
        return None;
    }
    let resolved = try_resolve_against_cwd(Path::new(trimmed), clean_working_dir)?;
    let file_name = resolved.file_name()?;
    let path = std::fs::canonicalize(resolved.parent()?)
        .ok()?
        .join(file_name);
    let file_type = std::fs::symlink_metadata(&path).ok()?.file_type();
    if file_type.is_file() && !arg.text.ends_with('/') {
        Some(DeletionTarget::File(path))
    } else if file_type.is_dir() {
        Some(DeletionTarget::Tree(path))
    } else {
        None
    }
}

/// Walks `dir` without following symlinks and returns `true` when every file and symlink in it is
/// in `tracked`. Stops at the first untracked or unreadable entry, so deleting an ignored build
/// tree costs a few directory reads, and gives up beyond [`MAX_WALKED_TREE_ENTRIES`] so a huge
/// tree keeps the prompt instead of stalling the hook.
fn tree_is_fully_tracked(dir: &Path, tracked: &HashSet<PathBuf>, max_entries: usize) -> bool {
    let mut pending = vec![dir.to_path_buf()];
    let mut walked = 0_usize;
    while let Some(current) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(&current) else {
            return false;
        };
        for entry in entries {
            walked += 1;
            if walked > max_entries {
                return false;
            }
            let Ok(entry) = entry else {
                return false;
            };
            let Ok(file_type) = entry.file_type() else {
                return false;
            };
            let path = entry.path();
            if file_type.is_dir() {
                pending.push(path);
            } else if !(file_type.is_file() || file_type.is_symlink()) || !tracked.contains(&path) {
                return false;
            }
        }
    }
    true
}

/// Rejects pre-`--` positional operands whose static prefix is empty or starts with `-`, so GNU
/// (permuting) and BSD/macOS (non-permuting) option parsers agree on every auto-approved operand
/// and trailing unprefixed globs (`rm -rf /tmp/work/a *.tmp`) cannot inject options (CWE-88).
fn has_unsafe_pre_double_dash_positional(parsed_cli: &ParsedCli<'_>) -> bool {
    parsed_cli
        .positionals()
        .iter()
        .enumerate()
        .any(|(index, arg)| {
            !parsed_cli.has_double_dash_before_positional(index)
                && (arg.static_prefix().is_empty() || arg.static_prefix().starts_with('-'))
        })
}

fn operand_strictly_within_tmp_roots(
    arg: &CommandArg,
    clean_working_dir: Option<&Path>,
    allowed_tmp_roots: &[AllowedTmpRoot],
) -> bool {
    // Reject empty operands, POSIX §4.16 implementation-defined leading `//` paths (three or more
    // slashes collapse to `/`), and raw `..` segments before lexical normalization.
    if arg.text.is_empty()
        || (arg.text.starts_with("//") && !arg.text.starts_with("///"))
        || arg.text.split('/').any(|component| component == "..")
    {
        return false;
    }
    match arg.expansion {
        WordExpansion::Static => {
            static_operand_within_tmp_roots(&arg.text, clean_working_dir, allowed_tmp_roots)
        }
        WordExpansion::GlobOnly => {
            glob_operand_within_tmp_roots(arg, clean_working_dir, allowed_tmp_roots)
        }
        WordExpansion::Dynamic => false,
    }
}

fn static_operand_within_tmp_roots(
    raw_text: &str,
    clean_working_dir: Option<&Path>,
    allowed_tmp_roots: &[AllowedTmpRoot],
) -> bool {
    let trimmed = raw_text.trim_end_matches('/');
    if trimmed.rsplit('/').next() == Some(".") {
        return false;
    }
    let Some(normalized) = try_resolve_against_cwd(Path::new(raw_text), clean_working_dir) else {
        return false;
    };
    let Some(matched) = match_tmp_root(&normalized, allowed_tmp_roots) else {
        return false;
    };
    if matched.tail.as_os_str().is_empty() {
        return false;
    }
    has_no_symlink_components(matched.canonical, matched.tail, raw_text.ends_with('/'))
}

fn glob_operand_within_tmp_roots(
    arg: &CommandArg,
    clean_working_dir: Option<&Path>,
    allowed_tmp_roots: &[AllowedTmpRoot],
) -> bool {
    let raw_text = arg.text.as_str();
    if raw_text.ends_with('/') {
        return false;
    }
    let (parent_raw, basename, literal_prefix) = match raw_text.rsplit_once('/') {
        Some((parent, name)) => {
            let Some(basename_prefix) = arg
                .static_prefix()
                .strip_prefix(parent)
                .and_then(|rest| rest.strip_prefix('/'))
            else {
                return false;
            };
            let parent_dir = if parent.is_empty() { "/" } else { parent };
            (Some(parent_dir), name, basename_prefix)
        }
        None => (None, raw_text, arg.static_prefix()),
    };
    if basename.contains("**") || matches!(literal_prefix, "." | "..") {
        return false;
    }
    let parent = parent_raw.map_or_else(
        || clean_working_dir.map(Path::to_path_buf),
        |raw_parent| try_resolve_against_cwd(Path::new(raw_parent), clean_working_dir),
    );
    let Some(normalized_parent) = parent else {
        return false;
    };
    let Some(matched) = match_tmp_root(&normalized_parent, allowed_tmp_roots) else {
        return false;
    };
    if matched.tail.as_os_str().is_empty()
        && (literal_prefix.is_empty() || literal_prefix.starts_with('.'))
    {
        return false;
    }
    has_no_symlink_components(matched.canonical, matched.tail, true)
}

fn invokes_delete_command(parsed: &ParsedCommand) -> bool {
    if parsed.commands().iter().any(|cmd| {
        !cmd.program.is_dynamic() && DeleteProgram::from_name(cmd.program_base_name()).is_some()
    }) {
        return true;
    }
    parsed.has_syntax_error()
        && parsed
            .source()
            .split(|character: char| {
                !(character.is_ascii_alphanumeric() || character == '_' || character == '-')
            })
            .any(|token| DeleteProgram::from_name(token).is_some())
}

// --- Temporary root resolution ---

/// Resolves the platform's default OS-owned temporary roots: on Unix, `/tmp` plus
/// `std::env::temp_dir()` when its canonical path lies inside `/tmp`, `/private/tmp`, or strictly
/// beneath `/private/var/folders`.
#[cfg(unix)]
fn default_tmp_roots() -> Vec<AllowedTmpRoot> {
    let extra_temp_dir = std::env::temp_dir();
    build_tmp_roots(Path::new(POSIX_TMP_ROOT), Some(extra_temp_dir.as_path()))
}

#[cfg(not(unix))]
const fn default_tmp_roots() -> Vec<AllowedTmpRoot> {
    Vec::new()
}

#[cfg(any(unix, test))]
fn build_tmp_roots(primary_tmp: &Path, extra_temp_dir: Option<&Path>) -> Vec<AllowedTmpRoot> {
    let mut roots = Vec::new();
    push_tmp_root(&mut roots, primary_tmp, false);
    if let Some(extra) = extra_temp_dir {
        push_tmp_root(&mut roots, extra, true);
    }
    roots
}

#[cfg(any(unix, test))]
fn push_tmp_root(roots: &mut Vec<AllowedTmpRoot>, candidate: &Path, require_os_owned: bool) {
    if !is_rooted_path(candidate) || has_parent_dir_component(candidate) {
        return;
    }
    let Ok(canonical) = std::fs::canonicalize(candidate) else {
        return;
    };
    if require_os_owned && !is_os_owned_temp_dir(&canonical) {
        return;
    }
    let alias = trusted_root_alias(candidate, &canonical, require_os_owned);
    if let Some(existing) = roots.iter_mut().find(|root| root.canonical == canonical) {
        if let Some(alias) = alias
            && !existing.aliases.contains(&alias)
        {
            existing.aliases.push(alias);
        }
        return;
    }
    roots.push(AllowedTmpRoot {
        canonical,
        aliases: alias.into_iter().collect(),
    });
}

#[cfg(any(unix, test))]
fn is_os_owned_temp_dir(canonical: &Path) -> bool {
    canonical.starts_with(Path::new(POSIX_TMP_ROOT))
        || canonical.starts_with(Path::new(MACOS_TMP_ROOT))
        || canonical
            .strip_prefix(Path::new(MACOS_USER_TEMP_PARENT))
            .is_ok_and(|tail| !tail.as_os_str().is_empty())
}

#[cfg(any(unix, test))]
fn trusted_root_alias(
    candidate: &Path,
    canonical: &Path,
    require_os_owned: bool,
) -> Option<PathBuf> {
    let normalized = lexical_normalize(candidate);
    let allowed = !require_os_owned || is_macos_private_alias(&normalized, canonical);
    (normalized != canonical && allowed).then_some(normalized)
}

#[cfg(any(unix, test))]
fn is_macos_private_alias(alias: &Path, canonical: &Path) -> bool {
    canonical
        .strip_prefix(Path::new(MACOS_PRIVATE_PREFIX))
        .is_ok_and(|tail| !tail.as_os_str().is_empty() && alias == Path::new("/").join(tail))
}

// --- Shared delete-program, path & symlink helpers ---

/// A single standalone simple command running a trusted delete program, with no NUL bytes, env
/// assignments, redirections, or dynamic program name.
struct StandaloneDelete<'a> {
    program: DeleteProgram,
    arguments: &'a [CommandArg],
}

impl<'a> StandaloneDelete<'a> {
    fn from_parsed(parsed: &'a ParsedCommand) -> Option<Self> {
        if parsed.source().contains('\0') {
            return None;
        }
        let cmd = parsed.single_simple_command()?;
        if !cmd.env_assignments.is_empty() || !cmd.redirects.is_empty() || cmd.program.is_dynamic()
        {
            return None;
        }
        Some(Self {
            program: DeleteProgram::from_trusted_program(cmd.program_name())?,
            arguments: &cmd.arguments,
        })
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DeleteProgram {
    Rm,
    Rmdir,
    Unlink,
}

impl DeleteProgram {
    fn from_trusted_program(program: &str) -> Option<Self> {
        let base = TRUSTED_BIN_PREFIXES
            .iter()
            .find_map(|prefix| program.strip_prefix(prefix))
            .unwrap_or(program);
        Self::from_name(base)
    }

    fn from_name(name: &str) -> Option<Self> {
        match name {
            "rm" => Some(Self::Rm),
            "rmdir" => Some(Self::Rmdir),
            "unlink" => Some(Self::Unlink),
            _ => None,
        }
    }

    fn parse_strict(self, arguments: &[CommandArg]) -> Option<ParsedCli<'_>> {
        match self {
            Self::Rm => RM_SPEC
                .parse(arguments)
                .filter(|parsed| !parsed.positionals().is_empty()),
            Self::Rmdir => RMDIR_SPEC
                .parse(arguments)
                .filter(|parsed| !parsed.positionals().is_empty()),
            Self::Unlink => Self::parse_unlink(arguments),
        }
    }

    /// Parses invocations whose operands the jj-tracked policy checks: `rm` with only
    /// [`RM_TRACKED_SPEC`] options, and `unlink`.
    fn parse_tracked(self, arguments: &[CommandArg]) -> Option<ParsedCli<'_>> {
        match self {
            Self::Rm => RM_TRACKED_SPEC
                .parse(arguments)
                .filter(|parsed| !parsed.positionals().is_empty()),
            Self::Rmdir => None,
            Self::Unlink => Self::parse_unlink(arguments),
        }
    }

    fn parse_unlink(arguments: &[CommandArg]) -> Option<ParsedCli<'_>> {
        UNLINK_SPEC.parse(arguments).filter(|parsed| {
            matches!(
                parsed.positionals(),
                [only] if only.expansion == WordExpansion::Static
            )
        })
    }
}

struct MatchedTmpRoot<'a> {
    canonical: &'a Path,
    tail: &'a Path,
}

fn match_tmp_root<'a>(
    normalized: &'a Path,
    allowed_tmp_roots: &'a [AllowedTmpRoot],
) -> Option<MatchedTmpRoot<'a>> {
    allowed_tmp_roots.iter().find_map(|root| {
        std::iter::once(root.canonical.as_path())
            .chain(root.aliases.iter().map(PathBuf::as_path))
            .find_map(|prefix| normalized.strip_prefix(prefix).ok())
            .map(|tail| MatchedTmpRoot {
                canonical: root.canonical.as_path(),
                tail,
            })
    })
}

fn has_no_symlink_components(root_canonical: &Path, tail: &Path, check_leaf: bool) -> bool {
    let components: Vec<_> = tail.components().collect();
    let walk_len = if check_leaf {
        components.len()
    } else {
        components.len().saturating_sub(1)
    };
    let mut current = root_canonical.to_path_buf();
    for component in components.into_iter().take(walk_len) {
        current.push(component.as_os_str());
        match std::fs::symlink_metadata(&current) {
            Ok(metadata) if metadata.file_type().is_symlink() => return false,
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return true,
            Err(_) => return false,
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use rstest::rstest;

    use super::*;

    const AUTO_ONLY: HookRmConfig = HookRmConfig {
        auto_approve_in_tmp: true,
        auto_approve_jj_tracked: false,
        force_ask_others: false,
    };
    const AUTO_AND_ASK: HookRmConfig = HookRmConfig {
        auto_approve_in_tmp: true,
        auto_approve_jj_tracked: false,
        force_ask_others: true,
    };
    const ASK_ONLY: HookRmConfig = HookRmConfig {
        auto_approve_in_tmp: false,
        auto_approve_jj_tracked: false,
        force_ask_others: true,
    };
    const JJ_AND_ASK: HookRmConfig = HookRmConfig {
        auto_approve_in_tmp: false,
        auto_approve_jj_tracked: true,
        force_ask_others: true,
    };

    fn shell_path(path: &Path) -> String {
        path.to_string_lossy().replace('\\', "/")
    }

    fn eval_with_roots(
        parsed: &ParsedCommand,
        relative_base_dir: Option<&Path>,
        sandbox_mode: SandboxMode,
        policy: HookRmConfig,
        roots: &[AllowedTmpRoot],
    ) -> PreToolDecision {
        evaluate_rm_policy_with(
            parsed,
            relative_base_dir,
            sandbox_mode,
            policy,
            || roots.to_vec(),
            |_| Err("jj-tracked approval is disabled in /tmp policy tests".to_owned()),
        )
    }

    fn test_root(dir: &Path) -> Vec<AllowedTmpRoot> {
        build_tmp_roots(dir, None)
    }

    fn force_ask() -> PreToolDecision {
        PreToolDecision::ForceAsk {
            reason: FORCE_ASK_REASON.to_owned(),
        }
    }

    #[rstest]
    #[case::posix_tmp("/tmp", true)]
    #[case::posix_tmp_subdir("/tmp/custom", true)]
    #[case::macos_tmp("/private/tmp", true)]
    #[case::macos_tmp_subdir("/private/tmp/work", true)]
    #[case::macos_user_temp("/private/var/folders/ab/cd123/T", true)]
    #[case::macos_user_temp_parent_rejected("/private/var/folders", false)]
    #[case::root_rejected("/", false)]
    #[case::var_tmp_rejected("/var/tmp", false)]
    #[case::home_rejected("/home/user", false)]
    #[case::tmp_prefix_sibling_rejected("/tmp_other", false)]
    fn test_is_os_owned_temp_dir(#[case] candidate: &str, #[case] expected: bool) {
        assert_eq!(is_os_owned_temp_dir(Path::new(candidate)), expected);
    }

    #[rstest]
    #[case::macos_tmp_alias("/tmp", "/private/tmp", true, Some("/tmp"))]
    #[case::macos_var_folders_alias(
        "/var/folders/ab/cd/T",
        "/private/var/folders/ab/cd/T",
        true,
        Some("/var/folders/ab/cd/T")
    )]
    #[case::untrusted_symlink_to_tmp_rejected("/home/user/link", "/tmp/sub", true, None)]
    #[case::untrusted_symlink_to_private_tmp_rejected(
        "/home/user/link",
        "/private/tmp",
        true,
        None
    )]
    #[case::private_root_rejected("/", "/private", true, None)]
    #[case::equal_os_owned_has_no_alias("/private/tmp", "/private/tmp", true, None)]
    #[case::primary_root_symlink_alias_allowed(
        "/tmp/alias",
        "/tmp/real",
        false,
        Some("/tmp/alias")
    )]
    #[case::primary_root_equal_has_no_alias("/tmp/real", "/tmp/real", false, None)]
    fn test_trusted_root_alias(
        #[case] candidate: &str,
        #[case] canonical: &str,
        #[case] require_os_owned: bool,
        #[case] expected: Option<&str>,
    ) {
        assert_eq!(
            trusted_root_alias(Path::new(candidate), Path::new(canonical), require_os_owned),
            expected.map(PathBuf::from)
        );
    }

    #[cfg(unix)]
    #[test]
    fn test_default_tmp_roots_and_evaluate_rm_policy_use_posix_tmp() {
        let roots = default_tmp_roots();
        let canonical_tmp = std::fs::canonicalize(POSIX_TMP_ROOT).unwrap();
        let temp_dir = tempfile::tempdir_in(POSIX_TMP_ROOT).unwrap();
        let in_tmp =
            ParsedCommand::new(&format!("rm -f {}/stage.txt", shell_path(temp_dir.path())));
        let outside = ParsedCommand::new("rm -f /workspace/keep.txt");

        assert!(roots.iter().any(|root| root.canonical == canonical_tmp));
        assert_eq!(
            evaluate_rm_policy(&in_tmp, None, SandboxMode::Sandboxed, AUTO_AND_ASK),
            PreToolDecision::AutoApprove
        );
        assert_eq!(
            evaluate_rm_policy(&outside, None, SandboxMode::Sandboxed, AUTO_AND_ASK),
            force_ask()
        );
    }

    #[cfg(unix)]
    #[test]
    fn test_build_tmp_roots_rejects_non_os_owned_extra_and_missing_paths() {
        let temp_dir = tempfile::tempdir_in(POSIX_TMP_ROOT).unwrap();
        let extra_sub = temp_dir.path().join("extra_sub");
        std::fs::create_dir(&extra_sub).unwrap();
        let missing = temp_dir.path().join("does_not_exist");

        let roots_with_root_extra = build_tmp_roots(temp_dir.path(), Some(Path::new("/")));
        let roots_with_os_extra = build_tmp_roots(temp_dir.path(), Some(&extra_sub));
        let roots_with_primary_root = build_tmp_roots(Path::new("/"), None);
        let roots_with_missing = build_tmp_roots(&missing, Some(&missing));

        assert_eq!(roots_with_root_extra.len(), 1);
        assert_eq!(roots_with_os_extra.len(), 2);
        assert_eq!(roots_with_primary_root.len(), 1);
        assert_eq!(roots_with_missing, Vec::<AllowedTmpRoot>::new());
    }

    #[cfg(unix)]
    #[test]
    fn test_push_tmp_root_deduplicates_aliases_for_same_canonical_root() {
        let temp_dir = tempfile::tempdir_in(POSIX_TMP_ROOT).unwrap();
        // Canonicalize the temp base so macOS `/tmp` -> `/private/tmp` does not pre-register
        // `real_root` itself as an alias before testing explicit symlink alias deduplication.
        let base = std::fs::canonicalize(temp_dir.path()).unwrap();
        let real_root = base.join("real");
        let alias_link = base.join("alias");
        std::fs::create_dir(&real_root).unwrap();
        std::os::unix::fs::symlink(&real_root, &alias_link).unwrap();

        let mut roots = build_tmp_roots(&real_root, None);
        push_tmp_root(&mut roots, &real_root, false);
        push_tmp_root(&mut roots, &alias_link, false);
        push_tmp_root(&mut roots, &alias_link, false);
        let from_alias = build_tmp_roots(&alias_link, None);

        assert_eq!(roots.len(), 1);
        assert_eq!(roots[0].aliases, vec![lexical_normalize(&alias_link)]);
        assert_eq!(from_alias[0].aliases, vec![lexical_normalize(&alias_link)]);
    }

    #[cfg(unix)]
    #[test]
    fn test_push_tmp_root_rejects_unrooted_and_parent_dir_candidates() {
        let temp_dir = tempfile::tempdir_in(POSIX_TMP_ROOT).unwrap();
        let real_sub = temp_dir.path().join("real_sub");
        let symlink_sub = temp_dir.path().join("symlink_sub");
        std::fs::create_dir(&real_sub).unwrap();
        std::os::unix::fs::symlink(&real_sub, &symlink_sub).unwrap();

        let mut roots = Vec::new();
        push_tmp_root(&mut roots, Path::new("relative/tmp"), true);
        push_tmp_root(&mut roots, &symlink_sub.join(".."), true);

        assert_eq!(roots, Vec::<AllowedTmpRoot>::new());
    }

    #[cfg(unix)]
    #[test]
    fn test_push_tmp_root_omits_untrusted_symlink_aliases_for_os_owned_extra() {
        let temp_dir = tempfile::tempdir_in(POSIX_TMP_ROOT).unwrap();
        let real_sub = temp_dir.path().join("real_sub");
        let symlink_sub = temp_dir.path().join("symlink_sub");
        std::fs::create_dir(&real_sub).unwrap();
        std::os::unix::fs::symlink(&real_sub, &symlink_sub).unwrap();

        let mut roots = Vec::new();
        push_tmp_root(&mut roots, &symlink_sub, true);
        push_tmp_root(&mut roots, &symlink_sub, true);

        assert_eq!(roots.len(), 1);
        assert_eq!(roots[0].aliases, Vec::<PathBuf>::new());
    }

    #[rstest]
    #[case::non_delete_skips_loader("ls /tmp/a", SandboxMode::Sandboxed, AUTO_AND_ASK, 0)]
    #[case::bypassed_sandbox_skips_loader("rm -f /tmp/a", SandboxMode::Bypassed, AUTO_AND_ASK, 0)]
    #[case::disabled_policy_skips_loader(
        "rm -f /tmp/a",
        SandboxMode::Sandboxed,
        HookRmConfig::default(),
        0
    )]
    #[case::untrusted_program_skips_loader(
        "./rm -f /tmp/a",
        SandboxMode::Sandboxed,
        AUTO_AND_ASK,
        0
    )]
    #[case::nul_byte_skips_loader("rm -f /tmp/\0a", SandboxMode::Sandboxed, AUTO_AND_ASK, 0)]
    #[case::syntactically_valid_rm_invokes_loader(
        "rm -f /tmp/a",
        SandboxMode::Sandboxed,
        AUTO_AND_ASK,
        1
    )]
    fn test_evaluate_rm_policy_loads_tmp_roots_lazily(
        #[case] command: &str,
        #[case] sandbox_mode: SandboxMode,
        #[case] policy: HookRmConfig,
        #[case] expected_loads: usize,
    ) {
        let loads = Cell::new(0usize);
        let parsed = ParsedCommand::new(command);
        let _ = evaluate_rm_policy_with(
            &parsed,
            None,
            sandbox_mode,
            policy,
            || {
                loads.set(loads.get() + 1);
                Vec::new()
            },
            |_| Err("jj-tracked approval is disabled in /tmp policy tests".to_owned()),
        );
        assert_eq!(loads.get(), expected_loads);
    }

    #[rstest]
    #[case::disabled_by_default(
        "rm -rf {root}/a",
        SandboxMode::Sandboxed,
        HookRmConfig::default(),
        PreToolDecision::NoObjection
    )]
    #[case::bypass_sandbox_not_auto_approved(
        "rm -rf {root}/a",
        SandboxMode::Bypassed,
        AUTO_ONLY,
        PreToolDecision::NoObjection
    )]
    #[case::bypass_sandbox_force_ask(
        "rm -rf {root}/a",
        SandboxMode::Bypassed,
        AUTO_AND_ASK,
        force_ask()
    )]
    #[case::ask_only_prompts_even_in_tmp(
        "rm -rf {root}/a",
        SandboxMode::Sandboxed,
        ASK_ONLY,
        force_ask()
    )]
    #[case::non_delete_command_is_no_objection(
        "ls {root}/a",
        SandboxMode::Sandboxed,
        AUTO_AND_ASK,
        PreToolDecision::NoObjection
    )]
    #[case::valid_syntax_echo_rm_argument_is_no_objection(
        "echo rm",
        SandboxMode::Sandboxed,
        AUTO_AND_ASK,
        PreToolDecision::NoObjection
    )]
    #[case::rm_static_file(
        "rm -f {root}/a.txt",
        SandboxMode::Sandboxed,
        AUTO_AND_ASK,
        PreToolDecision::AutoApprove
    )]
    #[case::rm_bin_qualified_binary(
        "/bin/rm -rfv --one-file-system {root}/build",
        SandboxMode::Sandboxed,
        AUTO_AND_ASK,
        PreToolDecision::AutoApprove
    )]
    #[case::rm_usr_bin_qualified_binary(
        "/usr/bin/rm -f {root}/a.txt",
        SandboxMode::Sandboxed,
        AUTO_AND_ASK,
        PreToolDecision::AutoApprove
    )]
    #[case::rm_dot_slash_untrusted_rejected(
        "./rm -f {root}/a",
        SandboxMode::Sandboxed,
        AUTO_AND_ASK,
        force_ask()
    )]
    #[case::rm_parent_rel_untrusted_rejected(
        "../evil/rm -f {root}/a",
        SandboxMode::Sandboxed,
        AUTO_AND_ASK,
        force_ask()
    )]
    #[case::rm_root_path_untrusted_rejected(
        "{root}/rm -f {root}/a",
        SandboxMode::Sandboxed,
        AUTO_AND_ASK,
        force_ask()
    )]
    #[case::rm_bin_subdir_untrusted_rejected(
        "/bin/sub/rm -f {root}/a",
        SandboxMode::Sandboxed,
        AUTO_AND_ASK,
        force_ask()
    )]
    #[case::rm_usr_local_bin_untrusted_rejected(
        "/usr/local/bin/rm -f {root}/a",
        SandboxMode::Sandboxed,
        AUTO_AND_ASK,
        force_ask()
    )]
    #[case::rm_trailing_slash_program_rejected(
        "rm/ -f {root}/a",
        SandboxMode::Sandboxed,
        AUTO_AND_ASK,
        force_ask()
    )]
    #[case::rm_all_allowed_flags(
        "rm -fdrRv --force --dir --recursive --verbose {root}/a {root}/b",
        SandboxMode::Sandboxed,
        AUTO_ONLY,
        PreToolDecision::AutoApprove
    )]
    #[case::rm_trailing_slash_on_real_dir(
        "rm -rf {root}/work/",
        SandboxMode::Sandboxed,
        AUTO_ONLY,
        PreToolDecision::AutoApprove
    )]
    #[case::rm_trailing_slash_on_nonexistent(
        "rm -rf {root}/missing/",
        SandboxMode::Sandboxed,
        AUTO_ONLY,
        PreToolDecision::AutoApprove
    )]
    #[case::rm_deep_nonexistent_ancestor(
        "rm -rf {root}/absent/b/c",
        SandboxMode::Sandboxed,
        AUTO_ONLY,
        PreToolDecision::AutoApprove
    )]
    #[case::rm_ansi_c_plain_literal_allowed(
        "rm -f {root}/$'plain.txt'",
        SandboxMode::Sandboxed,
        AUTO_ONLY,
        PreToolDecision::AutoApprove
    )]
    #[case::rm_ansi_c_escaped_parent_dir_rejected(
        r"rm -rf {root}/$'\x2e\x2e'/escape",
        SandboxMode::Sandboxed,
        AUTO_AND_ASK,
        force_ask()
    )]
    #[case::rm_ansi_c_escaped_slash_rejected(
        r"rm -rf {root}/a$'\x2f'b",
        SandboxMode::Sandboxed,
        AUTO_AND_ASK,
        force_ask()
    )]
    #[case::rm_ansi_c_escaped_flag_rejected(
        r"rm $'\x2d'i {root}/a",
        SandboxMode::Sandboxed,
        AUTO_AND_ASK,
        force_ask()
    )]
    #[case::rm_gettext_double_quoted_rejected(
        r#"rm -rf $"{root}/a""#,
        SandboxMode::Sandboxed,
        AUTO_AND_ASK,
        force_ask()
    )]
    #[case::rm_extglob_negation_rejected(
        "rm -rf {root}/work/!(keep)",
        SandboxMode::Sandboxed,
        AUTO_AND_ASK,
        force_ask()
    )]
    #[case::rm_extglob_quoted_paren_smuggling_rejected(
        "rm -rf {root}/a@('(');rm -rf /workspace #)",
        SandboxMode::Sandboxed,
        AUTO_AND_ASK,
        force_ask()
    )]
    #[case::rm_nul_byte_rejected(
        "rm -f {root}/\0x",
        SandboxMode::Sandboxed,
        AUTO_AND_ASK,
        force_ask()
    )]
    #[cfg_attr(
        unix,
        case::rm_leading_double_slash_rejected(
            "rm -f /{root}/a",
            SandboxMode::Sandboxed,
            AUTO_AND_ASK,
            force_ask()
        )
    )]
    #[cfg_attr(
        unix,
        case::rm_leading_triple_slash_allowed(
            "rm -f //{root}/a",
            SandboxMode::Sandboxed,
            AUTO_AND_ASK,
            PreToolDecision::AutoApprove
        )
    )]
    #[case::rm_prefixed_glob_in_root(
        "rm -rf {root}/cargo-mutants-*",
        SandboxMode::Sandboxed,
        AUTO_ONLY,
        PreToolDecision::AutoApprove
    )]
    #[case::rm_glob_in_subdir(
        "rm -rf {root}/work/*.tmp",
        SandboxMode::Sandboxed,
        AUTO_ONLY,
        PreToolDecision::AutoApprove
    )]
    #[cfg_attr(
        unix,
        case::rm_quoted_glob_in_parent_allowed(
            r#"rm -rf "{root}/dir*"/foo*"#,
            SandboxMode::Sandboxed,
            AUTO_ONLY,
            PreToolDecision::AutoApprove
        )
    )]
    #[case::rm_dotfile_prefix_glob_in_subdir(
        "rm -f {root}/work/.tmp_*",
        SandboxMode::Sandboxed,
        AUTO_ONLY,
        PreToolDecision::AutoApprove
    )]
    #[case::rm_double_dash_dash_prefixed_name(
        "rm -rf -- {root}/work/a -weird",
        SandboxMode::Sandboxed,
        AUTO_ONLY,
        PreToolDecision::AutoApprove
    )]
    #[case::rm_double_dash_relative_glob(
        "rm -rf -- *.tmp",
        SandboxMode::Sandboxed,
        AUTO_ONLY,
        PreToolDecision::AutoApprove
    )]
    #[case::rmdir_allowed_flags(
        "rmdir -v --ignore-fail-on-non-empty --verbose {root}/work/empty",
        SandboxMode::Sandboxed,
        AUTO_ONLY,
        PreToolDecision::AutoApprove
    )]
    #[case::rmdir_glob_allowed(
        "rmdir {root}/work/dir_*",
        SandboxMode::Sandboxed,
        AUTO_ONLY,
        PreToolDecision::AutoApprove
    )]
    #[case::unlink_single_static(
        "unlink {root}/work/file.txt",
        SandboxMode::Sandboxed,
        AUTO_ONLY,
        PreToolDecision::AutoApprove
    )]
    #[case::rm_root_itself_rejected(
        "rm -rf {root}",
        SandboxMode::Sandboxed,
        AUTO_AND_ASK,
        force_ask()
    )]
    #[case::rm_root_trailing_slash_rejected(
        "rm -rf {root}/",
        SandboxMode::Sandboxed,
        AUTO_AND_ASK,
        force_ask()
    )]
    #[case::rm_empty_operand_rejected(
        "rm -f ''",
        SandboxMode::Sandboxed,
        AUTO_AND_ASK,
        force_ask()
    )]
    #[case::rm_empty_operand_after_double_dash_rejected(
        "rm -f -- ''",
        SandboxMode::Sandboxed,
        AUTO_AND_ASK,
        force_ask()
    )]
    #[case::rm_no_operands_rejected("rm -rf", SandboxMode::Sandboxed, AUTO_AND_ASK, force_ask())]
    #[case::rmdir_no_operands_rejected(
        "rmdir -v",
        SandboxMode::Sandboxed,
        AUTO_AND_ASK,
        force_ask()
    )]
    #[case::rmdir_parents_flag_rejected(
        "rmdir -p {root}/work/a/b",
        SandboxMode::Sandboxed,
        AUTO_AND_ASK,
        force_ask()
    )]
    #[case::rmdir_trailing_flag_rejected(
        "rmdir {root}/work/a -v",
        SandboxMode::Sandboxed,
        AUTO_AND_ASK,
        force_ask()
    )]
    #[case::unlink_flag_rejected(
        "unlink -f {root}/a",
        SandboxMode::Sandboxed,
        AUTO_AND_ASK,
        force_ask()
    )]
    #[case::unlink_trailing_double_dash_rejected(
        "unlink {root}/a --",
        SandboxMode::Sandboxed,
        AUTO_AND_ASK,
        force_ask()
    )]
    #[case::unlink_two_operands_rejected(
        "unlink {root}/a {root}/b",
        SandboxMode::Sandboxed,
        AUTO_AND_ASK,
        force_ask()
    )]
    #[case::unlink_glob_after_double_dash_rejected(
        "unlink -- {root}/cargo-*",
        SandboxMode::Sandboxed,
        AUTO_AND_ASK,
        force_ask()
    )]
    #[case::rm_interactive_flag_rejected(
        "rm -i {root}/a",
        SandboxMode::Sandboxed,
        AUTO_AND_ASK,
        force_ask()
    )]
    #[case::rm_no_preserve_root_rejected(
        "rm -rf --no-preserve-root {root}/a",
        SandboxMode::Sandboxed,
        AUTO_AND_ASK,
        force_ask()
    )]
    #[case::rm_trailing_flag_bsd_gnu_rejected(
        "rm {root}/work/a -rf",
        SandboxMode::Sandboxed,
        AUTO_AND_ASK,
        force_ask()
    )]
    #[case::rm_trailing_interactive_gnu_rejected(
        "rm -rf {root}/work/a -i",
        SandboxMode::Sandboxed,
        AUTO_AND_ASK,
        force_ask()
    )]
    #[case::rm_trailing_double_dash_rejected(
        "rm -rf {root}/work/a -- -weird",
        SandboxMode::Sandboxed,
        AUTO_AND_ASK,
        force_ask()
    )]
    #[case::rm_trailing_unprefixed_glob_rejected(
        "rm -rf {root}/work/a *.tmp",
        SandboxMode::Sandboxed,
        AUTO_AND_ASK,
        force_ask()
    )]
    #[case::rm_unprefixed_glob_without_double_dash_rejected(
        "rm -rf *.tmp",
        SandboxMode::Sandboxed,
        AUTO_AND_ASK,
        force_ask()
    )]
    #[case::rm_single_dash_without_double_dash_rejected(
        "rm -rf -",
        SandboxMode::Sandboxed,
        AUTO_AND_ASK,
        force_ask()
    )]
    #[case::rm_parent_dir_component_rejected(
        "rm -rf {root}/work/../other",
        SandboxMode::Sandboxed,
        AUTO_AND_ASK,
        force_ask()
    )]
    #[case::rm_dot_operand_rejected("rm -rf .", SandboxMode::Sandboxed, AUTO_AND_ASK, force_ask())]
    #[case::rm_dot_slash_operand_rejected(
        "rm -rf ./",
        SandboxMode::Sandboxed,
        AUTO_AND_ASK,
        force_ask()
    )]
    #[case::rm_trailing_dot_component_rejected(
        "rm -rf {root}/work/.///",
        SandboxMode::Sandboxed,
        AUTO_AND_ASK,
        force_ask()
    )]
    #[case::rm_dynamic_operand_rejected(
        r#"rm -rf "{root}/$FILE""#,
        SandboxMode::Sandboxed,
        AUTO_AND_ASK,
        force_ask()
    )]
    #[case::rm_dynamic_after_double_dash_rejected(
        r#"rm -rf -- "{root}/$FILE""#,
        SandboxMode::Sandboxed,
        AUTO_AND_ASK,
        force_ask()
    )]
    #[case::rm_dynamic_program_rejected(
        r#""$RM" -rf {root}/a"#,
        SandboxMode::Sandboxed,
        AUTO_AND_ASK,
        PreToolDecision::NoObjection
    )]
    #[case::rm_dynamic_dir_prefix_program_rejected(
        r#""$DIR/rm" -rf {root}/a"#,
        SandboxMode::Sandboxed,
        AUTO_AND_ASK,
        PreToolDecision::NoObjection
    )]
    #[case::rm_env_assignment_rejected(
        "LC_ALL=C rm -rf {root}/a",
        SandboxMode::Sandboxed,
        AUTO_AND_ASK,
        force_ask()
    )]
    #[case::rm_redirect_rejected(
        "rm -rf {root}/a > {root}/log",
        SandboxMode::Sandboxed,
        AUTO_AND_ASK,
        force_ask()
    )]
    #[case::rm_compound_and_rejected(
        "cd {root} && rm -rf a",
        SandboxMode::Sandboxed,
        AUTO_AND_ASK,
        force_ask()
    )]
    #[case::rm_background_rejected(
        "rm -rf {root}/a &",
        SandboxMode::Sandboxed,
        AUTO_AND_ASK,
        force_ask()
    )]
    #[case::rm_redirect_only_proc_sub_rejected(
        "> /workspace/f < <(rm {root}/a)",
        SandboxMode::Sandboxed,
        AUTO_AND_ASK,
        force_ask()
    )]
    #[case::rm_mixed_outside_operand_rejected(
        "rm -rf {root}/a /workspace/b",
        SandboxMode::Sandboxed,
        AUTO_AND_ASK,
        force_ask()
    )]
    #[case::rm_glob_trailing_slash_rejected(
        "rm -rf {root}/work/*/",
        SandboxMode::Sandboxed,
        AUTO_AND_ASK,
        force_ask()
    )]
    #[case::rm_glob_in_parent_rejected(
        "rm -rf {root}/*/a",
        SandboxMode::Sandboxed,
        AUTO_AND_ASK,
        force_ask()
    )]
    #[case::rm_glob_in_parent_with_static_leaf_rejected(
        "rm -rf {root}/work/a*b/c",
        SandboxMode::Sandboxed,
        AUTO_AND_ASK,
        force_ask()
    )]
    #[case::rm_globstar_rejected(
        "rm -rf {root}/work/a**b",
        SandboxMode::Sandboxed,
        AUTO_AND_ASK,
        force_ask()
    )]
    #[case::rm_glob_dot_star_rejected(
        "rm -rf {root}/work/.*",
        SandboxMode::Sandboxed,
        AUTO_AND_ASK,
        force_ask()
    )]
    #[case::rm_glob_dot_question_rejected(
        "rm -rf {root}/work/.?",
        SandboxMode::Sandboxed,
        AUTO_AND_ASK,
        force_ask()
    )]
    #[case::rm_glob_quoted_dot_star_rejected(
        r#"rm -rf {root}/work/"."*"#,
        SandboxMode::Sandboxed,
        AUTO_AND_ASK,
        force_ask()
    )]
    #[case::rm_glob_dotdot_star_rejected(
        "rm -rf {root}/work/..*",
        SandboxMode::Sandboxed,
        AUTO_AND_ASK,
        force_ask()
    )]
    #[case::rm_glob_root_star_rejected(
        "rm -rf /*",
        SandboxMode::Sandboxed,
        AUTO_AND_ASK,
        force_ask()
    )]
    #[case::rm_glob_shared_root_star_rejected(
        "rm -rf {root}/*",
        SandboxMode::Sandboxed,
        AUTO_AND_ASK,
        force_ask()
    )]
    #[case::rm_glob_shared_root_quoted_prefix_star_rejected(
        r#"rm -rf "{root}/"*"#,
        SandboxMode::Sandboxed,
        AUTO_AND_ASK,
        force_ask()
    )]
    #[case::rm_glob_shared_root_dot_prefix_rejected(
        "rm -rf {root}/.hidden_*",
        SandboxMode::Sandboxed,
        AUTO_AND_ASK,
        force_ask()
    )]
    #[case::syntax_error_with_rm_token(
        r#"rm -rf "{root}/unterminated"#,
        SandboxMode::Sandboxed,
        AUTO_AND_ASK,
        force_ask()
    )]
    #[case::syntax_error_with_qualified_rm(
        r#"/bin/rm "{root}/unterminated"#,
        SandboxMode::Sandboxed,
        AUTO_AND_ASK,
        force_ask()
    )]
    #[case::syntax_error_with_rmdir_token(
        r#"rmdir "{root}/unterminated"#,
        SandboxMode::Sandboxed,
        AUTO_AND_ASK,
        force_ask()
    )]
    #[case::syntax_error_with_unlink_token(
        r#"unlink "{root}/unterminated"#,
        SandboxMode::Sandboxed,
        AUTO_AND_ASK,
        force_ask()
    )]
    #[case::syntax_error_with_hyphenated_rm_ignored(
        r#"echo rm-rf "unterminated"#,
        SandboxMode::Sandboxed,
        AUTO_AND_ASK,
        PreToolDecision::NoObjection
    )]
    #[case::syntax_error_with_underscored_rm_ignored(
        r#"echo my_rm "unterminated"#,
        SandboxMode::Sandboxed,
        AUTO_AND_ASK,
        PreToolDecision::NoObjection
    )]
    #[case::syntax_error_with_alphanumeric_rm_ignored(
        r#"echo rm2 "unterminated"#,
        SandboxMode::Sandboxed,
        AUTO_AND_ASK,
        PreToolDecision::NoObjection
    )]
    fn test_evaluate_rm_policy_cases(
        #[case] template: &str,
        #[case] sandbox_mode: SandboxMode,
        #[case] policy: HookRmConfig,
        #[case] expected: PreToolDecision,
    ) {
        let temp_dir = tempfile::tempdir().unwrap();
        let work_dir = temp_dir.path().join("work");
        std::fs::create_dir(&work_dir).unwrap();
        let command = template.replace("{root}", &shell_path(temp_dir.path()));
        let parsed = ParsedCommand::new(&command);
        let roots = test_root(temp_dir.path());

        let actual = eval_with_roots(&parsed, Some(&work_dir), sandbox_mode, policy, &roots);
        assert_eq!(actual, expected, "command: `{command}`");
    }

    #[rstest]
    #[case::relative_static_rejected_without_base_dir(
        "rm -f file.txt",
        false,
        PreToolDecision::NoObjection
    )]
    #[case::relative_glob_rejected_without_base_dir(
        "rm -f -- *.tmp",
        false,
        PreToolDecision::NoObjection
    )]
    #[case::relative_subdir_glob_rejected_without_base_dir(
        "rm -f sub/*.tmp",
        false,
        PreToolDecision::NoObjection
    )]
    #[case::absolute_static_still_allowed_without_base_dir(
        "rm -f {root}/work/file.txt",
        false,
        PreToolDecision::AutoApprove
    )]
    #[case::relative_static_allowed_with_base_dir(
        "rm -f file.txt",
        true,
        PreToolDecision::AutoApprove
    )]
    #[case::relative_subdir_glob_allowed_with_base_dir(
        "rm -f sub/*.tmp",
        true,
        PreToolDecision::AutoApprove
    )]
    fn test_missing_relative_base_dir_blocks_relative_operands(
        #[case] template: &str,
        #[case] provide_base_dir: bool,
        #[case] expected: PreToolDecision,
    ) {
        let temp_dir = tempfile::tempdir().unwrap();
        let work_dir = temp_dir.path().join("work");
        std::fs::create_dir_all(work_dir.join("sub")).unwrap();
        let command = template.replace("{root}", &shell_path(temp_dir.path()));
        let parsed = ParsedCommand::new(&command);
        let roots = test_root(temp_dir.path());
        let base_dir = provide_base_dir.then_some(work_dir.as_path());

        let actual = eval_with_roots(&parsed, base_dir, SandboxMode::Sandboxed, AUTO_ONLY, &roots);
        assert_eq!(actual, expected, "command: `{command}`");
    }

    #[test]
    fn test_unrooted_working_dir_rejects_relative_operands() {
        let temp_dir = tempfile::tempdir().unwrap();
        let roots = test_root(temp_dir.path());
        let static_parsed = ParsedCommand::new("rm -f file.txt");
        let glob_parsed = ParsedCommand::new("rm -f -- *.tmp");
        assert_eq!(
            eval_with_roots(
                &static_parsed,
                Some(Path::new("relative/dir")),
                SandboxMode::Sandboxed,
                AUTO_ONLY,
                &roots,
            ),
            PreToolDecision::NoObjection
        );
        assert_eq!(
            eval_with_roots(
                &glob_parsed,
                Some(Path::new("relative/dir")),
                SandboxMode::Sandboxed,
                AUTO_ONLY,
                &roots,
            ),
            PreToolDecision::NoObjection
        );
    }

    #[cfg(unix)]
    #[rstest]
    #[case::unlink_symlink_leaf_without_trailing_slash(
        "rm -f {alias}/link",
        PreToolDecision::AutoApprove
    )]
    #[case::trailing_slash_on_symlink_leaf_rejected(
        "rm -rf {alias}/link/",
        PreToolDecision::NoObjection
    )]
    #[case::ancestor_symlink_rejected("rm -rf {alias}/link/child", PreToolDecision::NoObjection)]
    #[case::glob_parent_symlink_rejected("rm -rf {alias}/link/*", PreToolDecision::NoObjection)]
    #[case::nested_glob_parent_symlink_rejected(
        "rm -rf {alias}/real/inner_link/*",
        PreToolDecision::NoObjection
    )]
    #[case::non_not_found_io_error_enotdir_fails_closed(
        "rm -rf {alias}/regular_file/sub/leaf",
        PreToolDecision::NoObjection
    )]
    #[case::alias_prefix_rebased_onto_canonical_root(
        "rm -rf {alias}/real/target.txt",
        PreToolDecision::AutoApprove
    )]
    #[case::canonical_prefix_also_matches(
        "rm -rf {canonical}/real/target.txt",
        PreToolDecision::AutoApprove
    )]
    #[case::relative_static_in_symlink_cwd_rejected("rm -f file.txt", PreToolDecision::NoObjection)]
    #[case::relative_glob_in_symlink_cwd_rejected("rm -f -- *.tmp", PreToolDecision::NoObjection)]
    fn test_symlink_and_alias_guards(#[case] template: &str, #[case] expected: PreToolDecision) {
        let outer = tempfile::tempdir().unwrap();
        let outside = outer.path().join("outside");
        let canonical_root = outer.path().join("canonical_tmp");
        let alias_root = outer.path().join("alias_tmp");
        let real_sub = canonical_root.join("real");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::create_dir_all(&real_sub).unwrap();
        std::fs::write(canonical_root.join("regular_file"), "data").unwrap();
        std::os::unix::fs::symlink(&outside, canonical_root.join("link")).unwrap();
        std::os::unix::fs::symlink(&outside, real_sub.join("inner_link")).unwrap();
        std::os::unix::fs::symlink(&canonical_root, &alias_root).unwrap();

        let roots = vec![AllowedTmpRoot {
            canonical: std::fs::canonicalize(&canonical_root).unwrap(),
            aliases: vec![lexical_normalize(&alias_root)],
        }];
        let command = template
            .replace("{alias}", &shell_path(&alias_root))
            .replace("{canonical}", &shell_path(&roots[0].canonical));
        let parsed = ParsedCommand::new(&command);
        let symlink_cwd = alias_root.join("link");

        let actual = eval_with_roots(
            &parsed,
            Some(&symlink_cwd),
            SandboxMode::Sandboxed,
            AUTO_ONLY,
            &roots,
        );
        assert_eq!(actual, expected, "command: `{command}`");
    }

    #[test]
    fn test_relative_glob_directly_inside_shared_root_is_rejected() {
        let temp_dir = tempfile::tempdir().unwrap();
        let roots = test_root(temp_dir.path());
        let parsed = ParsedCommand::new("rm -rf -- *.tmp");
        assert_eq!(
            eval_with_roots(
                &parsed,
                Some(temp_dir.path()),
                SandboxMode::Sandboxed,
                AUTO_ONLY,
                &roots,
            ),
            PreToolDecision::NoObjection
        );
    }

    // --- jj-tracked deletions ---

    /// A canonical workspace directory where `tracked.txt`, `other.txt`, and `real/inner.txt` are
    /// tracked; `untracked.txt` is not; `real/` is a directory that also holds an empty
    /// subdirectory and (on Unix) a tracked symlink; `mixed/` holds one tracked and one untracked
    /// file; `untracked_link_dir/` holds an untracked symlink; `dir_link` and `stale_link` link to
    /// `real/`; `file_link` links to `tracked.txt`; and `escape` links to a directory outside the
    /// workspace holding `secret.txt`, whose parent holds an untracked `tracked.txt`. The fake jj
    /// also reports `real`, `file_link`, a tracked file named `-f`, and (as a stale snapshot would)
    /// paths beneath `stale_link` and `escape/secret.txt` as tracked, so only the policy's own
    /// guards can reject them. Commands name the workspace by `command_root`, its uncanonicalized
    /// path as an agent would type it; the fake reports entries under the canonical `root`.
    struct TrackedWorkspace {
        _temp_dir: tempfile::TempDir,
        _outside_dir: tempfile::TempDir,
        root: PathBuf,
        command_root: String,
        tracked: HashSet<PathBuf>,
    }

    fn tracked_workspace() -> TrackedWorkspace {
        let temp_dir = tempfile::tempdir().unwrap();
        let outside_dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(temp_dir.path()).unwrap();
        let outside = std::fs::canonicalize(outside_dir.path()).unwrap();
        std::fs::create_dir_all(root.join("real/empty")).unwrap();
        std::fs::create_dir(root.join("mixed")).unwrap();
        std::fs::create_dir(root.join("untracked_link_dir")).unwrap();
        std::fs::create_dir(outside.join("deep")).unwrap();
        std::fs::write(root.join("tracked.txt"), "data").unwrap();
        std::fs::write(root.join("other.txt"), "data").unwrap();
        std::fs::write(root.join("untracked.txt"), "data").unwrap();
        std::fs::write(root.join("real/inner.txt"), "data").unwrap();
        std::fs::write(root.join("mixed/tracked.txt"), "data").unwrap();
        std::fs::write(root.join("mixed/untracked.txt"), "data").unwrap();
        std::fs::write(root.join("-f"), "data").unwrap();
        std::fs::write(outside.join("tracked.txt"), "secret").unwrap();
        std::fs::write(outside.join("deep/secret.txt"), "secret").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(root.join("real"), root.join("dir_link")).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(root.join("real"), root.join("stale_link")).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(root.join("tracked.txt"), root.join("file_link")).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(outside.join("deep"), root.join("escape")).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink("inner.txt", root.join("real/inner_link")).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink("../tracked.txt", root.join("untracked_link_dir/link")).unwrap();
        let tracked = HashSet::from([
            root.join("tracked.txt"),
            root.join("other.txt"),
            root.join("real/inner.txt"),
            root.join("real/inner_link"),
            root.join("real"),
            root.join("mixed/tracked.txt"),
            root.join("file_link"),
            root.join("stale_link/inner.txt"),
            root.join("stale_link/inner_link"),
            root.join("escape/secret.txt"),
            root.join("-f"),
        ]);
        TrackedWorkspace {
            command_root: shell_path(temp_dir.path()),
            _temp_dir: temp_dir,
            _outside_dir: outside_dir,
            root,
            tracked,
        }
    }

    /// Fakes `tracked_files`: the tracked entries at or beneath any queried path.
    fn fake_tracked_files(workspace: &TrackedWorkspace, paths: &[PathBuf]) -> HashSet<PathBuf> {
        workspace
            .tracked
            .iter()
            .filter(|entry| paths.iter().any(|path| entry.starts_with(path)))
            .cloned()
            .collect()
    }

    fn eval_tracked(
        workspace: &TrackedWorkspace,
        template: &str,
        sandbox_mode: SandboxMode,
        policy: HookRmConfig,
    ) -> PreToolDecision {
        let command = template.replace("{root}", &workspace.command_root);
        evaluate_rm_policy_with(
            &ParsedCommand::new(&command),
            Some(&workspace.root),
            sandbox_mode,
            policy,
            Vec::new,
            |paths| Ok(fake_tracked_files(workspace, paths)),
        )
    }

    #[rstest]
    #[case::tracked_file("rm {root}/tracked.txt", PreToolDecision::AutoApprove)]
    #[case::several_tracked_files_with_file_flags(
        "rm -fv {root}/tracked.txt {root}/other.txt",
        PreToolDecision::AutoApprove
    )]
    #[case::long_file_flags(
        "rm --force --verbose {root}/tracked.txt",
        PreToolDecision::AutoApprove
    )]
    #[case::flag_after_operand("rm {root}/tracked.txt -f", force_ask())]
    #[case::relative_tracked_file("rm tracked.txt", PreToolDecision::AutoApprove)]
    #[case::dot_slash_tracked_file("rm ./tracked.txt", PreToolDecision::AutoApprove)]
    #[case::inner_dot_component("rm {root}/real/./inner.txt", PreToolDecision::AutoApprove)]
    #[case::tracked_file_after_double_dash("rm -- tracked.txt", PreToolDecision::AutoApprove)]
    #[case::unlink_tracked_file("unlink {root}/tracked.txt", PreToolDecision::AutoApprove)]
    #[case::untracked_file("rm {root}/untracked.txt", force_ask())]
    #[case::one_untracked_among_tracked("rm {root}/tracked.txt {root}/untracked.txt", force_ask())]
    #[case::missing_file("rm -f {root}/missing.txt", force_ask())]
    #[case::recursive_flag_on_tracked_file(
        "rm -r {root}/tracked.txt",
        PreToolDecision::AutoApprove
    )]
    #[case::directory_operand_without_recursive_flag(
        "rm {root}/real",
        PreToolDecision::AutoApprove
    )]
    #[case::trailing_slash("rm {root}/tracked.txt/", force_ask())]
    #[case::rmdir("rmdir {root}/real", force_ask())]
    #[case::tracked_tree("rm -r {root}/real", PreToolDecision::AutoApprove)]
    #[case::tracked_tree_with_trailing_slash("rm -rf {root}/real/", PreToolDecision::AutoApprove)]
    #[case::tracked_tree_and_file_with_long_flags(
        "rm --recursive --verbose {root}/real {root}/tracked.txt",
        PreToolDecision::AutoApprove
    )]
    #[case::tree_with_untracked_file("rm -R {root}/mixed", force_ask())]
    #[case::tracked_tree_among_untracked_tree("rm -r {root}/real {root}/mixed", force_ask())]
    #[case::workspace_root_tree("rm -rf {root}", force_ask())]
    #[case::filesystem_root("rm -rf /", force_ask())]
    #[case::current_directory_component("rm -r {root}/real/.", force_ask())]
    #[case::tree_without_tracked_files("rm -r {root}/real/empty", force_ask())]
    #[case::empty_directory_flag("rm -d {root}/real/empty", force_ask())]
    #[case::glob_operand("rm {root}/*.txt", force_ask())]
    #[case::dynamic_operand("rm \"$TARGET\"", force_ask())]
    #[case::decoded_ansi_c_operand_after_double_dash(
        "rm -- $'{root}/tracked\\x2etxt'",
        force_ask()
    )]
    #[case::decoded_ansi_c_operand_naming_tracked_file("rm $'{root}/tracked\\x2etxt'", force_ask())]
    #[case::empty_operand("rm ''", force_ask())]
    #[case::chained_command("rm {root}/tracked.txt && true", force_ask())]
    fn test_jj_tracked_policy_cases(#[case] template: &str, #[case] expected: PreToolDecision) {
        let workspace = tracked_workspace();
        let actual = eval_tracked(&workspace, template, SandboxMode::Sandboxed, JJ_AND_ASK);
        assert_eq!(actual, expected, "command: `{template}`");
    }

    #[cfg(unix)]
    #[rstest]
    #[case::tracked_file_through_parent_symlink(
        "rm {root}/dir_link/inner.txt",
        PreToolDecision::AutoApprove
    )]
    #[case::symlink_leaf_to_tracked_file("rm {root}/file_link", force_ask())]
    #[case::recursive_symlink_leaf_to_tracked_tree("rm -r {root}/stale_link", force_ask())]
    #[case::recursive_symlink_with_trailing_slash("rm -r {root}/stale_link/", force_ask())]
    #[case::stale_tracked_path_through_symlink_leaving_workspace(
        "rm {root}/escape/secret.txt",
        force_ask()
    )]
    #[case::tree_with_untracked_symlink("rm -r {root}/untracked_link_dir", force_ask())]
    #[case::parent_dir_through_symlink_escapes_workspace(
        "rm {root}/escape/../tracked.txt",
        force_ask()
    )]
    #[case::relative_parent_dir_through_symlink("rm escape/../tracked.txt", force_ask())]
    fn test_jj_tracked_policy_resolves_parent_symlinks_but_not_leaf_symlinks(
        #[case] template: &str,
        #[case] expected: PreToolDecision,
    ) {
        let workspace = tracked_workspace();
        let actual = eval_tracked(&workspace, template, SandboxMode::Sandboxed, JJ_AND_ASK);
        assert_eq!(actual, expected, "command: `{template}`");
    }

    #[rstest]
    #[case::bypassed_sandbox(SandboxMode::Bypassed, JJ_AND_ASK)]
    #[case::policy_disabled(SandboxMode::Sandboxed, ASK_ONLY)]
    fn test_jj_tracked_policy_requires_sandbox_and_opt_in(
        #[case] sandbox_mode: SandboxMode,
        #[case] policy: HookRmConfig,
    ) {
        let workspace = tracked_workspace();
        let actual = eval_tracked(&workspace, "rm {root}/tracked.txt", sandbox_mode, policy);
        assert_eq!(actual, force_ask());
    }

    #[test]
    fn test_jj_tracked_policy_fails_closed_when_query_fails() {
        let workspace = tracked_workspace();
        let command = format!("rm {}/tracked.txt", workspace.command_root);

        let actual = evaluate_rm_policy_with(
            &ParsedCommand::new(&command),
            None,
            SandboxMode::Sandboxed,
            JJ_AND_ASK,
            Vec::new,
            |_| Err("jj failed".to_owned()),
        );

        assert_eq!(actual, force_ask());
    }

    #[rstest]
    #[case::tracked_candidate_queries("rm {root}/tracked.txt", 1)]
    #[case::recursive_candidate_queries("rm -r {root}/real", 1)]
    #[case::missing_directory_skips_query("rm -r {root}/missing_dir", 0)]
    #[case::empty_directory_flag_skips_query("rm -d {root}/real/empty", 0)]
    #[case::missing_file_skips_query("rm {root}/missing.txt", 0)]
    #[case::non_delete_skips_query("ls {root}/tracked.txt", 0)]
    fn test_jj_tracked_policy_queries_jj_only_for_candidate_deletions(
        #[case] template: &str,
        #[case] expected_queries: usize,
    ) {
        let workspace = tracked_workspace();
        let command = template.replace("{root}", &workspace.command_root);
        let queries = Cell::new(0usize);

        let _ = evaluate_rm_policy_with(
            &ParsedCommand::new(&command),
            None,
            SandboxMode::Sandboxed,
            JJ_AND_ASK,
            Vec::new,
            |_| {
                queries.set(queries.get() + 1);
                Ok(HashSet::new())
            },
        );

        assert_eq!(queries.get(), expected_queries);
    }

    #[test]
    fn test_jj_tracked_policy_rejects_empty_operand_in_fully_tracked_working_directory() {
        let workspace = tracked_workspace();
        let fully_tracked_dir = workspace.root.join("real");

        let actual = evaluate_rm_policy_with(
            &ParsedCommand::new("rm -r -- ''"),
            Some(&fully_tracked_dir),
            SandboxMode::Sandboxed,
            JJ_AND_ASK,
            Vec::new,
            |paths| Ok(fake_tracked_files(&workspace, paths)),
        );

        assert_eq!(actual, force_ask());
    }

    #[rstest]
    #[case::limit_covers_every_entry(2, true)]
    #[case::limit_one_short(1, false)]
    fn test_tree_walk_keeps_the_prompt_beyond_the_entry_limit(
        #[case] max_entries: usize,
        #[case] expected: bool,
    ) {
        let temp_dir = tempfile::tempdir().unwrap();
        let first = temp_dir.path().join("a.txt");
        let second = temp_dir.path().join("b.txt");
        std::fs::write(&first, "data").unwrap();
        std::fs::write(&second, "data").unwrap();
        let tracked = HashSet::from([first, second]);

        assert_eq!(
            tree_is_fully_tracked(temp_dir.path(), &tracked, max_entries),
            expected
        );
    }
}

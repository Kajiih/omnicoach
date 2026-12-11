//! Read-only Jujutsu (`jj`) repository state query client and per-run memoization cache.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::OsStr;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};

use serde::Deserialize;

const COMMIT_SUMMARY_JSONL_TEMPLATE: &str = concat!(
    r#""{\"change_id\":" ++ json(change_id.short(8))"#,
    r#" ++ ",\"description\":" ++ json(description)"#,
    r#" ++ ",\"conflict\":" ++ json(self.conflict())"#,
    r#" ++ ",\"divergent\":" ++ json(self.divergent())"#,
    r#" ++ ",\"in_other_workspace\":" ++ json(!self.immutable() && (self.contained_in("::(working_copies() ~ present(@))") || self.working_copies().len() > 1))"#,
    // Compatibility with `jj <= 0.46`: `WorkspaceRef::current_workspace()` was added in `jj 0.47.0`.
    // When two workspaces share `@`, `in_other_workspace` still flags it while `other_workspaces`
    // degrades to `[]`. Switch back to `working_copies().filter(|w| !w.current_workspace())` once
    // minimum supported `jj` is `>= 0.47`.
    r#" ++ ",\"other_workspaces\":" ++ if(self.current_working_copy(), "[]", json(self.working_copies().map(|w| w.name())))"#,
    r#" ++ "}\n""#,
);

const MAX_QUERIED_REVISIONS: &str = "256";

const WORKSPACE_MARKER_DIR: &str = ".jj";

type RevisionQueryResult = Result<Vec<CommitSummary>, String>;
type RevisionQueryCache = HashMap<(PathBuf, String), RevisionQueryResult>;

/// Summary of a single Jujutsu commit returned by a read-only `jj log` query.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CommitSummary {
    /// Short 8-character change ID (`change_id.short(8)`).
    pub change_id: String,
    /// Commit description text.
    pub description: String,
    /// Whether the revision currently has unresolved conflicts (`self.conflict()`).
    pub conflict: bool,
    /// Whether multiple visible commits share this change ID (`self.divergent()`).
    pub divergent: bool,
    /// Whether this commit is mutable and checked out by or an ancestor of another workspace's `@`.
    pub in_other_workspace: bool,
    /// Names of Jujutsu workspaces whose working-copy commit is this commit, or empty when this
    /// commit is the current workspace's `@` (for compatibility with `jj <= 0.46`).
    pub other_workspaces: Vec<String>,
}

/// Interface for read-only Jujutsu revision queries.
pub trait JjClient {
    /// Evaluates `revset` in `repo_dir` with `--ignore-working-copy` and returns up to the 256 most
    /// recent matching commits.
    ///
    /// # Errors
    ///
    /// Returns an error if the VCS client fails to spawn `jj` or evaluate `revset`.
    fn query_revisions(&self, repo_dir: &Path, revset: &str) -> Result<Vec<CommitSummary>, String>;
}

/// Command-line client executing read-only `jj log` subprocesses.
#[derive(Debug, Clone, Copy, Default)]
pub struct JjCliClient;

impl JjClient for JjCliClient {
    fn query_revisions(&self, repo_dir: &Path, revset: &str) -> Result<Vec<CommitSummary>, String> {
        let existing_directory = existing_working_directory(repo_dir)
            .ok_or_else(|| format!("working directory does not exist: {}", repo_dir.display()))?;
        let stdout = run_read_only_jj(
            existing_directory,
            &["log"],
            COMMIT_SUMMARY_JSONL_TEMPLATE,
            [
                "--no-graph",
                "--limit",
                MAX_QUERIED_REVISIONS,
                &format!("-r={revset}"),
            ],
        )?;
        parse_commit_summaries_jsonl(&stdout)
    }
}

/// Returns the files tracked in the working-copy commit (`@`) of their jj workspace that lie at or
/// beneath any of `paths`, as recorded by the workspace's last snapshot.
///
/// `paths` must be absolute, without symlinked parent directories; a file path yields itself when
/// tracked, and a directory path yields every tracked file beneath it. A path contributes nothing
/// when no ancestor directory holds a `.jj` workspace marker, or when its workspace-relative path
/// cannot be written as a jj fileset string (non-UTF-8, `"`, `\`, or control characters). Each
/// workspace is queried with one read-only `jj file list --ignore-working-copy`, so the query never
/// snapshots the working copy.
///
/// # Errors
///
/// Returns an error if `jj` fails to spawn or exits unsuccessfully.
pub fn tracked_files(paths: &[PathBuf]) -> Result<HashSet<PathBuf>, String> {
    let mut repo_paths_by_workspace: BTreeMap<&Path, Vec<String>> = BTreeMap::new();
    for path in paths {
        if let Some(workspace_root) = enclosing_workspace_root(path)
            && let Some(repo_path) = workspace_relative_fileset_path(path, workspace_root)
        {
            repo_paths_by_workspace
                .entry(workspace_root)
                .or_default()
                .push(repo_path);
        }
    }

    let mut tracked = HashSet::new();
    for (workspace_root, repo_paths) in repo_paths_by_workspace {
        let listed =
            list_tracked_repo_paths(workspace_root, repo_paths.iter().map(String::as_str))?;
        tracked.extend(
            listed
                .iter()
                .map(|repo_path| workspace_root.join(repo_path)),
        );
    }
    Ok(tracked)
}

/// Per-command-lint memoization wrapper around [`JjClient`] deduplicating `(repo_dir, revset)`
/// queries across rules evaluated in the same run.
pub struct CachedJjSession<'a> {
    client: &'a dyn JjClient,
    cache: RefCell<RevisionQueryCache>,
}

impl<'a> CachedJjSession<'a> {
    /// Wraps `client` with an empty query cache.
    #[must_use]
    pub fn new(client: &'a dyn JjClient) -> Self {
        Self {
            client,
            cache: RefCell::new(HashMap::new()),
        }
    }

    /// Queries `(repo_dir, revset)`, returning a cached result if already evaluated in this session.
    ///
    /// # Errors
    ///
    /// Returns the underlying [`JjClient::query_revisions`] error on failure.
    pub fn query_revisions(&self, repo_dir: &Path, revset: &str) -> RevisionQueryResult {
        let key = (repo_dir.to_path_buf(), revset.to_owned());
        if let Some(cached) = self.cache.borrow().get(&key) {
            return cached.clone();
        }
        let fetched = self.client.query_revisions(repo_dir, revset);
        self.cache.borrow_mut().insert(key, fetched.clone());
        fetched
    }
}

fn existing_working_directory(directory: &Path) -> Option<&Path> {
    directory
        .ancestors()
        .find(|ancestor| !ancestor.as_os_str().is_empty() && ancestor.is_dir())
}

fn parse_commit_summaries_jsonl(stdout: &[u8]) -> Result<Vec<CommitSummary>, String> {
    let text = std::str::from_utf8(stdout).map_err(|error| error.to_string())?;
    text.lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str::<CommitSummary>(line).map_err(|error| error.to_string()))
        .collect()
}

/// Returns the nearest ancestor of `path` holding a `.jj` workspace marker directory, matching how
/// `jj` itself discovers the workspace of its working directory.
fn enclosing_workspace_root(path: &Path) -> Option<&Path> {
    path.ancestors()
        .skip(1)
        .find(|dir| dir.join(WORKSPACE_MARKER_DIR).is_dir())
}

/// Converts `path` to the `/`-separated workspace-relative path that `jj` prints and that a
/// double-quoted fileset string literal can hold without escapes.
fn workspace_relative_fileset_path(path: &Path, workspace_root: &Path) -> Option<String> {
    let segments = path
        .strip_prefix(workspace_root)
        .ok()?
        .components()
        .map(|component| match component {
            Component::Normal(segment) => segment.to_str(),
            _ => None,
        })
        .collect::<Option<Vec<&str>>>()?;
    let repo_path = segments.join("/");
    let is_literal_safe = !repo_path.is_empty()
        && !repo_path
            .chars()
            .any(|character| matches!(character, '"' | '\\') || character.is_control());
    is_literal_safe.then_some(repo_path)
}

fn list_tracked_repo_paths<'a>(
    workspace_root: &Path,
    repo_paths: impl Iterator<Item = &'a str>,
) -> Result<HashSet<String>, String> {
    // `root:` matches the path itself and everything beneath it, so one pattern serves both file
    // and directory paths.
    let fileset_args = repo_paths.map(|repo_path| format!("root:\"{repo_path}\""));
    let stdout = run_read_only_jj(
        workspace_root,
        &["file", "list"],
        // NUL-terminated, because paths may contain newlines; splitting on lines would turn one
        // tracked path into several fake ones.
        r#"path ++ "\0""#,
        ["-r", "@", "--"]
            .map(str::to_owned)
            .into_iter()
            .chain(fileset_args),
    )?;
    let text = String::from_utf8(stdout).map_err(|error| error.to_string())?;
    Ok(text.split_terminator('\0').map(str::to_owned).collect())
}

/// Runs `jj <subcommand> --no-pager --color=never --ignore-working-copy -T <template> <args>` in
/// `working_dir` and returns its stdout. `--ignore-working-copy` keeps the query read-only: it
/// reads the last snapshot instead of snapshotting the working copy.
fn run_read_only_jj(
    working_dir: &Path,
    subcommand: &[&str],
    template: &str,
    args: impl IntoIterator<Item = impl AsRef<OsStr>>,
) -> Result<Vec<u8>, String> {
    let output = Command::new("jj")
        .stdin(Stdio::null())
        .current_dir(working_dir)
        .args(subcommand)
        .args([
            "--no-pager",
            "--color=never",
            "--ignore-working-copy",
            "-T",
            template,
        ])
        .args(args)
        .output()
        .map_err(|error| error.to_string())?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).to_string());
    }
    Ok(output.stdout)
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;

    struct CountingClient {
        calls: Cell<usize>,
    }

    impl JjClient for CountingClient {
        fn query_revisions(
            &self,
            repo_dir: &Path,
            revset: &str,
        ) -> Result<Vec<CommitSummary>, String> {
            self.calls.set(self.calls.get() + 1);
            if revset == "missing" {
                return Err("unknown revision".to_owned());
            }
            Ok(vec![CommitSummary {
                change_id: format!("{}:{revset}", repo_dir.display()),
                ..CommitSummary::default()
            }])
        }
    }

    #[rstest::rstest]
    #[case::empty_stdout(b"", vec![])]
    #[case::multiple_commits(
        indoc::indoc! {br#"
            {"change_id":"kpqxywon","description":"feat: title\n\nbody with \"quotes\"","conflict":false,"divergent":true,"in_other_workspace":false,"other_workspaces":[]}
            {"change_id":"zyultkup","description":"","conflict":true,"divergent":false,"in_other_workspace":true,"other_workspaces":["agent-a","review-b"]}
        "#},
        vec![
            CommitSummary {
                change_id: "kpqxywon".to_owned(),
                description: indoc::indoc! {r#"
                    feat: title

                    body with "quotes""#}
                .to_owned(),
                conflict: false,
                divergent: true,
                in_other_workspace: false,
                other_workspaces: Vec::new(),
            },
            CommitSummary {
                change_id: "zyultkup".to_owned(),
                description: String::new(),
                conflict: true,
                divergent: false,
                in_other_workspace: true,
                other_workspaces: vec!["agent-a".to_owned(), "review-b".to_owned()],
            },
        ]
    )]
    fn test_parse_commit_summaries_jsonl(
        #[case] raw_stdout: &[u8],
        #[case] expected: Vec<CommitSummary>,
    ) {
        let parsed = parse_commit_summaries_jsonl(raw_stdout).expect("valid JSONL");
        assert_eq!(parsed, expected);
    }

    #[rstest::rstest]
    #[case::malformed_json(b"{not-json}\n")]
    #[case::missing_required_field(br#"{"change_id":"kpqxywon"}"#)]
    #[case::missing_other_workspaces(br#"{"change_id":"kpqxywon","description":"","conflict":false,"divergent":false,"in_other_workspace":false}"#)]
    #[case::unknown_field(br#"{"change_id":"kpqxywon","description":"","conflict":false,"divergent":false,"in_other_workspace":false,"other_workspaces":[],"extra":1}"#)]
    fn test_parse_commit_summaries_jsonl_rejects_invalid_records(#[case] raw_stdout: &[u8]) {
        assert!(parse_commit_summaries_jsonl(raw_stdout).is_err());
    }

    #[test]
    fn test_cached_jj_session_deduplicates_identical_repo_and_revset() {
        let backing = CountingClient {
            calls: Cell::new(0),
        };
        let session = CachedJjSession::new(&backing);

        let first = session.query_revisions(Path::new("/ws1"), "@").unwrap();
        let duplicate = session.query_revisions(Path::new("/ws1"), "@").unwrap();
        let other_repo = session.query_revisions(Path::new("/ws2"), "@").unwrap();
        let other_rev = session.query_revisions(Path::new("/ws1"), "@-").unwrap();

        assert_eq!(first, duplicate);
        assert_eq!(other_repo[0].change_id, "/ws2:@");
        assert_eq!(other_rev[0].change_id, "/ws1:@-");
        assert_eq!(backing.calls.get(), 3);
    }

    #[test]
    fn test_cached_jj_session_memoizes_query_errors() {
        let backing = CountingClient {
            calls: Cell::new(0),
        };
        let session = CachedJjSession::new(&backing);

        let first_error = session.query_revisions(Path::new("/ws1"), "missing");
        let second_error = session.query_revisions(Path::new("/ws1"), "missing");

        assert!(first_error.is_err());
        assert_eq!(first_error, second_error);
        assert_eq!(backing.calls.get(), 1);
    }

    #[test]
    fn test_jj_cli_client_queries_real_repo_and_ancestor_of_uncreated_subdir() {
        let temp_repo = init_temp_jj_repo();
        let nested_uncreated = temp_repo.path().join("uncreated_subdir");

        let direct_summaries = JjCliClient
            .query_revisions(temp_repo.path(), "@")
            .expect("repo root resolves");
        let nested_summaries = JjCliClient
            .query_revisions(&nested_uncreated, "@")
            .expect("ancestor repo directory resolves");

        assert_eq!(direct_summaries.len(), 1);
        assert_eq!(direct_summaries[0].change_id.len(), 8);
        assert_eq!(nested_summaries, direct_summaries);
    }

    #[test]
    fn test_jj_cli_client_reports_other_workspace_names_on_descendant_working_copies() {
        let (_parent, main_ws) = init_multi_workspace_jj_repo("agent-ws");
        let base = JjCliClient
            .query_revisions(&main_ws, "@-")
            .expect("base resolves");
        let current = JjCliClient
            .query_revisions(&main_ws, "@")
            .expect("current working copy resolves");
        let descendant_revset =
            super::super::revset::descendant_working_copies_revset(&base[0].change_id)
                .expect("change id is valid");
        let working_copy_commits = JjCliClient
            .query_revisions(&main_ws, &descendant_revset)
            .expect("working copies resolve");
        let other_names: Vec<&str> = working_copy_commits
            .iter()
            .flat_map(|commit| commit.other_workspaces.iter().map(String::as_str))
            .collect();

        assert!(base[0].in_other_workspace);
        assert_eq!(base[0].other_workspaces, Vec::<String>::new());
        assert_eq!(current[0].other_workspaces, Vec::<String>::new());
        assert_eq!(other_names, vec!["agent-ws"]);
    }

    #[test]
    fn test_jj_cli_client_returns_error_on_unknown_revision_or_missing_directory() {
        let temp_repo = init_temp_jj_repo();

        let bad_rev_result = JjCliClient.query_revisions(temp_repo.path(), "nonexistent_rev_xyz");
        let missing_dir_result =
            JjCliClient.query_revisions(Path::new("nonexistent_relative_root_xyz"), "@");
        let empty_dir_result = JjCliClient.query_revisions(Path::new(""), "@");

        assert!(bad_rev_result.is_err());
        assert!(missing_dir_result.is_err());
        assert!(empty_dir_result.is_err());
    }

    fn init_temp_jj_repo() -> tempfile::TempDir {
        let temp_repo = tempfile::tempdir().unwrap();
        run_isolated_jj(
            temp_repo.path(),
            &[
                "git",
                "init",
                "--config",
                "user.name=\"Test\"",
                "--config",
                "user.email=\"test@example.com\"",
            ],
        );
        temp_repo
    }

    fn init_multi_workspace_jj_repo(secondary_name: &str) -> (tempfile::TempDir, PathBuf) {
        let parent = tempfile::tempdir().unwrap();
        let main_ws = parent.path().join("main_ws");
        let secondary_ws = parent.path().join("secondary_ws");
        std::fs::create_dir(&main_ws).unwrap();
        run_isolated_jj(
            &main_ws,
            &[
                "git",
                "init",
                "--config",
                "user.name=\"Test\"",
                "--config",
                "user.email=\"test@example.com\"",
            ],
        );
        std::fs::write(main_ws.join("shared.txt"), "base\n").unwrap();
        run_isolated_jj(&main_ws, &["commit", "-m", "feat: shared base"]);
        run_isolated_jj(
            &main_ws,
            &[
                "workspace",
                "add",
                "-r",
                "@-",
                "--name",
                secondary_name,
                secondary_ws.to_str().unwrap(),
            ],
        );
        (parent, main_ws)
    }

    fn run_isolated_jj(repo_dir: &Path, args: &[&str]) {
        let isolated_xdg = repo_dir.join(".isolated_xdg");
        let status = Command::new("jj")
            .args(args)
            .env("XDG_CONFIG_HOME", &isolated_xdg)
            .stdin(Stdio::null())
            .current_dir(repo_dir)
            .output()
            .expect("jj runs")
            .status;
        assert!(status.success());
    }

    /// A snapshotted jj workspace holding one file of each tracking state. On Unix, `exotic/`
    /// also holds names Windows forbids: a tracked file whose name contains a newline followed by
    /// `ignored.txt`, the repo-relative path of an ignored file, and a tracked file whose name
    /// contains `"`.
    struct TrackingFixture {
        _repo: tempfile::TempDir,
        tracked: PathBuf,
        nested: PathBuf,
        ignored: PathBuf,
        created_after_snapshot: PathBuf,
        #[cfg(unix)]
        newline_named: PathBuf,
        #[cfg(unix)]
        quote_named: PathBuf,
    }

    fn snapshotted_tracking_fixture() -> TrackingFixture {
        let repo = init_temp_jj_repo();
        let root = std::fs::canonicalize(repo.path()).unwrap();
        let fixture = TrackingFixture {
            tracked: root.join("tracked.txt"),
            nested: root.join("nested/inner.txt"),
            ignored: root.join("ignored.txt"),
            created_after_snapshot: root.join("fresh.txt"),
            #[cfg(unix)]
            newline_named: root.join("exotic/evil\nignored.txt"),
            #[cfg(unix)]
            quote_named: root.join("exotic/say \"hi\".txt"),
            _repo: repo,
        };
        std::fs::create_dir(root.join("nested")).unwrap();
        std::fs::write(root.join(".gitignore"), "ignored.txt\n.isolated_xdg/\n").unwrap();
        for file in [&fixture.tracked, &fixture.nested, &fixture.ignored] {
            std::fs::write(file, "content\n").unwrap();
        }
        #[cfg(unix)]
        {
            std::fs::create_dir(root.join("exotic")).unwrap();
            for file in [&fixture.newline_named, &fixture.quote_named] {
                std::fs::write(file, "content\n").unwrap();
            }
        }
        run_isolated_jj(&root, &["status"]);
        std::fs::write(&fixture.created_after_snapshot, "content\n").unwrap();
        fixture
    }

    #[test]
    fn test_tracked_files_lists_only_files_recorded_in_working_copy_snapshot() {
        let fixture = snapshotted_tracking_fixture();
        let outside_workspace = tempfile::tempdir().unwrap().path().join("outside.txt");

        let listed = tracked_files(&[
            fixture.tracked.clone(),
            fixture.nested.clone(),
            fixture.ignored,
            fixture.created_after_snapshot,
            outside_workspace,
        ])
        .expect("jj file list succeeds");

        assert_eq!(listed, HashSet::from([fixture.tracked, fixture.nested]));
    }

    #[test]
    fn test_tracked_files_lists_tracked_files_beneath_a_directory() {
        let fixture = snapshotted_tracking_fixture();
        let nested_dir = fixture.nested.parent().unwrap().to_path_buf();

        let listed = tracked_files(&[nested_dir]).expect("jj file list succeeds");

        assert_eq!(listed, HashSet::from([fixture.nested]));
    }

    #[cfg(unix)]
    #[test]
    fn test_tracked_files_skips_paths_unquotable_in_filesets() {
        let fixture = snapshotted_tracking_fixture();

        let listed = tracked_files(&[fixture.quote_named]).expect("jj file list succeeds");

        assert_eq!(listed, HashSet::new());
    }

    #[cfg(unix)]
    #[test]
    fn test_tracked_files_lists_newline_and_quote_named_files_beneath_a_directory_intact() {
        let fixture = snapshotted_tracking_fixture();
        let exotic_dir = fixture.newline_named.parent().unwrap().to_path_buf();

        let listed = tracked_files(&[exotic_dir]).expect("jj file list succeeds");

        assert_eq!(
            listed,
            HashSet::from([fixture.newline_named, fixture.quote_named])
        );
    }

    #[test]
    fn test_tracked_files_reports_jj_failure_for_invalid_workspace_marker() {
        let temp_dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(temp_dir.path().join(WORKSPACE_MARKER_DIR)).unwrap();
        let file = temp_dir.path().join("file.txt");
        std::fs::write(&file, "content\n").unwrap();

        assert!(tracked_files(&[file]).is_err());
    }
}

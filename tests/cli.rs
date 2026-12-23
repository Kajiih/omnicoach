//! End-to-end command-line interface integration tests.

// Workaround for rust-lang/rust-clippy#13981 so clippy.toml `allow-*-in-tests` applies to the whole file.
#![cfg(test)]

use assert_cmd::Command;
use indoc::{formatdoc, indoc};
use std::fs;

fn create_temp_file(file_name: &str, content: &str) -> tempfile::TempDir {
    let temp_dir = tempfile::tempdir().unwrap();
    fs::write(temp_dir.path().join(file_name), content).unwrap();
    temp_dir
}

fn setup_temp_jj_repo() -> tempfile::TempDir {
    // Ensure jj binary is installed and executable
    let jj_check = std::process::Command::new("jj")
        .arg("--version")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();

    assert!(
        matches!(jj_check, Ok(status) if status.success()),
        "Error: Jujutsu CLI ('jj') is not installed or not in PATH.\n\
         Please install Jujutsu to run VCS-related integration tests."
    );

    let temp = tempfile::tempdir().unwrap();

    let xdg_config_home = isolated_xdg_config_home();

    // Initialize temporary repository with test user identity so the initial working-copy
    // commit is authored by the test user before repo config is written.
    let init_output = std::process::Command::new("jj")
        .args([
            "git",
            "init",
            "--config",
            "user.name=\"Test User\"",
            "--config",
            "user.email=\"test@example.com\"",
        ])
        .env("XDG_CONFIG_HOME", xdg_config_home)
        .current_dir(temp.path())
        .output()
        .expect("failed to run jj git init");
    assert!(init_output.status.success(), "jj git init failed");

    for (key, value) in [
        ("user.name", "Test User"),
        ("user.email", "test@example.com"),
    ] {
        let output = std::process::Command::new("jj")
            .args(["config", "set", "--repo", key, value])
            .env("XDG_CONFIG_HOME", xdg_config_home)
            .current_dir(temp.path())
            .output()
            .expect("failed to set jj repo config");
        assert!(output.status.success());
    }

    temp
}

const BIN_NAME: &str = "omnicoach";

fn isolated_xdg_config_home() -> &'static std::path::Path {
    static CELL: std::sync::OnceLock<tempfile::TempDir> = std::sync::OnceLock::new();
    CELL.get_or_init(|| tempfile::tempdir().expect("create hermetic test config dir"))
        .path()
}

struct CliOutput {
    code: i32,
    stdout: String,
    stderr: String,
}

fn run_cli_output_with_config_home(
    args: &[&str],
    current_dir: Option<&std::path::Path>,
    config_home: &std::path::Path,
) -> CliOutput {
    let mut command = Command::cargo_bin(BIN_NAME).unwrap();
    command.args(args).env("XDG_CONFIG_HOME", config_home);
    if let Some(dir) = current_dir {
        command.current_dir(dir);
    }
    let output = command.output().unwrap();
    CliOutput {
        code: output.status.code().unwrap_or(-1),
        stdout: String::from_utf8(output.stdout)
            .unwrap()
            .replace("\r\n", "\n"),
        stderr: String::from_utf8(output.stderr)
            .unwrap()
            .replace("\r\n", "\n"),
    }
}

fn run_cli_output(args: &[&str], current_dir: &std::path::Path) -> CliOutput {
    run_cli_output_with_config_home(args, Some(current_dir), isolated_xdg_config_home())
}

fn run_cli(args: &[&str], current_dir: Option<&std::path::Path>) -> String {
    let output = run_cli_output_with_config_home(args, current_dir, isolated_xdg_config_home());
    let combined = formatdoc! {"
        --- exit code ---
        {}
        --- stdout ---
        {}
        --- stderr ---
        {}",
        output.code,
        output.stdout,
        output.stderr
    };

    // Normalize .exe binary suffix in Usage output
    combined.replace(
        &format!("{BIN_NAME}{}", std::env::consts::EXE_SUFFIX),
        BIN_NAME,
    )
}

fn run_hook_stdin_with_config_home(
    event_arg: &str,
    stdin_payload: &str,
    current_dir: Option<&std::path::Path>,
    config_home: &std::path::Path,
) -> String {
    let mut command = Command::cargo_bin(BIN_NAME).unwrap();
    command
        .args(["hook", "antigravity", event_arg])
        .env("XDG_CONFIG_HOME", config_home)
        .write_stdin(stdin_payload);
    if let Some(dir) = current_dir {
        command.current_dir(dir);
    }
    let output = command.output().unwrap();
    assert!(
        output.status.success(),
        "omnicoach hook failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

fn run_hook_stdin(
    event_arg: &str,
    stdin_payload: &str,
    current_dir: Option<&std::path::Path>,
) -> String {
    run_hook_stdin_with_config_home(
        event_arg,
        stdin_payload,
        current_dir,
        isolated_xdg_config_home(),
    )
}

fn run_pre_tool_use_hook(
    cwd: &std::path::Path,
    artifact_dir: Option<&std::path::Path>,
    tool_name: &str,
    tool_args: &serde_json::Value,
) -> String {
    let payload = serde_json::json!({
        "workspacePaths": [cwd],
        "artifactDirectoryPath": artifact_dir.unwrap_or_else(|| std::path::Path::new("")),
        "toolCall": {
            "name": tool_name,
            "args": tool_args,
        },
    })
    .to_string();
    run_hook_stdin("pre-tool-use", &payload, Some(cwd))
}

fn run_pre_invocation_hook(cwd: &std::path::Path, artifact_dir: &std::path::Path) -> String {
    let payload = serde_json::json!({
        "workspacePaths": [cwd],
        "artifactDirectoryPath": artifact_dir,
    })
    .to_string();
    run_hook_stdin("pre-invocation", &payload, Some(cwd))
}

#[test]
fn test_code_lint_help_flag() {
    let output = run_cli(&["--help"], None);
    insta::assert_snapshot!(output);
}

#[test]
fn test_code_lint_no_violations() {
    let clean_code = indoc! {r"
        def calculate_sum(num1, num2):
            return num1 + num2
    "};
    let temp_dir = create_temp_file("test.py", clean_code);
    let output = run_cli(&["code", "test.py"], Some(temp_dir.path()));
    insta::assert_snapshot!(output);
}

#[test]
fn test_code_lint_with_violations() {
    let violating_code = indoc! {r"
        def outer():
            def inner():
                pass
    "};
    let temp_dir = create_temp_file("test.py", violating_code);
    let output = run_cli(&["code", "test.py"], Some(temp_dir.path()));
    insta::assert_snapshot!(output);
}

#[test]
fn test_code_lint_invalid_config() {
    let temp_dir = tempfile::tempdir().unwrap();
    fs::write(
        temp_dir
            .path()
            .join(omnicoach::code_lint::project::CONFIG_FILE_NAME),
        "select = [invalid syntax]",
    )
    .unwrap();
    let output = run_cli(&[], Some(temp_dir.path()));
    insta::assert_snapshot!(output);
}

#[rstest::rstest]
#[case::list_rules(&["--list-rules"], "list_rules")]
#[case::list_tags(&["--list-tags"], "list_tags")]
#[case::tag_typo(&["--list-rules", "--tag", "tesing"], "tag_typo")]
#[case::tag_without_list(&["--tag", "testing"], "tag_without_list")]
#[case::explain(&["--explain", "sleep-in-tests"], "explain_sleep_in_tests")]
#[case::explain_typo(&["command", "--explain", "sleep-in-test"], "explain_typo")]
#[case::format_typo(&["code", "--format", "jsno", "."], "format_typo")]
#[case::command_lint_needs_cmd(&["command"], "command_lint_needs_cmd")]
fn test_discovery_and_cli_errors(#[case] args: &[&str], #[case] snapshot: &str) {
    let output = run_cli(args, None);
    insta::assert_snapshot!(snapshot, output.replace(BIN_NAME, "<binary>"));
}

/// Top-level and subcommand discovery flags serve the same rule catalog.
#[rstest::rstest]
#[case::list_rules(&["--list-rules"])]
#[case::list_tags(&["--list-tags"])]
#[case::explain(&["--explain", "edit-of-described-commit"])]
fn test_discovery_is_identical_across_subcommands(#[case] args: &[&str]) {
    let top_level = run_cli(args, None);
    let code_args: Vec<&str> = std::iter::once("code")
        .chain(args.iter().copied())
        .collect();
    let command_args: Vec<&str> = std::iter::once("command")
        .chain(args.iter().copied())
        .collect();
    let architecture_args: Vec<&str> = std::iter::once("arch")
        .chain(args.iter().copied())
        .collect();
    let code_lint = run_cli(&code_args, None);
    let command_lint = run_cli(&command_args, None);
    let architecture_lint = run_cli(&architecture_args, None);
    assert!(top_level.contains("--- exit code ---\n0\n"), "{top_level}");
    assert_eq!(top_level, code_lint);
    assert_eq!(top_level, command_lint);
    assert_eq!(top_level, architecture_lint);
}

// TODO: We are repeating setup, like
// .env("XDG_CONFIG_HOME", isolated_xdg_config_home())
// a lot, is it normal and ricr?
#[test]
fn test_command_lint_described_commit_blocked() {
    let temp_repo = setup_temp_jj_repo();

    let describe_output = std::process::Command::new("jj")
        .args(["describe", "-m", "wip commit"])
        .env("XDG_CONFIG_HOME", isolated_xdg_config_home())
        .current_dir(temp_repo.path())
        .output()
        .expect("failed to describe commit");
    let output = run_cli(&["command", "--cmd", "jj edit @"], Some(temp_repo.path()));

    assert!(describe_output.status.success());
    insta::assert_snapshot!(output);
}

#[test]
fn test_command_lint_empty_commit_allowed() {
    let temp_repo = setup_temp_jj_repo();
    let output = run_cli(&["command", "--cmd", "jj edit @"], Some(temp_repo.path()));
    insta::assert_snapshot!(output);
}

#[test]
fn test_code_lint_diff_flag_jj() {
    let temp_repo = setup_temp_jj_repo();
    let repo_path = temp_repo.path();

    // 1. Create a file with a violation
    let violating_code_1 = indoc! {r"
        def outer():
            def inner():
                pass
    "};
    let file_path = repo_path.join("test.py");
    fs::write(&file_path, violating_code_1).unwrap();

    // 2. Commit it to draft state by creating a new change on top of it
    let new_output = std::process::Command::new("jj")
        .arg("new")
        .env("XDG_CONFIG_HOME", isolated_xdg_config_home())
        .current_dir(repo_path)
        .output()
        .expect("failed to run jj new");

    // 3. Now the first violation is in parent `@-`.
    // Let's add a second violation in the working copy `@`
    let violating_code_2 = indoc! {r"
        def outer():
            def inner():
                pass
        def hello():
            def world():
                pass
    "};
    fs::write(&file_path, violating_code_2).unwrap();

    // 4. Run full linter (should report BOTH violations: `inner` and `world`)
    let output_full = run_cli(&["code", "test.py"], Some(repo_path));

    // 5. Run with --diff-rev @- (compares @ relative to parent @-)
    // It should ONLY report `world` because `inner` was already in the parent commit!
    let output_diff = run_cli(&["code", "--diff-rev", "@-", "test.py"], Some(repo_path));

    assert!(new_output.status.success());
    insta::assert_snapshot!("full_baseline", output_full);
    insta::assert_snapshot!("diff_only", output_diff);
}

#[cfg(unix)]
#[test]
fn test_code_lint_diff_rev_unifies_symlink_alias_targets_and_ignores() {
    use std::os::unix::fs::symlink;

    let temp_repo = setup_temp_jj_repo();
    let real_repo = temp_repo.path().join("repo");
    let link_repo = temp_repo.path().join("link_repo");
    fs::create_dir_all(real_repo.join("ignored")).unwrap();
    fs::create_dir_all(real_repo.join("checked")).unwrap();
    fs::write(
        real_repo.join(".omnicoach.toml"),
        indoc! {r#"
            select = ["single-letter-name"]

            [per-file-ignores]
            "ignored/**" = ["single-letter-name"]
        "#},
    )
    .unwrap();
    let new_output = std::process::Command::new("jj")
        .arg("new")
        .env("XDG_CONFIG_HOME", isolated_xdg_config_home())
        .current_dir(temp_repo.path())
        .output()
        .expect("failed to run jj new");

    fs::write(real_repo.join("ignored/skip.py"), "k = 1\n").unwrap();
    fs::write(real_repo.join("checked/keep.py"), "k = 1\n").unwrap();
    symlink(&real_repo, &link_repo).unwrap();

    let output = run_cli_output(
        &[
            "code",
            "--diff-rev",
            "@-",
            link_repo.join("ignored/skip.py").to_str().unwrap(),
            link_repo.join("checked/keep.py").to_str().unwrap(),
        ],
        &real_repo,
    );
    assert!(new_output.status.success());
    assert_eq!(
        output.code, 1,
        "stdout: {}\nstderr: {}",
        output.stdout, output.stderr
    );
    assert!(
        output.stdout.contains("checked/keep.py:1:1:"),
        "{}",
        output.stdout
    );
    assert!(
        !output.stdout.contains("ignored/skip.py"),
        "{}",
        output.stdout
    );
}

#[test]
fn test_code_lint_non_existent_file_fails() {
    let output = run_cli(&["code", "non_existent_file.rs"], None);
    assert!(output.contains("Path does not exist: non_existent_file.rs"));
    assert!(output.contains("exit code ---\n2"));
}

#[test]
fn test_code_lint_unreadable_file_reports_error_and_lints_the_rest() {
    let temp_dir = tempfile::tempdir().unwrap();
    fs::write(temp_dir.path().join("latin1.py"), b"name = '\xe9'\n").unwrap();
    fs::write(
        temp_dir.path().join("nested.py"),
        indoc! {r"
            def outer():
                def inner():
                    pass
        "},
    )
    .unwrap();

    let output = run_cli(&["code", "latin1.py", "nested.py"], Some(temp_dir.path()));

    assert!(output.contains("exit code ---\n2"), "{output}");
    assert!(output.contains("nested.py:2:"), "{output}");
    assert!(
        output.contains("Error: Failed to read file 'latin1.py'"),
        "{output}"
    );
}

#[rstest::rstest]
#[case::complex_revset("immutable()..")]
#[case::range_revset("@-..@")]
fn test_code_lint_diff_revset_jj(#[case] revset: &str) {
    let temp_repo = setup_temp_jj_repo();
    let repo_path = temp_repo.path();

    let violating_code = indoc! {r"
        def outer():
            def inner():
                pass
    "};
    let file_path = repo_path.join("test.py");
    fs::write(&file_path, violating_code).unwrap();

    let output = run_cli(&["code", "--diff-rev", revset, "test.py"], Some(repo_path));
    assert!(output.contains("Function `inner` is defined inside another function."));
}

#[test]
fn test_self_dogfooding_code_lint() {
    let manifest_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let output = Command::cargo_bin(BIN_NAME)
        .unwrap()
        .args(["code", "."])
        .env("XDG_CONFIG_HOME", isolated_xdg_config_home())
        .current_dir(&manifest_dir)
        .output()
        .expect("failed to execute omnicoach on workspace");

    assert!(
        output.status.success(),
        "omnicoach reported violations on its own repository:\n{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn test_code_lint_json_format_deterministic() {
    let violating_code = indoc! {r"
        def outer():
            def inner():
                pass
    "};
    let temp_dir = create_temp_file("test.py", violating_code);
    let output = run_cli(
        &["code", "--format", "json", "test.py"],
        Some(temp_dir.path()),
    );
    insta::assert_snapshot!(output);
}

/// `suppressed-exception` defaults to `require-explanation` and `nested-function` to `ban`, so
/// only the `suppressed-exception` finding carries the explanation hint.
const EXPLANATION_HINT_CODE: &str = indoc! {r"
    import contextlib

    def outer():
        def inner():
            pass
        with contextlib.suppress(OSError):
            inner()
"};

#[rstest::rstest]
#[case::plain("plain")]
#[case::json("json")]
fn test_code_lint_explanation_hint(#[case] format: &str) {
    let temp_dir = create_temp_file("test.py", EXPLANATION_HINT_CODE);
    let output = run_cli(
        &["code", "--format", format, "test.py"],
        Some(temp_dir.path()),
    );
    insta::assert_snapshot!(format!("explanation_hint_{format}"), output);
}

#[test]
fn test_cli_config_override_and_missing_file_error() {
    let temp_dir = create_temp_file(
        "test.py",
        indoc! {r"
            def outer():
                def inner():
                    pass
        "},
    );
    fs::write(
        temp_dir.path().join("custom.toml"),
        "ignore = [\"nested-function\"]\n",
    )
    .unwrap();
    let custom_output = run_cli(
        &["--config", "custom.toml", "code", "test.py"],
        Some(temp_dir.path()),
    );
    let missing_output = run_cli(
        &["--config", "missing.toml", "code", "test.py"],
        Some(temp_dir.path()),
    );

    assert!(
        custom_output.contains("--- exit code ---\n0\n"),
        "{custom_output}"
    );
    assert!(
        custom_output.contains("All checks passed!"),
        "{custom_output}"
    );
    assert!(
        missing_output.contains("--- exit code ---\n2\n"),
        "{missing_output}"
    );
    assert!(
        missing_output.contains("failed to read `missing.toml`"),
        "{missing_output}"
    );
}

#[test]
fn test_cli_select_and_ignore_override_toml_and_explain() {
    let temp_dir = create_temp_file(
        "test.py",
        indoc! {r"
            def outer():
                def inner():
                    pass
        "},
    );
    fs::write(
        temp_dir
            .path()
            .join(omnicoach::code_lint::project::CONFIG_FILE_NAME),
        "select = [\"nested-function\"]\n",
    )
    .unwrap();
    let ignored_output = run_cli(
        &["code", "--ignore", "nested-function", "test.py"],
        Some(temp_dir.path()),
    );
    let selected_other_output = run_cli(
        &["code", "--select", "testing", "test.py"],
        Some(temp_dir.path()),
    );
    let explain_output = run_cli(
        &[
            "--select",
            "testing",
            "--ignore",
            "sleep-in-tests",
            "--explain",
            "sleep-in-tests",
        ],
        Some(temp_dir.path()),
    );

    assert!(
        ignored_output.contains("--- exit code ---\n0\n"),
        "{ignored_output}"
    );
    assert!(
        selected_other_output.contains("--- exit code ---\n0\n"),
        "{selected_other_output}"
    );
    assert!(
        explain_output.contains("Status: disabled by `ignore = [\"sleep-in-tests\"]`"),
        "{explain_output}"
    );
}

#[test]
fn test_selector_without_effect_is_warned_about_on_stderr() {
    let temp_dir = create_temp_file("test.py", "VALUE = 1\n");
    fs::write(
        temp_dir
            .path()
            .join(omnicoach::code_lint::project::CONFIG_FILE_NAME),
        "select = [\"testing\", \"test-timing\"]\n",
    )
    .unwrap();
    let output = run_cli(&["code", "test.py"], Some(temp_dir.path()));

    assert!(
        output.contains(
            "--- stderr ---\nWarning: `test-timing` in `select` changes no rule's outcome; \
             remove it\n"
        ),
        "{output}"
    );
}

#[test]
fn test_graph_single_file_and_no_signatures() {
    let source = indoc! {r"
        pub fn run(limit: usize) -> usize {
            helper(limit)
        }

        fn helper(value: usize) -> usize {
            value + 1
        }
    "};
    let temp_dir = create_temp_file("sample.rs", source);
    let default_output = run_cli(&["graph", "sample.rs"], Some(temp_dir.path()));
    let compact_output = run_cli(
        &["graph", "--no-signatures", "sample.rs"],
        Some(temp_dir.path()),
    );

    assert!(
        default_output.contains("[ALPHA — experimental, under active investigation & design;"),
        "{default_output}"
    );
    assert!(
        default_output.contains("pub fn run(limit: usize) -> usize"),
        "{default_output}"
    );
    assert!(
        compact_output.contains("- [L1] pub fn run (sample.rs:1..3, roots=[run])"),
        "{compact_output}"
    );
}

#[test]
fn test_graph_project_depth_levels_and_declared_components() {
    let temp_dir = tempfile::tempdir().unwrap();
    let src_dir = temp_dir.path().join("src");
    fs::create_dir_all(&src_dir).unwrap();
    fs::write(
        temp_dir.path().join("Cargo.toml"),
        indoc! {r#"
            [package]
            name = "demo"
            version = "0.1.0"
        "#},
    )
    .unwrap();
    fs::write(
        src_dir.join("lib.rs"),
        indoc! {r"
            mod api;
            mod architecture;
            mod core;
        "},
    )
    .unwrap();
    fs::write(
        src_dir.join("architecture.rs"),
        indoc! {r"
            define_architecture! {
                Core => [],
                Api => [Core],
            }
        "},
    )
    .unwrap();
    fs::write(
        src_dir.join("api.rs"),
        indoc! {r"
            use crate::core::compute;
            pub fn serve() -> usize {
                compute()
            }
        "},
    )
    .unwrap();
    fs::write(
        src_dir.join("core.rs"),
        indoc! {r"
            pub fn compute() -> usize {
                helper()
            }
            fn helper() -> usize {
                1
            }
        "},
    )
    .unwrap();

    let module_output = run_cli(&["graph", "--depth", "module", "."], Some(temp_dir.path()));
    let public_output = run_cli(&["graph", "--depth", "public", "."], Some(temp_dir.path()));

    assert!(
        module_output.contains("## Component [L1] Api (depends_on=[Core])"),
        "{module_output}"
    );
    assert!(
        module_output.contains("## Component [L0] Core (depends_on=[])"),
        "{module_output}"
    );
    assert!(
        public_output.contains("pub fn compute() -> usize"),
        "{public_output}"
    );
    assert!(!public_output.contains("fn helper()"), "{public_output}");
}

#[test]
fn test_hook_pre_tool_use_allows_safe_command_and_denies_described_commit_edit() {
    let temp_repo = setup_temp_jj_repo();
    let repo_dir = temp_repo.path();
    let describe_output = std::process::Command::new("jj")
        .args(["describe", "-m", "feat: described working copy"])
        .env("XDG_CONFIG_HOME", isolated_xdg_config_home())
        .current_dir(repo_dir)
        .output()
        .unwrap();

    let safe_stdout = run_pre_tool_use_hook(
        repo_dir,
        None,
        "run_command",
        &serde_json::json!({ "CommandLine": "jj status" }),
    );
    let edit_stdout = run_pre_tool_use_hook(
        repo_dir,
        None,
        "run_command",
        &serde_json::json!({ "CommandLine": "jj edit @" }),
    );

    assert!(describe_output.status.success());
    assert_eq!(safe_stdout.trim(), "");
    assert!(
        edit_stdout.contains(r#"{"decision":"deny","reason":"#),
        "{edit_stdout}"
    );
    assert!(
        edit_stdout.contains("edit-of-described-commit"),
        "{edit_stdout}"
    );
}

#[test]
fn test_hook_queues_code_lint_warning_and_drains_on_pre_invocation() {
    let temp_dir = tempfile::tempdir().unwrap();
    let artifact_dir = temp_dir.path().join("artifacts");
    let target_file = temp_dir.path().join("sample.rs");
    let bad_rust_code = indoc! {"
        pub fn compute() -> i32 {
            let err = 1;
            err
        }
    "};

    let write_stdout = run_pre_tool_use_hook(
        temp_dir.path(),
        Some(&artifact_dir),
        "write_file",
        &serde_json::json!({
            "Path": target_file,
            "Content": bad_rust_code,
        }),
    );
    let first_invoke_stdout = run_pre_invocation_hook(temp_dir.path(), &artifact_dir);
    let second_invoke_stdout = run_pre_invocation_hook(temp_dir.path(), &artifact_dir);

    let required_snippets = [
        "abbreviated-name",
        "Rationale:",
        "Suggestion:",
        "omni:ignore [<rule>] -- <reason>",
        "omnicoach --explain <rule>",
    ];
    let missing_snippets: Vec<&str> = required_snippets
        .into_iter()
        .filter(|snippet| !first_invoke_stdout.contains(snippet))
        .collect();

    assert_eq!(write_stdout.trim(), "");
    assert_eq!(
        missing_snippets,
        Vec::<&str>::new(),
        "{first_invoke_stdout}"
    );
    assert_eq!(second_invoke_stdout.trim(), "");
}

#[test]
fn test_hook_fails_open_on_malformed_stdin() {
    let malformed_stdout = run_hook_stdin("pre-tool-use", "not valid json", None);
    assert_eq!(malformed_stdout.trim(), "");
}

#[test]
fn test_hook_resolves_workspace_paths_when_current_dir_differs() {
    let temp_repo = setup_temp_jj_repo();
    let repo_dir = temp_repo.path();
    let unrelated_dir = tempfile::tempdir().unwrap();

    let describe_output = std::process::Command::new("jj")
        .args(["describe", "-m", "feat: described working copy"])
        .env("XDG_CONFIG_HOME", isolated_xdg_config_home())
        .current_dir(repo_dir)
        .output()
        .unwrap();

    let payload = serde_json::json!({
        "workspacePaths": [repo_dir],
        "artifactDirectoryPath": "",
        "toolCall": {
            "name": "run_command",
            "args": {
                "CommandLine": "jj edit @"
            }
        }
    })
    .to_string();

    let edit_stdout = run_hook_stdin("pre-tool-use", &payload, Some(unrelated_dir.path()));

    assert!(describe_output.status.success());
    assert!(
        edit_stdout.contains(r#"{"decision":"deny","reason":"#),
        "{edit_stdout}"
    );
    assert!(
        edit_stdout.contains("edit-of-described-commit"),
        "{edit_stdout}"
    );
}

#[test]
fn test_global_config_fallback_for_code_and_repo_precedence() {
    let temp_dir = tempfile::tempdir().unwrap();
    let global_config_dir = temp_dir.path().join("global");
    let global_config_file = global_config_dir.join("omnicoach/config.toml");
    fs::create_dir_all(global_config_dir.join("omnicoach")).unwrap();
    fs::write(&global_config_file, "ignore = [\"nested-function\"]\n").unwrap();

    let repo_dir = temp_dir.path().join("repo");
    fs::create_dir_all(&repo_dir).unwrap();
    let violating_code = indoc! {r"
        def outer():
            def inner():
                pass
    "};
    fs::write(repo_dir.join("test.py"), violating_code).unwrap();

    let mut command_fallback = Command::cargo_bin(BIN_NAME).unwrap();
    command_fallback
        .args(["code", "test.py"])
        .current_dir(&repo_dir)
        .env("XDG_CONFIG_HOME", &global_config_dir);
    let output_fallback = command_fallback.output().unwrap();

    fs::write(
        repo_dir.join(omnicoach::code_lint::project::CONFIG_FILE_NAME),
        "select = [\"nested-function\"]\n",
    )
    .unwrap();

    let mut command_repo_wins = Command::cargo_bin(BIN_NAME).unwrap();
    command_repo_wins
        .args(["code", "test.py"])
        .current_dir(&repo_dir)
        .env("XDG_CONFIG_HOME", &global_config_dir);
    let output_repo_wins = command_repo_wins.output().unwrap();

    assert!(output_fallback.status.success());
    assert_eq!(output_repo_wins.status.code(), Some(1));
}

#[test]
fn test_global_config_precedence_for_command() {
    let temp_repo = setup_temp_jj_repo();
    let repo_dir = temp_repo.path();
    let describe_output = std::process::Command::new("jj")
        .args(["describe", "-m", "feat: described commit"])
        .env("XDG_CONFIG_HOME", isolated_xdg_config_home())
        .current_dir(repo_dir)
        .output()
        .expect("failed to run jj describe");

    // Repo config selects only python, which would disable command rules if repo config won
    fs::write(
        repo_dir.join(omnicoach::code_lint::project::CONFIG_FILE_NAME),
        "select = [\"python\"]\n",
    )
    .unwrap();

    let global_config_dir = repo_dir.join("global_config");
    let global_config_file = global_config_dir.join("omnicoach/config.toml");
    fs::create_dir_all(global_config_dir.join("omnicoach")).unwrap();
    fs::write(&global_config_file, "select = [\"command\"]\n").unwrap();

    let mut command_check = Command::cargo_bin(BIN_NAME).unwrap();
    command_check
        .args(["command", "--cmd", "jj edit @"])
        .current_dir(repo_dir)
        .env("XDG_CONFIG_HOME", &global_config_dir);
    let output_check = command_check.output().unwrap();

    assert!(describe_output.status.success());
    assert_eq!(output_check.status.code(), Some(1));
}

#[test]
fn test_hook_global_config_precedence_for_command() {
    let temp_repo = setup_temp_jj_repo();
    let repo_dir = temp_repo.path();
    let describe_output = std::process::Command::new("jj")
        .args(["describe", "-m", "feat: described commit"])
        .env("XDG_CONFIG_HOME", isolated_xdg_config_home())
        .current_dir(repo_dir)
        .output()
        .expect("failed to run jj describe");

    // Repo config selects only python, which would disable command rules if repo config won
    fs::write(
        repo_dir.join(omnicoach::code_lint::project::CONFIG_FILE_NAME),
        "select = [\"python\"]\n",
    )
    .unwrap();

    let global_config_dir = repo_dir.join("global_config");
    let global_config_file = global_config_dir.join("omnicoach/config.toml");
    fs::create_dir_all(global_config_dir.join("omnicoach")).unwrap();
    fs::write(&global_config_file, "select = [\"command\"]\n").unwrap();

    let payload = serde_json::json!({
        "workspacePaths": [repo_dir],
        "artifactDirectoryPath": "",
        "toolCall": {
            "name": "run_command",
            "args": {
                "CommandLine": "jj edit @"
            }
        }
    })
    .to_string();

    let mut hook_cmd = Command::cargo_bin(BIN_NAME).unwrap();
    hook_cmd
        .args(["hook", "antigravity", "pre-tool-use"])
        .current_dir(repo_dir)
        .env("XDG_CONFIG_HOME", &global_config_dir)
        .write_stdin(payload);
    let output = hook_cmd.output().unwrap();
    let stdout = String::from_utf8(output.stdout).unwrap();

    assert!(describe_output.status.success());
    assert!(output.status.success());
    assert!(
        stdout.contains(r#"{"decision":"deny","reason":"#),
        "{stdout}"
    );
    assert!(stdout.contains("edit-of-described-commit"), "{stdout}");
}

#[test]
fn test_global_config_precedence_for_explain() {
    let temp_repo = setup_temp_jj_repo();
    let repo_dir = temp_repo.path();

    // Repo config selects only python, which would disable command rules if repo config won
    fs::write(
        repo_dir.join(omnicoach::code_lint::project::CONFIG_FILE_NAME),
        "select = [\"python\"]\n",
    )
    .unwrap();

    let global_config_dir = repo_dir.join("global_config");
    let global_config_file = global_config_dir.join("omnicoach/config.toml");
    fs::create_dir_all(global_config_dir.join("omnicoach")).unwrap();
    fs::write(&global_config_file, "select = [\"command\"]\n").unwrap();

    let mut explain_check = Command::cargo_bin(BIN_NAME).unwrap();
    explain_check
        .args(["--explain", "edit-of-described-commit"])
        .current_dir(repo_dir)
        .env("XDG_CONFIG_HOME", &global_config_dir);
    let output_explain = explain_check.output().unwrap();

    let explain_text = String::from_utf8(output_explain.stdout).unwrap();
    assert!(output_explain.status.success());
    assert!(explain_text.contains("Status: enabled by `select = [\"command\"]`"));
}

#[test]
fn test_subdirectory_invocation_discovers_ancestor_config_and_anchors_globs() {
    let temp_dir = tempfile::tempdir().unwrap();
    let repo_dir = temp_dir.path().join("repo");
    let tests_dir = repo_dir.join("tests");
    fs::create_dir_all(&tests_dir).unwrap();

    fs::write(
        repo_dir.join(omnicoach::code_lint::project::CONFIG_FILE_NAME),
        indoc! {r#"
            [per-file-ignores]
            "tests/**" = ["single-letter-name"]
        "#},
    )
    .unwrap();

    let python_code = indoc! {r"
        k = 1
    "};
    fs::write(tests_dir.join("sample.py"), python_code).unwrap();
    fs::write(repo_dir.join("root_sample.py"), python_code).unwrap();

    let output = run_cli(&["code", "sample.py"], Some(&tests_dir));
    let output_root = run_cli(&["code", "../root_sample.py"], Some(&tests_dir));

    assert!(output.contains("--- exit code ---\n0\n"), "{output}");
    assert!(output.contains("All checks passed!"), "{output}");
    assert!(
        output_root.contains("--- exit code ---\n1\n"),
        "{output_root}"
    );
    assert!(
        output_root.contains("[single-letter-name]"),
        "{output_root}"
    );
}

#[cfg(unix)]
#[test]
fn test_cli_symlinked_config_and_alias_targets_apply_per_file_ignores() {
    use std::os::unix::fs::symlink;

    let temp_dir = tempfile::tempdir().unwrap();
    let real_repo = temp_dir.path().join("real_repo");
    let link_repo = temp_dir.path().join("link_repo");
    fs::create_dir_all(real_repo.join("ignored")).unwrap();
    fs::create_dir_all(real_repo.join("checked")).unwrap();
    let external_config = temp_dir.path().join("external.toml");
    fs::write(
        &external_config,
        indoc! {r#"
            select = ["single-letter-name"]

            [per-file-ignores]
            "ignored/**" = ["single-letter-name"]
        "#},
    )
    .unwrap();
    symlink(&external_config, real_repo.join("linked.toml")).unwrap();
    fs::write(real_repo.join("ignored/skip.py"), "k = 1\n").unwrap();
    fs::write(real_repo.join("checked/keep.py"), "k = 1\n").unwrap();
    symlink(&real_repo, &link_repo).unwrap();

    let linked_config_via_alias = link_repo.join("linked.toml");
    let output = run_cli_output(
        &[
            "--config",
            linked_config_via_alias.to_str().unwrap(),
            "code",
            ".",
        ],
        &real_repo,
    );
    assert_eq!(
        output.code, 1,
        "stdout: {}\nstderr: {}",
        output.stdout, output.stderr
    );
    assert!(
        output.stdout.contains("checked/keep.py:1:1:"),
        "{}",
        output.stdout
    );
    assert!(
        !output.stdout.contains("ignored/skip.py"),
        "{}",
        output.stdout
    );
}

#[test]
fn test_in_process_run_from_args_public_entrypoint() {
    let temp_dir = create_temp_file("sample.py", "k = 1\n");
    let config_path = temp_dir.path().join(".omnicoach.toml");
    fs::write(&config_path, "").unwrap();
    let file_path = temp_dir.path().join("sample.py");

    assert_eq!(
        omnicoach::cli::run_from_args([
            "omnicoach",
            "code",
            "--config",
            config_path.to_str().unwrap(),
            "--select",
            "single-letter-name",
            file_path.to_str().unwrap(),
        ]),
        omnicoach::cli::EXIT_VIOLATIONS
    );
}

#[rstest::rstest]
#[case::help(&["--help"])]
#[case::list_rules(&["--list-rules"])]
fn test_closed_stdout_pipe_on_discovery_exits_zero(#[case] args: &[&str]) {
    let (code, stderr) = run_with_closed_stdout_pipe(args);

    assert_eq!(code, Some(0), "stderr: {stderr}");
    assert!(stderr.is_empty(), "unexpected stderr: {stderr}");
}

#[test]
fn test_explain_multiple_rules_renders_separator() {
    let output = run_cli(&["--explain", "sleep-in-tests", "single-letter-name"], None);

    assert!(output.contains("--- exit code ---\n0\n"), "{output}");
    assert!(output.contains("# sleep-in-tests\n"), "{output}");
    assert!(output.contains("\n---\n# single-letter-name\n"), "{output}");
}

#[rstest::rstest]
#[case::clean_plain(&["code", "--select", "single-letter-name"], "def compute_total() -> int:\n    return 0\n", 0)]
#[case::violation_plain(&["code", "--select", "single-letter-name"], "k = 1\n", 1)]
#[case::violation_json(&["code", "--format", "json", "--select", "single-letter-name"], "k = 1\n", 1)]
fn test_closed_stdout_pipe_on_code_preserves_exit_code_with_empty_stderr(
    #[case] prefix_args: &[&str],
    #[case] source: &str,
    #[case] expected_code: i32,
) {
    let temp_dir = tempfile::tempdir().unwrap();
    let config_path = temp_dir.path().join(".omnicoach.toml");
    fs::write(&config_path, "").unwrap();
    let target = temp_dir.path().join("sample.py");
    fs::write(&target, source).unwrap();

    let mut args: Vec<&str> = prefix_args.to_vec();
    args.extend([
        "--config",
        config_path.to_str().unwrap(),
        target.to_str().unwrap(),
    ]);

    let (code, stderr) = run_with_closed_stdout_pipe(&args);

    assert_eq!(code, Some(expected_code), "stderr: {stderr}");
    assert!(stderr.is_empty(), "unexpected stderr: {stderr}");
}

#[test]
fn test_command_lint_interactive_jj_squash_on_real_jj_repo() {
    let temp_repo = setup_temp_jj_repo();
    let repo_dir = temp_repo.path();
    fs::write(repo_dir.join("file.txt"), "v1\n").unwrap();
    run_jj_in(repo_dir, &["commit", "-m", "feat: parent commit"]);
    fs::write(repo_dir.join("file.txt"), "v2\n").unwrap();

    let undescribed_child_squash = run_cli(&["command", "--cmd", "jj squash"], Some(repo_dir));
    run_jj_in(repo_dir, &["describe", "-m", "feat: child commit"]);
    let interactive_squash = run_cli(&["command", "--cmd", "jj squash"], Some(repo_dir));
    let non_interactive_squash = run_cli(&["command", "--cmd", "jj squash -u"], Some(repo_dir));

    assert!(
        undescribed_child_squash.contains("--- exit code ---\n0\n"),
        "{undescribed_child_squash}"
    );
    assert!(
        interactive_squash.contains("[interactive-jj-command]"),
        "{interactive_squash}"
    );
    assert!(
        non_interactive_squash.contains("--- exit code ---\n0\n"),
        "{non_interactive_squash}"
    );
}

#[test]
fn test_command_lint_multi_workspace_shared_rewrite_cd_and_repo_flag() {
    let fixture = setup_multi_workspace_jj_repo();
    let shared_base_cmd = format!(
        "jj describe -r {} -m 'feat: rewrite shared'",
        fixture.shared_base_id
    );
    let cd_shared_cmd = format!("cd main_ws && {shared_base_cmd}");
    let repo_flag_cmd = format!(
        "jj describe -R main_ws -r {} -m 'feat: rewrite shared'",
        fixture.shared_base_id
    );

    let private_out = run_cli(
        &["command", "--cmd", "jj describe -m 'feat: private leaf'"],
        Some(&fixture.main_ws),
    );
    let shared_out = run_cli(
        &["command", "--cmd", &shared_base_cmd],
        Some(&fixture.main_ws),
    );
    let cd_out = run_cli(
        &["command", "--cmd", &cd_shared_cmd],
        Some(fixture.parent_dir.path()),
    );
    let repo_flag_out = run_cli(
        &["command", "--cmd", &repo_flag_cmd],
        Some(fixture.parent_dir.path()),
    );

    assert!(
        private_out.contains("--- exit code ---\n0\n"),
        "{private_out}"
    );
    assert!(
        shared_out.contains("Jujutsu workspace `secondary_ws`"),
        "{shared_out}"
    );
    assert!(cd_out.contains("[shared-workspace-rewrite]"), "{cd_out}");
    assert!(
        repo_flag_out.contains("[shared-workspace-rewrite]"),
        "{repo_flag_out}"
    );
}

#[test]
fn test_hook_top_level_cwd_blocks_shared_workspace_rewrite() {
    let fixture = setup_multi_workspace_jj_repo();
    let shared_base_cmd = format!(
        "jj describe -r {} -m 'feat: rewrite shared'",
        fixture.shared_base_id
    );
    let shared_stdout = run_hook_stdin(
        "pre-tool-use",
        &shared_workspace_hook_payload(&fixture, &shared_base_cmd),
        Some(fixture.parent_dir.path()),
    );
    let private_stdout = run_hook_stdin(
        "pre-tool-use",
        &shared_workspace_hook_payload(&fixture, "jj describe -m 'feat: private leaf'"),
        Some(fixture.parent_dir.path()),
    );

    assert_eq!(private_stdout.trim(), "");
    assert!(
        shared_stdout.contains(r#"{"decision":"deny","reason":"#),
        "{shared_stdout}"
    );
    assert!(
        shared_stdout.contains("omnicoach --explain shared-workspace-rewrite"),
        "{shared_stdout}"
    );
    assert!(!shared_stdout.contains("omni:ask"), "{shared_stdout}");
}

#[test]
fn test_hook_escalates_shared_workspace_rewrite_while_cli_still_reports_violation() {
    let fixture = setup_multi_workspace_jj_repo();
    let escalated_cmd = format!(
        "jj describe -r {} -m 'feat: rewrite shared' # omni:ask[shared-workspace-rewrite] -- secondary_ws is idle; update-stale follows",
        fixture.shared_base_id
    );
    let hook_stdout = run_hook_stdin(
        "pre-tool-use",
        &shared_workspace_hook_payload(&fixture, &escalated_cmd),
        Some(fixture.parent_dir.path()),
    );
    let cli_out = run_cli(
        &["command", "--cmd", &escalated_cmd],
        Some(&fixture.main_ws),
    );

    assert!(
        hook_stdout.contains(r#"{"decision":"force_ask","reason":"#),
        "{hook_stdout}"
    );
    assert!(hook_stdout.contains("secondary_ws"), "{hook_stdout}");
    assert!(
        hook_stdout.contains("Agent rationale: secondary_ws is idle; update-stale follows"),
        "{hook_stdout}"
    );
    assert!(cli_out.contains("--- exit code ---\n1\n"), "{cli_out}");
}

#[test]
fn test_command_cli_footer_mentions_hook_escalation_only_for_escalatable_rules() {
    let fixture = setup_multi_workspace_jj_repo();
    let shared_cmd = format!(
        "jj describe -r {} -m 'feat: rewrite shared'",
        fixture.shared_base_id
    );
    let escalatable_out = run_cli(&["command", "--cmd", &shared_cmd], Some(&fixture.main_ws));
    let deny_only_out = run_cli(
        &["command", "--cmd", "cat README.md"],
        Some(&fixture.main_ws),
    );

    assert!(
        escalatable_out.contains("# omni:ask[<rule>] -- <reason>"),
        "{escalatable_out}"
    );
    assert!(!deny_only_out.contains("# omni:ask"), "{deny_only_out}");
}

fn shared_workspace_hook_payload(fixture: &MultiWorkspaceFixture, cmd: &str) -> String {
    serde_json::json!({
        "workspacePaths": [fixture.parent_dir.path(), &fixture.main_ws],
        "cwd": &fixture.main_ws,
        "toolCall": {
            "name": "run_command",
            "args": {
                "CommandLine": cmd
            }
        }
    })
    .to_string()
}

#[test]
fn test_command_lint_divergent_push_on_real_jj_repo() {
    let temp_repo = setup_temp_jj_repo();
    let repo_dir = temp_repo.path();
    fs::write(repo_dir.join("file.txt"), "v1\n").unwrap();
    run_jj_in(repo_dir, &["commit", "-m", "feat: parent commit"]);
    let parent_change_id = run_jj_in(
        repo_dir,
        &["log", "--no-graph", "-r", "@-", "-T", "change_id.short(8)"],
    )
    .trim()
    .to_owned();
    fs::write(repo_dir.join("file.txt"), "v2\n").unwrap();
    run_jj_in(repo_dir, &["describe", "-m", "feat: child commit"]);
    run_jj_in(repo_dir, &["bookmark", "create", "feat", "-r", "@"]);

    let clean_push = run_cli(&["command", "--cmd", "jj git push"], Some(repo_dir));

    run_jj_in(
        repo_dir,
        &[
            "describe",
            "-r",
            &parent_change_id,
            "-m",
            "feat: parent edit a",
        ],
    );
    run_jj_in(
        repo_dir,
        &[
            "describe",
            "--at-op=@-",
            "-r",
            &parent_change_id,
            "-m",
            "feat: parent edit b",
        ],
    );
    let divergent_push = run_cli(&["command", "--cmd", "jj git push"], Some(repo_dir));
    let bookmark_union_push = run_cli(
        &["command", "--cmd", "jj git push -b 'feat | other'"],
        Some(repo_dir),
    );
    let dry_run_push = run_cli(
        &["command", "--cmd", "jj git push --dry-run"],
        Some(repo_dir),
    );

    assert!(
        clean_push.contains("--- exit code ---\n0\n"),
        "{clean_push}"
    );
    assert!(
        divergent_push.contains("[divergent-jj-push]"),
        "{divergent_push}"
    );
    assert!(
        bookmark_union_push.contains("[divergent-jj-push]"),
        "{bookmark_union_push}"
    );
    assert!(
        dry_run_push.contains("--- exit code ---\n0\n"),
        "{dry_run_push}"
    );
}

#[rstest::rstest]
#[case::sandboxed_pipeline_passes(
    &["command", "--cmd", "jj status | head -n 5"],
    "--- exit code ---\n0\n",
    false
)]
#[case::bypass_sandbox_pipeline_fails(
    &["command", "--bypass-sandbox", "--cmd", "jj status | head -n 5"],
    "--- exit code ---\n1\n",
    true
)]
fn test_command_lint_bypass_sandbox_flag(
    #[case] args: &[&str],
    #[case] expected_exit: &str,
    #[case] expect_rule: bool,
) {
    let temp_dir = tempfile::tempdir().unwrap();
    let output = run_cli(args, Some(temp_dir.path()));
    assert!(output.contains(expected_exit), "{output}");
    assert_eq!(
        output.contains("[unsandboxed-shell-pipeline]"),
        expect_rule,
        "{output}"
    );
}

#[test]
fn test_hook_antigravity_bypass_sandbox_payload() {
    let temp_dir = tempfile::tempdir().unwrap();
    let sandboxed_stdout = run_pre_tool_use_hook(
        temp_dir.path(),
        None,
        "run_command",
        &serde_json::json!({ "CommandLine": "jj status | head -n 5" }),
    );
    let bypass_stdout = run_pre_tool_use_hook(
        temp_dir.path(),
        None,
        "run_command",
        &serde_json::json!({
            "CommandLine": "jj status | head -n 5",
            "BypassSandbox": true
        }),
    );

    assert_eq!(sandboxed_stdout.trim(), "");
    assert!(
        bypass_stdout.contains(r#"{"decision":"deny","reason":"#),
        "{bypass_stdout}"
    );
    assert!(
        bypass_stdout.contains("[unsandboxed-shell-pipeline]"),
        "{bypass_stdout}"
    );
}

#[cfg(unix)]
#[test]
fn test_hook_antigravity_rm_auto_approve_emits_exact_protojson() {
    let stdout =
        run_rm_approval_hook_case("xdg/omnicoach/config.toml", "rm -f {tmp}/stage.txt", false);
    assert_eq!(stdout.trim(), r#"{"decision":"auto_approve"}"#);
}

#[rstest::rstest]
#[case::global_force_ask_outside_tmp(
    "xdg/omnicoach/config.toml",
    "rm -f /workspace/keep.txt",
    false,
    &[r#"{"decision":"force_ask","reason":"#]
)]
#[case::global_force_ask_when_bypassing_sandbox(
    "xdg/omnicoach/config.toml",
    "rm -f {tmp}/stage.txt",
    true,
    &[r#"{"decision":"force_ask","reason":"#]
)]
#[case::coaching_rm_in_scratch_beats_auto_approve(
    "xdg/omnicoach/config.toml",
    "rm -f {artifact}/scratch/notes.txt",
    false,
    &[
        r#"{"decision":"deny","reason":"#,
        "[rm-in-scratch]",
        "omnicoach --explain rm-in-scratch",
    ]
)]
#[case::escalated_rm_in_scratch_force_asks_never_auto_approves(
    "xdg/omnicoach/config.toml",
    "rm -rf {artifact}/scratch/big_checkout # omni:ask[rm-in-scratch] -- reclaiming 4 GB forgotten checkout",
    false,
    &[
        r#"{"decision":"force_ask","reason":"#,
        "[rm-in-scratch]",
        "Agent rationale: reclaiming 4 GB forgotten checkout",
    ]
)]
#[case::repo_local_hook_rm_config_is_ignored(
    "repo/.omnicoach.toml",
    "rm -f {tmp}/stage.txt",
    false,
    &[]
)]
fn test_hook_antigravity_rm_approval_policy_end_to_end(
    #[case] config_relative_path: &str,
    #[case] command_template: &str,
    #[case] bypass_sandbox: bool,
    #[case] expected_fragments: &[&str],
) {
    let stdout = run_rm_approval_hook_case(config_relative_path, command_template, bypass_sandbox);
    let trimmed = stdout.trim();
    assert_eq!(
        trimmed.is_empty(),
        expected_fragments.is_empty(),
        "{stdout}"
    );
    assert!(
        expected_fragments
            .iter()
            .all(|fragment| trimmed.contains(fragment)),
        "expected {expected_fragments:?} in `{stdout}`"
    );
}

#[cfg(unix)]
fn hook_rm_test_tempdir() -> tempfile::TempDir {
    tempfile::tempdir_in("/tmp").unwrap()
}

#[cfg(not(unix))]
fn hook_rm_test_tempdir() -> tempfile::TempDir {
    tempfile::tempdir().unwrap()
}

fn run_rm_approval_hook_case(
    config_relative_path: &str,
    command_template: &str,
    bypass_sandbox: bool,
) -> String {
    let temp_dir = hook_rm_test_tempdir();
    let repo_dir = temp_dir.path().join("repo");
    let xdg_dir = temp_dir.path().join("xdg");
    let artifact_dir = temp_dir.path().join("brain");
    fs::create_dir_all(&repo_dir).unwrap();
    fs::create_dir_all(xdg_dir.join("omnicoach")).unwrap();
    fs::create_dir_all(&artifact_dir).unwrap();

    let hook_toml = indoc! {"
        [hook.rm]
        auto-approve-in-tmp = true
        force-ask-others = true
    "};
    fs::write(temp_dir.path().join(config_relative_path), hook_toml).unwrap();

    let tmp_posix = temp_dir.path().to_string_lossy().replace('\\', "/");
    let artifact_posix = artifact_dir.to_string_lossy().replace('\\', "/");
    let command_line = command_template
        .replace("{tmp}", &tmp_posix)
        .replace("{artifact}", &artifact_posix);
    run_antigravity_pre_tool_use(
        &repo_dir,
        &artifact_dir,
        &xdg_dir,
        &command_line,
        bypass_sandbox,
    )
}

fn run_antigravity_pre_tool_use(
    workspace_dir: &std::path::Path,
    artifact_dir: &std::path::Path,
    xdg_dir: &std::path::Path,
    command_line: &str,
    bypass_sandbox: bool,
) -> String {
    let payload = serde_json::json!({
        "workspacePaths": [workspace_dir],
        "artifactDirectoryPath": artifact_dir,
        "toolCall": {
            "name": "run_command",
            "args": {
                "CommandLine": command_line,
                "BypassSandbox": bypass_sandbox
            }
        }
    })
    .to_string();

    let mut command = Command::cargo_bin(BIN_NAME).unwrap();
    command
        .args(["hook", "antigravity", "pre-tool-use"])
        .current_dir(workspace_dir)
        .env("XDG_CONFIG_HOME", xdg_dir)
        .write_stdin(payload);
    let output = command.output().unwrap();
    assert!(output.status.success());
    String::from_utf8(output.stdout).unwrap()
}

/// A snapshotted jj workspace where `src/` holds only tracked files, `build/` holds an ignored
/// file, and `fresh.txt` was created after the last snapshot, with a user-global config that
/// enables jj-tracked deletion approval.
#[cfg(unix)]
struct JjTrackedRmFixture {
    temp_dir: tempfile::TempDir,
    repo_dir: std::path::PathBuf,
}

#[cfg(unix)]
fn jj_tracked_rm_fixture() -> JjTrackedRmFixture {
    let temp_dir = tempfile::tempdir().unwrap();
    let repo_dir = temp_dir.path().join("repo");
    fs::create_dir_all(repo_dir.join("src/nested")).unwrap();
    fs::create_dir_all(repo_dir.join("build")).unwrap();
    run_jj_in(&repo_dir, &["git", "init"]);
    fs::write(repo_dir.join(".gitignore"), "build/\n").unwrap();
    fs::write(repo_dir.join("src/main.rs"), "fn main() {}\n").unwrap();
    fs::write(repo_dir.join("src/nested/lib.rs"), "pub fn f() {}\n").unwrap();
    fs::write(repo_dir.join("build/out.o"), "binary\n").unwrap();
    run_jj_in(&repo_dir, &["status"]);
    fs::write(repo_dir.join("fresh.txt"), "new\n").unwrap();
    write_jj_tracked_hook_config(temp_dir.path());
    JjTrackedRmFixture { temp_dir, repo_dir }
}

/// Writes a user-global config under `<base>/xdg` that enables jj-tracked deletion approval.
#[cfg(unix)]
fn write_jj_tracked_hook_config(base: &std::path::Path) {
    fs::create_dir_all(base.join("xdg/omnicoach")).unwrap();
    let hook_toml = indoc! {"
        [hook.rm]
        auto-approve-jj-tracked = true
        force-ask-others = true
    "};
    fs::write(base.join("xdg/omnicoach/config.toml"), hook_toml).unwrap();
}

#[cfg(unix)]
#[rstest::rstest]
#[case::tracked_file("rm {repo}/src/main.rs", r#"{"decision":"auto_approve"}"#)]
#[case::tracked_tree("rm -rf {repo}/src/", r#"{"decision":"auto_approve"}"#)]
#[case::ignored_tree("rm -rf {repo}/build", r#"{"decision":"force_ask""#)]
#[case::file_created_after_snapshot("rm {repo}/fresh.txt", r#"{"decision":"force_ask""#)]
fn test_hook_antigravity_jj_tracked_rm_approval_end_to_end(
    #[case] command_template: &str,
    #[case] expected_prefix: &str,
) {
    let fixture = jj_tracked_rm_fixture();
    let repo_posix = fixture.repo_dir.to_string_lossy().replace('\\', "/");
    let command_line = command_template.replace("{repo}", &repo_posix);

    let stdout = run_antigravity_pre_tool_use(
        &fixture.repo_dir,
        &fixture.temp_dir.path().join("brain"),
        &fixture.temp_dir.path().join("xdg"),
        &command_line,
        false,
    );

    assert!(
        stdout.trim().starts_with(expected_prefix),
        "`{command_line}` produced `{stdout}`"
    );
}

/// Deleting a whole workspace never qualifies, even when every working-copy file is tracked: no
/// ancestor of the workspace root holds a `.jj` directory, so jj tracks nothing for the operand,
/// and its own `.jj` metadata is untracked anyway.
#[cfg(unix)]
#[rstest::rstest]
#[case::tracked_subtree("rm -rf {repo}/src", r#"{"decision":"auto_approve"}"#)]
#[case::whole_workspace("rm -rf {repo}", r#"{"decision":"force_ask""#)]
fn test_hook_antigravity_jj_tracked_rm_never_approves_deleting_a_workspace(
    #[case] command_template: &str,
    #[case] expected_prefix: &str,
) {
    let temp_dir = tempfile::tempdir().unwrap();
    let repo_dir = temp_dir.path().join("repo");
    fs::create_dir_all(repo_dir.join("src")).unwrap();
    run_jj_in(&repo_dir, &["git", "init"]);
    fs::write(repo_dir.join("src/main.rs"), "fn main() {}\n").unwrap();
    run_jj_in(&repo_dir, &["status"]);
    write_jj_tracked_hook_config(temp_dir.path());
    let repo_posix = repo_dir.to_string_lossy().replace('\\', "/");
    let command_line = command_template.replace("{repo}", &repo_posix);

    let stdout = run_antigravity_pre_tool_use(
        &repo_dir,
        &temp_dir.path().join("brain"),
        &temp_dir.path().join("xdg"),
        &command_line,
        false,
    );

    assert!(
        stdout.trim().starts_with(expected_prefix),
        "`{command_line}` produced `{stdout}`"
    );
}

fn run_with_closed_stdout_pipe(args: &[&str]) -> (Option<i32>, String) {
    use std::process::Stdio;

    let (reader, writer) = std::io::pipe().unwrap();
    drop(reader);

    let output = std::process::Command::new(assert_cmd::cargo::cargo_bin(BIN_NAME))
        .args(args)
        .env("XDG_CONFIG_HOME", isolated_xdg_config_home())
        .stdin(Stdio::null())
        .stdout(Stdio::from(writer))
        .stderr(Stdio::piped())
        .output()
        .unwrap();
    (
        output.status.code(),
        String::from_utf8(output.stderr).unwrap(),
    )
}

struct MultiWorkspaceFixture {
    parent_dir: tempfile::TempDir,
    main_ws: std::path::PathBuf,
    shared_base_id: String,
}

fn setup_multi_workspace_jj_repo() -> MultiWorkspaceFixture {
    let parent_dir = tempfile::tempdir().unwrap();
    let main_ws = parent_dir.path().join("main_ws");
    let secondary_ws = parent_dir.path().join("secondary_ws");
    fs::create_dir_all(&main_ws).unwrap();

    run_jj_in(&main_ws, &["git", "init"]);
    fs::write(main_ws.join("shared.txt"), "base\n").unwrap();
    run_jj_in(&main_ws, &["commit", "-m", "feat: shared base"]);
    let shared_base_id = run_jj_in(
        &main_ws,
        &["log", "--no-graph", "-r", "@-", "-T", "change_id.short(8)"],
    )
    .trim()
    .to_owned();
    run_jj_in(
        &main_ws,
        &[
            "workspace",
            "add",
            secondary_ws.to_str().unwrap(),
            "-r",
            "@-",
        ],
    );

    MultiWorkspaceFixture {
        parent_dir,
        main_ws,
        shared_base_id,
    }
}

fn run_jj_in(directory: &std::path::Path, args: &[&str]) -> String {
    let output = std::process::Command::new("jj")
        .args(args)
        .args([
            "--config",
            "user.name=\"Test User\"",
            "--config",
            "user.email=\"test@example.com\"",
        ])
        .env("XDG_CONFIG_HOME", isolated_xdg_config_home())
        .stdin(std::process::Stdio::null())
        .current_dir(directory)
        .output()
        .expect("run jj");
    assert!(
        output.status.success(),
        "jj {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

fn write_fixture_files(root: &std::path::Path, files: &[(&str, &str)]) {
    for (relative_path, content) in files {
        let full_path = root.join(relative_path);
        if let Some(parent) = full_path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(full_path, content).unwrap();
    }
}

fn write_rust_architecture_crate(root: &std::path::Path, package_name: &str) {
    let manifest = formatdoc! {r#"
        [package]
        name = "{package_name}"
        version = "0.1.0"
        edition = "2024"
    "#};
    let lib_source = indoc! {r"
        pub mod architecture;
        pub mod app;
        pub mod core;
    "};
    let architecture_source = indoc! {r"
        omnicoach_arch::architecture_component!(Architecture);
        omnicoach_arch::define_architecture! {
            Architecture => [],
            Core => [],
            App => [Core],
        }
    "};
    let core_source = indoc! {r"
        omnicoach_arch::architecture_component!(Core);
        pub fn compute() -> i32 {
            1
        }
    "};
    let app_source = indoc! {r"
        omnicoach_arch::architecture_component!(App);
        pub fn run() -> i32 {
            crate::core::compute()
        }
    "};
    write_fixture_files(
        root,
        &[
            ("Cargo.toml", &manifest),
            ("src/lib.rs", lib_source),
            ("src/architecture.rs", architecture_source),
            ("src/core.rs", core_source),
            ("src/app.rs", app_source),
        ],
    );
}

#[test]
fn test_architecture_clean_macro_crate() {
    let temp = tempfile::tempdir().unwrap();
    write_rust_architecture_crate(temp.path(), "sample");

    let output = run_cli_output(&["arch"], temp.path());
    assert_eq!(output.code, 0, "stderr: {}", output.stderr);
    assert!(
        output
            .stdout
            .contains("Architecture OK: 1 project(s) (3 component(s)), 0 violations."),
        "{}",
        output.stdout
    );
    assert!(output.stderr.is_empty(), "{}", output.stderr);
}

#[rstest::rstest]
#[case::sibling_module("src/app.rs")]
#[case::architecture_file("src/architecture.rs")]
fn test_architecture_single_file_arg_checks_whole_crate(#[case] target: &str) {
    let temp = tempfile::tempdir().unwrap();
    write_rust_architecture_crate(temp.path(), "sample");
    fs::write(
        temp.path().join("src/core.rs"),
        indoc! {r"
            omnicoach_arch::architecture_component!(Core);
            pub fn compute() -> i32 {
                crate::app::run()
            }
        "},
    )
    .unwrap();

    let output = run_cli_output(&["arch", target], temp.path());
    assert_eq!(output.code, 1, "stderr: {}", output.stderr);
    assert!(
        output.stdout.contains("undeclared-component-dependency"),
        "{}",
        output.stdout
    );
    assert!(
        output
            .stdout
            .contains("Architecture FAILED: 1 project(s) (3 component(s)), 1 violation(s)."),
        "{}",
        output.stdout
    );
}

#[test]
fn test_architecture_missing_root_reports_exact_span() {
    let temp = tempfile::tempdir().unwrap();
    write_rust_architecture_crate(temp.path(), "sample");
    let architecture_source = indoc! {r"
        omnicoach_arch::architecture_component!(Architecture);
        omnicoach_arch::define_architecture! {
            Architecture => [],
            Core => [],
            Ghost => [Core],
            App => [Core],
        }
    "};
    fs::write(temp.path().join("src/architecture.rs"), architecture_source).unwrap();

    let output = run_cli_output(&["arch", "--format", "json"], temp.path());
    let diagnostics: serde_json::Value = serde_json::from_str(&output.stdout).unwrap();
    let entries = diagnostics.as_array().unwrap();
    let start = usize::try_from(entries[0]["location"]["span"]["start"].as_u64().unwrap()).unwrap();
    let end = usize::try_from(entries[0]["location"]["span"]["end"].as_u64().unwrap()).unwrap();

    assert_eq!(output.code, 1, "stderr: {}", output.stderr);
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0]["rule_name"], "missing-architecture-root");
    assert_eq!(&architecture_source[start..end], "Ghost");
}

#[test]
fn test_architecture_python_single_file_discovers_sibling_source_root() {
    let temp = tempfile::tempdir().unwrap();
    write_fixture_files(
        temp.path(),
        &[
            (
                ".omnicoach.toml",
                indoc! {r#"
                    [[architecture.components]]
                    name = "Alpha"
                    roots = ["alpha_pkg"]

                    [[architecture.components]]
                    name = "Beta"
                    roots = ["beta_pkg"]
                "#},
            ),
            ("alpha/src/alpha_pkg/__init__.py", "value = 1\n"),
            (
                "beta/src/beta_pkg/__init__.py",
                "from alpha_pkg import value\n",
            ),
        ],
    );

    let output = run_cli_output(&["arch", "alpha/src/alpha_pkg/__init__.py"], temp.path());
    assert_eq!(output.code, 1, "stderr: {}", output.stderr);
    assert!(
        output.stdout.contains("undeclared-component-dependency"),
        "{}",
        output.stdout
    );
    assert!(
        output
            .stdout
            .contains("Architecture FAILED: 1 project(s) (2 component(s)), 1 violation(s)."),
        "{}",
        output.stdout
    );
    assert!(
        !output.stdout.contains("unmapped-architecture-module"),
        "{}",
        output.stdout
    );
}

#[test]
fn test_architecture_shared_toml_monorepo_expands_siblings_and_skips_closer_config() {
    let temp = tempfile::tempdir().unwrap();
    write_fixture_files(
        temp.path(),
        &[
            (
                ".omnicoach.toml",
                indoc! {r#"
                    [context]
                    source-roots = ["packages/a/src", "packages/b/src"]

                    [[architecture.components]]
                    name = "PkgA"
                    roots = ["pkg_a"]

                    [[architecture.components]]
                    name = "PkgB"
                    roots = ["pkg_b"]
                "#},
            ),
            ("packages/a/pyproject.toml", "[project]\nname = \"a\"\n"),
            ("packages/a/src/pkg_a/__init__.py", "value = 1\n"),
            ("packages/b/pyproject.toml", "[project]\nname = \"b\"\n"),
            (
                "packages/b/src/pkg_b/__init__.py",
                "from pkg_a import value\n",
            ),
            ("packages/c/pyproject.toml", "[project]\nname = \"c\"\n"),
            ("packages/c/.omnicoach.toml", ""),
            (
                "packages/c/src/pkg_b/__init__.py",
                "from pkg_a import value\n",
            ),
        ],
    );

    let output = run_cli_output(&["arch", "packages/a/src/pkg_a/__init__.py"], temp.path());
    assert_eq!(output.code, 1, "stderr: {}", output.stderr);
    assert!(
        output.stdout.contains("packages/b/src/pkg_b/__init__.py"),
        "{}",
        output.stdout
    );
    assert!(!output.stdout.contains("packages/c"), "{}", output.stdout);
    assert!(
        output
            .stdout
            .contains("Architecture FAILED: 1 project(s) (2 component(s)), 1 violation(s)."),
        "{}",
        output.stdout
    );
}

#[rstest::rstest]
#[case::top_level_config(&["--config", "../cfg/architecture.toml", "arch", "."])]
#[case::subcommand_config(&["arch", "--config", "../cfg/architecture.toml", "."])]
fn test_architecture_explicit_config_in_sibling_directory_anchors_to_repo(#[case] args: &[&str]) {
    let temp = tempfile::tempdir().unwrap();
    write_fixture_files(
        temp.path(),
        &[
            (
                "cfg/architecture.toml",
                indoc! {r#"
                    [[architecture.components]]
                    name = "Alpha"
                    roots = ["alpha"]

                    [[architecture.components]]
                    name = "Beta"
                    roots = ["beta"]
                "#},
            ),
            ("repo/pyproject.toml", "[project]\nname = \"repo\"\n"),
            ("repo/alpha.py", "import beta\n"),
            ("repo/beta.py", "value = 1\n"),
        ],
    );
    fs::write(temp.path().join("cfg/sibling.py"), [0xff_u8, 0xfe_u8]).unwrap();

    let output = run_cli_output(args, &temp.path().join("repo"));
    assert_eq!(output.code, 1, "stderr: {}", output.stderr);
    assert!(
        output.stdout.contains("undeclared-component-dependency"),
        "{}",
        output.stdout
    );
    assert!(
        output
            .stdout
            .contains("Architecture FAILED: 1 project(s) (2 component(s)), 1 violation(s)."),
        "{}",
        output.stdout
    );
    assert!(!output.stderr.contains("sibling.py"), "{}", output.stderr);
}

#[test]
fn test_architecture_explicit_repo_config_preserves_source_roots_and_counts_once() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    write_fixture_files(
        &repo,
        &[
            (
                ".omnicoach.toml",
                indoc! {r#"
                    [context]
                    source-roots = ["packages/a/src", "packages/b/src"]

                    [[architecture.components]]
                    name = "PkgA"
                    roots = ["pkg_a"]

                    [[architecture.components]]
                    name = "PkgB"
                    roots = ["pkg_b"]
                "#},
            ),
            ("packages/a/pyproject.toml", "[project]\nname = \"a\"\n"),
            ("packages/a/src/pkg_a/__init__.py", "value = 1\n"),
            ("packages/b/pyproject.toml", "[project]\nname = \"b\"\n"),
            (
                "packages/b/src/pkg_b/__init__.py",
                "from pkg_a import value\n",
            ),
        ],
    );
    let config_path = repo.join(".omnicoach.toml");

    let output = run_cli_output(
        &["--config", config_path.to_str().unwrap(), "arch", "."],
        &repo,
    );
    assert_eq!(
        output.code, 1,
        "stdout: {}\nstderr: {}",
        output.stdout, output.stderr
    );
    assert!(
        output.stdout.contains("undeclared-component-dependency"),
        "{}",
        output.stdout
    );
    assert!(
        output
            .stdout
            .contains("Architecture FAILED: 1 project(s) (2 component(s)), 1 violation(s)."),
        "{}",
        output.stdout
    );
}

#[test]
fn test_architecture_explicit_empty_config_counts_two_macro_crates() {
    let temp = tempfile::tempdir().unwrap();
    let workspace = temp.path().join("workspace");
    write_fixture_files(
        temp.path(),
        &[
            ("cfg/empty.toml", ""),
            (
                "workspace/Cargo.toml",
                indoc! {r#"
                    [workspace]
                    members = ["crates/one", "crates/two"]
                    resolver = "3"
                "#},
            ),
        ],
    );
    write_rust_architecture_crate(&workspace.join("crates/one"), "one");
    write_rust_architecture_crate(&workspace.join("crates/two"), "two");
    let config_path = temp.path().join("cfg/empty.toml");

    let output = run_cli_output(
        &["--config", config_path.to_str().unwrap(), "arch", "."],
        &workspace,
    );
    assert_eq!(output.code, 0, "stderr: {}", output.stderr);
    assert!(
        output
            .stdout
            .contains("Architecture OK: 2 project(s) (6 component(s)), 0 violations."),
        "{}",
        output.stdout
    );
}

#[test]
fn test_architecture_missing_declaration_exits_two() {
    let temp = tempfile::tempdir().unwrap();
    write_fixture_files(
        temp.path(),
        &[
            (
                "Cargo.toml",
                indoc! {r#"
                    [package]
                    name = "plain"
                    version = "0.1.0"
                    edition = "2024"
                "#},
            ),
            ("src/lib.rs", "pub fn value() -> i32 { 1 }\n"),
        ],
    );

    let output = run_cli_output(&["arch"], temp.path());
    assert_eq!(output.code, 2, "stdout: {}", output.stdout);
    assert!(
        output.stderr.contains("no architecture declaration found"),
        "{}",
        output.stderr
    );
}

#[rstest::rstest]
#[case::plain_root(
    &["arch", "--if-configured"],
    &["src/lib.rs"],
    "Note: no architecture declaration found (unconfigured project root(s): .); skipping.\n"
)]
#[case::plain_multiple_crates(
    &["arch", "--if-configured"],
    &["crates/alpha/src/lib.rs", "crates/beta/src/lib.rs"],
    "Note: no architecture declaration found (unconfigured project root(s): crates/alpha, crates/beta); skipping.\n"
)]
#[case::json_root(&["arch", "--if-configured", "--format", "json"], &["src/lib.rs"], "")]
fn test_architecture_if_configured_skips_unconfigured_crate(
    #[case] args: &[&str],
    #[case] source_paths: &[&str],
    #[case] expected_stdout: &str,
) {
    let temp = tempfile::tempdir().unwrap();
    let files: Vec<(String, &'static str)> = source_paths
        .iter()
        .flat_map(|source_path| {
            let manifest_path = std::path::Path::new(source_path)
                .parent()
                .unwrap()
                .parent()
                .unwrap()
                .join("Cargo.toml")
                .to_string_lossy()
                .into_owned();
            [
                (
                    manifest_path,
                    indoc! {r#"
                        [package]
                        name = "plain"
                        version = "0.1.0"
                        edition = "2024"
                    "#},
                ),
                ((*source_path).to_string(), "pub fn value() -> i32 { 1 }\n"),
            ]
        })
        .collect();
    let file_refs: Vec<(&str, &str)> = files
        .iter()
        .map(|(path, body)| (path.as_str(), *body))
        .collect();
    write_fixture_files(temp.path(), &file_refs);

    let output = run_cli_output(args, temp.path());
    assert_eq!(output.code, 0, "stderr: {}", output.stderr);
    assert_eq!(output.stdout, expected_stdout);
    assert!(output.stderr.is_empty(), "{}", output.stderr);
}

#[test]
fn test_architecture_if_configured_formats_root_outside_cwd() {
    let temp = tempfile::tempdir().unwrap();
    write_fixture_files(
        temp.path(),
        &[
            ("workspace/.keep", ""),
            (
                "sibling/Cargo.toml",
                indoc! {r#"
                    [package]
                    name = "sibling"
                    version = "0.1.0"
                    edition = "2024"
                "#},
            ),
            ("sibling/src/lib.rs", "pub fn value() -> i32 { 1 }\n"),
        ],
    );
    let canonical_sibling = fs::canonicalize(temp.path().join("sibling")).unwrap();

    let output = run_cli_output(
        &["arch", "--if-configured", "../sibling"],
        &temp.path().join("workspace"),
    );
    assert_eq!(output.code, 0, "stderr: {}", output.stderr);
    assert_eq!(
        output.stdout,
        format!(
            "Note: no architecture declaration found (unconfigured project root(s): {}); skipping.\n",
            canonical_sibling.display()
        )
    );
    assert!(output.stderr.is_empty(), "{}", output.stderr);
}

#[rstest::rstest]
#[case::plain(
    &["arch", "--if-configured", "docs", "notes"],
    "Note: no architecture declaration found under docs, notes; skipping.\n"
)]
#[case::json(&["arch", "--if-configured", "--format", "json", "docs"], "")]
fn test_architecture_if_configured_skips_directory_without_sources(
    #[case] args: &[&str],
    #[case] expected_stdout: &str,
) {
    let temp = tempfile::tempdir().unwrap();
    write_fixture_files(
        temp.path(),
        &[
            ("docs/guide.md", "# Guide\n"),
            ("notes/todo.md", "# Notes\n"),
        ],
    );

    let output = run_cli_output(args, temp.path());
    assert_eq!(output.code, 0, "stderr: {}", output.stderr);
    assert_eq!(output.stdout, expected_stdout);
    assert!(output.stderr.is_empty(), "{}", output.stderr);
}

#[test]
fn test_architecture_if_configured_skips_code_only_config() {
    let temp = tempfile::tempdir().unwrap();
    write_fixture_files(
        temp.path(),
        &[
            (".omnicoach.toml", "select = [\"naming\"]\n"),
            ("src/lib.rs", "pub fn value() -> i32 { 1 }\n"),
        ],
    );

    let output = run_cli_output(&["arch", "--if-configured"], temp.path());
    assert_eq!(output.code, 0, "stderr: {}", output.stderr);
    assert_eq!(
        output.stdout,
        "Note: no architecture declaration found (unconfigured project root(s): .); skipping.\n"
    );
    assert!(output.stderr.is_empty(), "{}", output.stderr);
}

#[rstest::rstest]
#[case::clean(
    indoc! {r"
        omnicoach_arch::architecture_component!(Core);
        pub fn compute() -> i32 {
            1
        }
    "},
    0,
    &["Architecture OK: 1 project(s)"]
)]
#[case::violation(
    indoc! {r"
        omnicoach_arch::architecture_component!(Core);
        pub fn compute() -> i32 {
            crate::app::run()
        }
    "},
    1,
    &["undeclared-component-dependency", "Architecture FAILED: 1 project(s) (3 component(s)), 1 violation(s)."]
)]
fn test_architecture_if_configured_enforces_configured_crate(
    #[case] core_source: &str,
    #[case] expected_code: i32,
    #[case] expected_fragments: &[&str],
) {
    let temp = tempfile::tempdir().unwrap();
    write_rust_architecture_crate(temp.path(), "sample");
    write_fixture_files(temp.path(), &[("src/core.rs", core_source)]);

    let output = run_cli_output(&["arch", "--if-configured"], temp.path());
    assert_eq!(output.code, expected_code, "stderr: {}", output.stderr);
    assert!(
        expected_fragments
            .iter()
            .all(|fragment| output.stdout.contains(fragment)),
        "expected {expected_fragments:?} in:\n{}",
        output.stdout
    );
    assert!(output.stderr.is_empty(), "{}", output.stderr);
}

#[test]
fn test_architecture_if_configured_missing_path_exits_two() {
    let temp = tempfile::tempdir().unwrap();

    let output = run_cli_output(&["arch", "--if-configured", "missing-dir"], temp.path());
    assert_eq!(
        output.code, 2,
        "stdout: {}\nstderr: {}",
        output.stdout, output.stderr
    );
    assert!(
        output.stderr.contains("Path does not exist"),
        "{}",
        output.stderr
    );
    assert!(output.stdout.is_empty(), "{}", output.stdout);
}

#[rstest::rstest]
#[case::malformed_toml(".omnicoach.toml", b"[invalid".as_slice(), "Failed to load configuration")]
#[case::empty_architecture_table(
    ".omnicoach.toml",
    b"[architecture]\ntransitive-dependencies = false\n".as_slice(),
    "must declare at least one `[[architecture.components]]` entry"
)]
#[case::explicit_empty_architecture_components(
    ".omnicoach.toml",
    b"[architecture]\ncomponents = []\n".as_slice(),
    "must declare at least one `[[architecture.components]]` entry"
)]
#[case::empty_macro(
    "src/architecture.rs",
    b"omnicoach_arch::define_architecture! {}\n".as_slice(),
    "must declare at least one component"
)]
#[case::invalid_macro(
    "src/architecture.rs",
    b"omnicoach_arch::define_architecture! { ??? }\n".as_slice(),
    "invalid `define_architecture!` declaration"
)]
#[case::unreadable_architecture_file(
    "src/architecture.rs",
    b"\xff\xfe".as_slice(),
    "failed to read"
)]
fn test_architecture_if_configured_preserves_error_exit_codes(
    #[case] relative_path: &str,
    #[case] bytes: &[u8],
    #[case] expected_stderr: &str,
) {
    let temp = tempfile::tempdir().unwrap();
    write_fixture_files(
        temp.path(),
        &[
            (
                "Cargo.toml",
                indoc! {r#"
                    [package]
                    name = "broken"
                    version = "0.1.0"
                    edition = "2024"
                "#},
            ),
            ("src/lib.rs", "pub fn value() -> i32 { 1 }\n"),
        ],
    );
    fs::write(temp.path().join(relative_path), bytes).unwrap();

    let output = run_cli_output(&["arch", "--if-configured"], temp.path());
    assert_eq!(
        output.code, 2,
        "stdout: {}\nstderr: {}",
        output.stdout, output.stderr
    );
    assert!(output.stderr.contains(expected_stderr), "{}", output.stderr);
    assert!(output.stdout.is_empty(), "{}", output.stdout);
}

#[test]
fn test_architecture_rejects_empty_toml_architecture_paired_with_rust_macro() {
    let temp = tempfile::tempdir().unwrap();
    write_rust_architecture_crate(temp.path(), "sample");
    fs::write(
        temp.path().join(".omnicoach.toml"),
        "[architecture]\ntransitive-dependencies = false\n",
    )
    .unwrap();

    let output = run_cli_output(&["arch"], temp.path());
    assert_eq!(
        output.code, 2,
        "stdout: {}\nstderr: {}",
        output.stdout, output.stderr
    );
    assert!(
        output
            .stderr
            .contains("must declare at least one `[[architecture.components]]` entry"),
        "{}",
        output.stderr
    );
    assert!(output.stdout.is_empty(), "{}", output.stdout);
}

#[rstest::rstest]
#[case::source_file("src/broken.rs")]
#[case::architecture_file("src/architecture.rs")]
fn test_architecture_unreadable_file_exits_two_without_ok(#[case] relative_path: &str) {
    let temp = tempfile::tempdir().unwrap();
    write_rust_architecture_crate(temp.path(), "sample");
    fs::write(temp.path().join(relative_path), [0xff_u8, 0xfe_u8]).unwrap();

    let output = run_cli_output(&["arch"], temp.path());
    assert_eq!(
        output.code, 2,
        "stdout: {}\nstderr: {}",
        output.stdout, output.stderr
    );
    assert!(output.stderr.contains(relative_path), "{}", output.stderr);
    assert!(
        output
            .stderr
            .to_ascii_lowercase()
            .contains("failed to read"),
        "{}",
        output.stderr
    );
    assert!(
        !output.stdout.contains("Architecture OK"),
        "{}",
        output.stdout
    );
}

#[test]
fn test_architecture_python_unreadable_file_exits_two_over_violation() {
    let temp = tempfile::tempdir().unwrap();
    write_fixture_files(
        temp.path(),
        &[
            (
                ".omnicoach.toml",
                indoc! {r#"
                    [[architecture.components]]
                    name = "Alpha"
                    roots = ["alpha"]

                    [[architecture.components]]
                    name = "Beta"
                    roots = ["beta"]
                "#},
            ),
            ("alpha.py", "import beta\n"),
            ("beta.py", "value = 1\n"),
        ],
    );
    fs::write(temp.path().join("broken.py"), [0xff_u8, 0xfe_u8]).unwrap();

    let output = run_cli_output(&["arch"], temp.path());
    assert_eq!(
        output.code, 2,
        "stdout: {}\nstderr: {}",
        output.stdout, output.stderr
    );
    assert!(
        output.stderr.contains("Failed to read file"),
        "{}",
        output.stderr
    );
    assert!(
        output.stdout.contains("undeclared-component-dependency"),
        "{}",
        output.stdout
    );
    assert!(
        !output.stdout.contains("Architecture OK"),
        "{}",
        output.stdout
    );
}

#[test]
fn test_architecture_mixed_workspace_lists_unconfigured_and_omits_virtual_root() {
    let temp = tempfile::tempdir().unwrap();
    write_fixture_files(
        temp.path(),
        &[
            (
                "Cargo.toml",
                indoc! {r#"
                    [workspace]
                    members = ["crates/configured", "crates/plain"]
                    resolver = "3"
                "#},
            ),
            (
                "crates/plain/Cargo.toml",
                indoc! {r#"
                    [package]
                    name = "plain"
                    version = "0.1.0"
                    edition = "2024"
                "#},
            ),
            ("crates/plain/src/lib.rs", "pub fn value() -> i32 { 1 }\n"),
        ],
    );
    write_rust_architecture_crate(&temp.path().join("crates/configured"), "configured");

    let output = run_cli_output(&["arch"], temp.path());
    assert_eq!(output.code, 0, "stderr: {}", output.stderr);
    assert!(
        output
            .stdout
            .contains("Architecture OK: 1 project(s) (3 component(s)), 0 violations."),
        "{}",
        output.stdout
    );
    assert!(
        output.stdout.contains(
            "Note: 1 other project root(s) have no architecture declaration: crates/plain"
        ),
        "{}",
        output.stdout
    );
}

#[test]
fn test_architecture_ignores_config_ignore_and_per_file_ignores() {
    let temp = tempfile::tempdir().unwrap();
    write_rust_architecture_crate(temp.path(), "sample");
    write_fixture_files(
        temp.path(),
        &[
            (
                ".omnicoach.toml",
                indoc! {r#"
                    ignore = ["missing-suppression-reason"]

                    [per-file-ignores]
                    "src/core.rs" = ["unused-suppression"]
                "#},
            ),
            (
                "src/core.rs",
                indoc! {r"
                    omnicoach_arch::architecture_component!(Core);
                    // omni:ignore [undeclared-component-dependency]
                    use crate::app::run;
                    // omni:ignore [private-component-import] -- stale
                    pub fn compute() -> i32 {
                        1
                    }
                "},
            ),
        ],
    );

    let output = run_cli_output(&["arch"], temp.path());
    assert_eq!(output.code, 1, "stderr: {}", output.stderr);
    assert!(
        output.stdout.contains("missing-suppression-reason"),
        "{}",
        output.stdout
    );
    assert!(
        output.stdout.contains("unused-suppression"),
        "{}",
        output.stdout
    );
}

#[rstest::rstest]
#[case::global_select(&["--select", "testing", "arch"], "does not accept")]
#[case::global_ignore(&["--ignore", "opinionated", "arch"], "does not accept")]
#[case::top_diff(&["--diff", "arch"], "does not accept")]
#[case::top_diff_rev(&["--diff-rev", "@-", "arch"], "does not accept")]
#[case::sub_diff(&["arch", "--diff"], "unexpected argument")]
#[case::sub_diff_rev(&["arch", "--diff-rev", "@-"], "unexpected argument")]
#[case::sub_select(&["arch", "--select", "testing"], "unexpected argument")]
#[case::sub_ignore(&["arch", "--ignore", "opinionated"], "unexpected argument")]
#[case::global_config_with_if_configured(
    &["--config", "missing.toml", "arch", "--if-configured"],
    "does not accept `--if-configured` together with `--config`"
)]
#[case::sub_config_before_if_configured(
    &["arch", "--config", "missing.toml", "--if-configured"],
    "cannot be used with"
)]
#[case::sub_config_after_if_configured(
    &["arch", "--if-configured", "--config", "missing.toml"],
    "cannot be used with"
)]
#[case::global_existing_config_with_if_configured(
    &["--config", "existing.toml", "arch", "--if-configured"],
    "does not accept `--if-configured` together with `--config`"
)]
#[case::duplicate_top_and_sub_config(
    &["--config", "existing.toml", "arch", "--config", "existing.toml"],
    "cannot be specified both before and after"
)]
fn test_architecture_rejects_incompatible_flags(
    #[case] args: &[&str],
    #[case] expected_stderr: &str,
) {
    let temp = tempfile::tempdir().unwrap();
    write_fixture_files(temp.path(), &[("existing.toml", "select = [\"naming\"]\n")]);

    let output = run_cli_output(args, temp.path());
    assert_eq!(
        output.code, 2,
        "stdout: {}\nstderr: {}",
        output.stdout, output.stderr
    );
    assert!(output.stderr.contains(expected_stderr), "{}", output.stderr);
    assert!(output.stdout.is_empty(), "{}", output.stdout);
}

#[rstest::rstest]
#[case::select(
    r#"select = ["undeclared-component-dependency"]"#,
    "in `select`",
    "omni:ignore [undeclared-component-dependency] -- <reason>",
    "[rules.undeclared-component-dependency]"
)]
#[case::ignore(
    r#"ignore = ["undeclared-component-dependency"]"#,
    "in `ignore`",
    "omni:ignore [undeclared-component-dependency] -- <reason>",
    "[rules.undeclared-component-dependency]"
)]
#[case::per_file(
    "[per-file-ignores]\n\"src/**\" = [\"undeclared-component-dependency\"]\n",
    "in `per-file-ignores.\"src/**\"`",
    "omni:ignore [undeclared-component-dependency] -- <reason>",
    "[rules.undeclared-component-dependency]"
)]
#[case::rules_table(
    "[rules.undeclared-component-dependency]\nenforcement-mode = \"ban\"\n",
    "in `[rules]`",
    "omni:ignore [undeclared-component-dependency] -- <reason>",
    "[rules.undeclared-component-dependency]"
)]
#[case::file_level_audit(
    r#"ignore = ["file-level-architecture-suppression"]"#,
    "is an architecture check, not a selectable code rule",
    "cannot be disabled via config or inline directives",
    "omni:ignore [file-level-architecture-suppression]"
)]
fn test_architecture_rejects_architecture_check_in_config(
    #[case] config_toml: &str,
    #[case] expected_location: &str,
    #[case] expected_hint: &str,
    #[case] forbidden_snippet: &str,
) {
    let temp = tempfile::tempdir().unwrap();
    fs::write(temp.path().join(".omnicoach.toml"), config_toml).unwrap();

    let output = run_cli_output(&["arch"], temp.path());
    assert_eq!(output.code, 2, "stdout: {}", output.stdout);
    assert!(
        output.stderr.contains(expected_location),
        "{}",
        output.stderr
    );
    assert!(output.stderr.contains(expected_hint), "{}", output.stderr);
    assert!(
        !output.stderr.contains(forbidden_snippet),
        "{}",
        output.stderr
    );
}

#[test]
fn test_deleted_architecture_topic_is_unknown_selector() {
    let temp = tempfile::tempdir().unwrap();
    fs::write(
        temp.path().join(".omnicoach.toml"),
        "select = [\"architecture\"]\n",
    )
    .unwrap();

    let output = run_cli_output(&["code", "."], temp.path());
    assert_eq!(output.code, 2, "stdout: {}", output.stdout);
    assert!(
        output.stderr.contains("`architecture`"),
        "{}",
        output.stderr
    );
    assert!(
        !output
            .stderr
            .contains("is an architecture check, not a selectable code rule"),
        "{}",
        output.stderr
    );
}

#[test]
fn test_architecture_counts_reasoned_inline_suppression() {
    let temp = tempfile::tempdir().unwrap();
    write_rust_architecture_crate(temp.path(), "sample");
    fs::write(
        temp.path().join("src/core.rs"),
        indoc! {r"
            omnicoach_arch::architecture_component!(Core);
            // omni:ignore [undeclared-component-dependency] -- deliberate bridge
            use crate::app::run;
            pub fn compute() -> i32 {
                1
            }
        "},
    )
    .unwrap();

    let output = run_cli_output(&["arch"], temp.path());
    assert_eq!(
        output.code, 0,
        "stdout: {}\nstderr: {}",
        output.stdout, output.stderr
    );
    assert!(
        output.stdout.contains(
            "Architecture OK: 1 project(s) (3 component(s)), 0 violations, 1 suppressed."
        ),
        "{}",
        output.stdout
    );
}

#[test]
fn test_architecture_rejects_file_level_suppression() {
    let temp = tempfile::tempdir().unwrap();
    write_rust_architecture_crate(temp.path(), "sample");
    fs::write(
        temp.path().join("src/core.rs"),
        indoc! {r"
            // omni:disable-file [undeclared-component-dependency] -- deliberate bridge
            omnicoach_arch::architecture_component!(Core);
            use crate::app::run;
            pub fn compute() -> i32 {
                1
            }
        "},
    )
    .unwrap();

    let output = run_cli_output(&["arch"], temp.path());
    assert_eq!(output.code, 1, "stderr: {}", output.stderr);
    assert!(
        output
            .stdout
            .contains("file-level-architecture-suppression"),
        "{}",
        output.stdout
    );
    assert!(
        output.stdout.contains("undeclared-component-dependency"),
        "{}",
        output.stdout
    );
    assert!(
        output
            .stdout
            .contains("Architecture FAILED: 1 project(s) (3 component(s)), 2 violation(s)."),
        "{}",
        output.stdout
    );
}

#[test]
fn test_code_still_honors_code_rule_in_mixed_file_level_suppression() {
    let suppressed_temp = tempfile::tempdir().unwrap();
    let unsuppressed_temp = tempfile::tempdir().unwrap();
    let core_body = indoc! {r"
        omnicoach_arch::architecture_component!(Core);
        pub fn compute() -> i32 {
            let k = 1;
            k
        }
    "};
    let suppressed_core = format!(
        "// omni:disable-file [undeclared-component-dependency, single-letter-name] -- legacy\n\
         {core_body}"
    );
    write_rust_architecture_crate(suppressed_temp.path(), "sample");
    write_rust_architecture_crate(unsuppressed_temp.path(), "sample");
    fs::write(suppressed_temp.path().join("src/core.rs"), suppressed_core).unwrap();
    fs::write(unsuppressed_temp.path().join("src/core.rs"), core_body).unwrap();

    let code_output = run_cli_output(&["code", "."], suppressed_temp.path());
    let unsuppressed_code_output = run_cli_output(&["code", "."], unsuppressed_temp.path());
    let architecture_output = run_cli_output(&["arch"], suppressed_temp.path());
    assert_eq!(
        code_output.code, 0,
        "stdout: {}\nstderr: {}",
        code_output.stdout, code_output.stderr
    );
    assert!(
        unsuppressed_code_output
            .stdout
            .contains("single-letter-name"),
        "{}",
        unsuppressed_code_output.stdout
    );
    assert_eq!(
        architecture_output.code, 1,
        "stderr: {}",
        architecture_output.stderr
    );
    assert!(
        architecture_output
            .stdout
            .contains("file-level-architecture-suppression"),
        "{}",
        architecture_output.stdout
    );
}

#[test]
fn test_architecture_skips_rust_only_suppression_in_python_and_ignores_noqa() {
    let temp = tempfile::tempdir().unwrap();
    write_fixture_files(
        temp.path(),
        &[
            (
                ".omnicoach.toml",
                indoc! {r#"
                    [[architecture.components]]
                    name = "Alpha"
                    roots = ["alpha"]
                "#},
            ),
            (
                "alpha.py",
                indoc! {r"
                    # omni:ignore [missing-architecture-root] -- rust only check
                    value = 1  # noqa
                "},
            ),
        ],
    );

    let output = run_cli_output(&["arch"], temp.path());
    assert_eq!(
        output.code, 0,
        "stdout: {}\nstderr: {}",
        output.stdout, output.stderr
    );
    assert!(
        output
            .stdout
            .contains("Architecture OK: 1 project(s) (1 component(s)), 0 violations."),
        "{}",
        output.stdout
    );
}

#[test]
fn test_architecture_json_clean_stdout_is_empty() {
    let temp = tempfile::tempdir().unwrap();
    write_rust_architecture_crate(temp.path(), "sample");

    let output = run_cli_output(&["arch", "--format", "json"], temp.path());
    assert_eq!(output.code, 0, "stderr: {}", output.stderr);
    assert!(output.stdout.is_empty(), "{}", output.stdout);
}

#[test]
fn test_code_ignores_architecture_and_allows_architecture_suppression() {
    let temp = tempfile::tempdir().unwrap();
    write_rust_architecture_crate(temp.path(), "sample");
    write_fixture_files(
        temp.path(),
        &[
            (
                "src/architecture.rs",
                indoc! {r"
                    omnicoach_arch::architecture_component!(Architecture);
                    omnicoach_arch::define_architecture! {
                        Architecture => [],
                        Core => [],
                        Ghost => [Core],
                        App => [Core],
                    }
                "},
            ),
            (
                "src/core.rs",
                indoc! {r"
                    omnicoach_arch::architecture_component!(Core);
                    pub fn compute() -> i32 {
                        // omni:ignore [undeclared-component-dependency] -- deliberate bridge
                        crate::app::run()
                    }
                    pub fn compute_unsuppressed() -> i32 {
                        crate::app::run()
                    }
                "},
            ),
        ],
    );

    let code_output = run_cli_output(&["code", "."], temp.path());
    let architecture_output = run_cli_output(&["arch"], temp.path());
    assert_eq!(
        code_output.code, 0,
        "stdout: {}\nstderr: {}",
        code_output.stdout, code_output.stderr
    );
    assert_eq!(
        architecture_output.code, 1,
        "stderr: {}",
        architecture_output.stderr
    );
    assert!(
        architecture_output
            .stdout
            .contains("undeclared-component-dependency"),
        "{}",
        architecture_output.stdout
    );
    assert!(
        architecture_output
            .stdout
            .contains("missing-architecture-root"),
        "{}",
        architecture_output.stdout
    );
}

#[rstest::rstest]
#[case::component_rule("undeclared-component-dependency")]
#[case::file_level_audit("file-level-architecture-suppression")]
fn test_explain_architecture_check_omits_configuration_and_tags(#[case] check_name: &str) {
    let temp = tempfile::tempdir().unwrap();

    let output = run_cli_output(&["--explain", check_name], temp.path());
    assert_eq!(output.code, 0, "stderr: {}", output.stderr);
    assert!(
        output
            .stdout
            .contains("always enabled via `omnicoach arch`"),
        "{}",
        output.stdout
    );
    assert!(
        !output.stdout.contains("## Configuration"),
        "{}",
        output.stdout
    );
    assert!(!output.stdout.contains("## Tags"), "{}", output.stdout);
}

#[test]
fn test_architecture_nested_project_without_source_roots_is_not_poisoned_by_root() {
    let temp = tempfile::tempdir().unwrap();
    write_fixture_files(
        temp.path(),
        &[
            (
                ".omnicoach.toml",
                indoc! {r#"
                    [context]
                    source-roots = ["packages/a/src"]

                    [[architecture.components]]
                    name = "PkgA"
                    roots = ["pkg_a"]
                "#},
            ),
            ("packages/a/pyproject.toml", "[project]\nname = \"a\"\n"),
            ("packages/a/src/pkg_a/__init__.py", "value = 1\n"),
            ("packages/c/pyproject.toml", "[project]\nname = \"c\"\n"),
            (
                "packages/c/.omnicoach.toml",
                indoc! {r#"
                    [[architecture.components]]
                    name = "Alpha"
                    roots = ["alpha"]

                    [[architecture.components]]
                    name = "Beta"
                    roots = ["beta"]
                "#},
            ),
            ("packages/c/src/alpha/__init__.py", "import beta\n"),
            ("packages/c/src/beta/__init__.py", "value = 1\n"),
        ],
    );

    let output = run_cli_output(&["arch"], temp.path());
    assert_eq!(output.code, 1, "stderr: {}", output.stderr);
    assert!(
        output.stdout.contains("packages/c/src/alpha/__init__.py"),
        "{}",
        output.stdout
    );
    assert!(
        output.stdout.contains("undeclared-component-dependency"),
        "{}",
        output.stdout
    );
    assert!(
        output
            .stdout
            .contains("Architecture FAILED: 2 project(s) (3 component(s)), 1 violation(s)."),
        "{}",
        output.stdout
    );
}

#[test]
fn test_architecture_ignores_global_user_config() {
    let temp = tempfile::tempdir().unwrap();
    let config_home = temp.path().join("xdg");
    let configured = temp.path().join("configured");
    let plain = temp.path().join("plain");
    write_fixture_files(
        &config_home,
        &[(
            "omnicoach/config.toml",
            indoc! {r#"
                select = ["architecture"]

                [context]
                test-patterns = ["**/*.rs"]
            "#},
        )],
    );
    write_rust_architecture_crate(&configured, "sample");
    fs::write(
        configured.join("src/core.rs"),
        indoc! {r"
            omnicoach_arch::architecture_component!(Core);
            pub fn compute() -> i32 {
                crate::app::run()
            }
        "},
    )
    .unwrap();
    write_fixture_files(
        &plain,
        &[
            (
                "Cargo.toml",
                indoc! {r#"
                    [package]
                    name = "plain"
                    version = "0.1.0"
                    edition = "2024"
                "#},
            ),
            ("src/lib.rs", "pub fn value() -> i32 { 1 }\n"),
        ],
    );

    let configured_output =
        run_cli_output_with_config_home(&["arch"], Some(&configured), &config_home);
    let plain_output = run_cli_output_with_config_home(&["arch"], Some(&plain), &config_home);
    assert_eq!(
        configured_output.code, 1,
        "stdout: {}\nstderr: {}",
        configured_output.stdout, configured_output.stderr
    );
    assert!(
        configured_output
            .stdout
            .contains("undeclared-component-dependency"),
        "{}",
        configured_output.stdout
    );
    assert_eq!(plain_output.code, 2, "stdout: {}", plain_output.stdout);
    assert!(
        plain_output
            .stderr
            .contains("no architecture declaration found"),
        "{}",
        plain_output.stderr
    );
}

#[test]
fn test_architecture_root_single_file_expands_nested_subpackage_inheriting_toml() {
    let temp = tempfile::tempdir().unwrap();
    write_fixture_files(
        temp.path(),
        &[
            (
                ".omnicoach.toml",
                indoc! {r#"
                    [[architecture.components]]
                    name = "Root"
                    roots = ["root_pkg"]

                    [[architecture.components]]
                    name = "Sub"
                    roots = ["sub_pkg"]
                "#},
            ),
            ("pyproject.toml", "[project]\nname = \"root\"\n"),
            ("root_pkg/__init__.py", "value = 1\n"),
            ("packages/sub/pyproject.toml", "[project]\nname = \"sub\"\n"),
            (
                "packages/sub/src/sub_pkg/__init__.py",
                "from root_pkg import value\n",
            ),
        ],
    );

    let output = run_cli_output(&["arch", "root_pkg/__init__.py"], temp.path());
    assert_eq!(output.code, 1, "stderr: {}", output.stderr);
    assert!(
        output
            .stdout
            .contains("packages/sub/src/sub_pkg/__init__.py"),
        "{}",
        output.stdout
    );
    assert!(
        output.stdout.contains("undeclared-component-dependency"),
        "{}",
        output.stdout
    );
    assert!(
        output
            .stdout
            .contains("Architecture FAILED: 1 project(s) (2 component(s)), 1 violation(s)."),
        "{}",
        output.stdout
    );
}

#[test]
fn test_architecture_unconfigured_working_dir_displays_dot() {
    let temp = tempfile::tempdir().unwrap();
    write_fixture_files(
        temp.path(),
        &[
            ("pyproject.toml", "[project]\nname = \"root\"\n"),
            ("root.py", "value = 1\n"),
        ],
    );
    write_rust_architecture_crate(&temp.path().join("crates/configured"), "configured");

    let output = run_cli_output(&["arch"], temp.path());
    assert_eq!(output.code, 0, "stderr: {}", output.stderr);
    assert!(
        output
            .stdout
            .contains("Note: 1 other project root(s) have no architecture declaration: ."),
        "{}",
        output.stdout
    );
}

#[test]
fn test_hook_architecture_lane_ignores_global_user_context_and_architecture() {
    let temp = tempfile::tempdir().unwrap();
    let config_home = temp.path().join("xdg");
    let repo = temp.path().join("repo");
    let artifact_dir = temp.path().join("artifacts");
    fs::create_dir_all(&artifact_dir).unwrap();
    write_fixture_files(
        &config_home,
        &[(
            "omnicoach/config.toml",
            indoc! {r#"
                [context]
                test-patterns = ["**/*.rs"]

                [[architecture.components]]
                name = "Global"
                roots = ["global_pkg"]
            "#},
        )],
    );
    write_rust_architecture_crate(&repo, "sample");
    let payload = serde_json::json!({
        "workspacePaths": [&repo],
        "artifactDirectoryPath": &artifact_dir,
        "toolCall": {
            "name": "write_file",
            "args": {
                "Path": repo.join("src/core.rs"),
                "Content": indoc! {r"
                    omnicoach_arch::architecture_component!(Core);
                    pub fn compute() -> i32 {
                        crate::app::run()
                    }
                "},
            },
        },
    })
    .to_string();

    let pre_tool_stdout =
        run_hook_stdin_with_config_home("pre-tool-use", &payload, Some(&repo), &config_home);
    let pre_invocation_stdout = run_pre_invocation_hook(&repo, &artifact_dir);
    assert_eq!(pre_tool_stdout.trim(), "");
    assert!(
        pre_invocation_stdout.contains("undeclared-component-dependency"),
        "{pre_invocation_stdout}"
    );
}

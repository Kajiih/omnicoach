//! Agent-neutral evaluation of an intercepted tool call: command lint for shell commands and
//! diff-scoped code lint and architecture contract coaching for file edits.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use super::approval::evaluate_rm_policy;
use super::escalation::evaluate_command_diagnostics;
use super::event::{FileEdit, PreToolDecision, PreToolUseEvent, ToolCallPayload};
use super::virtual_edit::{VirtualFile, apply_virtual_edit};
use super::warning_queue::{QueuedWarning, WarningKind};
use crate::code_lint::runner::{
    VirtualFileReport, VirtualRuleFilter, evaluate_virtual_file,
    filter_code_against_kept_architecture,
};
use crate::command_lint::command::ParsedCommand;
use crate::command_lint::contract::{CommandContext, SandboxMode};
use crate::command_lint::runner::run_command_lint_parsed;
use crate::config::Config;
use crate::diagnostic::{Diagnostic, Language, RuleName};
use crate::paths::{
    canonicalize_paths_against_cwd, has_parent_dir_component, is_rooted_path, path_is_within,
    resolve_against_cwd, resolve_canonical_against_cwd,
};
use crate::rule_selection::{
    ConfigOverrides, discover_project_root, load_command_config_from_root, load_config_from_root,
};

/// Outcome of evaluating a tool call before it runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ToolCallOutcome {
    /// Whether the tool call may run.
    pub(super) decision: PreToolDecision,
    /// Code lint warnings introduced by a file edit (on modified lines or net-new on unmodified
    /// lines), one structured warning per diagnostic. How and when they reach the model depends on
    /// what the agent's hooks support, so delivering them is the adapter's job.
    pub(super) warnings: Vec<QueuedWarning>,
}

/// Evaluates a tool call against the repository on disk.
pub(super) fn evaluate_pre_tool_use(event: &PreToolUseEvent) -> ToolCallOutcome {
    evaluate_pre_tool_use_with_runner(event, run_command_lint_parsed)
}

fn evaluate_pre_tool_use_with_runner(
    event: &PreToolUseEvent,
    run_lint: impl FnOnce(&ParsedCommand, &Config, &CommandContext) -> Vec<Diagnostic>,
) -> ToolCallOutcome {
    match &event.payload {
        ToolCallPayload::RunCommand {
            command_line,
            cwd,
            sandbox_mode,
        } => ToolCallOutcome {
            decision: check_command(
                command_line,
                cwd.as_deref(),
                *sandbox_mode,
                event.scratch_dir.as_deref(),
                &event.workspace_paths,
                run_lint,
            ),
            warnings: Vec::new(),
        },
        ToolCallPayload::FileEdit { path, edit } => ToolCallOutcome {
            decision: PreToolDecision::NoObjection,
            warnings: lint_proposed_edit(event, path, edit),
        },
        ToolCallPayload::Other => ToolCallOutcome {
            decision: PreToolDecision::NoObjection,
            warnings: Vec::new(),
        },
    }
}

fn check_command(
    command_line: &str,
    cwd: Option<&Path>,
    sandbox_mode: SandboxMode,
    scratch_dir: Option<&Path>,
    workspace_paths: &[PathBuf],
    run_lint: impl FnOnce(&ParsedCommand, &Config, &CommandContext) -> Vec<Diagnostic>,
) -> PreToolDecision {
    let raw_cwd = cwd.unwrap_or_else(|| Path::new(""));
    let working_directory = resolve_in_workspace(raw_cwd, workspace_paths);
    let relative_base_dir = (!raw_working_dir_has_parent_dir(raw_cwd, workspace_paths))
        .then_some(working_directory.as_path());
    let canonical_workspaces = canonicalize_paths_against_cwd(workspace_paths, None);
    let canonical_working_dir =
        resolve_canonical_against_cwd(raw_cwd, canonical_workspaces.first().map(PathBuf::as_path));
    let project_root = resolve_project_root(&canonical_working_dir, &canonical_workspaces);
    let Some(config) = load_hook_config(&project_root, load_command_config_from_root) else {
        return PreToolDecision::NoObjection;
    };

    let mut context = CommandContext::new(&working_directory).with_sandbox_mode(sandbox_mode);
    if let Some(dir) = scratch_dir {
        context = context.with_scratch_dir(dir);
    }
    let parsed = ParsedCommand::new(command_line);
    evaluate_command_decision(
        &parsed,
        |parsed_cmd| run_lint(parsed_cmd, &config, &context),
        |parsed_cmd| {
            evaluate_rm_policy(
                parsed_cmd,
                relative_base_dir,
                context.sandbox_mode(),
                config.hook.rm,
            )
        },
    )
}

fn evaluate_command_decision(
    parsed: &ParsedCommand,
    run_lint: impl FnOnce(&ParsedCommand) -> Vec<Diagnostic>,
    evaluate_approval: impl FnOnce(&ParsedCommand) -> PreToolDecision,
) -> PreToolDecision {
    let diagnostics = run_lint(parsed);
    if !diagnostics.is_empty() {
        return evaluate_command_diagnostics(parsed, &diagnostics);
    }
    evaluate_approval(parsed)
}

fn raw_working_dir_has_parent_dir(raw_cwd: &Path, workspace_paths: &[PathBuf]) -> bool {
    has_parent_dir_component(raw_cwd)
        || (!is_rooted_path(raw_cwd)
            && workspace_paths
                .first()
                .is_some_and(|workspace| has_parent_dir_component(workspace)))
}

fn lint_proposed_edit(
    event: &PreToolUseEvent,
    raw_target_path: &Path,
    edit: &FileEdit,
) -> Vec<QueuedWarning> {
    let Some(ResolvedEditTarget {
        target_path: target_file_path,
        display_path: display_target_path,
        project_root,
    }) = resolve_edit_target(event, raw_target_path)
    else {
        return Vec::new();
    };

    let original_content = match std::fs::read_to_string(&target_file_path) {
        Ok(content) => Some(content),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => {
            eprintln!(
                "[omnicoach hook] skipping lint of {}: {error}",
                display_target_path.display()
            );
            return Vec::new();
        }
    };
    let Ok(virtual_file) = apply_virtual_edit(original_content.as_deref(), edit) else {
        return Vec::new();
    };
    let Some(config) = load_hook_config(&project_root, load_config_from_root) else {
        return Vec::new();
    };

    let VirtualFileReport {
        mut code,
        architecture,
    } = match evaluate_virtual_file(
        &project_root,
        &target_file_path,
        &virtual_file.content,
        &config,
        None,
    ) {
        Ok(report) => report,
        Err(error) => {
            eprintln!(
                "[omnicoach hook] skipping lint of {}: {error}",
                display_target_path.display()
            );
            return Vec::new();
        }
    };
    let post_architecture = match architecture {
        Ok(diagnostics) => Some(diagnostics),
        Err(error) => {
            eprintln!(
                "[omnicoach hook] skipping architecture check of {}: {error}",
                display_target_path.display()
            );
            None
        }
    };

    let baseline = evaluate_spillover_baseline(
        &code,
        post_architecture.as_deref().unwrap_or(&[]),
        original_content.as_deref(),
        &virtual_file,
        &project_root,
        &target_file_path,
        &config,
    );
    let (baseline_code, baseline_architecture) = match baseline {
        Some(report) => (Some(report.code), report.architecture.ok()),
        None => (None, None),
    };

    let kept_architecture = post_architecture.map_or_else(Vec::new, |diagnostics| {
        filter_diagnostics_against_baseline(diagnostics, baseline_architecture, &virtual_file)
    });
    filter_code_against_kept_architecture(&mut code, &kept_architecture);
    let kept_code = filter_diagnostics_against_baseline(code, baseline_code, &virtual_file);

    kept_architecture
        .iter()
        .map(|diagnostic| {
            format_warning(WarningKind::Architecture, &display_target_path, diagnostic)
        })
        .chain(
            kept_code.iter().map(|diagnostic| {
                format_warning(WarningKind::Code, &display_target_path, diagnostic)
            }),
        )
        .collect()
}

struct ResolvedEditTarget {
    target_path: PathBuf,
    display_path: PathBuf,
    project_root: PathBuf,
}

fn resolve_edit_target(
    event: &PreToolUseEvent,
    raw_target_path: &Path,
) -> Option<ResolvedEditTarget> {
    let display_path = resolve_in_workspace(raw_target_path, &event.workspace_paths);
    let canonical_workspaces = canonicalize_paths_against_cwd(&event.workspace_paths, None);
    let target_path = resolve_canonical_against_cwd(
        raw_target_path,
        canonical_workspaces.first().map(PathBuf::as_path),
    );
    let is_agent_owned_file = event
        .agent_owned_dir
        .as_ref()
        .filter(|agent_owned_dir| !agent_owned_dir.as_os_str().is_empty())
        .is_some_and(|agent_owned_dir| {
            let canonical_agent_dir = resolve_canonical_against_cwd(
                agent_owned_dir,
                canonical_workspaces.first().map(PathBuf::as_path),
            );
            path_is_within(&target_path, &canonical_agent_dir)
        });
    if is_agent_owned_file
        || !is_within_workspace(&target_path, &canonical_workspaces)
        || Language::from_path(&target_path).is_none()
    {
        return None;
    }
    let parent_directory = target_path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let project_root = resolve_project_root(parent_directory, &canonical_workspaces);
    Some(ResolvedEditTarget {
        target_path,
        display_path,
        project_root,
    })
}

fn evaluate_spillover_baseline(
    post_code: &[Diagnostic],
    post_architecture: &[Diagnostic],
    original_content: Option<&str>,
    virtual_file: &VirtualFile,
    project_root: &Path,
    target_file_path: &Path,
    config: &Config,
) -> Option<VirtualFileReport> {
    let before_source = original_content?;
    let code_rules = collect_unmodified_rule_names(post_code, virtual_file);
    let architecture_rules = collect_unmodified_rule_names(post_architecture, virtual_file);
    if code_rules.is_empty() && architecture_rules.is_empty() {
        return None;
    }
    evaluate_virtual_file(
        project_root,
        target_file_path,
        before_source,
        config,
        Some(VirtualRuleFilter {
            code: &code_rules,
            architecture: &architecture_rules,
        }),
    )
    .ok()
}

fn is_within_workspace(target_file_path: &Path, workspace_paths: &[PathBuf]) -> bool {
    workspace_paths.is_empty()
        || workspace_paths
            .iter()
            .any(|workspace| path_is_within(target_file_path, workspace))
}

fn collect_unmodified_rule_names(
    diagnostics: &[Diagnostic],
    virtual_file: &VirtualFile,
) -> Vec<RuleName> {
    diagnostics
        .iter()
        .filter(|diagnostic| {
            !virtual_file
                .modified_lines
                .contains(&diagnostic.location.line)
        })
        .map(|diagnostic| diagnostic.rule_name)
        .collect()
}

/// Keeps diagnostics on lines touched by the edit, plus net-new spillover onto unmodified
/// lines whose `(rule_name, summary)` multiplicity exceeds the pre-edit baseline.
///
/// Modified-line diagnostics bypass `baseline_counts` without decrementing it so adding a
/// violation on a modified line never unmasks a matching pre-existing violation on an unmodified
/// line.
fn filter_diagnostics_against_baseline(
    post_edit_diagnostics: Vec<Diagnostic>,
    baseline_diagnostics: Option<Vec<Diagnostic>>,
    virtual_file: &VirtualFile,
) -> Vec<Diagnostic> {
    let Some(baseline_diagnostics) = baseline_diagnostics else {
        return post_edit_diagnostics;
    };

    let mut baseline_counts: HashMap<(RuleName, String), usize> = HashMap::new();
    for diagnostic in baseline_diagnostics {
        if virtual_file
            .unmodified_old_lines
            .contains(&diagnostic.location.line)
        {
            *baseline_counts
                .entry((diagnostic.rule_name, diagnostic.message.summary))
                .or_default() += 1;
        }
    }

    post_edit_diagnostics
        .into_iter()
        .filter(|diagnostic| {
            if virtual_file
                .modified_lines
                .contains(&diagnostic.location.line)
            {
                return true;
            }
            let key = (diagnostic.rule_name, diagnostic.message.summary.clone());
            if let Some(count) = baseline_counts.get_mut(&key)
                && *count > 0
            {
                *count -= 1;
                false
            } else {
                true
            }
        })
        .collect()
}

/// Formats a diagnostic into a structured [`QueuedWarning`] carrying its lane, rule name, and
/// rendered warning block.
fn format_warning(kind: WarningKind, target_path: &Path, diagnostic: &Diagnostic) -> QueuedWarning {
    let mut warning = indoc::formatdoc! {"
        {}:{}:{}: [{}] {}
          Rationale: {}
          Suggestion: {}",
        target_path.display(),
        diagnostic.location.line,
        diagnostic.location.column,
        diagnostic.rule_name,
        diagnostic.message.summary,
        diagnostic.message.rationale,
        diagnostic.message.suggestion
    };
    if let Some(hint) = &diagnostic.message.explanation_hint {
        let _ = write!(warning, "\n  Or: {hint}");
    }
    QueuedWarning {
        kind,
        rule_name: diagnostic.rule_name.0.to_owned(),
        message: warning,
    }
}

fn resolve_in_workspace(raw_path: &Path, workspace_paths: &[PathBuf]) -> PathBuf {
    resolve_against_cwd(raw_path, workspace_paths.first().map(PathBuf::as_path))
}

fn resolve_project_root(directory: &Path, canonical_workspaces: &[PathBuf]) -> PathBuf {
    discover_project_root(directory)
        .or_else(|| {
            canonical_workspaces
                .iter()
                .find(|workspace| path_is_within(directory, workspace))
                .cloned()
        })
        .unwrap_or_else(|| directory.to_path_buf())
}

fn load_hook_config<E: std::fmt::Display>(
    project_root: &Path,
    load: impl FnOnce(&Path, &ConfigOverrides) -> Result<Config, E>,
) -> Option<Config> {
    match load(project_root, &ConfigOverrides::default()) {
        Ok(config) => Some(config),
        Err(error) => {
            eprintln!("[omnicoach hook] ignoring invalid config (failing open): {error}");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;
    use crate::command_lint::runner::run_command_lint_parsed_with;
    use crate::command_lint::vcs::{CommitSummary, JjClient};
    use crate::config::{HookConfig, HookRmConfig};
    use crate::diagnostic::SourceSpan;

    fn evaluate_pre_tool_use_with(
        event: &PreToolUseEvent,
        jj_client: &dyn JjClient,
    ) -> ToolCallOutcome {
        evaluate_pre_tool_use_with_runner(event, |parsed, config, context| {
            run_command_lint_parsed_with(parsed, config, context, jj_client)
        })
    }

    struct FakeVcsClient {
        description: String,
        conflict: bool,
    }

    impl JjClient for FakeVcsClient {
        fn query_revisions(
            &self,
            _repo_dir: &Path,
            _revset: &str,
        ) -> Result<Vec<CommitSummary>, String> {
            Ok(vec![CommitSummary {
                description: self.description.clone(),
                conflict: self.conflict,
                ..CommitSummary::default()
            }])
        }
    }

    struct RecordingVcsClient {
        queried_dirs: RefCell<Vec<PathBuf>>,
    }

    impl JjClient for RecordingVcsClient {
        fn query_revisions(
            &self,
            repo_dir: &Path,
            _revset: &str,
        ) -> Result<Vec<CommitSummary>, String> {
            self.queried_dirs.borrow_mut().push(repo_dir.to_path_buf());
            Ok(vec![CommitSummary::default()])
        }
    }

    #[test]
    fn evaluate_pre_tool_use_allows_safe_command() {
        let temp_dir = tempfile::tempdir().unwrap();
        let event = PreToolUseEvent {
            workspace_paths: vec![temp_dir.path().to_path_buf()],
            agent_owned_dir: None,
            scratch_dir: None,
            payload: ToolCallPayload::RunCommand {
                command_line: "jj status".to_owned(),
                cwd: None,
                sandbox_mode: SandboxMode::Sandboxed,
            },
        };
        let outcome = evaluate_pre_tool_use_with(
            &event,
            &FakeVcsClient {
                description: String::new(),
                conflict: false,
            },
        );
        assert_eq!(outcome.decision, PreToolDecision::NoObjection);
    }

    #[test]
    fn evaluate_pre_tool_use_forwards_sandbox_mode_to_command_lint() {
        let temp_dir = tempfile::tempdir().unwrap();
        let make_event = |sandbox_mode| PreToolUseEvent {
            workspace_paths: vec![temp_dir.path().to_path_buf()],
            agent_owned_dir: None,
            scratch_dir: None,
            payload: ToolCallPayload::RunCommand {
                command_line: "jj status | head -n 5".to_owned(),
                cwd: None,
                sandbox_mode,
            },
        };
        let fake_vcs = FakeVcsClient {
            description: String::new(),
            conflict: false,
        };
        let sandboxed_outcome =
            evaluate_pre_tool_use_with(&make_event(SandboxMode::Sandboxed), &fake_vcs);
        let bypassed_outcome =
            evaluate_pre_tool_use_with(&make_event(SandboxMode::Bypassed), &fake_vcs);

        assert_eq!(sandboxed_outcome.decision, PreToolDecision::NoObjection);
        assert!(
            matches!(
                bypassed_outcome.decision,
                PreToolDecision::Deny { ref reason }
                    if reason.contains("[unsandboxed-shell-pipeline]")
            ),
            "{:?}",
            bypassed_outcome.decision
        );
    }

    #[test]
    fn evaluate_pre_tool_use_forwards_scratch_dir_to_command_lint() {
        let temp_dir = tempfile::tempdir().unwrap();
        let scratch = temp_dir.path().join("brain/scratch");
        let scratch_posix = scratch.to_string_lossy().replace('\\', "/");
        let command_line = format!("rm -f {scratch_posix}/status.txt");
        let make_event = |scratch_dir, sandbox_mode| PreToolUseEvent {
            workspace_paths: vec![temp_dir.path().to_path_buf()],
            agent_owned_dir: None,
            scratch_dir,
            payload: ToolCallPayload::RunCommand {
                command_line: command_line.clone(),
                cwd: None,
                sandbox_mode,
            },
        };
        let fake_vcs = FakeVcsClient {
            description: String::new(),
            conflict: false,
        };

        let without_scratch =
            evaluate_pre_tool_use_with(&make_event(None, SandboxMode::Sandboxed), &fake_vcs);
        let with_scratch_sandboxed = evaluate_pre_tool_use_with(
            &make_event(Some(scratch.clone()), SandboxMode::Sandboxed),
            &fake_vcs,
        );
        let with_scratch_bypassed = evaluate_pre_tool_use_with(
            &make_event(Some(scratch), SandboxMode::Bypassed),
            &fake_vcs,
        );

        assert_eq!(without_scratch.decision, PreToolDecision::NoObjection);
        assert!(
            matches!(
                with_scratch_sandboxed.decision,
                PreToolDecision::Deny { ref reason } if reason.contains("[rm-in-scratch]")
            ),
            "{:?}",
            with_scratch_sandboxed.decision
        );
        assert!(
            matches!(
                with_scratch_bypassed.decision,
                PreToolDecision::Deny { ref reason } if reason.contains("[rm-in-scratch]")
            ),
            "{:?}",
            with_scratch_bypassed.decision
        );
    }

    #[test]
    fn evaluate_pre_tool_use_denies_jj_edit_on_described_commit() {
        let temp_dir = tempfile::tempdir().unwrap();
        let event = PreToolUseEvent {
            workspace_paths: vec![temp_dir.path().to_path_buf()],
            agent_owned_dir: None,
            scratch_dir: None,
            payload: ToolCallPayload::RunCommand {
                command_line: "jj edit main".to_owned(),
                cwd: None,
                sandbox_mode: SandboxMode::Sandboxed,
            },
        };
        let outcome = evaluate_pre_tool_use_with(
            &event,
            &FakeVcsClient {
                description: "feat: described commit".to_owned(),
                conflict: false,
            },
        );
        assert!(matches!(outcome.decision, PreToolDecision::Deny { .. }));
    }

    #[test]
    fn evaluate_pre_tool_use_resolves_multi_workspace_cwd_cd_and_repo_flag() {
        let temp_dir = tempfile::tempdir().unwrap();
        let ws1 = temp_dir.path().join("ws1");
        let ws2 = temp_dir.path().join("ws2");
        let ws3 = temp_dir.path().join("ws3");
        std::fs::create_dir_all(&ws1).unwrap();
        std::fs::create_dir_all(&ws2).unwrap();
        std::fs::create_dir_all(&ws3).unwrap();

        let event = PreToolUseEvent {
            workspace_paths: vec![ws1, ws2.clone()],
            agent_owned_dir: None,
            scratch_dir: None,
            payload: ToolCallPayload::RunCommand {
                command_line: "(cd ../ws3 && jj edit a) && jj edit -R ../ws1 b && jj edit c"
                    .to_owned(),
                cwd: Some(ws2.clone()),
                sandbox_mode: SandboxMode::Sandboxed,
            },
        };
        let recorder = RecordingVcsClient {
            queried_dirs: RefCell::new(Vec::new()),
        };
        let outcome = evaluate_pre_tool_use_with(&event, &recorder);

        assert_eq!(outcome.decision, PreToolDecision::NoObjection);
        assert_eq!(
            recorder.queried_dirs.into_inner(),
            vec![ws3, temp_dir.path().join("ws1"), ws2]
        );
    }

    #[test]
    fn evaluate_pre_tool_use_allows_file_edit_even_when_working_copy_described() {
        let temp_dir = tempfile::tempdir().unwrap();
        let event = PreToolUseEvent {
            workspace_paths: vec![temp_dir.path().to_path_buf()],
            agent_owned_dir: None,
            scratch_dir: None,
            payload: ToolCallPayload::FileEdit {
                path: PathBuf::from("src/test.rs"),
                edit: FileEdit::Overwrite("pub fn test_fn() {}\n".to_owned()),
            },
        };
        let outcome = evaluate_pre_tool_use_with(
            &event,
            &FakeVcsClient {
                description: "feat: described working copy".to_owned(),
                conflict: false,
            },
        );
        assert_eq!(outcome.decision, PreToolDecision::NoObjection);
    }

    #[test]
    fn evaluate_pre_tool_use_fails_open_when_config_is_invalid() {
        let temp_dir = tempfile::tempdir().unwrap();
        std::fs::write(
            temp_dir.path().join(".omnicoach.toml"),
            "select = [invalid syntax",
        )
        .unwrap();
        let event = PreToolUseEvent {
            workspace_paths: vec![temp_dir.path().to_path_buf()],
            agent_owned_dir: None,
            scratch_dir: None,
            payload: ToolCallPayload::RunCommand {
                command_line: "jj edit main".to_owned(),
                cwd: None,
                sandbox_mode: SandboxMode::Sandboxed,
            },
        };
        let outcome = evaluate_pre_tool_use_with(
            &event,
            &FakeVcsClient {
                description: "feat: described commit".to_owned(),
                conflict: false,
            },
        );
        assert_eq!(outcome.decision, PreToolDecision::NoObjection);
    }

    #[test]
    fn evaluate_pre_tool_use_blocks_traversal_into_agent_owned_dir() {
        let temp_dir = tempfile::tempdir().unwrap();
        let workspace = temp_dir.path().join("workspace");
        let artifacts = temp_dir.path().join("artifacts");
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::create_dir_all(&artifacts).unwrap();

        let bad_code = indoc::indoc! {"
            pub fn compute() -> i32 {
                let err = 1;
                err
            }
        "};
        let target_in_artifacts = workspace.join("../artifacts/notes.rs");

        let event = PreToolUseEvent {
            workspace_paths: vec![workspace],
            agent_owned_dir: Some(artifacts),
            scratch_dir: None,
            payload: ToolCallPayload::FileEdit {
                path: target_in_artifacts,
                edit: FileEdit::Overwrite(bad_code.to_owned()),
            },
        };
        let outcome = evaluate_pre_tool_use_with(
            &event,
            &FakeVcsClient {
                description: String::new(),
                conflict: false,
            },
        );
        assert_eq!(outcome.warnings, Vec::<QueuedWarning>::new());
    }

    #[test]
    fn evaluate_pre_tool_use_skips_file_outside_workspace_paths() {
        let temp_dir = tempfile::tempdir().unwrap();
        let workspace = temp_dir.path().join("workspace");
        std::fs::create_dir_all(&workspace).unwrap();

        let bad_code = indoc::indoc! {"
            pub fn compute() -> i32 {
                let err = 1;
                err
            }
        "};
        let outside_file = temp_dir.path().join("scratch.rs");

        let event = PreToolUseEvent {
            workspace_paths: vec![workspace],
            agent_owned_dir: None,
            scratch_dir: None,
            payload: ToolCallPayload::FileEdit {
                path: outside_file,
                edit: FileEdit::Overwrite(bad_code.to_owned()),
            },
        };
        let outcome = evaluate_pre_tool_use(&event);
        assert_eq!(outcome.warnings, Vec::<QueuedWarning>::new());
    }

    #[test]
    fn evaluate_pre_tool_use_reports_net_new_spillover_on_unmodified_line_and_suppresses_legacy_debt()
     {
        let temp_dir = tempfile::tempdir().unwrap();
        let file_path = temp_dir.path().join("billing.py");
        let initial_code = indoc::indoc! {r#"
            def legacy():
                x = 1
                return x

            def check_status(status: str) -> bool:
                return status == "payment settled"
        "#};
        std::fs::write(&file_path, initial_code).unwrap();

        let edit_code = indoc::indoc! {r#"
            STATUS_SETTLED = "payment settled"

            def is_settled(status: str) -> bool:
                return status == STATUS_SETTLED
        "#};

        let event = PreToolUseEvent {
            workspace_paths: vec![temp_dir.path().to_path_buf()],
            agent_owned_dir: None,
            scratch_dir: None,
            payload: ToolCallPayload::FileEdit {
                path: file_path,
                edit: FileEdit::Append(edit_code.to_owned()),
            },
        };
        let outcome = evaluate_pre_tool_use(&event);

        assert_eq!(outcome.warnings.len(), 1);
        assert_eq!(outcome.warnings[0].rule_name, "repeated-literal");
        assert!(outcome.warnings[0].message.contains("\"payment settled\""));
        assert!(
            !outcome
                .warnings
                .iter()
                .any(|warning| warning.rule_name == "single-letter-name")
        );
    }

    #[test]
    fn evaluate_pre_tool_use_does_not_unmask_unmodified_violation_when_same_violation_added_above()
    {
        let temp_dir = tempfile::tempdir().unwrap();
        let file_path = temp_dir.path().join("logic.py");
        let initial_code = indoc::indoc! {r"
            def legacy():
                k = 1
                return k
        "};
        std::fs::write(&file_path, initial_code).unwrap();

        let replacement_code = indoc::indoc! {r"
            def new_worker():
                k = 2
                return k

            def legacy():
                k = 1
                return k
        "};

        let event = PreToolUseEvent {
            workspace_paths: vec![temp_dir.path().to_path_buf()],
            agent_owned_dir: None,
            scratch_dir: None,
            payload: ToolCallPayload::FileEdit {
                path: file_path,
                edit: FileEdit::Overwrite(replacement_code.to_owned()),
            },
        };
        let outcome = evaluate_pre_tool_use(&event);

        let single_letter_warnings: Vec<&QueuedWarning> = outcome
            .warnings
            .iter()
            .filter(|warning| warning.rule_name == "single-letter-name")
            .collect();
        assert_eq!(single_letter_warnings.len(), 1);
        assert!(single_letter_warnings[0].message.contains("logic.py:2:"));
    }

    #[test]
    fn evaluate_pre_tool_use_does_not_suppress_new_spillover_when_deleted_line_had_same_violation()
    {
        let temp_dir = tempfile::tempdir().unwrap();
        let file_path = temp_dir.path().join("billing.py");
        let initial_code = indoc::indoc! {r#"
            def old_first(status: str) -> bool:
                return status == "payment settled"

            def old_second(status: str) -> bool:
                return status == "payment settled"

            def check_status(status: str) -> bool:
                return status == "payment settled"
        "#};
        std::fs::write(&file_path, initial_code).unwrap();

        let replacement_code = indoc::indoc! {r#"
            STATUS_SETTLED = "payment settled"

            def check_status(status: str) -> bool:
                return status == "payment settled"
        "#};
        let event = PreToolUseEvent {
            workspace_paths: vec![temp_dir.path().to_path_buf()],
            agent_owned_dir: None,
            scratch_dir: None,
            payload: ToolCallPayload::FileEdit {
                path: file_path,
                edit: FileEdit::Overwrite(replacement_code.to_owned()),
            },
        };
        let outcome = evaluate_pre_tool_use(&event);

        assert_eq!(outcome.warnings.len(), 1);
        assert_eq!(outcome.warnings[0].rule_name, "repeated-literal");
        assert!(outcome.warnings[0].message.contains("billing.py:4:"));
    }

    #[test]
    fn evaluate_pre_tool_use_suppresses_legacy_unused_suppression_on_unmodified_line() {
        let temp_dir = tempfile::tempdir().unwrap();
        let file_path = temp_dir.path().join("legacy.py");
        let initial_code = indoc::indoc! {r"
            def legacy():
                value = 1  # omni:ignore [nested-function] -- stale directive
                return value
        "};
        std::fs::write(&file_path, initial_code).unwrap();

        let event = PreToolUseEvent {
            workspace_paths: vec![temp_dir.path().to_path_buf()],
            agent_owned_dir: None,
            scratch_dir: None,
            payload: ToolCallPayload::FileEdit {
                path: file_path,
                edit: FileEdit::Append(
                    indoc::indoc! {r"


                        def total():
                            return 2
                    "}
                    .to_owned(),
                ),
            },
        };
        let outcome = evaluate_pre_tool_use(&event);

        assert!(
            !outcome
                .warnings
                .iter()
                .any(|warning| warning.rule_name == "unused-suppression"),
            "{:?}",
            outcome.warnings
        );
    }

    #[test]
    fn format_code_warning_includes_rationale_suggestion_and_optional_hint() {
        use crate::diagnostic::{LineColumn, SourceLocation, SourceSpan, ViolationMessage};

        let location = SourceLocation::file_span(
            "sample.rs",
            SourceSpan::new(0, 10),
            LineColumn { line: 1, column: 1 },
        );
        let mut message = ViolationMessage::new(
            "Summary message.",
            "Rationale explanation.",
            "Suggestion fix.",
        );
        message.explanation_hint = Some("Comment hint.".to_owned());

        let diagnostic = Diagnostic::new(RuleName("sample-rule"), message, location);
        let warning = format_warning(WarningKind::Code, Path::new("sample.rs"), &diagnostic);

        assert_eq!(
            warning,
            QueuedWarning {
                kind: WarningKind::Code,
                rule_name: "sample-rule".to_owned(),
                message: concat!(
                    "sample.rs:1:1: [sample-rule] Summary message.\n",
                    "  Rationale: Rationale explanation.\n",
                    "  Suggestion: Suggestion fix.\n",
                    "  Or: Comment hint.",
                )
                .to_owned(),
            }
        );
    }

    #[test]
    fn evaluate_pre_tool_use_handles_cross_file_spillover_and_suppresses_legacy_cross_file_debt() {
        let temp_dir = tempfile::tempdir().unwrap();
        let pkg_dir = temp_dir.path().join("pkg");
        let other_pkg_dir = temp_dir.path().join("other_pkg");
        std::fs::create_dir_all(&pkg_dir).unwrap();
        std::fs::create_dir_all(&other_pkg_dir).unwrap();
        std::fs::write(
            temp_dir.path().join("pyproject.toml"),
            "[project]\nname = \"demo\"\n",
        )
        .unwrap();
        std::fs::write(pkg_dir.join("__init__.py"), "").unwrap();
        std::fs::write(other_pkg_dir.join("__init__.py"), "").unwrap();
        std::fs::write(
            pkg_dir.join("interfaces.py"),
            indoc::indoc! {r"
                from typing import Protocol

                class Codec(Protocol):
                    def encode(self, item: str) -> bytes: ...
                    def decode(self, payload: bytes) -> str: ...
            "},
        )
        .unwrap();
        std::fs::write(
            other_pkg_dir.join("interfaces.py"),
            indoc::indoc! {r"
                from typing import Protocol

                class Store(Protocol):
                    def load(self, key: str) -> str: ...
                    def save(self, key: str, value: str) -> None: ...
            "},
        )
        .unwrap();

        let service_path = pkg_dir.join("service.py");
        let initial_service = indoc::indoc! {r"
            from .interfaces import Codec

            class LegacyCodec:
                def encode(self, item: str) -> bytes:
                    return item.encode()

                def decode(self, payload: bytes) -> str:
                    return payload.decode()

            class MemoryStore:
                def load(self, key: str) -> str:
                    return key

                def save(self, key: str, value: str) -> None:
                    pass
        "};
        std::fs::write(&service_path, initial_service).unwrap();

        let edited_service = initial_service.replacen(
            "from .interfaces import Codec",
            "from .interfaces import Codec\nfrom other_pkg.interfaces import Store",
            1,
        );
        let event = PreToolUseEvent {
            workspace_paths: vec![temp_dir.path().to_path_buf()],
            agent_owned_dir: None,
            scratch_dir: None,
            payload: ToolCallPayload::FileEdit {
                path: service_path,
                edit: FileEdit::Overwrite(edited_service),
            },
        };
        let outcome = evaluate_pre_tool_use(&event);

        assert_eq!(
            outcome.warnings.len(),
            1,
            "warnings: {:?}",
            outcome.warnings
        );
        assert_eq!(outcome.warnings[0].rule_name, "uninherited-protocol");
        assert!(outcome.warnings[0].message.contains("MemoryStore"));
        assert!(!outcome.warnings[0].message.contains("LegacyCodec"));
    }

    #[test]
    fn evaluate_pre_tool_use_fails_open_when_architecture_declarations_conflict() {
        let temp_dir = tempfile::tempdir().unwrap();
        let root = temp_dir.path();
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(root.join("Cargo.toml"), "[package]\nname = \"demo\"\n").unwrap();
        std::fs::write(
            root.join(".omnicoach.toml"),
            indoc::indoc! {r#"
                [[architecture.components]]
                name = "Core"
                roots = ["core"]
            "#},
        )
        .unwrap();
        std::fs::write(
            root.join("src/lib.rs"),
            indoc::indoc! {r"
                mod architecture;
                mod core;
            "},
        )
        .unwrap();
        std::fs::write(
            root.join("src/architecture.rs"),
            indoc::indoc! {r"
                define_architecture! {
                    Core => [],
                }
            "},
        )
        .unwrap();
        let event = PreToolUseEvent {
            workspace_paths: vec![root.to_path_buf()],
            agent_owned_dir: None,
            scratch_dir: None,
            payload: ToolCallPayload::FileEdit {
                path: root.join("src/core.rs"),
                edit: FileEdit::Overwrite(
                    indoc::indoc! {r"
                        pub fn compute() -> i32 {
                            let err = 1;
                            err
                        }
                    "}
                    .to_owned(),
                ),
            },
        };
        let outcome = evaluate_pre_tool_use(&event);
        let warning_pairs: Vec<(WarningKind, &str)> = outcome
            .warnings
            .iter()
            .map(|warning| (warning.kind, warning.rule_name.as_str()))
            .collect();

        assert_eq!(outcome.decision, PreToolDecision::NoObjection);
        assert_eq!(warning_pairs, vec![(WarningKind::Code, "abbreviated-name")]);
    }

    fn setup_rust_architecture_crate() -> tempfile::TempDir {
        let temp_dir = tempfile::tempdir().unwrap();
        let root = temp_dir.path();
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(root.join("Cargo.toml"), "[package]\nname = \"demo\"\n").unwrap();
        std::fs::write(
            root.join("src/lib.rs"),
            indoc::indoc! {r"
                mod architecture;
                pub mod core;
                pub mod api;
            "},
        )
        .unwrap();
        std::fs::write(
            root.join("src/architecture.rs"),
            indoc::indoc! {r"
                architecture_component!(Architecture);
                define_architecture! {
                    Architecture => [],
                    Core => [],
                    Api => [Core],
                }
            "},
        )
        .unwrap();
        std::fs::write(
            root.join("src/core.rs"),
            "architecture_component!(Core);\npub fn value() -> i32 { 1 }\n",
        )
        .unwrap();
        std::fs::write(
            root.join("src/api.rs"),
            "architecture_component!(Api);\npub fn serve() {}\n",
        )
        .unwrap();
        temp_dir
    }

    #[rstest::rstest]
    #[case::forbidden_import(
        "src/core.rs",
        indoc::indoc! {r"
            architecture_component!(Core);
            use crate::api::serve;
            pub fn value() -> i32 { 1 }
        "},
        &[(WarningKind::Architecture, "undeclared-component-dependency")][..],
    )]
    #[case::unexplained_architecture_ignore(
        "src/core.rs",
        indoc::indoc! {r"
            architecture_component!(Core);
            // omni:ignore [undeclared-component-dependency]
            use crate::api::serve;
            pub fn value() -> i32 { 1 }
        "},
        &[(WarningKind::Architecture, "missing-suppression-reason")][..],
    )]
    #[case::outside_primary_source_root_skipped(
        "build.rs",
        indoc::indoc! {r"
            // omni:disable-file [undeclared-component-dependency] -- ignored outside src
            fn main() {}
        "},
        &[][..],
    )]
    fn evaluate_pre_tool_use_architecture_overwrite_cases(
        #[case] relative_path: &str,
        #[case] content: &str,
        #[case] expected: &[(WarningKind, &str)],
    ) {
        let temp_dir = setup_rust_architecture_crate();
        let root = temp_dir.path();
        let event = PreToolUseEvent {
            workspace_paths: vec![root.to_path_buf()],
            agent_owned_dir: None,
            scratch_dir: None,
            payload: ToolCallPayload::FileEdit {
                path: root.join(relative_path),
                edit: FileEdit::Overwrite(content.to_owned()),
            },
        };

        let outcome = evaluate_pre_tool_use(&event);
        let warning_pairs: Vec<(WarningKind, &str)> = outcome
            .warnings
            .iter()
            .map(|warning| (warning.kind, warning.rule_name.as_str()))
            .collect();

        assert_eq!(outcome.decision, PreToolDecision::NoObjection);
        assert_eq!(warning_pairs, expected);
    }

    #[test]
    fn evaluate_pre_tool_use_does_not_unmask_legacy_architecture_ignore_when_macro_breaks() {
        let temp_dir = setup_rust_architecture_crate();
        let root = temp_dir.path();
        let architecture_path = root.join("src/architecture.rs");
        std::fs::write(
            &architecture_path,
            indoc::indoc! {r"
                architecture_component!(Architecture);
                // omni:ignore [missing-architecture-root]
                define_architecture! {
                    Architecture => [],
                    Core => [],
                    Api => [Core],
                }
            "},
        )
        .unwrap();
        let event = PreToolUseEvent {
            workspace_paths: vec![root.to_path_buf()],
            agent_owned_dir: None,
            scratch_dir: None,
            payload: ToolCallPayload::FileEdit {
                path: architecture_path,
                edit: FileEdit::Replace(vec![super::super::event::TextReplacement {
                    target: "Api => [Core],".to_owned(),
                    replacement: "Api => [Core] (unknown: []),".to_owned(),
                    allow_multiple: false,
                    line_range: None,
                }]),
            },
        };

        let outcome = evaluate_pre_tool_use(&event);
        assert_eq!(outcome.warnings, Vec::<QueuedWarning>::new());
    }

    fn evaluate_core_replacement(
        initial_source: &str,
        target: &str,
        replacement: &str,
    ) -> Vec<QueuedWarning> {
        let temp_dir = setup_rust_architecture_crate();
        let root = temp_dir.path();
        let core_path = root.join("src/core.rs");
        std::fs::write(&core_path, initial_source).unwrap();
        let event = PreToolUseEvent {
            workspace_paths: vec![root.to_path_buf()],
            agent_owned_dir: None,
            scratch_dir: None,
            payload: ToolCallPayload::FileEdit {
                path: core_path,
                edit: FileEdit::Replace(vec![super::super::event::TextReplacement {
                    target: target.to_owned(),
                    replacement: replacement.to_owned(),
                    allow_multiple: false,
                    line_range: None,
                }]),
            },
        };
        evaluate_pre_tool_use(&event).warnings
    }

    #[rstest::rstest]
    #[case::preexisting_forbidden_import_suppressed(
        indoc::indoc! {r"
            architecture_component!(Core);
            use crate::api::serve;
            pub fn value() -> i32 { 1 }
        "},
        "pub fn value() -> i32 { 1 }",
        "pub fn value() -> i32 { 2 }",
        &[],
    )]
    #[case::added_component_marker_surfaces_unmodified_import(
        indoc::indoc! {r"
            // unmapped before marker
            use crate::api::serve;
            pub fn value() -> i32 { 1 }
        "},
        "// unmapped before marker",
        "architecture_component!(Core);",
        &[(WarningKind::Architecture, "undeclared-component-dependency")],
    )]
    #[case::preexisting_architecture_file_disable_suppressed(
        indoc::indoc! {r"
            // omni:disable-file [undeclared-component-dependency] -- legacy
            architecture_component!(Core);
            pub fn value() -> i32 { 1 }
        "},
        "pub fn value() -> i32 { 1 }",
        "pub fn value() -> i32 { 2 }",
        &[],
    )]
    #[case::added_architecture_file_disable_reported(
        indoc::indoc! {r"
            // placeholder
            architecture_component!(Core);
            pub fn value() -> i32 { 1 }
        "},
        "// placeholder",
        "// omni:disable-file [undeclared-component-dependency] -- legacy",
        &[(WarningKind::Architecture, "file-level-architecture-suppression")],
    )]
    #[case::added_unexplained_architecture_file_disable_omits_missing_reason(
        indoc::indoc! {r"
            // placeholder
            architecture_component!(Core);
            pub fn value() -> i32 { 1 }
        "},
        "// placeholder",
        "// omni:disable-file [undeclared-component-dependency]",
        &[(WarningKind::Architecture, "file-level-architecture-suppression")],
    )]
    #[case::deleting_prose_above_preexisting_unexplained_file_disable_stays_quiet(
        indoc::indoc! {r"
            // legacy note
            // omni:disable-file [undeclared-component-dependency]
            architecture_component!(Core);
            pub fn value() -> i32 { 1 }
        "},
        "// legacy note\n",
        "",
        &[],
    )]
    #[case::added_unexplained_mixed_file_disable_keeps_missing_reason(
        indoc::indoc! {r"
            // placeholder
            architecture_component!(Core);
            pub fn value() -> i32 {
                let k = 1;
                k
            }
        "},
        "// placeholder",
        "// omni:disable-file [single-letter-name, undeclared-component-dependency]",
        &[
            (WarningKind::Architecture, "file-level-architecture-suppression"),
            (WarningKind::Code, "missing-suppression-reason"),
        ],
    )]
    fn evaluate_pre_tool_use_reports_net_new_architecture_spillover_only(
        #[case] initial_source: &str,
        #[case] target: &str,
        #[case] replacement: &str,
        #[case] expected: &[(WarningKind, &str)],
    ) {
        let warnings = evaluate_core_replacement(initial_source, target, replacement);
        let warning_pairs: Vec<(WarningKind, &str)> = warnings
            .iter()
            .map(|warning| (warning.kind, warning.rule_name.as_str()))
            .collect();
        assert_eq!(warning_pairs, expected);
    }

    #[rstest::rstest]
    #[case::raw_cwd_parent_dir("/tmp/link/..", &["/workspace"], true)]
    #[case::relative_cwd_with_workspace_parent_dir("sub", &["/tmp/link/.."], true)]
    #[case::empty_cwd_with_workspace_parent_dir("", &["/tmp/link/.."], true)]
    #[case::rooted_cwd_ignores_workspace_parent_dir("/tmp/work", &["/repo/a/../b"], false)]
    #[case::clean_relative_cwd("sub", &["/tmp/work"], false)]
    #[case::empty_workspaces("sub", &[], false)]
    fn raw_working_dir_has_parent_dir_checks_raw_inputs_before_normalization(
        #[case] raw_cwd: &str,
        #[case] workspaces: &[&str],
        #[case] expected: bool,
    ) {
        let workspace_paths: Vec<PathBuf> = workspaces.iter().map(PathBuf::from).collect();
        assert_eq!(
            raw_working_dir_has_parent_dir(Path::new(raw_cwd), &workspace_paths),
            expected
        );
    }

    #[test]
    fn evaluate_pre_tool_use_ignores_repo_local_hook_rm_config() {
        let temp_dir = tempfile::tempdir().unwrap();
        std::fs::write(
            temp_dir.path().join(".omnicoach.toml"),
            indoc::indoc! {"
                [hook.rm]
                auto-approve-in-tmp = true
                force-ask-others = true
            "},
        )
        .unwrap();
        let target = temp_dir.path().join("ephemeral.txt");
        let target_posix = target.to_string_lossy().replace('\\', "/");
        let event = PreToolUseEvent {
            workspace_paths: vec![temp_dir.path().to_path_buf()],
            agent_owned_dir: None,
            scratch_dir: None,
            payload: ToolCallPayload::RunCommand {
                command_line: format!("rm -f {target_posix}"),
                cwd: None,
                sandbox_mode: SandboxMode::Sandboxed,
            },
        };
        let outcome = evaluate_pre_tool_use(&event);
        assert_eq!(outcome.decision, PreToolDecision::NoObjection);
    }

    #[cfg(unix)]
    #[test]
    fn coaching_denial_takes_precedence_over_tmp_auto_approve() {
        let temp_dir = tempfile::tempdir_in("/tmp").unwrap();
        let scratch = temp_dir.path().join("scratch");
        let scratch_posix = scratch.to_string_lossy().replace('\\', "/");
        let command_line = format!("rm -f {scratch_posix}/status.txt");

        let denied = evaluate_tmp_scratch_rm(temp_dir.path(), Some(&scratch), &command_line);
        let approved = evaluate_tmp_scratch_rm(temp_dir.path(), None, &command_line);

        let PreToolDecision::Deny { reason } = denied else {
            panic!("expected Deny for bare rm-in-scratch, got {denied:?}");
        };
        assert!(reason.contains("[rm-in-scratch]"), "{reason}");
        assert!(
            reason.contains("omnicoach --explain rm-in-scratch"),
            "{reason}"
        );
        assert!(!reason.contains("omni:ask"), "{reason}");
        assert_eq!(approved, PreToolDecision::AutoApprove);
    }

    #[cfg(unix)]
    #[test]
    fn escalated_rm_in_scratch_returns_force_ask_never_auto_approve() {
        let temp_dir = tempfile::tempdir_in("/tmp").unwrap();
        let scratch = temp_dir.path().join("scratch");
        let scratch_posix = scratch.to_string_lossy().replace('\\', "/");
        let escalated_command = format!(
            "rm -rf {scratch_posix}/big_checkout # omni:ask[rm-in-scratch] -- reclaiming 4 GB forgotten checkout"
        );

        let escalated =
            evaluate_tmp_scratch_rm(temp_dir.path(), Some(&scratch), &escalated_command);
        let control = evaluate_tmp_scratch_rm(temp_dir.path(), None, &escalated_command);

        assert_eq!(
            escalated,
            PreToolDecision::ForceAsk {
                reason: indoc::indoc! {"
                    [rm-in-scratch] Shell command `rm` deletes files in the session scratch directory.
                      Agent rationale: reclaiming 4 GB forgotten checkout"}
                .to_owned(),
            }
        );
        assert_eq!(control, PreToolDecision::AutoApprove);
    }

    #[cfg(unix)]
    fn evaluate_tmp_scratch_rm(
        working_dir: &Path,
        scratch_dir: Option<&Path>,
        command_line: &str,
    ) -> PreToolDecision {
        let config = Config {
            hook: HookConfig {
                rm: HookRmConfig {
                    auto_approve_in_tmp: true,
                    auto_approve_jj_tracked: false,
                    force_ask_others: true,
                },
            },
            ..Config::default()
        };
        let parsed = ParsedCommand::new(command_line);
        let mut context = CommandContext::new(working_dir);
        if let Some(scratch) = scratch_dir {
            context = context.with_scratch_dir(scratch);
        }
        evaluate_command_decision(
            &parsed,
            |parsed_cmd| run_command_lint_parsed(parsed_cmd, &config, &context),
            |parsed_cmd| {
                evaluate_rm_policy(
                    parsed_cmd,
                    Some(working_dir),
                    context.sandbox_mode(),
                    config.hook.rm,
                )
            },
        )
    }

    #[test]
    fn coaching_denial_takes_precedence_over_force_ask() {
        let temp_dir = tempfile::tempdir().unwrap();
        let scratch = temp_dir.path().join("scratch");
        let scratch_posix = scratch.to_string_lossy().replace('\\', "/");
        let command_line = format!("rm -f {scratch_posix}/status.txt");
        let config = Config {
            hook: HookConfig {
                rm: HookRmConfig {
                    auto_approve_in_tmp: false,
                    auto_approve_jj_tracked: false,
                    force_ask_others: true,
                },
            },
            ..Config::default()
        };
        let parsed = ParsedCommand::new(&command_line);
        let with_scratch = CommandContext::new(temp_dir.path()).with_scratch_dir(&scratch);
        let without_scratch = CommandContext::new(temp_dir.path());

        let denied = evaluate_command_decision(
            &parsed,
            |parsed_cmd| run_command_lint_parsed(parsed_cmd, &config, &with_scratch),
            |parsed_cmd| {
                evaluate_rm_policy(
                    parsed_cmd,
                    Some(temp_dir.path()),
                    with_scratch.sandbox_mode(),
                    config.hook.rm,
                )
            },
        );
        let asked = evaluate_command_decision(
            &parsed,
            |parsed_cmd| run_command_lint_parsed(parsed_cmd, &config, &without_scratch),
            |parsed_cmd| {
                evaluate_rm_policy(
                    parsed_cmd,
                    Some(temp_dir.path()),
                    without_scratch.sandbox_mode(),
                    config.hook.rm,
                )
            },
        );
        assert!(
            matches!(denied, PreToolDecision::Deny { ref reason } if reason.contains("[rm-in-scratch]")),
            "{denied:?}"
        );
        assert!(
            matches!(asked, PreToolDecision::ForceAsk { .. }),
            "{asked:?}"
        );
    }

    #[test]
    fn escalated_command_rule_returns_force_ask_without_falling_through_to_auto_approve() {
        let parsed =
            ParsedCommand::new("rm -f out.txt # omni:ask[shared-workspace-rewrite] -- coordinated");
        let escalated = evaluate_command_decision(
            &parsed,
            |parsed_cmd| {
                vec![Diagnostic::new(
                    RuleName("shared-workspace-rewrite"),
                    crate::diagnostic::ViolationMessage::new(
                        "Synthetic shared rewrite.",
                        "Rationale.",
                        "Suggestion.",
                    ),
                    parsed_cmd.to_source_location(SourceSpan::new(0, 2)),
                )]
            },
            |_| PreToolDecision::AutoApprove,
        );
        let unflagged_control =
            evaluate_command_decision(&parsed, |_| Vec::new(), |_| PreToolDecision::AutoApprove);
        assert_eq!(
            escalated,
            PreToolDecision::ForceAsk {
                reason: indoc::indoc! {"
                    [shared-workspace-rewrite] Synthetic shared rewrite.
                      Agent rationale: coordinated"}
                .to_owned(),
            }
        );
        assert_eq!(unflagged_control, PreToolDecision::AutoApprove);
    }

    #[cfg(unix)]
    #[test]
    fn hook_file_edit_unifies_workspace_ignores_and_agent_dir_across_symlinks() {
        use std::os::unix::fs::symlink;

        let temp = tempfile::tempdir().expect("tempdir");
        let real_repo = temp.path().join("real_repo");
        let link_repo = temp.path().join("link_repo");
        let real_agent = real_repo.join("agent_dir");
        let link_agent = temp.path().join("link_agent");
        std::fs::create_dir_all(&real_agent).expect("mkdir agent_dir");
        std::fs::write(
            real_repo.join(".omnicoach.toml"),
            indoc::indoc! {r#"
                select = ["single-letter-name"]

                [per-file-ignores]
                "ignored/**" = ["single-letter-name"]
            "#},
        )
        .expect("write config");
        symlink(&real_repo, &link_repo).expect("symlink repo");
        symlink(&real_agent, &link_agent).expect("symlink agent_dir");

        let new_file_via_link = link_repo.join("src/new_dir/sample.py");
        let checked_outcome = evaluate_pre_tool_use(&PreToolUseEvent {
            workspace_paths: vec![link_repo.clone()],
            agent_owned_dir: Some(link_agent.clone()),
            scratch_dir: None,
            payload: ToolCallPayload::FileEdit {
                path: new_file_via_link.clone(),
                edit: FileEdit::Overwrite("k = 1\n".to_owned()),
            },
        });
        let ignored_outcome = evaluate_pre_tool_use(&PreToolUseEvent {
            workspace_paths: vec![real_repo],
            agent_owned_dir: Some(link_agent.clone()),
            scratch_dir: None,
            payload: ToolCallPayload::FileEdit {
                path: link_repo.join("ignored/new_dir/skip.py"),
                edit: FileEdit::Overwrite("k = 1\n".to_owned()),
            },
        });
        let agent_outcome = evaluate_pre_tool_use(&PreToolUseEvent {
            workspace_paths: vec![link_repo],
            agent_owned_dir: Some(link_agent),
            scratch_dir: None,
            payload: ToolCallPayload::FileEdit {
                path: real_agent.join("scratch/notes.py"),
                edit: FileEdit::Overwrite("k = 1\n".to_owned()),
            },
        });

        assert_eq!(checked_outcome.warnings.len(), 1, "{checked_outcome:?}");
        assert!(
            checked_outcome.warnings[0]
                .message
                .contains(&new_file_via_link.display().to_string()),
            "{}",
            checked_outcome.warnings[0].message
        );
        assert!(ignored_outcome.warnings.is_empty(), "{ignored_outcome:?}");
        assert!(agent_outcome.warnings.is_empty(), "{agent_outcome:?}");
    }

    #[cfg(unix)]
    #[test]
    fn hook_command_config_resolves_symlinked_cwd() {
        use std::os::unix::fs::symlink;

        let temp = tempfile::tempdir().expect("tempdir");
        let canonical_base = std::fs::canonicalize(temp.path()).expect("canonicalize tempdir");
        let real_repo = temp.path().join("real_repo");
        let link_repo = temp.path().join("link_repo");
        std::fs::create_dir_all(real_repo.join("sub")).expect("mkdir sub");
        std::fs::write(
            real_repo.join(".omnicoach.toml"),
            "select = [\"single-letter-name\"]\n",
        )
        .expect("write config");
        symlink(&real_repo, &link_repo).expect("symlink repo");

        let mut seen_root = None;
        let _ = evaluate_pre_tool_use_with_runner(
            &PreToolUseEvent {
                workspace_paths: vec![real_repo],
                agent_owned_dir: None,
                scratch_dir: None,
                payload: ToolCallPayload::RunCommand {
                    command_line: "echo hi".to_owned(),
                    cwd: Some(link_repo.join("sub")),
                    sandbox_mode: SandboxMode::Sandboxed,
                },
            },
            |_, config, _| {
                seen_root = config.project.root_dir().map(Path::to_path_buf);
                Vec::new()
            },
        );

        assert_eq!(seen_root, Some(canonical_base.join("real_repo")));
    }
}

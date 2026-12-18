//! Adapter for Antigravity agent lifecycle hooks (`hooks.json`).
//!
//! Antigravity's `PreToolUse` hook returns a permission decision (`deny`, `force_ask`,
//! `auto_approve`, or empty stdout for no objection) and cannot attach non-blocking text on a file
//! edit. Code lint and architecture contract warnings on a file edit are therefore queued in the
//! conversation's artifact directory and injected as an ephemeral message on the next
//! `PreInvocation`.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::event::{FileEdit, PreToolDecision, PreToolUseEvent, TextReplacement, ToolCallPayload};
use super::runner::evaluate_pre_tool_use;
use super::warning_queue::{QueuedWarning, WarningKind, WarningQueue};
use crate::command_lint::contract::SandboxMode;
use crate::rule_catalog::{architecture_report_footer_for_rules, code_report_footer_for_rules};

/// Subdirectory of the conversation's artifact directory that Antigravity reserves for session
/// scratch files (used for both the deferred warning queue and `PreToolUseEvent::scratch_dir`).
const ARTIFACT_SCRATCH_SUBDIR: &str = "scratch";

/// Antigravity lifecycle event that invoked the hook, passed on the command line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum AntigravityEvent {
    /// Fired before the agent executes a tool call.
    #[value(name = "pre-tool-use")]
    PreToolUse,
    /// Fired before the model is invoked for a new reasoning step.
    #[value(name = "pre-invocation")]
    PreInvocation,
}

/// Errors encountered while parsing or serializing Antigravity hook payloads.
#[derive(Debug, thiserror::Error)]
pub enum AntigravityProtocolError {
    /// JSON deserialization or serialization failure.
    #[error("JSON protocol error: {0}")]
    Json(#[from] serde_json::Error),
}

/// Runs the hook for an Antigravity event received as JSON on stdin, returning the JSON response.
///
/// # Errors
///
/// Returns [`AntigravityProtocolError`] if parsing input JSON or serializing response JSON fails.
pub fn run_antigravity_hook(
    event: AntigravityEvent,
    json_input: &str,
) -> Result<String, AntigravityProtocolError> {
    match event {
        AntigravityEvent::PreToolUse => {
            let input = parse_pre_tool_use(json_input)?;
            let outcome = evaluate_pre_tool_use(&input.tool_call);
            if let Some(queue) = &input.warning_queue {
                queue.push(&outcome.warnings);
            }
            serialize_pre_tool_decision(&outcome.decision)
        }
        AntigravityEvent::PreInvocation => {
            let warnings = parse_pre_invocation(json_input)?.map_or_default(|queue| queue.drain());
            serialize_pre_invocation(&warnings)
        }
    }
}

/// A `PreToolUse` payload translated into the agent-neutral tool call, plus the queue where the
/// warnings it produces wait for the next `PreInvocation`.
#[derive(Debug, PartialEq, Eq)]
struct PreToolUseInput {
    tool_call: PreToolUseEvent,
    warning_queue: Option<WarningQueue>,
}

fn parse_pre_tool_use(json_text: &str) -> Result<PreToolUseInput, AntigravityProtocolError> {
    let raw: RawPreToolUse = serde_json::from_str(json_text)?;
    let artifact_directory_path = non_empty_trimmed(raw.artifact_directory_path).map(PathBuf::from);
    let workspace_paths: Vec<PathBuf> = raw
        .workspace_paths
        .into_iter()
        .filter(|path| !path.trim().is_empty())
        .map(PathBuf::from)
        .collect();

    let scratch_dir = artifact_directory_path.as_deref().map(artifact_scratch_dir);
    Ok(PreToolUseInput {
        warning_queue: scratch_dir.as_deref().map(WarningQueue::in_dir),
        tool_call: PreToolUseEvent {
            workspace_paths,
            agent_owned_dir: artifact_directory_path,
            scratch_dir,
            payload: parse_tool_payload(raw.tool_call, raw.cwd),
        },
    })
}

fn parse_pre_invocation(json_text: &str) -> Result<Option<WarningQueue>, AntigravityProtocolError> {
    let raw: RawPreInvocation = serde_json::from_str(json_text)?;
    Ok(non_empty_trimmed(raw.artifact_directory_path)
        .as_deref()
        .map(|artifact_directory_path| artifact_warning_queue(Path::new(artifact_directory_path))))
}

fn artifact_warning_queue(artifact_directory_path: &Path) -> WarningQueue {
    WarningQueue::in_dir(&artifact_scratch_dir(artifact_directory_path))
}

fn artifact_scratch_dir(artifact_directory_path: &Path) -> PathBuf {
    artifact_directory_path.join(ARTIFACT_SCRATCH_SUBDIR)
}

fn serialize_pre_tool_decision(
    decision: &PreToolDecision,
) -> Result<String, AntigravityProtocolError> {
    match decision {
        PreToolDecision::NoObjection => Ok(String::new()),
        PreToolDecision::AutoApprove => Ok(serde_json::to_string(&WirePreToolResult {
            decision: "auto_approve",
            reason: None,
        })?),
        PreToolDecision::ForceAsk { reason } => Ok(serde_json::to_string(&WirePreToolResult {
            decision: "force_ask",
            reason: Some(reason),
        })?),
        PreToolDecision::Deny { reason } => Ok(serde_json::to_string(&WirePreToolResult {
            decision: "deny",
            reason: Some(reason),
        })?),
    }
}

fn serialize_pre_invocation(
    warnings: &[QueuedWarning],
) -> Result<String, AntigravityProtocolError> {
    if warnings.is_empty() {
        return Ok(String::new());
    }
    let mut architecture_warnings = Vec::new();
    let mut code_warnings = Vec::new();
    for warning in warnings {
        match warning.kind {
            WarningKind::Architecture => architecture_warnings.push(warning),
            WarningKind::Code => code_warnings.push(warning),
        }
    }
    let mut sections = Vec::new();
    if !architecture_warnings.is_empty() {
        let formatted = join_warning_messages(&architecture_warnings);
        let footer = architecture_report_footer_for_rules(
            "omnicoach",
            architecture_warnings
                .iter()
                .map(|warning| warning.rule_name.as_str()),
        );
        sections.push(indoc::formatdoc! {"
            [omnicoach] Proposed file modification(s) triggered architecture contract check(s) (evaluated pre-edit; paired edits in the same turn may resolve transient findings — run `omnicoach arch` to verify):

            {formatted}

            {footer}"});
    }
    if !code_warnings.is_empty() {
        let formatted = join_warning_messages(&code_warnings);
        let footer = code_report_footer_for_rules(
            "omnicoach",
            code_warnings
                .iter()
                .map(|warning| warning.rule_name.as_str()),
        );
        sections.push(indoc::formatdoc! {"
            [omnicoach] Proposed file modification(s) introduced code lint warnings. Please review and fix them if appropriate:

            {formatted}

            {footer}"});
    }
    let inject_steps = vec![WireInjectStep {
        ephemeral_message: sections.join("\n\n---\n\n"),
    }];
    Ok(serde_json::to_string(&WirePreInvocationResult {
        inject_steps,
    })?)
}

fn join_warning_messages(warnings: &[&QueuedWarning]) -> String {
    warnings
        .iter()
        .map(|warning| warning.message.as_str())
        .collect::<Vec<_>>()
        .join("\n\n")
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawPreToolUse {
    #[serde(default)]
    workspace_paths: Vec<String>,
    #[serde(default)]
    artifact_directory_path: Option<String>,
    #[serde(default)]
    cwd: Option<String>,
    #[serde(default)]
    tool_call: Option<RawToolCall>,
}

#[derive(Debug, Deserialize)]
struct RawToolCall {
    name: String,
    #[serde(default)]
    args: serde_json::Value,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawPreInvocation {
    #[serde(default)]
    artifact_directory_path: Option<String>,
}

fn parse_tool_payload(
    tool_call: Option<RawToolCall>,
    fallback_cwd: Option<String>,
) -> ToolCallPayload {
    let Some(call) = tool_call else {
        return ToolCallPayload::Other;
    };

    match call.name.as_str() {
        "run_command" => parse_run_command_args(&call.args, fallback_cwd, &call.name),
        "write_file" => parse_write_file_args(&call.args, &call.name),
        "write_to_file" => parse_write_to_file_args(&call.args, &call.name),
        "edit_file" => parse_edit_file_args(&call.args, &call.name),
        "replace_file_content" | "multi_replace_file_content" => {
            parse_replace_content_args(&call.args, &call.name)
        }
        _ => ToolCallPayload::Other,
    }
}

fn parse_run_command_args(
    args: &serde_json::Value,
    fallback_cwd: Option<String>,
    tool_name: &str,
) -> ToolCallPayload {
    let Some(parsed) = deserialize_tool_args::<RunCommandArgs>(args, tool_name) else {
        return ToolCallPayload::Other;
    };
    let explicit_cwd = non_empty_trimmed(parsed.cwd).map(PathBuf::from);
    let top_level_cwd = non_empty_trimmed(fallback_cwd).map(PathBuf::from);
    let resolved_cwd = match (explicit_cwd, top_level_cwd) {
        (Some(explicit), Some(base)) => Some(base.join(explicit)),
        (Some(explicit), None) => Some(explicit),
        (None, base) => base,
    };
    let sandbox_mode = if parsed.bypass_sandbox.unwrap_or(false) {
        SandboxMode::Bypassed
    } else {
        SandboxMode::Sandboxed
    };
    ToolCallPayload::RunCommand {
        command_line: parsed.command_line,
        cwd: resolved_cwd,
        sandbox_mode,
    }
}

fn parse_write_file_args(args: &serde_json::Value, tool_name: &str) -> ToolCallPayload {
    let Some(parsed) = deserialize_tool_args::<WriteFileArgs>(args, tool_name) else {
        return ToolCallPayload::Other;
    };
    ToolCallPayload::FileEdit {
        path: parsed.path,
        edit: if parsed.append {
            FileEdit::Append(parsed.content)
        } else {
            FileEdit::Overwrite(parsed.content)
        },
    }
}

fn parse_write_to_file_args(args: &serde_json::Value, tool_name: &str) -> ToolCallPayload {
    let Some(parsed) = deserialize_tool_args::<WriteToFileArgs>(args, tool_name) else {
        return ToolCallPayload::Other;
    };
    ToolCallPayload::FileEdit {
        path: parsed.target_file,
        edit: FileEdit::Overwrite(parsed.code_content),
    }
}

fn parse_edit_file_args(args: &serde_json::Value, tool_name: &str) -> ToolCallPayload {
    let Some(parsed) = deserialize_tool_args::<EditFileArgs>(args, tool_name) else {
        return ToolCallPayload::Other;
    };

    let replacements = if !parsed.edits.is_empty() {
        parsed
            .edits
            .into_iter()
            .map(|hunk| TextReplacement {
                target: hunk.target,
                replacement: hunk.replacement,
                line_range: None,
                allow_multiple: true,
            })
            .collect()
    } else if !parsed.target.is_empty() || !parsed.replacement.is_empty() {
        vec![TextReplacement {
            target: parsed.target,
            replacement: parsed.replacement,
            line_range: None,
            allow_multiple: true,
        }]
    } else {
        eprintln!(
            "[omnicoach hook] ignoring malformed {tool_name} args: missing target/replacement"
        );
        return ToolCallPayload::Other;
    };

    ToolCallPayload::FileEdit {
        path: parsed.path,
        edit: FileEdit::ReplaceSequential(replacements),
    }
}

fn parse_replace_content_args(args: &serde_json::Value, tool_name: &str) -> ToolCallPayload {
    let Some(parsed) = deserialize_tool_args::<ReplaceContentArgs>(args, tool_name) else {
        return ToolCallPayload::Other;
    };

    let replacements = if !parsed.replacement_chunks.is_empty() {
        let Some(chunks) = parsed
            .replacement_chunks
            .into_iter()
            .map(|chunk| {
                into_text_replacement(
                    chunk.target_content,
                    chunk.replacement_content,
                    chunk.start_line,
                    chunk.end_line,
                    chunk.allow_multiple,
                    tool_name,
                )
            })
            .collect::<Option<Vec<_>>>()
        else {
            return ToolCallPayload::Other;
        };
        chunks
    } else if !parsed.target_content.is_empty() || !parsed.replacement_content.is_empty() {
        let Some(single) = into_text_replacement(
            parsed.target_content,
            parsed.replacement_content,
            parsed.start_line,
            parsed.end_line,
            parsed.allow_multiple,
            tool_name,
        ) else {
            return ToolCallPayload::Other;
        };
        vec![single]
    } else {
        eprintln!(
            "[omnicoach hook] ignoring malformed {tool_name} args: missing target_content/replacement_content"
        );
        return ToolCallPayload::Other;
    };

    ToolCallPayload::FileEdit {
        path: parsed.target_file,
        edit: FileEdit::Replace(replacements),
    }
}

fn into_text_replacement(
    target: String,
    replacement: String,
    start_line: Option<usize>,
    end_line: Option<usize>,
    allow_multiple: bool,
    tool_name: &str,
) -> Option<TextReplacement> {
    let line_range = match (start_line, end_line) {
        (None, None) => None,
        (Some(start), Some(end)) if start > 0 && end >= start => Some(start..=end),
        (Some(line), None) | (None, Some(line)) if line > 0 => Some(line..=line),
        _ => {
            eprintln!("[omnicoach hook] ignoring malformed {tool_name} args: invalid line range");
            return None;
        }
    };
    Some(TextReplacement {
        target,
        replacement,
        line_range,
        allow_multiple,
    })
}

fn deserialize_tool_args<T: serde::de::DeserializeOwned>(
    args: &serde_json::Value,
    tool_name: &str,
) -> Option<T> {
    match T::deserialize(args) {
        Ok(parsed) => Some(parsed),
        Err(error) => {
            eprintln!("[omnicoach hook] ignoring malformed {tool_name} args: {error}");
            None
        }
    }
}

fn non_empty_trimmed(value: Option<String>) -> Option<String> {
    value.and_then(|text| {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_owned())
        }
    })
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RunCommandArgs {
    command_line: String,
    #[serde(default)]
    cwd: Option<String>,
    #[serde(default)]
    bypass_sandbox: Option<bool>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct WriteFileArgs {
    path: PathBuf,
    content: String,
    #[serde(default)]
    append: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct WriteToFileArgs {
    target_file: PathBuf,
    code_content: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct EditFileArgs {
    path: PathBuf,
    #[serde(default)]
    target: String,
    #[serde(default)]
    replacement: String,
    #[serde(default)]
    edits: Vec<EditHunkArgs>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct EditHunkArgs {
    target: String,
    replacement: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct ReplaceContentArgs {
    target_file: PathBuf,
    #[serde(default)]
    target_content: String,
    #[serde(default)]
    replacement_content: String,
    #[serde(default)]
    allow_multiple: bool,
    #[serde(default)]
    start_line: Option<usize>,
    #[serde(default)]
    end_line: Option<usize>,
    #[serde(default)]
    replacement_chunks: Vec<ReplacementChunkArgs>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct ReplacementChunkArgs {
    target_content: String,
    replacement_content: String,
    #[serde(default)]
    allow_multiple: bool,
    #[serde(default)]
    start_line: Option<usize>,
    #[serde(default)]
    end_line: Option<usize>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct WirePreToolResult<'a> {
    decision: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<&'a str>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct WirePreInvocationResult {
    inject_steps: Vec<WireInjectStep>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct WireInjectStep {
    ephemeral_message: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_pre_tool_use_run_command() {
        let json_text = indoc::indoc! {r#"
            {
                "workspacePaths": ["/home/user/repo"],
                "artifactDirectoryPath": "/tmp/brain",
                "toolCall": {
                    "name": "run_command",
                    "args": {
                        "CommandLine": "jj status",
                        "Cwd": "/home/user/repo"
                    }
                }
            }
        "#};
        assert_eq!(
            parse_pre_tool_use(json_text).expect("parse succeeds"),
            PreToolUseInput {
                tool_call: PreToolUseEvent {
                    workspace_paths: vec![PathBuf::from("/home/user/repo")],
                    agent_owned_dir: Some(PathBuf::from("/tmp/brain")),
                    scratch_dir: Some(PathBuf::from("/tmp/brain/scratch")),
                    payload: ToolCallPayload::RunCommand {
                        command_line: "jj status".to_owned(),
                        cwd: Some(PathBuf::from("/home/user/repo")),
                        sandbox_mode: SandboxMode::Sandboxed,
                    },
                },
                warning_queue: Some(WarningQueue::in_dir(Path::new("/tmp/brain/scratch"))),
            }
        );
    }

    #[rstest::rstest]
    #[case::explicit_absolute_cwd_overrides_top_level(
        r#"{"workspacePaths":["/ws1","/ws2"],"cwd":"/ws2","toolCall":{"name":"run_command","args":{"CommandLine":"jj status","Cwd":"/ws1"}}}"#,
        Some("/ws1")
    )]
    #[case::relative_args_cwd_joins_top_level_cwd(
        r#"{"workspacePaths":["/ws1","/ws2"],"cwd":"/ws2","toolCall":{"name":"run_command","args":{"CommandLine":"jj status","Cwd":"sub/pkg"}}}"#,
        Some("/ws2/sub/pkg")
    )]
    #[case::omitted_args_cwd_falls_back_to_top_level(
        r#"{"workspacePaths":["/ws1","/ws2"],"cwd":"/ws2","toolCall":{"name":"run_command","args":{"CommandLine":"jj status"}}}"#,
        Some("/ws2")
    )]
    #[case::blank_args_cwd_falls_back_to_top_level(
        r#"{"workspacePaths":["/ws1","/ws2"],"cwd":"/ws2","toolCall":{"name":"run_command","args":{"CommandLine":"jj status","Cwd":"   "}}}"#,
        Some("/ws2")
    )]
    fn parse_pre_tool_use_run_command_cwd_precedence(
        #[case] json_text: &str,
        #[case] expected_cwd: Option<&str>,
    ) {
        assert_eq!(
            parse_pre_tool_use(json_text)
                .expect("parse succeeds")
                .tool_call
                .payload,
            ToolCallPayload::RunCommand {
                command_line: "jj status".to_owned(),
                cwd: expected_cwd.map(PathBuf::from),
                sandbox_mode: SandboxMode::Sandboxed,
            }
        );
    }

    #[rstest::rstest]
    #[case::explicit_true(
        r#"{"toolCall":{"name":"run_command","args":{"CommandLine":"jj status","BypassSandbox":true}}}"#,
        SandboxMode::Bypassed
    )]
    #[case::explicit_false(
        r#"{"toolCall":{"name":"run_command","args":{"CommandLine":"jj status","BypassSandbox":false}}}"#,
        SandboxMode::Sandboxed
    )]
    #[case::explicit_null(
        r#"{"toolCall":{"name":"run_command","args":{"CommandLine":"jj status","BypassSandbox":null}}}"#,
        SandboxMode::Sandboxed
    )]
    #[case::omitted(
        r#"{"toolCall":{"name":"run_command","args":{"CommandLine":"jj status"}}}"#,
        SandboxMode::Sandboxed
    )]
    fn parse_pre_tool_use_run_command_bypass_sandbox(
        #[case] json_text: &str,
        #[case] expected_mode: SandboxMode,
    ) {
        assert_eq!(
            parse_pre_tool_use(json_text)
                .expect("parse succeeds")
                .tool_call
                .payload,
            ToolCallPayload::RunCommand {
                command_line: "jj status".to_owned(),
                cwd: None,
                sandbox_mode: expected_mode,
            }
        );
    }

    #[test]
    fn parse_pre_tool_use_run_command_wrong_bypass_sandbox_type_fails_open() {
        let json_text = r#"{"toolCall":{"name":"run_command","args":{"CommandLine":"jj status","BypassSandbox":"true"}}}"#;
        assert_eq!(
            parse_pre_tool_use(json_text)
                .expect("parse succeeds")
                .tool_call
                .payload,
            ToolCallPayload::Other
        );
    }

    #[test]
    fn parse_pre_tool_use_write_file() {
        let json_text = indoc::indoc! {r#"
            {
                "toolCall": {
                    "name": "write_file",
                    "args": {
                        "Path": "src/main.rs",
                        "Content": "fn main() {}\n",
                        "Append": true
                    }
                }
            }
        "#};
        assert_eq!(
            parse_pre_tool_use(json_text).expect("parse succeeds"),
            PreToolUseInput {
                tool_call: PreToolUseEvent {
                    workspace_paths: Vec::new(),
                    agent_owned_dir: None,
                    scratch_dir: None,
                    payload: ToolCallPayload::FileEdit {
                        path: PathBuf::from("src/main.rs"),
                        edit: FileEdit::Append("fn main() {}\n".to_owned()),
                    },
                },
                warning_queue: None,
            }
        );
    }

    #[test]
    fn parse_pre_tool_use_write_to_file() {
        let json_text = indoc::indoc! {r#"
            {
                "toolCall": {
                    "name": "write_to_file",
                    "args": {
                        "TargetFile": "src/main.rs",
                        "CodeContent": "fn main() {}\n"
                    }
                }
            }
        "#};
        assert_eq!(
            parse_pre_tool_use(json_text).expect("parse succeeds"),
            PreToolUseInput {
                tool_call: PreToolUseEvent {
                    workspace_paths: Vec::new(),
                    agent_owned_dir: None,
                    scratch_dir: None,
                    payload: ToolCallPayload::FileEdit {
                        path: PathBuf::from("src/main.rs"),
                        edit: FileEdit::Overwrite("fn main() {}\n".to_owned()),
                    },
                },
                warning_queue: None,
            }
        );
    }

    #[test]
    fn parse_pre_tool_use_edit_file_single() {
        let json_text = indoc::indoc! {r#"
            {
                "toolCall": {
                    "name": "edit_file",
                    "args": {
                        "Path": "src/main.rs",
                        "Target": "old",
                        "Replacement": "new"
                    }
                }
            }
        "#};
        assert_eq!(
            parse_pre_tool_use(json_text).expect("parse succeeds"),
            PreToolUseInput {
                tool_call: PreToolUseEvent {
                    workspace_paths: Vec::new(),
                    agent_owned_dir: None,
                    scratch_dir: None,
                    payload: ToolCallPayload::FileEdit {
                        path: PathBuf::from("src/main.rs"),
                        edit: FileEdit::ReplaceSequential(vec![TextReplacement {
                            target: "old".to_owned(),
                            replacement: "new".to_owned(),
                            line_range: None,
                            allow_multiple: true,
                        }]),
                    },
                },
                warning_queue: None,
            }
        );
    }

    #[test]
    fn parse_pre_tool_use_edit_file_edits_array() {
        let json_text = indoc::indoc! {r#"
            {
                "toolCall": {
                    "name": "edit_file",
                    "args": {
                        "Path": "src/main.rs",
                        "Edits": [
                            { "Target": "old1", "Replacement": "new1" },
                            { "Target": "old2", "Replacement": "new2" }
                        ]
                    }
                }
            }
        "#};
        assert_eq!(
            parse_pre_tool_use(json_text).expect("parse succeeds"),
            PreToolUseInput {
                tool_call: PreToolUseEvent {
                    workspace_paths: Vec::new(),
                    agent_owned_dir: None,
                    scratch_dir: None,
                    payload: ToolCallPayload::FileEdit {
                        path: PathBuf::from("src/main.rs"),
                        edit: FileEdit::ReplaceSequential(vec![
                            TextReplacement {
                                target: "old1".to_owned(),
                                replacement: "new1".to_owned(),
                                line_range: None,
                                allow_multiple: true,
                            },
                            TextReplacement {
                                target: "old2".to_owned(),
                                replacement: "new2".to_owned(),
                                line_range: None,
                                allow_multiple: true,
                            },
                        ]),
                    },
                },
                warning_queue: None,
            }
        );
    }

    #[test]
    fn parse_pre_tool_use_replace_file_content() {
        let json_text = indoc::indoc! {r#"
            {
                "toolCall": {
                    "name": "replace_file_content",
                    "args": {
                        "TargetFile": "src/main.rs",
                        "TargetContent": "old",
                        "ReplacementContent": "new",
                        "StartLine": 3,
                        "EndLine": 7,
                        "AllowMultiple": true
                    }
                }
            }
        "#};
        assert_eq!(
            parse_pre_tool_use(json_text).expect("parse succeeds"),
            PreToolUseInput {
                tool_call: PreToolUseEvent {
                    workspace_paths: Vec::new(),
                    agent_owned_dir: None,
                    scratch_dir: None,
                    payload: ToolCallPayload::FileEdit {
                        path: PathBuf::from("src/main.rs"),
                        edit: FileEdit::Replace(vec![TextReplacement {
                            target: "old".to_owned(),
                            replacement: "new".to_owned(),
                            line_range: Some(3..=7),
                            allow_multiple: true,
                        }]),
                    },
                },
                warning_queue: None,
            }
        );
    }

    #[test]
    fn parse_pre_tool_use_multi_replace_file_content() {
        let json_text = indoc::indoc! {r#"
            {
                "toolCall": {
                    "name": "multi_replace_file_content",
                    "args": {
                        "TargetFile": "src/main.rs",
                        "ReplacementChunks": [
                            {
                                "TargetContent": "chunk1",
                                "ReplacementContent": "repl1",
                                "StartLine": 10,
                                "EndLine": 12
                            }
                        ]
                    }
                }
            }
        "#};
        assert_eq!(
            parse_pre_tool_use(json_text).expect("parse succeeds"),
            PreToolUseInput {
                tool_call: PreToolUseEvent {
                    workspace_paths: Vec::new(),
                    agent_owned_dir: None,
                    scratch_dir: None,
                    payload: ToolCallPayload::FileEdit {
                        path: PathBuf::from("src/main.rs"),
                        edit: FileEdit::Replace(vec![TextReplacement {
                            target: "chunk1".to_owned(),
                            replacement: "repl1".to_owned(),
                            line_range: Some(10..=12),
                            allow_multiple: false,
                        }]),
                    },
                },
                warning_queue: None,
            }
        );
    }

    #[rstest::rstest]
    #[case::zero_start_line(
        r#"{"toolCall":{"name":"replace_file_content","args":{"TargetFile":"src/main.rs","TargetContent":"old","ReplacementContent":"new","StartLine":0,"EndLine":3}}}"#
    )]
    #[case::single_zero_start_line(
        r#"{"toolCall":{"name":"replace_file_content","args":{"TargetFile":"src/main.rs","TargetContent":"old","ReplacementContent":"new","StartLine":0}}}"#
    )]
    #[case::end_before_start(
        r#"{"toolCall":{"name":"replace_file_content","args":{"TargetFile":"src/main.rs","TargetContent":"old","ReplacementContent":"new","StartLine":8,"EndLine":4}}}"#
    )]
    #[case::chunk_end_before_start(
        r#"{"toolCall":{"name":"multi_replace_file_content","args":{"TargetFile":"src/main.rs","ReplacementChunks":[{"TargetContent":"a","ReplacementContent":"b","StartLine":1,"EndLine":2},{"TargetContent":"c","ReplacementContent":"d","StartLine":9,"EndLine":5}]}}}"#
    )]
    fn parse_pre_tool_use_rejects_malformed_line_ranges_as_other(#[case] json_text: &str) {
        assert_eq!(
            parse_pre_tool_use(json_text)
                .expect("parse succeeds")
                .tool_call
                .payload,
            ToolCallPayload::Other
        );
    }

    #[test]
    fn parse_pre_tool_use_malformed_args_falls_back_to_other() {
        let json_text = indoc::indoc! {r#"
            {
                "toolCall": {
                    "name": "run_command",
                    "args": { "WrongField": 123 }
                }
            }
        "#};
        assert_eq!(
            parse_pre_tool_use(json_text)
                .expect("parse succeeds")
                .tool_call
                .payload,
            ToolCallPayload::Other
        );
    }

    #[test]
    fn parse_pre_invocation_locates_the_artifact_queue() {
        let json_text = r#"{"artifactDirectoryPath":"/tmp/brain"}"#;
        assert_eq!(
            parse_pre_invocation(json_text).expect("parse succeeds"),
            Some(WarningQueue::in_dir(Path::new("/tmp/brain/scratch")))
        );
    }

    #[test]
    fn parse_handles_unpopulated_empty_strings() {
        let json_text = indoc::indoc! {r#"
            {
                "artifactDirectoryPath": "",
                "workspacePaths": ["", "  "]
            }
        "#};
        let input = parse_pre_tool_use(json_text).expect("parse succeeds");
        assert_eq!(input.tool_call.workspace_paths, Vec::<PathBuf>::new());
        assert_eq!(input.tool_call.agent_owned_dir, None);
        assert_eq!(input.tool_call.scratch_dir, None);
        assert_eq!(input.warning_queue, None);
    }

    #[test]
    fn serialize_pre_tool_decision_no_objection() {
        let serialized = serialize_pre_tool_decision(&PreToolDecision::NoObjection)
            .expect("serialization succeeds");
        assert_eq!(serialized, "");
    }

    #[test]
    fn serialize_pre_tool_decision_auto_approve_omits_reason() {
        let serialized = serialize_pre_tool_decision(&PreToolDecision::AutoApprove)
            .expect("serialization succeeds");
        assert_eq!(serialized, r#"{"decision":"auto_approve"}"#);
    }

    #[test]
    fn serialize_pre_tool_decision_force_ask() {
        let serialized = serialize_pre_tool_decision(&PreToolDecision::ForceAsk {
            reason: "confirm delete".to_owned(),
        })
        .expect("serialization succeeds");
        assert_eq!(
            serialized,
            r#"{"decision":"force_ask","reason":"confirm delete"}"#
        );
    }

    #[test]
    fn serialize_pre_tool_decision_deny() {
        let serialized = serialize_pre_tool_decision(&PreToolDecision::Deny {
            reason: "blocked command".to_owned(),
        })
        .expect("serialization succeeds");
        assert_eq!(
            serialized,
            r#"{"decision":"deny","reason":"blocked command"}"#
        );
    }

    #[test]
    fn serialize_pre_invocation_injects_warnings_as_one_step() {
        let warning_one = QueuedWarning {
            kind: WarningKind::Code,
            rule_name: "sleep-in-tests".to_owned(),
            message: indoc::indoc! {"
                src/tests/test_foo.py:1:1: [sleep-in-tests] Test calls sleep.
                  Rationale: Slow.
                  Suggestion: Mock.
            "}
            .to_owned(),
        };
        let warning_two = QueuedWarning {
            kind: WarningKind::Code,
            rule_name: "sleep-in-tests".to_owned(),
            message: indoc::indoc! {"
                src/tests/test_bar.py:2:1: [sleep-in-tests] Test calls sleep.
                  Rationale: Slow.
                  Suggestion: Mock.
            "}
            .to_owned(),
        };
        let serialized =
            serialize_pre_invocation(&[warning_one, warning_two]).expect("serialization succeeds");
        assert!(serialized.contains("test_foo.py:1:1: [sleep-in-tests]"));
        assert!(serialized.contains("test_bar.py:2:1: [sleep-in-tests]"));
        assert!(serialized.contains(
            "Note: Fix the underlying design issue rather than reshaping syntax just to dodge a threshold"
        ));
        assert!(!serialized.contains("Note: When an opinionated rule flags intentional code"));
    }

    #[test]
    fn serialize_pre_invocation_includes_suppression_note_for_opinionated_rule() {
        let warning = QueuedWarning {
            kind: WarningKind::Code,
            rule_name: "abbreviated-name".to_owned(),
            message: indoc::indoc! {"
                src/lib.rs:2:9: [abbreviated-name] Variable uses abbreviated name.
                  Rationale: Unclear.
                  Suggestion: Rename.
            "}
            .to_owned(),
        };
        let serialized = serialize_pre_invocation(&[warning]).expect("serialization succeeds");
        assert!(serialized.contains("abbreviated-name"));
        assert!(serialized.contains(
            "Note: When an opinionated rule flags intentional code, match the resolution to its scope:"
        ));
        assert!(serialized.contains(
            "For details on a rule (including when to allow and known problems), run: omnicoach --explain <rule>..."
        ));
    }

    #[test]
    fn serialize_pre_invocation_without_warnings_is_empty() {
        let serialized = serialize_pre_invocation(&[]).expect("serialization succeeds");
        assert_eq!(serialized, "");
    }

    #[test]
    fn serialize_pre_invocation_separates_architecture_and_code_in_one_step() {
        let architecture = QueuedWarning {
            kind: WarningKind::Architecture,
            rule_name: "undeclared-component-dependency".to_owned(),
            message: "src/core.rs:2:1: [undeclared-component-dependency] Forbidden.".to_owned(),
        };
        let code = QueuedWarning {
            kind: WarningKind::Code,
            rule_name: "abbreviated-name".to_owned(),
            message: "src/core.rs:3:5: [abbreviated-name] Abbreviated.".to_owned(),
        };
        let serialized = serialize_pre_invocation(&[code, architecture]).expect("serialize");
        let parsed: serde_json::Value = serde_json::from_str(&serialized).expect("valid json");
        let steps = parsed["injectSteps"].as_array().expect("injectSteps array");
        let message = steps[0]["ephemeralMessage"].as_str().expect("message");
        let (architecture_section, code_section) = message
            .split_once("\n\n---\n\n")
            .expect("sections separated by divider");

        assert_eq!(steps.len(), 1);
        assert!(architecture_section.contains("Forbidden."));
        assert!(!architecture_section.contains("per-file-ignores"));
        assert!(code_section.contains("Abbreviated."));
    }

    #[test]
    fn serialize_pre_invocation_architecture_audit_only_omits_divider_and_ignore_note() {
        let audit = QueuedWarning {
            kind: WarningKind::Architecture,
            rule_name: "file-level-architecture-suppression".to_owned(),
            message: "src/core.rs:1:1: [file-level-architecture-suppression] Disallowed."
                .to_owned(),
        };
        let serialized = serialize_pre_invocation(&[audit]).expect("serialize");
        let parsed: serde_json::Value = serde_json::from_str(&serialized).expect("valid json");
        let message = parsed["injectSteps"][0]["ephemeralMessage"]
            .as_str()
            .expect("message");

        assert!(message.contains("Disallowed."));
        assert!(!message.contains("\n\n---\n\n"));
        assert!(!message.contains("Deliberate exceptions require"));
    }
}

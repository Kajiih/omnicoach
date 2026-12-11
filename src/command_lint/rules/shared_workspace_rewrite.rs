//! Validation checks for Jujutsu commands that rewrite commits shared with another workspace.

use std::collections::BTreeSet;

use crate::command_lint::command::{InterceptedCommand, ParsedCommand};
use crate::command_lint::contract::{CommandEnv, CommandRule, HookEscalation};
use crate::command_lint::vcs::{
    CommitSummary, JjRepository, descendant_working_copies_revset, parse_jj_invocation,
};
use crate::diagnostic::{Diagnostic, RuleName, ViolationTemplate, violation_template};
use crate::rule_declaration::{
    Classification, CommandExample, Consensus, Declaration, ImpactedQuality, Reference, RuleDoc,
    RuleOptions, Topic,
};

const MAX_DISPLAYED_WORKSPACES: usize = 3;

const TEMPLATE: ViolationTemplate = violation_template! {
    summary: "`{command}` rewrites mutable revision `{revision}` built on by {workspaces}.",
    rationale: "Rewriting a commit checked out or inherited by another active workspace leaves that workspace's working copy stale and creates divergent commits when both workspaces snapshot.",
    suggestion: "Create an isolated child change with `jj new` before editing, or coordinate the rewrite from a single workspace and then run `jj workspace update-stale` in the other workspace.",
};

/// The rule's declaration: flags Jujutsu history-rewriting commands whose target mutable commits
/// are checked out by or ancestors of another active workspace's working-copy commit.
pub const RULE: CommandRule = CommandRule {
    declaration: Declaration {
        name: RuleName("shared-workspace-rewrite"),
        template: &TEMPLATE,
        languages: &[],
        options: RuleOptions::none(),
        classification: Classification {
            topics: &[Topic::JJ],
            consensus: Consensus::Opinionated,
            impacted_quality: ImpactedQuality::Reliability,
        },
        doc: RuleDoc {
            summary: "Flags Jujutsu history-rewriting commands that mutate a commit another workspace builds on.",
            what_it_does: indoc::indoc! {r"
                Checks Jujutsu history-rewriting commands (`edit`, `commit`, `describe`,
                `metaedit`, `abandon`, `squash`, `split`, `rebase`, `restore`, `absorb`, `fix`,
                `diffedit`, non-`--list` `resolve`, and `new -A` / `-B`) and flags invocations
                whose target revision set contains a mutable commit checked out by or below
                another active workspace's working-copy commit (`working_copies() ~ @`)."},
            why_is_this_bad: indoc::indoc! {r"
                When multiple workspaces share a Jujutsu repository (such as parallel coding agents
                or side-by-side feature worktrees), rewriting a commit that another workspace has
                checked out or builds on immediately makes that other workspace stale. If the other
                workspace is concurrently editing files and snapshots its working copy, Jujutsu
                creates divergent commits with the same change ID and forces manual reconciliation.

                Keep concurrent workspaces on independent child changes (`jj new <base>`), and fold
                or rebase shared ancestor stacks only after coordinating across workspaces and then
                running `jj workspace update-stale` in the sibling workspace."},
            when_to_allow: Some(indoc::indoc! {r"
                When intentionally rebasing or squashing a shared commit stack while no process is
                active in the sibling workspace, followed immediately by
                `jj workspace update-stale` in that sibling workspace."}),
            known_problems: Some(indoc::indoc! {r"
                `jj absorb` and `jj fix` evaluate their candidate mutable revision range statically
                before content-level hunk or formatter matching runs, so they are flagged whenever
                a mutable commit in scope is shared with another workspace even if no lines in that
                commit end up changing.

                Queries inspect at most the 256 most recent commits matching the target revset.
                When two workspaces already share the exact same working-copy commit (`@`),
                rewriting `@` itself is flagged (falling back to generic wording rather than
                naming the sibling workspace, for compatibility with `jj <= 0.46`), while
                rewriting a strict ancestor below that shared `@` is not detected by
                `working_copies() ~ present(@)`. If a flagged commit is divergent, resolving
                affected workspace names via `change_id(<id>)::` may include workspaces building
                on a sibling commit with the same change ID."}),
            references: &[Reference {
                title: "Jujutsu: Working copy & Workspaces",
                url: "https://docs.jj-vcs.dev/latest/working-copy/",
            }],
            examples: &[CommandExample {
                flagged: "jj describe -r shared_rev -m 'feat: rewrite shared base'",
                flagged_span: "jj describe -r shared_rev -m 'feat: rewrite shared base'",
                fixed: "jj new shared_rev",
            }],
        },
    },
    hook_escalation: HookEscalation::AllowForceAsk,
    check: check_command,
};

fn check_command(
    rule: &CommandRule,
    parsed: &ParsedCommand,
    env: &CommandEnv<'_>,
) -> Vec<Diagnostic> {
    let source = parsed.source();
    parsed
        .commands()
        .iter()
        .filter_map(|command| {
            let invocation = parse_jj_invocation(command)?;
            let target_revset = invocation.rewritten_revset()?;
            let commits = env
                .query_jj_revisions(command, invocation.repository(), &target_revset)
                .ok()?;
            let shared_commit = commits.iter().find(|commit| commit.in_other_workspace)?;
            let affected_workspaces =
                collect_affected_workspaces(command, invocation.repository(), shared_commit, env);
            let workspaces_text = format_affected_workspaces(&affected_workspaces);
            let command_slice = &source[command.span.start..command.span.end];
            Some(rule.diagnostic_at(
                parsed,
                command.span,
                &[
                    ("command", command_slice),
                    ("revision", &shared_commit.change_id),
                    ("workspaces", &workspaces_text),
                ],
            ))
        })
        .collect()
}

fn collect_affected_workspaces(
    command: &InterceptedCommand,
    repository: &JjRepository,
    shared_commit: &CommitSummary,
    env: &CommandEnv<'_>,
) -> Vec<String> {
    let mut workspaces: BTreeSet<String> = shared_commit.other_workspaces.iter().cloned().collect();
    if let Some(descendant_revset) = descendant_working_copies_revset(&shared_commit.change_id)
        && let Ok(working_copy_commits) =
            env.query_jj_revisions(command, repository, &descendant_revset)
    {
        for commit in working_copy_commits {
            workspaces.extend(commit.other_workspaces);
        }
    }
    workspaces.into_iter().collect()
}

fn format_affected_workspaces(workspaces: &[String]) -> String {
    match workspaces {
        [] => "another Jujutsu workspace".to_owned(),
        [single] => format!("Jujutsu workspace `{single}`"),
        many => {
            let shown = many
                .iter()
                .take(MAX_DISPLAYED_WORKSPACES)
                .map(|name| format!("`{name}`"))
                .collect::<Vec<_>>()
                .join(", ");
            let remaining = many.len().saturating_sub(MAX_DISPLAYED_WORKSPACES);
            if remaining > 0 {
                format!("Jujutsu workspaces {shown} (+{remaining} more)")
            } else {
                format!("Jujutsu workspaces {shown}")
            }
        }
    }
}

#[cfg(test)]
crate::test_utils::command_rule_test!(
    RULE,
    jj: [
        "@" => CommitSummary {
            change_id: "llmqmzku".to_string(),
            in_other_workspace: false,
            ..CommitSummary::default()
        },
        "@-" => CommitSummary {
            change_id: "private0".to_string(),
            in_other_workspace: false,
            ..CommitSummary::default()
        },
        "shared_rev" => CommitSummary {
            change_id: "xszkspru".to_string(),
            description: "feat: shared base".to_string(),
            in_other_workspace: true,
            ..CommitSummary::default()
        },
        "other_ws_head" => CommitSummary {
            change_id: "rrynoqwt".to_string(),
            in_other_workspace: true,
            other_workspaces: vec!["agent-b".to_string()],
            ..CommitSummary::default()
        },
        "three_ws_rev" => CommitSummary {
            change_id: "trws0001".to_string(),
            in_other_workspace: true,
            other_workspaces: vec!["ws-c".to_string(), "ws-a".to_string(), "ws-b".to_string()],
            ..CommitSummary::default()
        },
        "many_ws_rev" => CommitSummary {
            change_id: "mnws0001".to_string(),
            in_other_workspace: true,
            other_workspaces: vec![
                "ws-e".to_string(),
                "ws-a".to_string(),
                "ws-d".to_string(),
                "ws-b".to_string(),
                "ws-c".to_string(),
            ],
            ..CommitSummary::default()
        },
        "unnamed_ws_rev" => CommitSummary {
            change_id: "unws0001".to_string(),
            in_other_workspace: true,
            ..CommitSummary::default()
        },
        "overlapping_ws_rev" => CommitSummary {
            change_id: "ovws0001".to_string(),
            in_other_workspace: true,
            other_workspaces: vec!["agent-b".to_string(), "agent-a".to_string()],
            ..CommitSummary::default()
        },
        "(change_id(ovws0001)::) & working_copies()" => CommitSummary {
            change_id: "ovdesc01".to_string(),
            other_workspaces: vec!["agent-b".to_string(), "agent-c".to_string()],
            ..CommitSummary::default()
        },
        "malformed_id_rev" => CommitSummary {
            change_id: "bad)id".to_string(),
            in_other_workspace: true,
            ..CommitSummary::default()
        },
        "(change_id(xszkspru)::) & working_copies()" => CommitSummary {
            change_id: "desc0001".to_string(),
            other_workspaces: vec!["review-ws".to_string(), "agent-a".to_string()],
            ..CommitSummary::default()
        },
        "mixed_stack" => CommitSummary {
            change_id: "llmqmzku".to_string(),
            in_other_workspace: false,
            ..CommitSummary::default()
        },
        "mixed_stack" => CommitSummary {
            change_id: "xszkspru".to_string(),
            in_other_workspace: true,
            ..CommitSummary::default()
        },
        "reachable(@, mutable())" => CommitSummary {
            change_id: "xszkspru".to_string(),
            in_other_workspace: true,
            ..CommitSummary::default()
        },
        "::@ & mutable()" => CommitSummary {
            change_id: "xszkspru".to_string(),
            in_other_workspace: true,
            ..CommitSummary::default()
        },
        "((main)..(@)) & mutable()" => CommitSummary {
            change_id: "llmqmzku".to_string(),
            in_other_workspace: false,
            ..CommitSummary::default()
        },
        "((main)..(shared_rev)) & mutable()" => CommitSummary {
            change_id: "xszkspru".to_string(),
            in_other_workspace: true,
            ..CommitSummary::default()
        },
        "(shared_parent)+ & mutable()" => CommitSummary {
            change_id: "xszkspru".to_string(),
            in_other_workspace: true,
            ..CommitSummary::default()
        },
    ],
    {
        pass: [
            describe_private_working_copy => "jj describe -m 'feat: private change'",
            commit_private_working_copy => "jj commit -m 'feat: private commit'",
            squash_into_private_parent => "jj squash -u",
            squash_onto_shared_commit_allowed => "jj squash -f @ -o shared_rev -m 'feat: new'",
            edit_private_parent => "jj edit @-",
            abandon_private_working_copy => "jj abandon",
            split_private_working_copy => "jj split -m 'part 1' src/lib.rs",
            restore_private_working_copy => "jj restore src/lib.rs",
            restore_from_shared_commit_allowed => "jj restore --from shared_rev src/lib.rs",
            rebase_private_branch_onto_main => "jj rebase -o main",
            rebase_private_source_onto_shared_commit_allowed => "jj rebase -s @ -o shared_rev",
            fix_scoped_to_private_source => "jj fix -s @",
            resolve_list_on_shared_commit_allowed => "jj resolve --list -r shared_rev",
            new_on_shared_commit_allowed => "jj new shared_rev",
            log_on_shared_commit_allowed => "jj log -r shared_rev",
            diff_on_shared_commit_allowed => "jj diff -r shared_rev",
            unknown_revision_error_ignored => "jj abandon unknown_rev",
            help_flag_exempt => "jj rebase -s shared_rev -o main --help",
            non_jj_command_exempt => "git rebase main",
        ],
        fail: [
            edit_other_workspace_head => "jj edit other_ws_head" => {
                summary: "`jj edit other_ws_head` rewrites mutable revision `rrynoqwt` built on by Jujutsu workspace `agent-b`.",
            },
            describe_shared_ancestor => "jj describe -r shared_rev -m 'feat: update'" => {
                summary: "`jj describe -r shared_rev -m 'feat: update'` rewrites mutable revision `xszkspru` built on by Jujutsu workspaces `agent-a`, `review-ws`.",
            },
            desc_alias_positional_shared_ancestor => "jj desc shared_rev -m 'feat: update'",
            metaedit_shared_ancestor => "jj metaedit -r shared_rev --update-author",
            abandon_shared_ancestor => "jj abandon shared_rev",
            abandon_mixed_stack_with_non_first_shared => "jj abandon mixed_stack",
            squash_into_shared_ancestor => "jj squash -u --into shared_rev",
            squash_from_shared_commit => "jj squash -u --from shared_rev --into @",
            split_shared_ancestor => "jj split -r shared_rev -m 'part 1' src/lib.rs",
            restore_into_shared_ancestor => "jj restore --into shared_rev src/lib.rs",
            restore_changes_in_shared_ancestor => "jj restore -c shared_rev",
            resolve_ours_on_shared_ancestor => "jj resolve --tool :ours -r shared_rev",
            diffedit_on_shared_ancestor => "jj diffedit -r shared_rev",
            new_insert_before_shared_ancestor => "jj new -B shared_rev -m 'feat: prep'",
            new_insert_after_shared_parent => "jj new -A shared_parent -m 'fixup!'",
            rebase_source_shared_ancestor => "jj rebase -s shared_rev -o main",
            rebase_revision_shared_ancestor => "jj rebase -r shared_rev -o main",
            rebase_branch_shared_ancestor => "jj rebase -b shared_rev -o main",
            absorb_across_shared_mutable_stack => "jj absorb",
            bare_fix_across_shared_mutable_stack => "jj fix",
            inside_subshell_cd => "(cd ../ws2 && jj abandon shared_rev)" => "jj abandon shared_rev",
            three_workspaces_listed_in_order => "jj describe -r three_ws_rev -m 'feat: update'" => {
                summary: "`jj describe -r three_ws_rev -m 'feat: update'` rewrites mutable revision `trws0001` built on by Jujutsu workspaces `ws-a`, `ws-b`, `ws-c`.",
            },
            overflow_workspaces_capped_at_three => "jj describe -r many_ws_rev -m 'feat: update'" => {
                summary: "`jj describe -r many_ws_rev -m 'feat: update'` rewrites mutable revision `mnws0001` built on by Jujutsu workspaces `ws-a`, `ws-b`, `ws-c` (+2 more).",
            },
            fallback_when_workspace_names_unavailable => "jj describe -r unnamed_ws_rev -m 'feat: update'" => {
                summary: "`jj describe -r unnamed_ws_rev -m 'feat: update'` rewrites mutable revision `unws0001` built on by another Jujutsu workspace.",
            },
            overlapping_direct_and_descendant_workspaces_deduplicated => "jj describe -r overlapping_ws_rev -m 'feat: update'" => {
                summary: "`jj describe -r overlapping_ws_rev -m 'feat: update'` rewrites mutable revision `ovws0001` built on by Jujutsu workspaces `agent-a`, `agent-b`, `agent-c`.",
            },
            malformed_change_id_skips_descendant_query => "jj describe -r malformed_id_rev -m 'feat: update'" => {
                summary: "`jj describe -r malformed_id_rev -m 'feat: update'` rewrites mutable revision `bad)id` built on by another Jujutsu workspace.",
            },
        ],
    }
);

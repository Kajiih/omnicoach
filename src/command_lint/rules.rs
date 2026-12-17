//! Command safety linter rules.

omnicoach_arch::architecture_component!(CommandLintRules);

use crate::command_lint::contract::CommandRule;

pub mod divergent_jj_push;
pub mod edit_of_described_commit;
pub mod global_flag_before_subcommand;
pub mod inline_interpreter_script;
pub mod interactive_jj_command;
pub mod redundant_shell_wrapper;
pub mod rm_in_scratch;
pub mod shared_workspace_rewrite;
pub mod shell_file_edit;
pub mod shell_file_read;
pub mod shell_file_write;
pub mod unbounded_jj_log;
pub mod unsandboxed_shell_pipeline;

/// Every registered command rule.
pub const COMMAND_RULES: &[CommandRule] = &[
    divergent_jj_push::RULE,
    edit_of_described_commit::RULE,
    global_flag_before_subcommand::RULE,
    inline_interpreter_script::RULE,
    interactive_jj_command::RULE,
    redundant_shell_wrapper::RULE,
    rm_in_scratch::RULE,
    shared_workspace_rewrite::RULE,
    shell_file_edit::RULE,
    shell_file_read::RULE,
    shell_file_write::RULE,
    unbounded_jj_log::RULE,
    unsandboxed_shell_pipeline::RULE,
];

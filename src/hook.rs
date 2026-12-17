//! Agent lifecycle hook support: agent-neutral tool-call evaluation, plus one adapter per agent.

omnicoach_arch::architecture_component!(Hook);

mod antigravity;
mod approval;
mod escalation;
mod event;
mod runner;
mod virtual_edit;
mod warning_queue;

pub use self::antigravity::{AntigravityEvent, AntigravityProtocolError, run_antigravity_hook};

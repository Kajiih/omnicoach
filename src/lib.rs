//! Omni Lint Toolkit library.
//!
//! Exposes linter domains for static file analysis and command safety checks.

#[cfg(test)]
#[macro_use]
extern crate pretty_assertions;

pub mod architecture;
pub mod cli;
pub mod code_lint;
pub mod command_lint;
pub mod config;
pub mod diagnostic;
mod diff;
/// Agent lifecycle hook protocols and runner.
pub mod hook;
mod paths;
pub mod rule_catalog;
pub mod rule_declaration;
pub mod rule_selection;

#[cfg(test)]
mod test_utils;

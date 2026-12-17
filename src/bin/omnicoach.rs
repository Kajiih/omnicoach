//! Static analysis and command workflow coach binary.

omnicoach_arch::architecture_component!(omnicoach::Bin);

use std::process::ExitCode;

fn main() -> ExitCode {
    ExitCode::from(omnicoach::cli::run_from_args(std::env::args_os()))
}

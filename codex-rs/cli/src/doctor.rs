//! Retired codex doctor diagnostic subcommand stub for SEN.

use std::path::PathBuf;

use clap::Parser;
use codex_arg0::Arg0DispatchPaths;
use codex_tui::Cli as TuiCli;
use codex_utils_cli::CliConfigOverrides;

#[derive(Debug, Parser)]
pub struct DoctorCommand {
    #[arg(long, hide = true)]
    pub probe_filesystem_path: Option<PathBuf>,

    #[arg(long, default_value_t = false)]
    pub json: bool,

    #[arg(long, default_value_t = false)]
    pub network_only: bool,

    #[arg(long, hide = true, default_value_t = false)]
    pub feedback: bool,

    #[arg(long, default_value_t = false)]
    pub summary: bool,

    #[arg(long, default_value_t = false)]
    pub all: bool,

    #[arg(long, default_value_t = false)]
    pub no_color: bool,

    #[arg(long, default_value_t = false)]
    pub ascii: bool,
}

pub async fn run_doctor(
    _cli: DoctorCommand,
    _root_config_overrides: CliConfigOverrides,
    _interactive: &TuiCli,
    _arg0_paths: &Arg0DispatchPaths,
) -> anyhow::Result<()> {
    anyhow::bail!("codex doctor is not available in SEN")
}

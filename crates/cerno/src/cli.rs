use std::path::PathBuf;

use cerno_kernel::exit::UnjudgeablePolicy;
use clap::{Args, Parser, Subcommand, ValueEnum};

use crate::check::{CheckOptions, CheckTarget, OutputFormat};

#[derive(Debug, Parser)]
#[command(name = "cerno", version, about = "cerno — Discern what matters.")]
pub struct Cli {
    #[command(subcommand)]
    pub command: Option<Command>,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Print build and default trust-boundary status without touching the network or working tree.
    Info,
    /// Check changed Rust and TypeScript/TSX comments against quality rules.
    Check(CheckArgs),
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, ValueEnum)]
pub enum CliFormat {
    Human,
    Json,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, ValueEnum)]
pub enum CliOnUnjudgeable {
    Report,
    Fail,
}

#[derive(Debug, Args)]
#[command(group(
    clap::ArgGroup::new("diff_target")
        .required(true)
        .multiple(false)
        .args(["staged", "base"])
))]
pub struct CheckArgs {
    /// Inspect staged changes strictly from the Git index (never reads working tree files).
    #[arg(long)]
    pub staged: bool,

    /// Inspect working tree changes (including non-ignored untracked files) relative to `<REV>`.
    #[arg(long, value_name = "REV")]
    pub base: Option<String>,

    /// Output format on stdout.
    #[arg(long, value_enum, default_value_t = CliFormat::Human)]
    pub format: CliFormat,

    /// Explicitly write structurally blind ReviewPacket JSON array to `<PATH>`.
    #[arg(long, value_name = "PATH")]
    pub blind_packets: Option<PathBuf>,

    /// Behavior when deterministic `Unjudgeable` cases occur.
    #[arg(long, value_enum, default_value_t = CliOnUnjudgeable::Report)]
    pub on_unjudgeable: CliOnUnjudgeable,

    /// Force offline mode (never authorize external egress).
    #[arg(long)]
    pub offline: bool,
}

impl CheckArgs {
    pub fn into_options(self) -> Option<CheckOptions> {
        let target = if self.staged {
            CheckTarget::Staged
        } else {
            CheckTarget::Base(self.base?)
        };
        let format = match self.format {
            CliFormat::Human => OutputFormat::Human,
            CliFormat::Json => OutputFormat::Json,
        };
        let on_unjudgeable = match self.on_unjudgeable {
            CliOnUnjudgeable::Report => UnjudgeablePolicy::ReportOnly,
            CliOnUnjudgeable::Fail => UnjudgeablePolicy::Fail,
        };
        Some(CheckOptions {
            target,
            format,
            blind_packets: self.blind_packets,
            on_unjudgeable,
            offline: self.offline,
        })
    }
}

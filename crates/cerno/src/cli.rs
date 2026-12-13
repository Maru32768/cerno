use clap::{Parser, Subcommand};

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
}

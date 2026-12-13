use std::path::PathBuf;

use cerno_kernel::authority::ProviderKind;
use cerno_kernel::exit::UnjudgeablePolicy;
use cerno_kernel::gate::ResolutionKind;
use cerno_kernel::review::ReviewerRole;
use clap::{Args, Parser, Subcommand, ValueEnum};

use crate::check::{CheckOptions, CheckTarget, OutputFormat};
use crate::resolve::{ResolveOptions, ResolveSource};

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
    /// Record an independent reviewer or human resolution in `.cerno/resolutions.jsonl`.
    Resolve(ResolveArgs),
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, ValueEnum)]
pub enum CliFormat {
    Human,
    Json,
    Sarif,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, ValueEnum)]
pub enum CliOnUnjudgeable {
    Report,
    Fail,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, ValueEnum)]
pub enum CliProvider {
    Gemini,
    Typesafe,
    Local,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, ValueEnum)]
pub enum CliResolutionKind {
    Confirmed,
    Dismissed,
    Unresolved,
}

/// Reviewer roles permitted to write resolution entries (`implementer` is intentionally absent).
#[derive(Copy, Clone, Debug, PartialEq, Eq, ValueEnum)]
pub enum CliReviewerRole {
    IndependentAgent,
    Human,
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

    /// Output format (`human`, `json`, or `sarif`).
    #[arg(long, value_enum, default_value_t = CliFormat::Human)]
    pub format: CliFormat,

    /// Explicitly write the formatted report to `<PATH>` instead of stdout.
    #[arg(long, value_name = "PATH")]
    pub output: Option<PathBuf>,

    /// Explicitly write structurally blind ReviewPacket JSON array to `<PATH>`.
    #[arg(long, value_name = "PATH")]
    pub blind_packets: Option<PathBuf>,

    /// Behavior when deterministic `Unjudgeable` cases occur.
    #[arg(long, value_enum, default_value_t = CliOnUnjudgeable::Report)]
    pub on_unjudgeable: CliOnUnjudgeable,

    /// Force offline mode (never authorize external or local egress).
    #[arg(long)]
    pub offline: bool,

    /// Out-of-repo user authority TOML path (defaults to `~/.config/cerno/authority.toml`).
    #[arg(long, value_name = "PATH")]
    pub authority_config: Option<PathBuf>,

    /// Narrow provider selection among already-authorized grants in `authority.toml`.
    #[arg(long, value_enum)]
    pub provider: Option<CliProvider>,

    /// Worker concurrency for live System 1 calls (clamped to 1..=16).
    #[arg(long, default_value_t = 4)]
    pub concurrency: usize,

    /// Retry count for retryable transient errors (clamped to 0..=3).
    #[arg(long, default_value_t = 1)]
    pub retries: u32,

    /// Overall deadline for live System 1 evaluation in milliseconds.
    #[arg(long, default_value_t = 30_000)]
    pub deadline_ms: u64,
}

#[derive(Debug, Args)]
pub struct ResolveArgs {
    /// Read target (`premise_digest`, `rule_id`, `path`) from a blind-packets JSON file.
    #[arg(long, value_name = "PATH", conflicts_with_all = ["premise_digest", "rule_id", "path"])]
    pub from_packet: Option<PathBuf>,

    /// 0-based index into `--from-packet` (optional when the file contains exactly 1 packet).
    #[arg(long, requires = "from_packet")]
    pub packet_index: Option<usize>,

    /// 64-character hex `premise_digest` of the target case.
    #[arg(long, value_name = "HEX64", requires_all = ["rule_id", "path"])]
    pub premise_digest: Option<String>,

    /// Stable rule ID (e.g. `comment/contradicts-code`).
    #[arg(long, value_name = "RULE_ID", requires_all = ["premise_digest", "path"])]
    pub rule_id: Option<String>,

    /// Repository-relative `/`-separated file path.
    #[arg(long, value_name = "REL_PATH", requires_all = ["premise_digest", "rule_id"])]
    pub path: Option<String>,

    /// Independent review outcome (`confirmed`, `dismissed`, or `unresolved`).
    #[arg(long, value_enum)]
    pub kind: CliResolutionKind,

    /// Reviewer role (`independent-agent` or `human`; `implementer` is forbidden).
    #[arg(long, value_enum)]
    pub reviewer: CliReviewerRole,

    /// Concise non-empty rationale grounded in verified code evidence.
    #[arg(long, value_name = "TEXT")]
    pub rationale: String,

    /// Optional evidence references (e.g. `src/lib.rs:42`), repeatable.
    #[arg(long = "evidence", value_name = "REF")]
    pub evidence: Vec<String>,

    /// Optional explicit ledger path override (defaults to `<repo>/.cerno/resolutions.jsonl`).
    #[arg(long, value_name = "PATH")]
    pub ledger: Option<PathBuf>,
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
            CliFormat::Sarif => OutputFormat::Sarif,
        };
        let on_unjudgeable = match self.on_unjudgeable {
            CliOnUnjudgeable::Report => UnjudgeablePolicy::ReportOnly,
            CliOnUnjudgeable::Fail => UnjudgeablePolicy::Fail,
        };
        let provider = self.provider.map(|p| match p {
            CliProvider::Gemini => ProviderKind::Gemini,
            CliProvider::Typesafe => ProviderKind::TypeSafe,
            CliProvider::Local => ProviderKind::LocalSystemOne,
        });
        Some(CheckOptions {
            target,
            format,
            output: self.output,
            blind_packets: self.blind_packets,
            on_unjudgeable,
            offline: self.offline,
            authority_config: self.authority_config,
            provider,
            concurrency: self.concurrency,
            retries: self.retries,
            deadline_ms: self.deadline_ms,
            loopback_endpoint_override: None,
        })
    }
}

impl ResolveArgs {
    pub fn into_options(self) -> Option<ResolveOptions> {
        let source = if let Some(packet_file) = self.from_packet {
            ResolveSource::FromPacket {
                packet_file,
                index: self.packet_index,
            }
        } else {
            ResolveSource::Explicit {
                premise_digest_hex: self.premise_digest?,
                rule_id: self.rule_id?,
                path: self.path?,
            }
        };
        let kind = match self.kind {
            CliResolutionKind::Confirmed => ResolutionKind::Confirmed,
            CliResolutionKind::Dismissed => ResolutionKind::Dismissed,
            CliResolutionKind::Unresolved => ResolutionKind::Unresolved,
        };
        let reviewer = match self.reviewer {
            CliReviewerRole::IndependentAgent => ReviewerRole::IndependentAgent,
            CliReviewerRole::Human => ReviewerRole::Human,
        };
        Some(ResolveOptions {
            source,
            kind,
            reviewer,
            rationale: self.rationale,
            evidence_refs: self.evidence,
            ledger_override: self.ledger,
        })
    }
}

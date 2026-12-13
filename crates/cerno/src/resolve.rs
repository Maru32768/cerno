use std::fs;
use std::path::{Path, PathBuf};

use cerno_kernel::diag::DiagCode;
use cerno_kernel::exit::ExitStatus;
use cerno_kernel::gate::ResolutionKind;
use cerno_kernel::primitives::{Digest256, RepoRelPath, RuleId};
use cerno_kernel::review::{ResolutionRecord, ReviewPacket, ReviewerRole};
use serde::Serialize;

use crate::git::{MAX_FILE_BYTES, RESOLUTIONS_REL_PATH};
use crate::ledger::ResolutionLedger;

#[derive(Clone, Debug)]
pub enum ResolveSource {
    Explicit {
        premise_digest_hex: String,
        rule_id: String,
        path: String,
    },
    FromPacket {
        packet_file: PathBuf,
        index: Option<usize>,
    },
}

#[derive(Clone, Debug)]
pub struct ResolveOptions {
    pub source: ResolveSource,
    pub kind: ResolutionKind,
    pub reviewer: ReviewerRole,
    pub rationale: String,
    pub evidence_refs: Vec<String>,
    pub ledger_override: Option<PathBuf>,
}

#[derive(Clone, Debug)]
pub struct ResolveExecution {
    pub status: ExitStatus,
    pub diag: Option<DiagCode>,
    pub stdout: Option<String>,
}

#[derive(Serialize)]
struct ResolveReport {
    schema: &'static str,
    status: &'static str,
    premise_digest_hex: String,
    rule_id: RuleId,
    path: RepoRelPath,
    kind: ResolutionKind,
    reviewer: ReviewerRole,
}

fn config_error() -> ResolveExecution {
    ResolveExecution {
        status: ExitStatus::UsageOrConfig,
        diag: Some(DiagCode::ConfigInvalid),
        stdout: None,
    }
}

fn load_target_from_source(source: &ResolveSource) -> Result<(Digest256, RuleId, RepoRelPath), ()> {
    match source {
        ResolveSource::Explicit {
            premise_digest_hex,
            rule_id,
            path,
        } => {
            let digest = Digest256::from_hex(premise_digest_hex).map_err(|_| ())?;
            let rule = RuleId::try_new(rule_id.as_str()).map_err(|_| ())?;
            let rel = RepoRelPath::try_new(path.as_str()).map_err(|_| ())?;
            Ok((digest, rule, rel))
        }
        ResolveSource::FromPacket { packet_file, index } => {
            let meta = fs::symlink_metadata(packet_file).map_err(|_| ())?;
            if !meta.file_type().is_file()
                || usize::try_from(meta.len()).unwrap_or(usize::MAX) > MAX_FILE_BYTES * 4
            {
                return Err(());
            }
            let raw = fs::read_to_string(packet_file).map_err(|_| ())?;
            let packets: Vec<ReviewPacket> = serde_json::from_str(&raw).map_err(|_| ())?;
            let idx = match index {
                Some(i) => *i,
                None if packets.len() == 1 => 0,
                None => return Err(()),
            };
            let packet = packets.get(idx).ok_or(())?;
            Ok((
                packet.premise_digest,
                packet.rule_id.clone(),
                packet.path.clone(),
            ))
        }
    }
}

/// Records an independent reviewer or human resolution in `.cerno/resolutions.jsonl` (ADR-0005 §3).
/// Rejects `implementer` (structurally impossible via `ReviewerRole`), empty rationale, corrupt
/// existing ledgers, symlinks, and conflicting `ResolutionKind` rows for the same `(premise_digest, rule_id)`.
pub fn run_resolve(cwd: &Path, opts: &ResolveOptions) -> ResolveExecution {
    let Ok((premise_digest, rule_id, path)) = load_target_from_source(&opts.source) else {
        return config_error();
    };

    let Ok(record) = ResolutionRecord::try_new(
        premise_digest,
        rule_id.clone(),
        path.clone(),
        opts.kind,
        opts.reviewer,
        opts.rationale.clone(),
        opts.evidence_refs.clone(),
    ) else {
        return config_error();
    };

    let ledger_path = match &opts.ledger_override {
        Some(p) => {
            if p.is_absolute() {
                p.clone()
            } else {
                cwd.join(p)
            }
        }
        None => {
            let Ok(repo) = gix::discover(cwd) else {
                return config_error();
            };
            let Some(workdir) = repo.workdir() else {
                return config_error();
            };
            workdir.join(RESOLUTIONS_REL_PATH)
        }
    };

    let existing_bytes = match fs::symlink_metadata(&ledger_path) {
        Ok(m) if m.file_type().is_file() => {
            if usize::try_from(m.len()).unwrap_or(usize::MAX) > MAX_FILE_BYTES {
                return config_error();
            }
            let Ok(bytes) = fs::read(&ledger_path) else {
                return ResolveExecution {
                    status: ExitStatus::Internal,
                    diag: Some(DiagCode::InternalDefect),
                    stdout: None,
                };
            };
            if bytes.len() > MAX_FILE_BYTES {
                return config_error();
            }
            Some(bytes)
        }
        Ok(_) => return config_error(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(_) => {
            return ResolveExecution {
                status: ExitStatus::Internal,
                diag: Some(DiagCode::InternalDefect),
                stdout: None,
            };
        }
    };

    let Ok(existing_ledger) = ResolutionLedger::parse(existing_bytes.as_deref()) else {
        return config_error();
    };

    let already_present = existing_ledger
        .lookup(premise_digest, &rule_id, &path)
        .is_some_and(|existing| existing.kind == opts.kind);

    let Ok(new_line) = serde_json::to_string(&record) else {
        return ResolveExecution {
            status: ExitStatus::Internal,
            diag: Some(DiagCode::InternalDefect),
            stdout: None,
        };
    };

    let mut combined = match existing_bytes {
        Some(bytes) => {
            let Ok(mut text) = String::from_utf8(bytes) else {
                return config_error();
            };
            if !text.is_empty() && !text.ends_with('\n') {
                text.push('\n');
            }
            text
        }
        None => String::new(),
    };

    if !already_present {
        combined.push_str(&new_line);
        combined.push('\n');
        // Re-validate the full ledger (including cross-path `(premise_digest, rule_id)` conflict check)
        // before touching disk so a conflicting write never mutates `.cerno/resolutions.jsonl`.
        if ResolutionLedger::parse(Some(combined.as_bytes())).is_err() {
            return config_error();
        }
        if combined.len() > MAX_FILE_BYTES {
            return config_error();
        }
        if let Some(parent) = ledger_path.parent()
            && fs::create_dir_all(parent).is_err()
        {
            return ResolveExecution {
                status: ExitStatus::Internal,
                diag: Some(DiagCode::InternalDefect),
                stdout: None,
            };
        }
        if fs::write(&ledger_path, combined.as_bytes()).is_err() {
            return ResolveExecution {
                status: ExitStatus::Internal,
                diag: Some(DiagCode::InternalDefect),
                stdout: None,
            };
        }
    }

    let report = ResolveReport {
        schema: "cerno.resolve.v1",
        status: if already_present {
            "already_present"
        } else {
            "recorded"
        },
        premise_digest_hex: premise_digest.to_hex(),
        rule_id,
        path,
        kind: opts.kind,
        reviewer: opts.reviewer,
    };
    let Ok(stdout) = serde_json::to_string(&report) else {
        return ResolveExecution {
            status: ExitStatus::Internal,
            diag: Some(DiagCode::InternalDefect),
            stdout: None,
        };
    };
    ResolveExecution {
        status: ExitStatus::Ok,
        diag: None,
        stdout: Some(stdout),
    }
}

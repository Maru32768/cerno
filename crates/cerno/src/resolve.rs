use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use cerno_kernel::diag::DiagCode;
use cerno_kernel::exit::ExitStatus;
use cerno_kernel::gate::ResolutionKind;
use cerno_kernel::primitives::{Digest256, RepoRelPath, RuleId};
use cerno_kernel::review::{ResolutionRecord, ReviewPacket, ReviewerRole};
use serde::Serialize;

use crate::git::{MAX_FILE_BYTES, RESOLUTIONS_REL_PATH};
use crate::ledger::ResolutionLedger;

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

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

fn internal_error() -> ResolveExecution {
    ResolveExecution {
        status: ExitStatus::Internal,
        diag: Some(DiagCode::InternalDefect),
        stdout: None,
    }
}

struct DirLockGuard {
    lock_path: PathBuf,
}

impl DirLockGuard {
    fn acquire(dir: &Path, timeout: Duration) -> Result<Self, ()> {
        let lock_path = dir.join(".resolutions.lock");
        let deadline = Instant::now() + timeout;
        loop {
            match OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&lock_path)
            {
                Ok(_) => return Ok(Self { lock_path }),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    if Instant::now() >= deadline {
                        return Err(());
                    }
                    thread::sleep(Duration::from_millis(10));
                }
                Err(_) => return Err(()),
            }
        }
    }
}

impl Drop for DirLockGuard {
    fn drop(&mut self) {
        drop(fs::remove_file(&self.lock_path));
    }
}

fn ensure_non_symlink_parent(parent: &Path, repo_root: Option<&Path>) -> Result<(), ()> {
    if let Some(root) = repo_root {
        let canon_root = fs::canonicalize(root).map_err(|_| ())?;
        // Check every intermediate component under `root` before creating or writing so a
        // symlinked `.cerno` directory can never redirect writes outside the repository.
        if let Ok(rel) = parent.strip_prefix(root) {
            let mut cur = root.to_path_buf();
            for comp in rel.components() {
                cur.push(comp);
                match fs::symlink_metadata(&cur) {
                    Ok(m) => {
                        if m.file_type().is_symlink() || !m.file_type().is_dir() {
                            return Err(());
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                        fs::create_dir(&cur).map_err(|_| ())?;
                    }
                    Err(_) => return Err(()),
                }
            }
        } else {
            return Err(());
        }
        let canon_parent = fs::canonicalize(parent).map_err(|_| ())?;
        if canon_parent != canon_root && !canon_parent.starts_with(&canon_root) {
            return Err(());
        }
        return Ok(());
    }

    match fs::symlink_metadata(parent) {
        Ok(m) if !m.file_type().is_symlink() && m.file_type().is_dir() => Ok(()),
        Ok(_) => Err(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            fs::create_dir_all(parent).map_err(|_| ())
        }
        Err(_) => Err(()),
    }
}

fn atomic_write_file(target: &Path, parent: &Path, bytes: &[u8]) -> Result<(), ()> {
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let tmp_path = parent.join(format!(".resolutions.{pid}.{seq}.tmp"));

    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp_path)
        .map_err(|_| ())?;
    if file.write_all(bytes).is_err() || file.sync_all().is_err() {
        drop(file);
        drop(fs::remove_file(&tmp_path));
        return Err(());
    }
    drop(file);

    if fs::rename(&tmp_path, target).is_err() {
        drop(fs::remove_file(&tmp_path));
        return Err(());
    }
    Ok(())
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
/// Uses an exclusive lock file and same-directory atomic temp-file replacement so concurrent
/// writers never lose entries, never commit conflicting resolutions, and never follow symlinks.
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

    let (ledger_path, repo_root_guard): (PathBuf, Option<PathBuf>) = match &opts.ledger_override {
        Some(p) => {
            let resolved = if p.is_absolute() {
                p.clone()
            } else {
                cwd.join(p)
            };
            (resolved, None)
        }
        None => {
            let Ok(repo) = gix::discover(cwd) else {
                return config_error();
            };
            let Some(workdir) = repo.workdir() else {
                return config_error();
            };
            let root = workdir.to_path_buf();
            (root.join(RESOLUTIONS_REL_PATH), Some(root))
        }
    };

    let Some(parent) = ledger_path.parent() else {
        return config_error();
    };
    if ensure_non_symlink_parent(parent, repo_root_guard.as_deref()).is_err() {
        return config_error();
    }

    let Ok(_lock) = DirLockGuard::acquire(parent, Duration::from_secs(5)) else {
        return internal_error();
    };

    let existing_bytes = match fs::symlink_metadata(&ledger_path) {
        Ok(m) if m.file_type().is_file() && !m.file_type().is_symlink() => {
            if usize::try_from(m.len()).unwrap_or(usize::MAX) > MAX_FILE_BYTES {
                return config_error();
            }
            let Ok(bytes) = fs::read(&ledger_path) else {
                return internal_error();
            };
            if bytes.len() > MAX_FILE_BYTES {
                return config_error();
            }
            Some(bytes)
        }
        Ok(_) => return config_error(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(_) => return internal_error(),
    };

    let Ok(existing_ledger) = ResolutionLedger::parse(existing_bytes.as_deref()) else {
        return config_error();
    };

    let already_present = existing_ledger
        .lookup(premise_digest, &rule_id, &path)
        .is_some_and(|existing| existing.kind == opts.kind);

    let Ok(new_line) = serde_json::to_string(&record) else {
        return internal_error();
    };

    if !already_present {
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
        combined.push_str(&new_line);
        combined.push('\n');

        // Re-validate the full ledger (including cross-path `(premise_digest, rule_id)` conflict check)
        // under the exclusive lock before atomically replacing `.cerno/resolutions.jsonl`.
        if ResolutionLedger::parse(Some(combined.as_bytes())).is_err()
            || combined.len() > MAX_FILE_BYTES
        {
            return config_error();
        }
        if atomic_write_file(&ledger_path, parent, combined.as_bytes()).is_err() {
            return internal_error();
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
        return internal_error();
    };
    ResolveExecution {
        status: ExitStatus::Ok,
        diag: None,
        stdout: Some(stdout),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Barrier;
    use tempfile::TempDir;

    #[test]
    fn concurrent_resolve_preserves_both_rules_and_blocks_conflicts() {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        let ledger = root.join(".cerno").join("resolutions.jsonl");
        let digest = Digest256::from_parts("test.concurrent", &[b"snippet"]);

        // 1. Two threads resolve two distinct rules concurrently -> both must survive.
        let barrier = Barrier::new(2);
        thread::scope(|s| {
            let b1 = &barrier;
            let l1 = ledger.clone();
            let d1 = digest.to_hex();
            let h1 = s.spawn(move || {
                b1.wait();
                run_resolve(
                    root,
                    &ResolveOptions {
                        source: ResolveSource::Explicit {
                            premise_digest_hex: d1,
                            rule_id: "comment/contradicts-code".into(),
                            path: "src/lib.rs".into(),
                        },
                        kind: ResolutionKind::Dismissed,
                        reviewer: ReviewerRole::IndependentAgent,
                        rationale: "Rule 1 verified.".into(),
                        evidence_refs: vec!["src/lib.rs:1".into()],
                        ledger_override: Some(l1),
                    },
                )
            });

            let b2 = &barrier;
            let l2 = ledger.clone();
            let d2 = digest.to_hex();
            let h2 = s.spawn(move || {
                b2.wait();
                run_resolve(
                    root,
                    &ResolveOptions {
                        source: ResolveSource::Explicit {
                            premise_digest_hex: d2,
                            rule_id: "comment/restates-code".into(),
                            path: "src/lib.rs".into(),
                        },
                        kind: ResolutionKind::Dismissed,
                        reviewer: ReviewerRole::IndependentAgent,
                        rationale: "Rule 2 verified.".into(),
                        evidence_refs: vec!["src/lib.rs:1".into()],
                        ledger_override: Some(l2),
                    },
                )
            });

            assert_eq!(h1.join().unwrap().status, ExitStatus::Ok);
            assert_eq!(h2.join().unwrap().status, ExitStatus::Ok);
        });

        let raw = fs::read(&ledger).unwrap();
        let parsed = ResolutionLedger::parse(Some(&raw)).unwrap();
        assert_eq!(parsed.len(), 2);

        // 2. Two threads race with conflicting kinds on a fresh premise -> exactly one wins, one exits 2.
        let conflict_digest = Digest256::from_parts("test.conflict", &[b"snippet2"]);
        let barrier2 = Barrier::new(2);
        let (st_a, st_b) = thread::scope(|s| {
            let ba = &barrier2;
            let la = ledger.clone();
            let da = conflict_digest.to_hex();
            let ha = s.spawn(move || {
                ba.wait();
                run_resolve(
                    root,
                    &ResolveOptions {
                        source: ResolveSource::Explicit {
                            premise_digest_hex: da,
                            rule_id: "comment/contradicts-code".into(),
                            path: "src/a.rs".into(),
                        },
                        kind: ResolutionKind::Dismissed,
                        reviewer: ReviewerRole::IndependentAgent,
                        rationale: "Dismissed.".into(),
                        evidence_refs: vec![],
                        ledger_override: Some(la),
                    },
                )
                .status
            });
            let bb = &barrier2;
            let lb = ledger.clone();
            let db = conflict_digest.to_hex();
            let hb = s.spawn(move || {
                bb.wait();
                run_resolve(
                    root,
                    &ResolveOptions {
                        source: ResolveSource::Explicit {
                            premise_digest_hex: db,
                            rule_id: "comment/contradicts-code".into(),
                            path: "src/a.rs".into(),
                        },
                        kind: ResolutionKind::Confirmed,
                        reviewer: ReviewerRole::Human,
                        rationale: "Confirmed.".into(),
                        evidence_refs: vec![],
                        ledger_override: Some(lb),
                    },
                )
                .status
            });
            (ha.join().unwrap(), hb.join().unwrap())
        });
        assert!(
            (st_a == ExitStatus::Ok && st_b == ExitStatus::UsageOrConfig)
                || (st_b == ExitStatus::Ok && st_a == ExitStatus::UsageOrConfig),
            "expected exactly one winner and one conflict rejection, got ({st_a:?}, {st_b:?})"
        );
        let raw_after = fs::read(&ledger).unwrap();
        assert_eq!(ResolutionLedger::parse(Some(&raw_after)).unwrap().len(), 3);
    }
}

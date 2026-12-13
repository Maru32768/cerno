use std::collections::BTreeMap;
use std::fs;
use std::panic::{self, AssertUnwindSafe};
use std::path::{Component, Path, PathBuf};

use cerno_extract::{
    CommentSubject, ExtractError, detect_language, extract_file, select_changed_subjects,
};
use cerno_kernel::authority::{
    Authority, BudgetState, ModelGrant, ProviderKind, Restrictions, TrustBoundary,
};
use cerno_kernel::diag::DiagCode;
use cerno_kernel::exit::{ExitStatus, UnjudgeablePolicy, exit_of};
use cerno_kernel::gate::{
    Cause, DefectCause, RiskFeature, TransientCause, UnitOutcome, UnjudgeableReason,
};
use cerno_kernel::hygiene::{
    compute_premise_digest, contains_suspected_secret, extract_risk_features, is_denied_secret_path,
};
use cerno_kernel::primitives::{Digest256, ModelPin, RepoRelPath, RuleId};
use cerno_kernel::review::{HandoffTrigger, ReviewPacket};
use cerno_kernel::tally::{CaseTally, CommentTally, ExcludeReason};
use serde::Serialize;

use crate::git::{
    ChangedFilePayload, GitError, RESOLUTIONS_REL_PATH, collect_base, collect_staged,
};
use crate::ledger::ResolutionLedger;
use crate::rules::{RuleSpec, builtin_comment_rules};

const REDACTED_SNIPPET: &str =
    "[REDACTED: suspected secret or denied path; inspect locally without external egress]";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CheckTarget {
    Staged,
    Base(String),
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum OutputFormat {
    Human,
    Json,
}

#[derive(Clone, Debug)]
pub struct CheckOptions {
    pub target: CheckTarget,
    pub format: OutputFormat,
    pub blind_packets: Option<PathBuf>,
    pub on_unjudgeable: UnjudgeablePolicy,
    pub offline: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct CaseReport {
    pub premise_digest: Digest256,
    pub rule_id: RuleId,
    pub path: RepoRelPath,
    pub owner_symbol: Option<String>,
    pub start_line: u32,
    pub end_line: u32,
    pub outcome: UnitOutcome,
    pub risk_features: Vec<RiskFeature>,
    pub remediation_hint: &'static str,
}

#[derive(Clone, Debug, Serialize)]
pub struct CheckReport {
    pub schema: &'static str,
    pub complete: bool,
    pub exit_code: u8,
    pub skipped_files: BTreeMap<ExcludeReason, u64>,
    pub comment_tally: CommentTally,
    pub case_tally: CaseTally,
    pub blind_packets_count: usize,
    pub cases: Vec<CaseReport>,
    pub next: &'static str,
}

#[derive(Clone, Debug)]
pub struct CheckExecution {
    pub status: ExitStatus,
    pub diag: Option<DiagCode>,
    pub stdout: Option<String>,
}

fn add_excluded(tally: &mut CommentTally, reason: ExcludeReason, count: u64) {
    if count > 0 {
        *tally.excluded.entry(reason).or_insert(0) += count;
    }
}

fn add_skipped_file(skipped: &mut BTreeMap<ExcludeReason, u64>, reason: ExcludeReason) {
    *skipped.entry(reason).or_insert(0) += 1;
}

fn push_indeterminate_case(
    cases: &mut Vec<CaseReport>,
    expected_cases: &mut u64,
    rule: &RuleSpec,
    domain: &str,
    path: &RepoRelPath,
    lines: (u32, u32),
    cause: Cause,
) {
    let (start_line, end_line) = lines;
    *expected_cases += 1;
    let line_bytes = start_line.to_le_bytes();
    cases.push(CaseReport {
        premise_digest: Digest256::from_parts(domain, &[path.as_str().as_bytes(), &line_bytes]),
        rule_id: rule.id.clone(),
        path: path.clone(),
        owner_symbol: None,
        start_line,
        end_line,
        outcome: UnitOutcome::Indeterminate {
            cause,
            severity: rule.severity,
        },
        risk_features: Vec::new(),
        remediation_hint: rule.remediation_hint,
    });
}

fn build_blind_packet(
    premise_digest: Digest256,
    rule: &RuleSpec,
    subject: &CommentSubject,
    trigger: HandoffTrigger,
    redacted: bool,
) -> ReviewPacket {
    let (target_snippet, related_context) = if redacted {
        (REDACTED_SNIPPET.to_string(), REDACTED_SNIPPET.to_string())
    } else {
        (
            subject.normalized_comment.clone(),
            subject.normalized_anchor.clone(),
        )
    };
    ReviewPacket {
        premise_digest,
        rule_id: rule.id.clone(),
        severity: rule.severity,
        trigger,
        path: subject.path.clone(),
        start_line: subject.comment_span.start_line,
        end_line: subject.comment_span.end_line,
        rule_question: rule.question.to_string(),
        criteria: rule.criteria.iter().map(|s| (*s).to_string()).collect(),
        target_snippet,
        related_context,
        diff_excerpt: None,
        spec_refs: Vec::new(),
    }
}

fn format_outcome_label(outcome: UnitOutcome) -> String {
    match outcome {
        UnitOutcome::Resolved { kind, .. } => format!("Resolved({kind:?})"),
        UnitOutcome::Judged { judgment, .. } => format!("{judgment:?}"),
        UnitOutcome::Indeterminate { cause, .. } => match cause {
            Cause::Transient(reason) => format!("Indeterminate(Transient::{reason:?})"),
            Cause::Unjudgeable(reason) => format!("Indeterminate(Unjudgeable::{reason:?})"),
            Cause::Defect(reason) => format!("Indeterminate(Defect::{reason:?})"),
        },
    }
}

fn render_human(report: &CheckReport) -> String {
    let mut lines = Vec::new();
    lines.push(format!(
        "cerno check: exit={} complete={} comments(enumerated={}, selected={}, unbound={}) cases(total={}, resolved={}, flag={}, pass={}, escalate={}, unjudgeable={}, transient={}, defect={})",
        report.exit_code,
        report.complete,
        report.comment_tally.enumerated,
        report.comment_tally.selected,
        report.comment_tally.unbound,
        report.case_tally.expected_cases,
        report.case_tally.resolved_confirmed
            + report.case_tally.resolved_dismissed
            + report.case_tally.resolved_unresolved_normal
            + report.case_tally.resolved_unresolved_high,
        report.case_tally.flag_advisory + report.case_tally.flag_blocking,
        report.case_tally.pass,
        report.case_tally.escalate,
        report.case_tally.unjudgeable,
        report.case_tally.transient,
        report.case_tally.defect,
    ));
    for c in &report.cases {
        let sym = c.owner_symbol.as_deref().unwrap_or("<redacted-or-anon>");
        lines.push(format!(
            "  {}:{}-{} [{}] {} ({})",
            c.path.as_str(),
            c.start_line,
            c.end_line,
            format_outcome_label(c.outcome),
            c.rule_id.as_str(),
            sym,
        ));
    }
    if report.blind_packets_count > 0 {
        lines.push(format!(
            "  blind_packets: {} (next: {})",
            report.blind_packets_count, report.next
        ));
    }
    lines.join("\n")
}

/// Lexically resolves `.` and `..` and canonicalizes the deepest existing ancestor so path
/// comparisons catch relative/symlink aliases even when the leaf file does not exist yet.
fn resolve_path_for_comparison(base: &Path, raw: &Path) -> PathBuf {
    let joined = if raw.is_absolute() {
        raw.to_path_buf()
    } else {
        base.join(raw)
    };
    let mut normalized = PathBuf::new();
    for comp in joined.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                normalized.pop();
            }
            other => normalized.push(other.as_os_str()),
        }
    }

    let mut existing = normalized.as_path();
    let mut suffix_parts = Vec::new();
    loop {
        if existing.exists() {
            if let Ok(canon) = fs::canonicalize(existing) {
                let mut resolved = canon;
                for part in suffix_parts.into_iter().rev() {
                    resolved.push(part);
                }
                return resolved;
            }
            return normalized;
        }
        let Some(name) = existing.file_name() else {
            return normalized;
        };
        suffix_parts.push(name.to_os_string());
        match existing.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => existing = parent,
            _ => return normalized,
        }
    }
}

fn paths_target_same_file(a: &Path, b: &Path) -> bool {
    if cfg!(windows) {
        a.to_string_lossy().to_ascii_lowercase() == b.to_string_lossy().to_ascii_lowercase()
    } else {
        a == b
    }
}

/// Prevents `--blind-packets` from overwriting the read-only `.cerno/resolutions.jsonl` ledger (ADR-0005 §3).
fn targets_resolution_ledger(cwd: &Path, repo_root: &Path, packet_path: &Path) -> bool {
    let resolved_target = resolve_path_for_comparison(cwd, packet_path);
    let resolved_ledger = resolve_path_for_comparison(repo_root, Path::new(RESOLUTIONS_REL_PATH));
    paths_target_same_file(&resolved_target, &resolved_ledger)
}

fn write_blind_packets_file(path: &Path, packets: &[ReviewPacket]) -> Result<(), ()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|_| ())?;
    }
    let json = serde_json::to_string_pretty(packets).map_err(|_| ())?;
    fs::write(path, json).map_err(|_| ())
}

fn next_action_label(status: ExitStatus) -> &'static str {
    match status {
        ExitStatus::Ok => "ok",
        ExitStatus::Findings => "fix_findings",
        ExitStatus::UsageOrConfig => "fix_config",
        ExitStatus::Incomplete => "run_independent_review_or_enable_authority",
        ExitStatus::Internal => "inspect_internal_defect",
    }
}

/// Runs the deterministic offline-first `cerno check` pipeline without mutating the working tree.
pub fn run_check(cwd: &Path, opts: &CheckOptions) -> CheckExecution {
    let snapshot = match &opts.target {
        CheckTarget::Staged => collect_staged(cwd),
        CheckTarget::Base(rev) => collect_base(cwd, rev),
    };
    let snapshot = match snapshot {
        Ok(s) => s,
        Err(
            GitError::NotAGitRepository
            | GitError::InvalidRevision
            | GitError::MergeConflict
            | GitError::InvalidPath
            | GitError::BareRepository,
        ) => {
            return CheckExecution {
                status: ExitStatus::UsageOrConfig,
                diag: Some(DiagCode::ConfigInvalid),
                stdout: None,
            };
        }
        Err(GitError::RepositoryReadFailed) => {
            return CheckExecution {
                status: ExitStatus::Internal,
                diag: Some(DiagCode::InternalDefect),
                stdout: None,
            };
        }
    };

    if let Some(packet_path) = &opts.blind_packets
        && targets_resolution_ledger(cwd, &snapshot.repo_root, packet_path)
    {
        return CheckExecution {
            status: ExitStatus::UsageOrConfig,
            diag: Some(DiagCode::ConfigInvalid),
            stdout: None,
        };
    }

    let ledger = match ResolutionLedger::parse(snapshot.resolutions_bytes.as_deref()) {
        Ok(l) => l,
        Err(_) => {
            return CheckExecution {
                status: ExitStatus::UsageOrConfig,
                diag: Some(DiagCode::ConfigInvalid),
                stdout: None,
            };
        }
    };

    let Ok(rules) = builtin_comment_rules() else {
        return CheckExecution {
            status: ExitStatus::Internal,
            diag: Some(DiagCode::InternalDefect),
            stdout: None,
        };
    };
    let Some(first_rule) = rules.first() else {
        return CheckExecution {
            status: ExitStatus::Internal,
            diag: Some(DiagCode::InternalDefect),
            stdout: None,
        };
    };

    let Ok(default_model) = ModelPin::try_new("gemini-decision-1") else {
        return CheckExecution {
            status: ExitStatus::Internal,
            diag: Some(DiagCode::InternalDefect),
            stdout: None,
        };
    };
    let Ok(default_grant) = ModelGrant::try_new(
        ProviderKind::Gemini,
        default_model,
        TrustBoundary::ExternalPaidProvider,
    ) else {
        return CheckExecution {
            status: ExitStatus::Internal,
            diag: Some(DiagCode::InternalDefect),
            stdout: None,
        };
    };

    let authority = Authority::offline_default().narrowed_by(&Restrictions {
        force_offline: opts.offline,
        disable_local_models: opts.offline,
        max_requests: None,
        max_micro_usd: None,
        max_input_bytes: None,
    });
    let mut budget = BudgetState::new();

    let mut skipped_files: BTreeMap<ExcludeReason, u64> = BTreeMap::new();
    let mut comment_tally = CommentTally::empty();
    let mut expected_cases: u64 = 0;
    let mut cases: Vec<CaseReport> = Vec::new();
    let mut blind_packets: Vec<ReviewPacket> = Vec::new();
    let mut had_panic = false;
    let mut had_offline = false;

    for changed in &snapshot.changed_files {
        match &changed.payload {
            ChangedFilePayload::Submodule => {
                add_skipped_file(&mut skipped_files, ExcludeReason::Submodule);
                continue;
            }
            ChangedFilePayload::BinaryOrTooLarge => {
                add_skipped_file(&mut skipped_files, ExcludeReason::BinaryOrTooLarge);
                continue;
            }
            ChangedFilePayload::Content {
                before,
                after,
                is_untracked: _,
            } => {
                let Some(lang) = detect_language(&changed.path) else {
                    add_skipped_file(&mut skipped_files, ExcludeReason::UnsupportedLanguage);
                    continue;
                };

                // Isolate CST extraction per file with zero shared locks inside the unwind boundary.
                let path_clone = changed.path.clone();
                let after_res = panic::catch_unwind(AssertUnwindSafe(|| {
                    extract_file(&path_clone, after, lang)
                }));

                let after_ext = match after_res {
                    Err(_) => {
                        had_panic = true;
                        push_indeterminate_case(
                            &mut cases,
                            &mut expected_cases,
                            first_rule,
                            "cerno.panic.v1",
                            &changed.path,
                            (1, 1),
                            Cause::Defect(DefectCause::Panic),
                        );
                        continue;
                    }
                    Ok(Err(ExtractError::InvalidUtf8)) => {
                        add_skipped_file(&mut skipped_files, ExcludeReason::BinaryOrTooLarge);
                        continue;
                    }
                    Ok(Err(ExtractError::TooDeep { .. })) => {
                        push_indeterminate_case(
                            &mut cases,
                            &mut expected_cases,
                            first_rule,
                            "cerno.toodeep.v1",
                            &changed.path,
                            (1, 1),
                            Cause::Unjudgeable(UnjudgeableReason::TooDeep),
                        );
                        continue;
                    }
                    Ok(Err(ExtractError::ParseFailed | ExtractError::GrammarUnavailable(_))) => {
                        push_indeterminate_case(
                            &mut cases,
                            &mut expected_cases,
                            first_rule,
                            "cerno.unparseable.v1",
                            &changed.path,
                            (1, 1),
                            Cause::Unjudgeable(UnjudgeableReason::Unparseable),
                        );
                        continue;
                    }
                    Ok(Ok(ext)) => ext,
                };

                let before_subjects = match before {
                    Some(before_bytes) => {
                        let path_b = changed.path.clone();
                        match panic::catch_unwind(AssertUnwindSafe(|| {
                            extract_file(&path_b, before_bytes, lang)
                        })) {
                            Ok(Ok(ext)) => ext.subjects,
                            Ok(Err(_)) => Vec::new(),
                            Err(_) => {
                                had_panic = true;
                                push_indeterminate_case(
                                    &mut cases,
                                    &mut expected_cases,
                                    first_rule,
                                    "cerno.panic.before.v1",
                                    &changed.path,
                                    (1, 1),
                                    Cause::Defect(DefectCause::Panic),
                                );
                                continue;
                            }
                        }
                    }
                    None => Vec::new(),
                };

                let diff = select_changed_subjects(&before_subjects, &after_ext.subjects);

                comment_tally.enumerated += after_ext.tally.enumerated;
                for (&reason, &count) in &after_ext.tally.excluded {
                    add_excluded(&mut comment_tally, reason, count);
                }
                add_excluded(
                    &mut comment_tally,
                    ExcludeReason::Unchanged,
                    u64::try_from(diff.unchanged.len()).unwrap_or(u64::MAX),
                );
                comment_tally.unbound += after_ext.tally.unbound;
                comment_tally.selected += u64::try_from(diff.selected.len()).unwrap_or(u64::MAX);

                for span in &after_ext.unparseable_spans {
                    push_indeterminate_case(
                        &mut cases,
                        &mut expected_cases,
                        first_rule,
                        "cerno.unparseable.span.v1",
                        &changed.path,
                        (span.start_line, span.end_line),
                        Cause::Unjudgeable(UnjudgeableReason::Unparseable),
                    );
                }

                // Derive CaseTally denominator independently from `selected * rules` so any
                // dropped case during evaluation breaks `CaseTally::verify_identity()` (Exit 4).
                let planned_selected_cases = u64::try_from(diff.selected.len())
                    .unwrap_or(u64::MAX)
                    .saturating_mul(u64::try_from(rules.len()).unwrap_or(u64::MAX));
                expected_cases = expected_cases.saturating_add(planned_selected_cases);

                let path_denied = is_denied_secret_path(changed.path.as_str());

                for subject in &diff.selected {
                    let secret_suspected = contains_suspected_secret(&subject.normalized_comment)
                        || contains_suspected_secret(&subject.normalized_anchor);
                    let risk_features = extract_risk_features(
                        &subject.normalized_comment,
                        &subject.normalized_anchor,
                    );
                    // Suppress symbol names on secret-bearing or denied paths so stdout never leaks secrets.
                    let safe_owner_symbol = if path_denied || secret_suspected {
                        None
                    } else {
                        subject.owner_symbol.clone()
                    };

                    for rule in &rules {
                        let premise_digest = compute_premise_digest(
                            &rule.id,
                            rule.rule_digest,
                            &subject.normalized_comment,
                            &subject.normalized_anchor,
                            subject.context_digest,
                        );

                        if let Some(res) = ledger.lookup(premise_digest, &rule.id, &subject.path) {
                            cases.push(CaseReport {
                                premise_digest,
                                rule_id: rule.id.clone(),
                                path: subject.path.clone(),
                                owner_symbol: safe_owner_symbol.clone(),
                                start_line: subject.comment_span.start_line,
                                end_line: subject.comment_span.end_line,
                                outcome: UnitOutcome::Resolved {
                                    kind: res.kind,
                                    severity: rule.severity,
                                },
                                risk_features: risk_features.clone(),
                                remediation_hint: rule.remediation_hint,
                            });
                            continue;
                        }

                        // Verify trust boundary before any System 1 egress; offline default yields Transient(Offline).
                        let cause = match authority.permit(
                            &default_grant,
                            Vec::new(),
                            path_denied,
                            secret_suspected,
                            0,
                            &mut budget,
                        ) {
                            Ok(_permitted) => Cause::Transient(TransientCause::Offline),
                            Err(c) => c,
                        };
                        let redacted = matches!(
                            cause,
                            Cause::Unjudgeable(
                                UnjudgeableReason::DenyGlob | UnjudgeableReason::SecretSuspected
                            )
                        );
                        let trigger = if redacted {
                            HandoffTrigger::UnjudgeableAlternativeReview
                        } else {
                            HandoffTrigger::NeedsIndependentReview
                        };
                        if matches!(cause, Cause::Transient(TransientCause::Offline)) {
                            had_offline = true;
                        }
                        blind_packets.push(build_blind_packet(
                            premise_digest,
                            rule,
                            subject,
                            trigger,
                            redacted,
                        ));
                        cases.push(CaseReport {
                            premise_digest,
                            rule_id: rule.id.clone(),
                            path: subject.path.clone(),
                            owner_symbol: safe_owner_symbol.clone(),
                            start_line: subject.comment_span.start_line,
                            end_line: subject.comment_span.end_line,
                            outcome: UnitOutcome::Indeterminate {
                                cause,
                                severity: rule.severity,
                            },
                            risk_features: risk_features.clone(),
                            remediation_hint: rule.remediation_hint,
                        });
                    }
                }
            }
        }
    }

    let mut case_tally = CaseTally::new(expected_cases);
    for c in &cases {
        case_tally.record(c.outcome);
    }

    if comment_tally.verify_identity().is_err() || case_tally.verify_identity().is_err() {
        return CheckExecution {
            status: ExitStatus::Internal,
            diag: Some(DiagCode::InternalDefect),
            stdout: None,
        };
    }

    let status = exit_of(&case_tally, opts.on_unjudgeable);

    if let Some(packet_path) = &opts.blind_packets
        && write_blind_packets_file(packet_path, &blind_packets).is_err()
    {
        return CheckExecution {
            status: ExitStatus::UsageOrConfig,
            diag: Some(DiagCode::ConfigInvalid),
            stdout: None,
        };
    }

    let report = CheckReport {
        schema: "cerno.check.v1",
        complete: case_tally.transient == 0 && case_tally.defect == 0,
        exit_code: status.code(),
        skipped_files,
        comment_tally,
        case_tally,
        blind_packets_count: blind_packets.len(),
        cases,
        next: next_action_label(status),
    };

    let stdout = match opts.format {
        OutputFormat::Json => match serde_json::to_string(&report) {
            Ok(s) => Some(s),
            Err(_) => {
                return CheckExecution {
                    status: ExitStatus::Internal,
                    diag: Some(DiagCode::InternalDefect),
                    stdout: None,
                };
            }
        },
        OutputFormat::Human => Some(render_human(&report)),
    };

    let diag = match status {
        ExitStatus::Internal => {
            if had_panic {
                Some(DiagCode::InternalPanic)
            } else {
                Some(DiagCode::InternalDefect)
            }
        }
        ExitStatus::Incomplete if had_offline => Some(DiagCode::OfflineModeActive),
        ExitStatus::Ok
        | ExitStatus::Findings
        | ExitStatus::UsageOrConfig
        | ExitStatus::Incomplete => None,
    };

    CheckExecution {
        status,
        diag,
        stdout,
    }
}

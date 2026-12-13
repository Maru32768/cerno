use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::panic::{self, AssertUnwindSafe};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use cerno_extract::{
    CommentSubject, ExtractError, detect_language, extract_file, select_changed_subjects,
};
use cerno_kernel::authority::{BudgetState, ModelGrant, ProviderKind, Restrictions, TrustBoundary};
use cerno_kernel::diag::DiagCode;
use cerno_kernel::exit::{ExitStatus, UnjudgeablePolicy, exit_of};
use cerno_kernel::gate::{
    Cause, DefectCause, Judgment, RiskFeature, TransientCause, UnitOutcome, UnjudgeableReason,
    evaluate_gate,
};
use cerno_kernel::hygiene::{
    compute_premise_digest, contains_suspected_secret, extract_risk_features, is_denied_secret_path,
};
use cerno_kernel::primitives::{Digest256, ModelPin, RepoRelPath, RuleId};
use cerno_kernel::review::{HandoffTrigger, ReviewPacket};
use cerno_kernel::tally::{CaseTally, CommentTally, ExcludeReason};
use serde::Serialize;

use crate::calibration::resolve_rule_band;
use crate::git::{
    ChangedFilePayload, GitError, POLICY_REL_PATH, RESOLUTIONS_REL_PATH, collect_base,
    collect_staged,
};
use crate::ledger::ResolutionLedger;
use crate::policy::RepoPolicy;
use crate::rules::{RuleSpec, builtin_comment_rules, format_subject_state};
use crate::runner::{
    LiveExecutionParams, RunMetrics, RunnerError, RuntimeEnv, SubjectScoresResult, SubjectWorkItem,
    execute_live_batch,
};
use crate::sarif::{
    compute_changed_after_lines, render_sarif, sanitize_untrusted_text, select_pr_primary_span,
};
use crate::trust::resolve_user_trust;

const REDACTED_SNIPPET: &str =
    "[REDACTED: suspected secret or denied path; inspect locally without external egress]";
const DEFAULT_CONCURRENCY: usize = 4;
const DEFAULT_DEADLINE_MS: u64 = 30_000;
const DEFAULT_RETRIES: u32 = 1;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CheckTarget {
    Staged,
    Base(String),
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum OutputFormat {
    Human,
    Json,
    Sarif,
}

#[derive(Clone, Debug)]
pub struct CheckOptions {
    pub target: CheckTarget,
    pub format: OutputFormat,
    pub output: Option<PathBuf>,
    pub blind_packets: Option<PathBuf>,
    pub on_unjudgeable: UnjudgeablePolicy,
    pub offline: bool,
    pub authority_config: Option<PathBuf>,
    pub provider: Option<ProviderKind>,
    pub concurrency: usize,
    pub retries: u32,
    pub deadline_ms: u64,
    /// Library-only loopback endpoint override for offline mock-HTTP tests (never a CLI flag).
    pub loopback_endpoint_override: Option<String>,
}

impl CheckOptions {
    pub fn offline_defaults(target: CheckTarget, format: OutputFormat) -> Self {
        Self {
            target,
            format,
            output: None,
            blind_packets: None,
            on_unjudgeable: UnjudgeablePolicy::ReportOnly,
            offline: false,
            authority_config: None,
            provider: None,
            concurrency: DEFAULT_CONCURRENCY,
            retries: DEFAULT_RETRIES,
            deadline_ms: DEFAULT_DEADLINE_MS,
            loopback_endpoint_override: None,
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct CaseReport {
    pub premise_digest: Digest256,
    pub rule_id: RuleId,
    pub path: RepoRelPath,
    pub owner_symbol: Option<String>,
    pub start_line: u32,
    pub end_line: u32,
    /// Changed code span inside the anchor when the comment itself was untouched (SARIF PR primary location).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub primary_diff_span: Option<(u32, u32)>,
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
    pub metrics: RunMetrics,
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
        primary_diff_span: None,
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
        let sym = c
            .owner_symbol
            .as_deref()
            .map(sanitize_untrusted_text)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "<redacted-or-anon>".to_string());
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

static OUTPUT_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

fn same_existing_inode(a: &Path, b: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if let (Ok(ma), Ok(mb)) = (fs::metadata(a), fs::metadata(b)) {
            return ma.dev() == mb.dev() && ma.ino() == mb.ino();
        }
    }
    let _ = (a, b);
    false
}

/// Prevents `--blind-packets` or `--output` from overwriting protected repository config/ledger files (ADR-0005 §3).
fn targets_protected_repo_file(cwd: &Path, repo_root: &Path, target_path: &Path) -> bool {
    let resolved_target = resolve_path_for_comparison(cwd, target_path);
    let resolved_ledger = resolve_path_for_comparison(repo_root, Path::new(RESOLUTIONS_REL_PATH));
    let resolved_policy = resolve_path_for_comparison(repo_root, Path::new(POLICY_REL_PATH));
    paths_target_same_file(&resolved_target, &resolved_ledger)
        || paths_target_same_file(&resolved_target, &resolved_policy)
        || same_existing_inode(&resolved_target, &resolved_ledger)
        || same_existing_inode(&resolved_target, &resolved_policy)
}

/// Atomically writes output via a sibling temporary file + `fs::rename`, rejecting symlink leaves
/// and preventing hardlinked paths from mutating protected inodes in place.
fn write_output_bytes_atomically(path: &Path, bytes: &[u8]) -> Result<(), ()> {
    if let Ok(meta) = fs::symlink_metadata(path)
        && (meta.file_type().is_symlink() || meta.file_type().is_dir())
    {
        return Err(());
    }
    let parent = match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    if let Ok(pm) = fs::symlink_metadata(parent)
        && pm.file_type().is_symlink()
    {
        return Err(());
    }
    fs::create_dir_all(parent).map_err(|_| ())?;
    let seq = OUTPUT_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_path = parent.join(format!(".cerno-out.{}.{seq}.tmp", std::process::id()));
    let mut f = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp_path)
        .map_err(|_| ())?;
    if f.write_all(bytes).is_err() || f.sync_all().is_err() {
        drop(f);
        drop(fs::remove_file(&tmp_path));
        return Err(());
    }
    drop(f);
    if fs::rename(&tmp_path, path).is_err() {
        drop(fs::remove_file(&tmp_path));
        return Err(());
    }
    Ok(())
}

fn write_text_output_file(path: &Path, content: &str) -> Result<(), ()> {
    write_output_bytes_atomically(path, content.as_bytes())
}

fn write_blind_packets_file(path: &Path, packets: &[ReviewPacket]) -> Result<(), ()> {
    let json = serde_json::to_string_pretty(packets).map_err(|_| ())?;
    write_output_bytes_atomically(path, json.as_bytes())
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

fn select_transient_diag(cases: &[CaseReport]) -> Option<DiagCode> {
    let mut best: Option<(u8, DiagCode)> = None;
    for c in cases {
        let UnitOutcome::Indeterminate {
            cause: Cause::Transient(t),
            ..
        } = c.outcome
        else {
            continue;
        };
        let (prio, code) = match t {
            TransientCause::AuthRejected => (6, DiagCode::ProviderCredentialsRejected),
            TransientCause::RateLimited => (5, DiagCode::ProviderRateLimited),
            TransientCause::BudgetExhausted => (4, DiagCode::BudgetLimitReached),
            TransientCause::DeadlineExceeded => (3, DiagCode::DeadlineReached),
            TransientCause::Unreachable => (2, DiagCode::ProviderTransportFailed),
            TransientCause::Offline => (1, DiagCode::OfflineModeActive),
        };
        if best.is_none_or(|(p, _)| prio > p) {
            best = Some((prio, code));
        }
    }
    best.map(|(_, code)| code)
}

struct PendingSubject {
    subject: CommentSubject,
    primary_diff_span: Option<(u32, u32)>,
    path_denied: bool,
    secret_suspected: bool,
    risk_features: Vec<RiskFeature>,
    safe_owner_symbol: Option<String>,
    unresolved_rules: Vec<(usize, Digest256)>,
}

/// Runs `cerno check` using process environment captured at the CLI boundary.
pub fn run_check(cwd: &Path, opts: &CheckOptions) -> CheckExecution {
    let env = RuntimeEnv::capture_from_process();
    run_check_with_env(cwd, opts, &env)
}

/// Runs the deterministic offline-first `cerno check` pipeline with explicit `RuntimeEnv`
/// (zero `std::env::set_var` in tests) and zero unintended working-tree writes.
pub fn run_check_with_env(cwd: &Path, opts: &CheckOptions, env: &RuntimeEnv) -> CheckExecution {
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
            | GitError::InvalidConfigFile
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
        && targets_protected_repo_file(cwd, &snapshot.repo_root, packet_path)
    {
        return CheckExecution {
            status: ExitStatus::UsageOrConfig,
            diag: Some(DiagCode::ConfigInvalid),
            stdout: None,
        };
    }
    if let Some(output_path) = &opts.output
        && targets_protected_repo_file(cwd, &snapshot.repo_root, output_path)
    {
        return CheckExecution {
            status: ExitStatus::UsageOrConfig,
            diag: Some(DiagCode::ConfigInvalid),
            stdout: None,
        };
    }
    if let (Some(packet_path), Some(output_path)) = (&opts.blind_packets, &opts.output) {
        let p1 = resolve_path_for_comparison(cwd, packet_path);
        let p2 = resolve_path_for_comparison(cwd, output_path);
        if paths_target_same_file(&p1, &p2) || same_existing_inode(&p1, &p2) {
            return CheckExecution {
                status: ExitStatus::UsageOrConfig,
                diag: Some(DiagCode::ConfigInvalid),
                stdout: None,
            };
        }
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

    let repo_policy = match RepoPolicy::parse(snapshot.policy_bytes.as_deref()) {
        Ok(p) => p,
        Err(_) => {
            return CheckExecution {
                status: ExitStatus::UsageOrConfig,
                diag: Some(DiagCode::ConfigInvalid),
                stdout: None,
            };
        }
    };

    let resolved_trust = match resolve_user_trust(
        &snapshot.repo_root,
        snapshot.origin_remote_url.as_deref(),
        opts.authority_config.as_deref(),
        env.home_dir.as_deref(),
        opts.provider,
    ) {
        Ok(t) => t,
        Err(_) => {
            return CheckExecution {
                status: ExitStatus::UsageOrConfig,
                diag: Some(DiagCode::ConfigInvalid),
                stdout: None,
            };
        }
    };

    // Monotonically narrow out-of-repo Authority with repo cerno.toml and CLI `--offline`.
    let mut authority = resolved_trust.authority;
    if let Some(ref repo_restrictions) = repo_policy.restrictions {
        authority = authority.narrowed_by(repo_restrictions);
    }
    authority = authority.narrowed_by(&Restrictions {
        force_offline: opts.offline,
        disable_local_models: opts.offline,
        max_requests: None,
        max_micro_usd: None,
        max_input_bytes: None,
    });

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

    let Ok(offline_fallback_model) = ModelPin::try_new("gemini-decision-1") else {
        return CheckExecution {
            status: ExitStatus::Internal,
            diag: Some(DiagCode::InternalDefect),
            stdout: None,
        };
    };
    let Ok(offline_fallback_grant) = ModelGrant::try_new(
        ProviderKind::Gemini,
        offline_fallback_model,
        TrustBoundary::ExternalPaidProvider,
    ) else {
        return CheckExecution {
            status: ExitStatus::Internal,
            diag: Some(DiagCode::InternalDefect),
            stdout: None,
        };
    };

    let mut skipped_files: BTreeMap<ExcludeReason, u64> = BTreeMap::new();
    let mut comment_tally = CommentTally::empty();
    let mut expected_cases: u64 = 0;
    let mut cases: Vec<CaseReport> = Vec::new();
    let mut blind_packets: Vec<ReviewPacket> = Vec::new();
    let mut had_panic = false;

    let mut pending_subjects: Vec<PendingSubject> = Vec::new();
    let mut seen_content_digests: BTreeSet<Digest256> = BTreeSet::new();
    let mut duplicate_input_subjects: u64 = 0;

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

                let path_denied = is_denied_secret_path(changed.path.as_str())
                    || repo_policy.is_extra_denied(changed.path.as_str());
                let changed_lines = compute_changed_after_lines(before.as_deref(), after);

                for subject in diff.selected {
                    let primary_diff_span = select_pr_primary_span(
                        subject.comment_span,
                        subject.anchor_span,
                        &changed_lines,
                    );
                    if !seen_content_digests.insert(subject.content_digest()) {
                        duplicate_input_subjects += 1;
                    }
                    // Check inherited `owner_symbol` too so a statement comment inside a secret-named
                    // function cannot leak the enclosing function name to JSON/Human/SARIF/wire.
                    let symbol_secret = subject
                        .owner_symbol
                        .as_deref()
                        .is_some_and(contains_suspected_secret);
                    let secret_suspected = contains_suspected_secret(&subject.normalized_comment)
                        || contains_suspected_secret(&subject.normalized_anchor)
                        || symbol_secret;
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

                    let mut unresolved_rules = Vec::new();
                    for (rule_idx, rule) in rules.iter().enumerate() {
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
                                primary_diff_span,
                                outcome: UnitOutcome::Resolved {
                                    kind: res.kind,
                                    severity: rule.severity,
                                },
                                risk_features: risk_features.clone(),
                                remediation_hint: rule.remediation_hint,
                            });
                        } else {
                            unresolved_rules.push((rule_idx, premise_digest));
                        }
                    }

                    if !unresolved_rules.is_empty() {
                        pending_subjects.push(PendingSubject {
                            subject,
                            primary_diff_span,
                            path_denied,
                            secret_suspected,
                            risk_features,
                            safe_owner_symbol,
                            unresolved_rules,
                        });
                    }
                }
            }
        }
    }

    // Decide whether live System 1 evaluation is permitted for the resolved target.
    let live_target = resolved_trust
        .active_target
        .as_ref()
        .filter(|t| match t.grant.boundary() {
            TrustBoundary::ExternalPaidProvider => authority.egress_enabled(),
            TrustBoundary::LocalLoopback => authority.allow_local_models(),
        });

    let metrics = if let Some(target) = live_target
        && !pending_subjects.is_empty()
    {
        let mut work_items = Vec::with_capacity(pending_subjects.len());
        for (idx, p) in pending_subjects.iter().enumerate() {
            let mut questions = BTreeMap::new();
            for &(rule_idx, _) in &p.unresolved_rules {
                let rule = &rules[rule_idx];
                questions.insert(rule.id.as_str().to_string(), rule.format_instructions());
            }
            let state_snippet =
                format_subject_state(&p.subject.normalized_comment, &p.subject.normalized_anchor);
            work_items.push(SubjectWorkItem {
                subject_idx: idx,
                state_snippet,
                path_denied: p.path_denied,
                secret_suspected: p.secret_suspected,
                questions,
            });
        }

        let deadline = Instant::now() + Duration::from_millis(opts.deadline_ms.max(1));
        let params = LiveExecutionParams {
            authority: &authority,
            target,
            env,
            loopback_override: opts.loopback_endpoint_override.as_deref(),
            concurrency: opts.concurrency,
            max_retries: opts.retries,
            deadline,
            duplicate_input_subjects,
        };
        let mut rule_bands = Vec::with_capacity(rules.len());
        for rule in &rules {
            let Ok(bound) = resolve_rule_band(target.grant.provider(), target.grant.model(), rule)
            else {
                return CheckExecution {
                    status: ExitStatus::UsageOrConfig,
                    diag: Some(DiagCode::CalibrationBandInvalid),
                    stdout: None,
                };
            };
            rule_bands.push(bound.band);
        }

        let batch_outcome = match execute_live_batch(&work_items, &params) {
            Ok(b) => b,
            Err(RunnerError::InvalidBand) => {
                return CheckExecution {
                    status: ExitStatus::UsageOrConfig,
                    diag: Some(DiagCode::CalibrationBandInvalid),
                    stdout: None,
                };
            }
            Err(RunnerError::SyncPoisoned) => {
                return CheckExecution {
                    status: ExitStatus::Internal,
                    diag: Some(DiagCode::InternalDefect),
                    stdout: None,
                };
            }
        };

        for (idx, p) in pending_subjects.iter().enumerate() {
            let subj_res: &SubjectScoresResult = batch_outcome
                .results
                .get(&idx)
                .unwrap_or(&Err(Cause::Defect(DefectCause::InvariantBroken)));
            let risk_veto = p.risk_features.first().copied();

            for &(rule_idx, premise_digest) in &p.unresolved_rules {
                let rule = &rules[rule_idx];
                let band = &rule_bands[rule_idx];
                let observed = match subj_res {
                    Ok(scores) => scores
                        .get(rule.id.as_str())
                        .copied()
                        .ok_or(Cause::Defect(DefectCause::InvariantBroken)),
                    Err(cause) => Err(*cause),
                };
                let outcome = evaluate_gate(observed, band, rule.severity, risk_veto);

                match outcome {
                    UnitOutcome::Judged {
                        judgment: Judgment::Escalate,
                        ..
                    } => {
                        blind_packets.push(build_blind_packet(
                            premise_digest,
                            rule,
                            &p.subject,
                            HandoffTrigger::NeedsIndependentReview,
                            p.path_denied || p.secret_suspected,
                        ));
                    }
                    UnitOutcome::Indeterminate { cause, .. } => {
                        let redacted = p.path_denied
                            || p.secret_suspected
                            || matches!(
                                cause,
                                Cause::Unjudgeable(
                                    UnjudgeableReason::DenyGlob
                                        | UnjudgeableReason::SecretSuspected
                                )
                            );
                        let trigger = if matches!(cause, Cause::Unjudgeable(_)) {
                            HandoffTrigger::UnjudgeableAlternativeReview
                        } else {
                            HandoffTrigger::NeedsIndependentReview
                        };
                        blind_packets.push(build_blind_packet(
                            premise_digest,
                            rule,
                            &p.subject,
                            trigger,
                            redacted,
                        ));
                    }
                    UnitOutcome::Judged {
                        judgment: Judgment::Flag | Judgment::Pass,
                        ..
                    }
                    | UnitOutcome::Resolved { .. } => {}
                }

                cases.push(CaseReport {
                    premise_digest,
                    rule_id: rule.id.clone(),
                    path: p.subject.path.clone(),
                    owner_symbol: p.safe_owner_symbol.clone(),
                    start_line: p.subject.comment_span.start_line,
                    end_line: p.subject.comment_span.end_line,
                    primary_diff_span: p.primary_diff_span,
                    outcome,
                    risk_features: p.risk_features.clone(),
                    remediation_hint: rule.remediation_hint,
                });
            }
        }

        batch_outcome.metrics
    } else {
        // Offline default (or narrowed offline): zero network I/O, still enforcing secret/deny classification.
        let mut budget = BudgetState::new();
        for p in &pending_subjects {
            for &(rule_idx, premise_digest) in &p.unresolved_rules {
                let rule = &rules[rule_idx];
                let cause = match authority.permit(
                    &offline_fallback_grant,
                    Vec::new(),
                    p.path_denied,
                    p.secret_suspected,
                    0,
                    &mut budget,
                ) {
                    Ok(_) => Cause::Transient(TransientCause::Offline),
                    Err(c) => c,
                };
                let redacted = p.path_denied
                    || p.secret_suspected
                    || matches!(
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
                blind_packets.push(build_blind_packet(
                    premise_digest,
                    rule,
                    &p.subject,
                    trigger,
                    redacted,
                ));
                cases.push(CaseReport {
                    premise_digest,
                    rule_id: rule.id.clone(),
                    path: p.subject.path.clone(),
                    owner_symbol: p.safe_owner_symbol.clone(),
                    start_line: p.subject.comment_span.start_line,
                    end_line: p.subject.comment_span.end_line,
                    primary_diff_span: p.primary_diff_span,
                    outcome: UnitOutcome::Indeterminate {
                        cause,
                        severity: rule.severity,
                    },
                    risk_features: p.risk_features.clone(),
                    remediation_hint: rule.remediation_hint,
                });
            }
        }
        RunMetrics {
            duplicate_input_subjects,
            ..RunMetrics::default()
        }
    };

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
        metrics,
        cases,
        next: next_action_label(status),
    };

    let diag = match status {
        ExitStatus::Internal => {
            if had_panic {
                Some(DiagCode::InternalPanic)
            } else {
                Some(DiagCode::InternalDefect)
            }
        }
        ExitStatus::Incomplete => select_transient_diag(&report.cases),
        ExitStatus::Ok | ExitStatus::Findings | ExitStatus::UsageOrConfig => None,
    };

    let rendered = match opts.format {
        OutputFormat::Json => match serde_json::to_string(&report) {
            Ok(s) => s,
            Err(_) => {
                return CheckExecution {
                    status: ExitStatus::Internal,
                    diag: Some(DiagCode::InternalDefect),
                    stdout: None,
                };
            }
        },
        OutputFormat::Human => render_human(&report),
        OutputFormat::Sarif => match render_sarif(&report, &rules, opts.on_unjudgeable, diag) {
            Ok(s) => s,
            Err(_) => {
                return CheckExecution {
                    status: ExitStatus::Internal,
                    diag: Some(DiagCode::InternalDefect),
                    stdout: None,
                };
            }
        },
    };

    let stdout = if let Some(output_path) = &opts.output {
        if write_text_output_file(output_path, &rendered).is_err() {
            return CheckExecution {
                status: ExitStatus::UsageOrConfig,
                diag: Some(DiagCode::ConfigInvalid),
                stdout: None,
            };
        }
        None
    } else {
        Some(rendered)
    };

    CheckExecution {
        status,
        diag,
        stdout,
    }
}

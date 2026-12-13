use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use cerno::backend::BackendCallError;
use cerno::backend::gemini::{GeminiDecisionAdapter, build_gemini_request_body};
use cerno::backend::secret::Secret;
use cerno::backend::systemone::{SystemOneAdapter, build_systemone_request_body};
use cerno::rules::{RuleSpec, builtin_comment_rules};
use cerno_extract::{Language, extract_file};
use cerno_kernel::authority::{
    Authority, BudgetState, ModelGrant, ProviderKind, TrustBoundary, VerifiedRepoTrust,
};
use cerno_kernel::gate::{
    Cause, DefectCause, GateBand, Judgment, Severity, TransientCause, UnitOutcome,
    UnjudgeableReason, evaluate_gate,
};
use cerno_kernel::hygiene::{contains_suspected_secret, is_denied_secret_path};
use cerno_kernel::primitives::{
    Digest256, ModelPin, PpmDelta, RepoRelPath, RuleId, Score, ScoreRange,
};
use cerno_kernel::record::{EvalObservation, EvalRecord};
use serde::{Deserialize, Serialize};

use crate::spike::{EvalRequestKey, compute_eval_request_digest};
use crate::{ConfusionMetrics, EvalError, EvalLabel, GroundTruth, evaluate_replay};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DatasetCase {
    pub case_id: String,
    pub split: String,
    pub language: String,
    pub path: String,
    pub rule_id: RuleId,
    pub label: GroundTruth,
    pub state: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AnchoringCase {
    pub case_id: String,
    pub language: String,
    pub path: String,
    pub comment_line: u32,
    pub expected_owner_symbol: String,
    pub expected_anchor_contains: String,
    pub source: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AnchoringReport {
    pub total: u64,
    pub passed: u64,
    pub failed: u64,
    pub accuracy: f64,
    pub rust_total: u64,
    pub rust_passed: u64,
    pub rust_accuracy: f64,
    pub typescript_total: u64,
    pub typescript_passed: u64,
    pub typescript_accuracy: f64,
    pub failures: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CalibratedRuleBand {
    pub provider: ProviderKind,
    pub model: ModelPin,
    pub rule_id: RuleId,
    pub rule_digest_hex: String,
    pub score_range: ScoreRange,
    pub wobble_ppm: u32,
    pub alpha_clean: f64,
    pub alpha_defect: f64,
    pub n_clean: u64,
    pub n_defect: u64,
    pub pass_below_ppm: Option<u32>,
    pub flag_at_ppm: Option<u32>,
    pub automation_capped: bool,
    pub ceiling_clean_contamination: f64,
    pub empirical_fpr: Option<f64>,
    pub empirical_recall: Option<f64>,
    pub empirical_escalate_rate: Option<f64>,
    pub promoted_severity: Severity,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CalibrationManifest {
    pub schema: String,
    pub dataset_split: String,
    pub rules: Vec<CalibratedRuleBand>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct T2CoverageReport {
    pub provider: ProviderKind,
    pub model: ModelPin,
    pub total_expected: u64,
    pub matched_digests: u64,
    pub coverage: f64,
    pub manifest_rule_digest_matches: bool,
    pub stale_cases: Vec<String>,
    pub per_rule_metrics: BTreeMap<String, ConfusionMetrics>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DriftReport {
    pub baseline_count: u64,
    pub candidate_count: u64,
    pub matched: u64,
    pub missing_cases: Vec<String>,
    pub model_drifted: bool,
    pub max_abs_delta_ppm: u32,
    pub p95_abs_delta_ppm: u32,
    pub mean_abs_delta_ppm: f64,
    pub boundary_flips: u64,
    pub max_delta_threshold_ppm: u32,
    pub max_flips_threshold: u64,
    pub drift_detected: bool,
}

fn parse_lang(raw: &str) -> Option<Language> {
    match raw.to_ascii_lowercase().as_str() {
        "rust" | "rs" => Some(Language::Rust),
        "typescript" | "ts" => Some(Language::TypeScript),
        "tsx" => Some(Language::Tsx),
        _ => None,
    }
}

/// Evaluates 2-language (Rust + TS/TSX) comment-to-code anchoring accuracy against ground truth.
pub fn evaluate_anchoring(cases: &[AnchoringCase]) -> AnchoringReport {
    let mut rust_total = 0u64;
    let mut rust_passed = 0u64;
    let mut ts_total = 0u64;
    let mut ts_passed = 0u64;
    let mut failures = Vec::new();

    for c in cases {
        let Some(lang) = parse_lang(&c.language) else {
            failures.push(format!(
                "{}: unsupported language {}",
                c.case_id, c.language
            ));
            continue;
        };
        let is_rust = lang == Language::Rust;
        if is_rust {
            rust_total += 1;
        } else {
            ts_total += 1;
        }

        let Ok(rel_path) = RepoRelPath::try_new(c.path.as_str()) else {
            failures.push(format!("{}: invalid path {}", c.case_id, c.path));
            continue;
        };
        let Ok(ext) = extract_file(&rel_path, c.source.as_bytes(), lang) else {
            failures.push(format!("{}: extract_file failed", c.case_id));
            continue;
        };
        if ext.tally.verify_identity().is_err() {
            failures.push(format!("{}: CommentTally identity broken", c.case_id));
            continue;
        }

        let matched = ext.subjects.iter().find(|s| {
            s.comment_span.start_line == c.comment_line
                && s.owner_symbol.as_deref() == Some(c.expected_owner_symbol.as_str())
                && s.normalized_anchor.contains(&c.expected_anchor_contains)
        });
        if matched.is_some() {
            if is_rust {
                rust_passed += 1;
            } else {
                ts_passed += 1;
            }
        } else {
            let found: Vec<String> = ext
                .subjects
                .iter()
                .map(|s| {
                    format!(
                        "L{}:{:?}({})",
                        s.comment_span.start_line,
                        s.owner_symbol,
                        s.normalized_anchor
                            .lines()
                            .next()
                            .unwrap_or_default()
                            .trim()
                    )
                })
                .collect();
            failures.push(format!(
                "{}: expected L{}:{} containing '{}' but got {:?}",
                c.case_id,
                c.comment_line,
                c.expected_owner_symbol,
                c.expected_anchor_contains,
                found
            ));
        }
    }

    let total = rust_total + ts_total;
    let passed = rust_passed + ts_passed;
    let failed = total.saturating_sub(passed);
    AnchoringReport {
        total,
        passed,
        failed,
        accuracy: if total == 0 {
            0.0
        } else {
            passed as f64 / total as f64
        },
        rust_total,
        rust_passed,
        rust_accuracy: if rust_total == 0 {
            0.0
        } else {
            rust_passed as f64 / rust_total as f64
        },
        typescript_total: ts_total,
        typescript_passed: ts_passed,
        typescript_accuracy: if ts_total == 0 {
            0.0
        } else {
            ts_passed as f64 / ts_total as f64
        },
        failures,
    }
}

pub fn expected_case_request_digest(
    case: &DatasetCase,
    rule: &RuleSpec,
    provider: ProviderKind,
    model: &ModelPin,
) -> Digest256 {
    let instructions = rule.format_instructions();
    compute_eval_request_digest(&EvalRequestKey {
        provider,
        model,
        model_epoch: 1,
        rule_id: &rule.id,
        rule_digest: rule.rule_digest,
        context_layer: "adjacent",
        state: &case.state,
        question: &instructions,
    })
}

fn builtin_rules_by_id() -> Result<BTreeMap<String, RuleSpec>, String> {
    let rules = builtin_comment_rules().map_err(|e| e.to_string())?;
    let mut map = BTreeMap::new();
    for r in rules {
        map.insert(r.id.as_str().to_string(), r);
    }
    Ok(map)
}

/// Computes Mondrian split-conformal thresholds (`flag_at` from clean quantile, `pass_below` from
/// defect quantile) with explicit ceiling-saturation guarding for clamped models (e.g. Gemini 0.99).
#[expect(
    clippy::too_many_arguments,
    reason = "explicit conformal calibration parameters keep call sites auditable"
)]
pub fn mondrian_calibrate_rule(
    rule: &RuleSpec,
    cases: &[DatasetCase],
    records: &[EvalRecord],
    provider: ProviderKind,
    model: &ModelPin,
    score_range: ScoreRange,
    wobble_ppm: u32,
    alpha_clean: f64,
    alpha_defect: f64,
) -> Result<CalibratedRuleBand, String> {
    if !(0.0..1.0).contains(&alpha_clean) || !(0.0..1.0).contains(&alpha_defect) {
        return Err("alpha_clean and alpha_defect must lie strictly in (0, 1)".to_string());
    }
    let wobble = PpmDelta::try_new(wobble_ppm).map_err(|e| e.to_string())?;

    let mut rec_by_case: BTreeMap<&str, &EvalRecord> = BTreeMap::new();
    for rec in records {
        if rec.run_index == 0
            && rec.provider == provider
            && rec.requested_model == *model
            && rec.rule_id == rule.id
            && rec_by_case.insert(rec.case_id.as_str(), rec).is_some()
        {
            return Err(format!("duplicate run_index=0 record for {}", rec.case_id));
        }
    }

    let mut clean_scores: Vec<u32> = Vec::new();
    let mut defect_scores: Vec<u32> = Vec::new();
    let mut rule_cases: Vec<&DatasetCase> = Vec::new();
    let mut seen_ids = BTreeSet::new();

    for c in cases {
        if c.rule_id != rule.id {
            continue;
        }
        if !seen_ids.insert(c.case_id.as_str()) {
            return Err(format!("duplicate case_id {} in dataset", c.case_id));
        }
        let expected_digest = expected_case_request_digest(c, rule, provider, model);
        let rec = rec_by_case.get(c.case_id.as_str()).ok_or_else(|| {
            format!(
                "missing eval record for case_id '{}' ({})",
                c.case_id,
                rule.id.as_str()
            )
        })?;
        if rec.request_digest != expected_digest {
            return Err(format!(
                "stale request_digest for case_id '{}': expected {} got {}",
                c.case_id,
                expected_digest.to_hex(),
                rec.request_digest.to_hex()
            ));
        }
        rule_cases.push(c);
        match &rec.outcome {
            EvalObservation::Score { score, .. } => match c.label {
                GroundTruth::Clean => clean_scores.push(score.ppm()),
                GroundTruth::Defect => defect_scores.push(score.ppm()),
            },
            EvalObservation::Failed { .. } => {}
        }
    }

    clean_scores.sort_unstable();
    defect_scores.sort_unstable();

    let n_c = clean_scores.len();
    let n_d = defect_scores.len();
    let ceil_ppm = score_range.ceil().ppm();
    let floor_ppm = score_range.floor().ppm();

    let clean_at_ceil = clean_scores.iter().filter(|&&s| s >= ceil_ppm).count();
    let ceiling_clean_contamination = if n_c == 0 {
        1.0
    } else {
        clean_at_ceil as f64 / n_c as f64
    };

    // Mondrian upper quantile: k_hi = ceil((n_c + 1) * (1 - alpha_clean)).
    let k_hi = (((n_c + 1) as f64) * (1.0 - alpha_clean)).ceil() as usize;
    let mut raw_flag_at: Option<u32> = if n_c == 0 || k_hi == 0 || k_hi > n_c {
        None
    } else {
        let cand = clean_scores[k_hi - 1];
        // Handle ties and clamped ceiling buckets: verify empirical FPR at `score >= threshold`
        // does not exceed `alpha_clean`.
        let fp_at_cand = clean_scores.iter().filter(|&&s| s >= cand).count();
        if (fp_at_cand as f64 / n_c as f64) <= alpha_clean + 1e-12 {
            Some(cand)
        } else if cand < ceil_ppm {
            let bumped = cand.saturating_add(1);
            let fp_bumped = clean_scores.iter().filter(|&&s| s >= bumped).count();
            if (fp_bumped as f64 / n_c as f64) <= alpha_clean + 1e-12 {
                Some(bumped)
            } else {
                None
            }
        } else {
            None
        }
    };

    // Guard clamped ceiling saturation explicitly.
    if raw_flag_at.is_some_and(|hi| hi >= ceil_ppm) && ceiling_clean_contamination > alpha_clean {
        raw_flag_at = None;
    }

    // Mondrian lower quantile: k_lo = floor((n_d + 1) * alpha_defect).
    let k_lo = (((n_d + 1) as f64) * alpha_defect).floor() as usize;
    let mut raw_pass_below: Option<u32> = if n_d == 0 || k_lo == 0 || k_lo > n_d {
        None
    } else {
        let cand = defect_scores[k_lo - 1];
        // Require `pass_below - wobble > floor` so `Pass` remains reachable (Core Invariant 3).
        if cand.saturating_sub(wobble_ppm) > floor_ppm {
            Some(cand)
        } else {
            None
        }
    };

    // When `pass_below_max > flag_at_min`, the clean and defect quantiles are strictly separated
    // (every cutoff in `[flag_at_min, pass_below_max]` satisfies BOTH `FPR <= alpha_clean` and
    // `FNR <= alpha_defect`). Pick the maximum-margin midpoint so `raw_pass_below <= raw_flag_at`
    // while maximizing headroom on both sides (with `2 * wobble` escalation margin automatically
    // added by `GateBand::new`).
    if let (Some(lo_max), Some(hi_min)) = (raw_pass_below, raw_flag_at)
        && lo_max > hi_min
    {
        let mid = hi_min + (lo_max - hi_min) / 2;
        if mid.saturating_sub(wobble_ppm) > floor_ppm {
            raw_pass_below = Some(mid);
            raw_flag_at = Some(mid);
        } else {
            raw_pass_below = None;
        }
    }

    let lo_score = raw_pass_below
        .map(Score::try_from_ppm)
        .transpose()
        .map_err(|e| e.to_string())?;
    let hi_score = raw_flag_at
        .map(Score::try_from_ppm)
        .transpose()
        .map_err(|e| e.to_string())?;
    let band = GateBand::new(lo_score, hi_score, wobble, score_range).map_err(|e| e.to_string())?;

    // Compute empirical metrics on the calibrated band.
    let labels: Vec<EvalLabel> = rule_cases
        .iter()
        .map(|c| EvalLabel {
            case_id: c.case_id.clone(),
            label: c.label,
        })
        .collect();
    let rule_recs: Vec<EvalRecord> = rule_cases
        .iter()
        .filter_map(|c| rec_by_case.get(c.case_id.as_str()).copied().cloned())
        .collect();
    let metrics = evaluate_replay(&rule_recs, &labels, &band).map_err(|e| e.to_string())?;
    let total_cases = rule_cases.len() as u64;
    let esc_total = metrics.escalated_defect + metrics.escalated_clean;
    let empirical_escalate_rate = (total_cases > 0).then(|| esc_total as f64 / total_cases as f64);

    // Promote from Advisory to Standard only when automated Flag is reachable, FPR satisfies target,
    // and recall demonstrates non-trivial automated detection (>= 50%).
    let promoted_severity = if !band.is_automation_capped()
        && metrics.fpr.is_some_and(|f| f <= alpha_clean + 1e-12)
        && metrics.recall.is_some_and(|r| r >= 0.50)
    {
        Severity::Standard
    } else {
        Severity::Advisory
    };

    Ok(CalibratedRuleBand {
        provider,
        model: model.clone(),
        rule_id: rule.id.clone(),
        rule_digest_hex: rule.rule_digest.to_hex(),
        score_range,
        wobble_ppm,
        alpha_clean,
        alpha_defect,
        n_clean: n_c as u64,
        n_defect: n_d as u64,
        pass_below_ppm: band.pass_below_eff().and(raw_pass_below),
        flag_at_ppm: if band.is_automation_capped() {
            None
        } else {
            raw_flag_at
        },
        automation_capped: band.is_automation_capped(),
        ceiling_clean_contamination,
        empirical_fpr: metrics.fpr,
        empirical_recall: metrics.recall,
        empirical_escalate_rate,
        promoted_severity,
    })
}

/// Runs the T2 100% Replay Coverage Gate (`D-T4`): verifies every case's live `request_digest`
/// matches committed `records` AND `manifest` rule digests match the current compiled code.
pub fn run_t2_coverage_gate(
    cases: &[DatasetCase],
    records: &[EvalRecord],
    manifest: &CalibrationManifest,
    provider: ProviderKind,
    model: &ModelPin,
) -> Result<T2CoverageReport, String> {
    let rules_map = builtin_rules_by_id()?;
    let mut rec_by_case: BTreeMap<&str, &EvalRecord> = BTreeMap::new();
    for rec in records {
        if rec.run_index == 0
            && rec.provider == provider
            && rec.requested_model == *model
            && rec_by_case.insert(rec.case_id.as_str(), rec).is_some()
        {
            return Err(format!("duplicate run_index=0 record for {}", rec.case_id));
        }
    }

    let mut band_by_rule: BTreeMap<String, GateBand> = BTreeMap::new();
    let mut manifest_rule_digest_matches = true;
    for entry in &manifest.rules {
        if entry.provider != provider || entry.model != *model {
            continue;
        }
        let Some(live_rule) = rules_map.get(entry.rule_id.as_str()) else {
            manifest_rule_digest_matches = false;
            continue;
        };
        if entry.rule_digest_hex != live_rule.rule_digest.to_hex() {
            manifest_rule_digest_matches = false;
        }
        let lo = entry
            .pass_below_ppm
            .map(Score::try_from_ppm)
            .transpose()
            .map_err(|e| e.to_string())?;
        let hi = entry
            .flag_at_ppm
            .map(Score::try_from_ppm)
            .transpose()
            .map_err(|e| e.to_string())?;
        let wobble = PpmDelta::try_new(entry.wobble_ppm).map_err(|e| e.to_string())?;
        let band = GateBand::new(lo, hi, wobble, entry.score_range).map_err(|e| e.to_string())?;
        band_by_rule.insert(entry.rule_id.as_str().to_string(), band);
    }

    let mut total_expected = 0u64;
    let mut matched_digests = 0u64;
    let mut stale_cases = Vec::new();
    let mut labels_by_rule: BTreeMap<String, Vec<EvalLabel>> = BTreeMap::new();
    let mut recs_by_rule: BTreeMap<String, Vec<EvalRecord>> = BTreeMap::new();

    for c in cases {
        total_expected += 1;
        let Some(rule) = rules_map.get(c.rule_id.as_str()) else {
            stale_cases.push(format!(
                "{}: unknown rule {}",
                c.case_id,
                c.rule_id.as_str()
            ));
            continue;
        };
        let expected_digest = expected_case_request_digest(c, rule, provider, model);
        match rec_by_case.get(c.case_id.as_str()) {
            Some(rec) if rec.request_digest == expected_digest => {
                matched_digests += 1;
                labels_by_rule
                    .entry(c.rule_id.as_str().to_string())
                    .or_default()
                    .push(EvalLabel {
                        case_id: c.case_id.clone(),
                        label: c.label,
                    });
                recs_by_rule
                    .entry(c.rule_id.as_str().to_string())
                    .or_default()
                    .push((*rec).clone());
            }
            Some(_) => {
                stale_cases.push(format!("{}: request_digest mismatch", c.case_id));
            }
            None => {
                stale_cases.push(format!("{}: missing record", c.case_id));
            }
        }
    }

    let mut per_rule_metrics = BTreeMap::new();
    for (rule_id, lbls) in &labels_by_rule {
        let Some(band) = band_by_rule.get(rule_id) else {
            manifest_rule_digest_matches = false;
            continue;
        };
        let recs = recs_by_rule.get(rule_id).map_or(&[][..], Vec::as_slice);
        let m = evaluate_replay(recs, lbls, band).map_err(|e| e.to_string())?;
        per_rule_metrics.insert(rule_id.clone(), m);
    }

    let coverage = if total_expected == 0 {
        0.0
    } else {
        matched_digests as f64 / total_expected as f64
    };

    Ok(T2CoverageReport {
        provider,
        model: model.clone(),
        total_expected,
        matched_digests,
        coverage,
        manifest_rule_digest_matches,
        stale_cases,
        per_rule_metrics,
    })
}

fn outcome_bucket(obs: &EvalObservation, band: &GateBand) -> u8 {
    let score = match obs {
        EvalObservation::Score { score, .. } => Ok(*score),
        EvalObservation::Failed { cause } => Err(*cause),
    };
    match evaluate_gate(score, band, Severity::Standard, None) {
        UnitOutcome::Judged {
            judgment: Judgment::Pass,
            ..
        } => 0,
        UnitOutcome::Judged {
            judgment: Judgment::Escalate,
            ..
        } => 1,
        UnitOutcome::Judged {
            judgment: Judgment::Flag,
            ..
        } => 2,
        UnitOutcome::Indeterminate { .. } | UnitOutcome::Resolved { .. } => 3,
    }
}

/// Compares baseline vs candidate canary records for silent model version drift (`ADR-0006 §5`).
pub fn evaluate_canary_drift(
    baseline: &[EvalRecord],
    candidate: &[EvalRecord],
    band_by_rule: &BTreeMap<String, GateBand>,
    max_delta_threshold_ppm: u32,
    max_flips_threshold: u64,
) -> Result<DriftReport, EvalError> {
    let mut base_map: BTreeMap<&str, &EvalRecord> = BTreeMap::new();
    for r in baseline {
        if r.run_index == 0 && base_map.insert(r.case_id.as_str(), r).is_some() {
            return Err(EvalError::DuplicateRecord(r.case_id.clone()));
        }
    }
    let mut cand_map: BTreeMap<&str, &EvalRecord> = BTreeMap::new();
    for r in candidate {
        if r.run_index == 0 && cand_map.insert(r.case_id.as_str(), r).is_some() {
            return Err(EvalError::DuplicateRecord(r.case_id.clone()));
        }
    }

    let mut missing_cases = Vec::new();
    let mut deltas: Vec<u32> = Vec::new();
    let mut model_drifted = false;
    let mut boundary_flips = 0u64;

    for (cid, b_rec) in &base_map {
        let Some(c_rec) = cand_map.get(cid) else {
            missing_cases.push((*cid).to_string());
            continue;
        };
        if b_rec.reported_model != c_rec.reported_model {
            model_drifted = true;
        }
        match (&b_rec.outcome, &c_rec.outcome) {
            (
                EvalObservation::Score { score: bs, .. },
                EvalObservation::Score { score: cs, .. },
            ) => {
                deltas.push(bs.ppm().abs_diff(cs.ppm()));
            }
            _ => {
                // Any transition to/from Failed counts as maximal drift.
                deltas.push(1_000_000);
            }
        }
        if let Some(band) = band_by_rule.get(b_rec.rule_id.as_str())
            && outcome_bucket(&b_rec.outcome, band) != outcome_bucket(&c_rec.outcome, band)
        {
            boundary_flips += 1;
        }
    }

    deltas.sort_unstable();
    let matched = deltas.len() as u64;
    let max_abs_delta_ppm = deltas.last().copied().unwrap_or(0);
    let p95_abs_delta_ppm = if deltas.is_empty() {
        0
    } else {
        let idx = (((deltas.len() - 1) as f64) * 0.95).round() as usize;
        deltas[idx.min(deltas.len() - 1)]
    };
    let mean_abs_delta_ppm = if deltas.is_empty() {
        0.0
    } else {
        let sum: u64 = deltas.iter().map(|&d| u64::from(d)).sum();
        sum as f64 / deltas.len() as f64
    };

    let drift_detected = !missing_cases.is_empty()
        || model_drifted
        || max_abs_delta_ppm > max_delta_threshold_ppm
        || boundary_flips > max_flips_threshold;

    Ok(DriftReport {
        baseline_count: base_map.len() as u64,
        candidate_count: cand_map.len() as u64,
        matched,
        missing_cases,
        model_drifted,
        max_abs_delta_ppm,
        p95_abs_delta_ppm,
        mean_abs_delta_ppm,
        boundary_flips,
        max_delta_threshold_ppm,
        max_flips_threshold,
        drift_detected,
    })
}

pub struct LiveDatasetConfig {
    pub provider: ProviderKind,
    pub model: ModelPin,
    pub concurrency: usize,
    pub max_requests: u32,
    pub max_micro_usd: u64,
    pub trust: VerifiedRepoTrust,
    pub api_key: Secret,
}

/// Records live System 1 evaluations for a `DatasetCase` JSONL file using current compiled rules.
pub fn record_dataset_live(
    cases: &[DatasetCase],
    out_path: &Path,
    cfg: LiveDatasetConfig,
) -> Result<Vec<EvalRecord>, String> {
    let rules_map = builtin_rules_by_id()?;
    let mut seen_ids = BTreeSet::new();
    for c in cases {
        if !seen_ids.insert(c.case_id.as_str()) {
            return Err(format!("duplicate case_id {}", c.case_id));
        }
        if !rules_map.contains_key(c.rule_id.as_str()) {
            return Err(format!("unknown rule_id {}", c.rule_id.as_str()));
        }
    }

    let grant = ModelGrant::try_new(
        cfg.provider,
        cfg.model.clone(),
        TrustBoundary::ExternalPaidProvider,
    )
    .map_err(|e| e.to_string())?;
    let mut grants = BTreeSet::new();
    grants.insert(grant.clone());
    let authority = Authority::from_user_grant(
        &cfg.trust,
        true,
        false,
        grants,
        cfg.max_requests,
        cfg.max_micro_usd,
        131_072,
    );
    let shared_budget = Mutex::new(BudgetState::new());
    let next_idx = AtomicUsize::new(0);
    let results: Mutex<BTreeMap<usize, EvalRecord>> = Mutex::new(BTreeMap::new());

    enum Adapter {
        Gemini(GeminiDecisionAdapter),
        TypeSafe(SystemOneAdapter),
    }

    let adapter = match cfg.provider {
        ProviderKind::Gemini => Adapter::Gemini(GeminiDecisionAdapter::production(cfg.api_key)),
        ProviderKind::TypeSafe => Adapter::TypeSafe(SystemOneAdapter::typesafe(cfg.api_key)),
        _ => return Err("only Gemini and TypeSafe live recording are supported".to_string()),
    };

    let workers = cfg.concurrency.clamp(1, 12).min(cases.len().max(1));
    let rate_micro = match cfg.provider {
        ProviderKind::Gemini => 100_000u64,
        ProviderKind::TypeSafe => 42_000u64,
        _ => 100_000u64,
    };

    thread::scope(|s| {
        for _ in 0..workers {
            s.spawn(|| {
                loop {
                    let idx = next_idx.fetch_add(1, Ordering::Relaxed);
                    if idx >= cases.len() {
                        break;
                    }
                    let case = &cases[idx];
                    let Some(rule) = rules_map.get(case.rule_id.as_str()) else {
                        continue;
                    };
                    let instructions = rule.format_instructions();
                    let req_digest =
                        expected_case_request_digest(case, rule, cfg.provider, &cfg.model);
                    let path_denied = is_denied_secret_path(&case.path);
                    let has_secret = contains_suspected_secret(&case.state);

                    let wire_qid = rule.wire_question_id();
                    let mut qs = BTreeMap::new();
                    qs.insert(wire_qid.clone(), instructions);

                    let body_res = match &adapter {
                        Adapter::Gemini(_) => {
                            build_gemini_request_body(&cfg.model, &case.state, &qs)
                        }
                        Adapter::TypeSafe(_) => {
                            build_systemone_request_body(&cfg.model, &case.state, &qs)
                        }
                    };
                    let Ok(body) = body_res else {
                        if let Ok(mut g) = results.lock() {
                            g.insert(
                                idx,
                                EvalRecord {
                                    schema_version: 1,
                                    case_id: case.case_id.clone(),
                                    rule_id: rule.id.clone(),
                                    request_digest: req_digest,
                                    provider: cfg.provider,
                                    requested_model: cfg.model.clone(),
                                    reported_model: None,
                                    model_epoch: 1,
                                    run_index: 0,
                                    outcome: EvalObservation::Failed {
                                        cause: Cause::Defect(DefectCause::InvariantBroken),
                                    },
                                    input_tokens: 0,
                                    s2_selection_reason: None,
                                    s2_propensity_ppm: None,
                                },
                            );
                        }
                        continue;
                    };

                    let est_tokens = (body.len() as u64).div_ceil(3).max(100);
                    let est_micro = est_tokens
                        .saturating_mul(rate_micro)
                        .div_ceil(1_000_000)
                        .max(1);

                    let permit_res = {
                        let Ok(mut bg) = shared_budget.lock() else {
                            break;
                        };
                        authority.permit(&grant, body, path_denied, has_secret, est_micro, &mut bg)
                    };

                    let start = Instant::now();
                    let (reported_model, input_tokens, outcome) = match permit_res {
                        Err(cause) => (None, 0, EvalObservation::Failed { cause }),
                        Ok(mut req) => {
                            let mut attempt = 0u32;
                            loop {
                                let deadline = Instant::now() + Duration::from_secs(30);
                                let call_res = match &adapter {
                                    Adapter::Gemini(a) => a.ask_batch(req, deadline),
                                    Adapter::TypeSafe(a) => a.ask_batch(req, deadline),
                                };
                                match call_res {
                                    Ok(batch) => {
                                        if let Some((raw_decimal, score)) =
                                            batch.answers.get(&wire_qid)
                                        {
                                            break (
                                                batch.reported_model,
                                                batch.input_tokens,
                                                EvalObservation::Score {
                                                    raw_decimal: raw_decimal.clone(),
                                                    score: *score,
                                                },
                                            );
                                        }
                                        break (
                                            batch.reported_model,
                                            batch.input_tokens,
                                            EvalObservation::Failed {
                                                cause: Cause::Defect(DefectCause::InvariantBroken),
                                            },
                                        );
                                    }
                                    Err(BackendCallError::Terminal { cause }) => {
                                        break (None, 0, EvalObservation::Failed { cause });
                                    }
                                    Err(BackendCallError::Retryable { cause, request }) => {
                                        if attempt >= 3 {
                                            break (None, 0, EvalObservation::Failed { cause });
                                        }
                                        let retry_body = request.body().to_vec();
                                        drop(request);
                                        let next_p = {
                                            let Ok(mut bg) = shared_budget.lock() else {
                                                break (
                                                    None,
                                                    0,
                                                    EvalObservation::Failed {
                                                        cause: Cause::Defect(
                                                            DefectCause::InvariantBroken,
                                                        ),
                                                    },
                                                );
                                            };
                                            authority.permit(
                                                &grant,
                                                retry_body,
                                                path_denied,
                                                has_secret,
                                                est_micro,
                                                &mut bg,
                                            )
                                        };
                                        match next_p {
                                            Ok(p) => {
                                                attempt += 1;
                                                thread::sleep(Duration::from_millis(
                                                    300u64 << attempt.min(3),
                                                ));
                                                req = p;
                                            }
                                            Err(c) => {
                                                break (
                                                    None,
                                                    0,
                                                    EvalObservation::Failed { cause: c },
                                                );
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    };

                    let _elapsed = start.elapsed();
                    if let Ok(mut g) = results.lock() {
                        g.insert(
                            idx,
                            EvalRecord {
                                schema_version: 1,
                                case_id: case.case_id.clone(),
                                rule_id: rule.id.clone(),
                                request_digest: req_digest,
                                provider: cfg.provider,
                                requested_model: cfg.model.clone(),
                                reported_model,
                                model_epoch: 1,
                                run_index: 0,
                                outcome,
                                input_tokens,
                                s2_selection_reason: None,
                                s2_propensity_ppm: None,
                            },
                        );
                    }
                }
            });
        }
    });

    let ordered: Vec<EvalRecord> = results
        .into_inner()
        .map_err(|_| "mutex poisoned".to_string())?
        .into_values()
        .collect();

    if let Some(parent) = out_path.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let file = File::create(out_path).map_err(|e| e.to_string())?;
    let mut writer = BufWriter::new(file);
    for rec in &ordered {
        let line = serde_json::to_string(rec).map_err(|e| e.to_string())?;
        writeln!(writer, "{line}").map_err(|e| e.to_string())?;
    }
    writer.flush().map_err(|e| e.to_string())?;

    // Guard against unexpected missing records due to worker break.
    if ordered.len() != cases.len() {
        return Err(format!(
            "recorded {} of {} cases",
            ordered.len(),
            cases.len()
        ));
    }
    let _ = (TransientCause::Offline, UnjudgeableReason::DenyGlob);
    Ok(ordered)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::load_jsonl;
    use std::path::PathBuf;

    #[test]
    fn anchoring_benchmark_achieves_at_least_95_percent_across_rust_and_typescript() {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("eval")
            .join("datasets")
            .join("v1")
            .join("anchoring.jsonl");
        let cases: Vec<AnchoringCase> = load_jsonl(&path).unwrap();
        assert_eq!(cases.len(), 40);
        let report = evaluate_anchoring(&cases);
        assert!(
            report.accuracy >= 0.95,
            "anchoring accuracy {:.3} < 0.95; failures: {:?}",
            report.accuracy,
            report.failures
        );
        assert!(
            report.rust_accuracy >= 0.95,
            "rust anchoring accuracy {:.3} < 0.95; failures: {:?}",
            report.rust_accuracy,
            report.failures
        );
        assert!(
            report.typescript_accuracy >= 0.95,
            "typescript anchoring accuracy {:.3} < 0.95; failures: {:?}",
            report.typescript_accuracy,
            report.failures
        );
    }

    #[test]
    fn mondrian_calibration_handles_clean_separation_and_ceiling_saturation() {
        let rules = builtin_comment_rules().unwrap();
        let rule = &rules[0];
        let model = ModelPin::try_new("gemini-decision-1").unwrap();

        let mut cases = Vec::new();
        let mut records = Vec::new();
        // 100 cleans in [0.01, 0.20], 40 defects in [0.85, 0.99] -> clean separation at alpha_c=0.01, alpha_d=0.05.
        for i in 0..100u32 {
            let case = DatasetCase {
                case_id: format!("c-{i:03}"),
                split: "calibration".into(),
                language: "rust".into(),
                path: "src/lib.rs".into(),
                rule_id: rule.id.clone(),
                label: GroundTruth::Clean,
                state: format!("// clean {i}\nfn f{i}() {{}}"),
            };
            let dig = expected_case_request_digest(&case, rule, ProviderKind::Gemini, &model);
            let ppm = 10_000 + i * 1_900;
            records.push(EvalRecord {
                schema_version: 1,
                case_id: case.case_id.clone(),
                rule_id: rule.id.clone(),
                request_digest: dig,
                provider: ProviderKind::Gemini,
                requested_model: model.clone(),
                reported_model: None,
                model_epoch: 1,
                run_index: 0,
                outcome: EvalObservation::Score {
                    raw_decimal: format!("0.{ppm:06}"),
                    score: Score::try_from_ppm(ppm).unwrap(),
                },
                input_tokens: 50,
                s2_selection_reason: None,
                s2_propensity_ppm: None,
            });
            cases.push(case);
        }
        for i in 0..40u32 {
            let case = DatasetCase {
                case_id: format!("d-{i:03}"),
                split: "calibration".into(),
                language: "rust".into(),
                path: "src/lib.rs".into(),
                rule_id: rule.id.clone(),
                label: GroundTruth::Defect,
                state: format!("// defect {i}\nfn d{i}() {{}}"),
            };
            let dig = expected_case_request_digest(&case, rule, ProviderKind::Gemini, &model);
            let ppm = 850_000 + i * 3_500;
            records.push(EvalRecord {
                schema_version: 1,
                case_id: case.case_id.clone(),
                rule_id: rule.id.clone(),
                request_digest: dig,
                provider: ProviderKind::Gemini,
                requested_model: model.clone(),
                reported_model: None,
                model_epoch: 1,
                run_index: 0,
                outcome: EvalObservation::Score {
                    raw_decimal: format!("0.{ppm:06}"),
                    score: Score::try_from_ppm(ppm).unwrap(),
                },
                input_tokens: 50,
                s2_selection_reason: None,
                s2_propensity_ppm: None,
            });
            cases.push(case);
        }

        let cal = mondrian_calibrate_rule(
            rule,
            &cases,
            &records,
            ProviderKind::Gemini,
            &model,
            ScoreRange::GEMINI_DECISION_1,
            0,
            0.01,
            0.05,
        )
        .unwrap();
        assert!(!cal.automation_capped);
        assert_eq!(cal.promoted_severity, Severity::Standard);
        assert!(cal.empirical_fpr.unwrap() <= 0.01);
        assert!(cal.empirical_recall.unwrap() >= 0.99);

        // Now saturate 5% of cleans at Gemini ceiling 0.99 -> must cap automation!
        for rec in records.iter_mut().take(5) {
            rec.outcome = EvalObservation::Score {
                raw_decimal: "0.99".into(),
                score: Score::try_from_ppm(990_000).unwrap(),
            };
        }
        let sat = mondrian_calibrate_rule(
            rule,
            &cases,
            &records,
            ProviderKind::Gemini,
            &model,
            ScoreRange::GEMINI_DECISION_1,
            0,
            0.01,
            0.05,
        )
        .unwrap();
        assert!(sat.automation_capped);
        assert_eq!(sat.flag_at_ppm, None);
        assert_eq!(sat.promoted_severity, Severity::Advisory);
    }

    #[test]
    fn t2_replay_gate_enforces_100_percent_coverage_on_committed_v1_records() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..");
        let dataset: Vec<DatasetCase> =
            load_jsonl(&root.join("eval/datasets/v1/calibration.jsonl")).unwrap();
        let man_text =
            fs::read_to_string(root.join("eval/calibration/v1/calibration.json")).unwrap();
        let manifest: CalibrationManifest = serde_json::from_str(&man_text).unwrap();

        for (provider, model_str, rec_file) in [
            (
                ProviderKind::Gemini,
                "gemini-decision-1",
                "eval/calibration/v1/gemini-decision-1.records.jsonl",
            ),
            (
                ProviderKind::TypeSafe,
                "jev-1.14.0",
                "eval/calibration/v1/jev-1.14.0.records.jsonl",
            ),
        ] {
            let model = ModelPin::try_new(model_str).unwrap();
            let records: Vec<EvalRecord> = load_jsonl(&root.join(rec_file)).unwrap();
            let rep =
                run_t2_coverage_gate(&dataset, &records, &manifest, provider, &model).unwrap();
            assert_eq!(rep.total_expected, 280);
            assert_eq!(
                rep.matched_digests, 280,
                "stale eval records for {model_str}: {:?}",
                rep.stale_cases
            );
            assert!(rep.manifest_rule_digest_matches);
        }

        // Mutating one case's state invalidates its request_digest and drops coverage below 100%.
        let mut stale_dataset = dataset;
        stale_dataset[0].state.push_str("\n// prompt-drift");
        let gemini = ModelPin::try_new("gemini-decision-1").unwrap();
        let gemini_recs: Vec<EvalRecord> =
            load_jsonl(&root.join("eval/calibration/v1/gemini-decision-1.records.jsonl")).unwrap();
        let stale_rep = run_t2_coverage_gate(
            &stale_dataset,
            &gemini_recs,
            &manifest,
            ProviderKind::Gemini,
            &gemini,
        )
        .unwrap();
        assert_eq!(stale_rep.matched_digests, 279);
        assert_eq!(stale_rep.stale_cases.len(), 1);
    }

    #[test]
    fn canary_drift_detects_score_shift_and_model_version_change() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..");
        let base: Vec<EvalRecord> =
            load_jsonl(&root.join("eval/canary/v1/gemini-decision-1.baseline.records.jsonl"))
                .unwrap();
        assert_eq!(base.len(), 32);

        let band = GateBand::new(
            Some(Score::try_from_ppm(790_846).unwrap()),
            Some(Score::try_from_ppm(837_115).unwrap()),
            PpmDelta::ZERO,
            ScoreRange::GEMINI_DECISION_1,
        )
        .unwrap();
        let mut bands = BTreeMap::new();
        bands.insert("comment/contradicts-code".to_string(), band);

        let clean = evaluate_canary_drift(&base, &base, &bands, 50_000, 0).unwrap();
        assert!(!clean.drift_detected);
        assert_eq!(clean.matched, 32);
        assert_eq!(clean.max_abs_delta_ppm, 0);

        // Simulate silent score drift on case 0.
        let mut drifted = base.clone();
        drifted[0].outcome = EvalObservation::Score {
            raw_decimal: "0.01".into(),
            score: Score::try_from_ppm(10_000).unwrap(),
        };
        let rep = evaluate_canary_drift(&base, &drifted, &bands, 50_000, 0).unwrap();
        assert!(rep.drift_detected);
        assert!(rep.max_abs_delta_ppm > 50_000);
        assert!(rep.boundary_flips >= 1);
    }
}

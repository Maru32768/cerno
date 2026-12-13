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
use cerno::rules::{RuleSpec, builtin_comment_rules, format_subject_state};
use cerno_extract::{Language, extract_file};
use cerno_kernel::authority::{Authority, BudgetState, ModelGrant, ProviderKind};
use cerno_kernel::gate::{
    Cause, DefectCause, GateBand, Judgment, Severity, UnitOutcome, evaluate_gate,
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
    pub unsupported_total: u64,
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
    pub scored_digests: u64,
    pub coverage: f64,
    pub manifest_rule_digest_matches: bool,
    pub stale_cases: Vec<String>,
    pub failed_cases: Vec<String>,
    pub per_rule_metrics: BTreeMap<String, ConfusionMetrics>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DriftReport {
    pub baseline_count: u64,
    pub candidate_count: u64,
    pub matched: u64,
    pub missing_cases: Vec<String>,
    pub extra_cases: Vec<String>,
    pub request_mismatches: Vec<String>,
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
/// Unsupported language tags count toward both `total` and `failed` so typos never inflate accuracy.
pub fn evaluate_anchoring(cases: &[AnchoringCase]) -> AnchoringReport {
    let mut rust_total = 0u64;
    let mut rust_passed = 0u64;
    let mut ts_total = 0u64;
    let mut ts_passed = 0u64;
    let mut unsupported_total = 0u64;
    let mut failures = Vec::new();

    for c in cases {
        let Some(lang) = parse_lang(&c.language) else {
            unsupported_total += 1;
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

    let total = rust_total + ts_total + unsupported_total;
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
        unsupported_total,
        failures,
    }
}

/// Extracts the single live `CommentSubject` from a dataset case using `cerno-extract` and
/// formats the canonical System 1 state payload via `format_subject_state`.
/// Coupling both live recording and T2 digest computation through `extract_file` ensures any
/// change to extraction, anchoring, context digest, or state assembly invalidates stale records.
pub fn extract_case_live_state(case: &DatasetCase) -> Result<(String, Digest256), String> {
    let lang = parse_lang(&case.language)
        .ok_or_else(|| format!("{}: unsupported language {}", case.case_id, case.language))?;
    let rel_path = RepoRelPath::try_new(case.path.as_str())
        .map_err(|_| format!("{}: invalid path {}", case.case_id, case.path))?;
    let ext = extract_file(&rel_path, case.state.as_bytes(), lang)
        .map_err(|e| format!("{}: extract_file failed: {e}", case.case_id))?;
    if ext.has_syntax_errors {
        return Err(format!("{}: syntax error in dataset case", case.case_id));
    }
    if ext.subjects.len() != 1 {
        return Err(format!(
            "{}: expected exactly 1 extracted subject, got {}",
            case.case_id,
            ext.subjects.len()
        ));
    }
    let subj = &ext.subjects[0];
    let live_state = format_subject_state(&subj.normalized_comment, &subj.normalized_anchor);
    Ok((live_state, subj.context_digest))
}

pub fn expected_case_request_digest(
    case: &DatasetCase,
    rule: &RuleSpec,
    provider: ProviderKind,
    model: &ModelPin,
) -> Result<(String, Digest256), String> {
    let (live_state, context_digest) = extract_case_live_state(case)?;
    let instructions = rule.format_instructions();
    let context_layer = format!("adjacent:{}", context_digest.to_hex());
    let digest = compute_eval_request_digest(&EvalRequestKey {
        provider,
        model,
        model_epoch: 1,
        rule_id: &rule.id,
        rule_digest: rule.rule_digest,
        context_layer: &context_layer,
        state: &live_state,
        question: &instructions,
    });
    Ok((live_state, digest))
}

fn builtin_rules_by_id() -> Result<BTreeMap<String, RuleSpec>, String> {
    let rules = builtin_comment_rules().map_err(|e| e.to_string())?;
    let mut map = BTreeMap::new();
    for r in rules {
        map.insert(r.id.as_str().to_string(), r);
    }
    Ok(map)
}

pub type ManifestBandKey = (ProviderKind, ModelPin, RuleId);
pub type ManifestBandMap = BTreeMap<ManifestBandKey, (String, GateBand)>;

/// Validates schema and key uniqueness of a `CalibrationManifest`, returning bands keyed by
/// `(provider, model, rule_id)` so multi-model manifests never overwrite one model with another.
pub fn parse_manifest_bands(manifest: &CalibrationManifest) -> Result<ManifestBandMap, String> {
    if manifest.schema != "cerno.calibration.v1" {
        return Err(format!("unknown calibration schema '{}'", manifest.schema));
    }
    let mut out = BTreeMap::new();
    for entry in &manifest.rules {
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
        let key = (entry.provider, entry.model.clone(), entry.rule_id.clone());
        if out
            .insert(key, (entry.rule_digest_hex.clone(), band))
            .is_some()
        {
            return Err(format!(
                "duplicate calibration manifest entry for ({:?}, {}, {})",
                entry.provider,
                entry.model.as_str(),
                entry.rule_id.as_str()
            ));
        }
    }
    Ok(out)
}

/// Computes Mondrian split-conformal thresholds (`flag_at` from clean quantile, `pass_below` from
/// defect quantile) with strict tie handling and ceiling-saturation guarding.
///
/// Because `evaluate_gate` triggers `Flag` on closed `score >= flag_at_eff`, finite-sample
/// split-conformal coverage under arbitrary ties requires `flag_at = q_clean + 1` (strictly above
/// the clean quantile `s_{(k_hi)}`). If `q_clean >= ceil`, no reachable score exceeds the quantile,
/// so automated `Flag` is explicitly capped (`flag_at_ppm = None`, `automation_capped = true`).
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
        let (_, expected_digest) = expected_case_request_digest(c, rule, provider, model)?;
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
            EvalObservation::Failed { cause } => {
                return Err(format!(
                    "cannot calibrate on failed observation for case_id '{}': {:?}",
                    c.case_id, cause
                ));
            }
        }
    }

    if clean_scores.is_empty() || defect_scores.is_empty() {
        return Err(format!(
            "insufficient scored samples for {}: clean={}, defect={}",
            rule.id.as_str(),
            clean_scores.len(),
            defect_scores.len()
        ));
    }

    clean_scores.sort_unstable();
    defect_scores.sort_unstable();

    let n_c = clean_scores.len();
    let n_d = defect_scores.len();
    let ceil_ppm = score_range.ceil().ppm();
    let floor_ppm = score_range.floor().ppm();

    let clean_at_ceil = clean_scores.iter().filter(|&&s| s >= ceil_ppm).count();
    let ceiling_clean_contamination = clean_at_ceil as f64 / n_c as f64;

    // Mondrian upper quantile: k_hi = ceil((n_c + 1) * (1 - alpha_clean)).
    // Strict `q_clean + 1` ensures `score >= flag_at` <=> `score > s_{(k_hi)}`, preserving
    // `P(Flag | Clean) <= alpha_clean` even under arbitrary score ties.
    let k_hi = (((n_c + 1) as f64) * (1.0 - alpha_clean)).ceil() as usize;
    let mut raw_flag_at: Option<u32> = if k_hi == 0 || k_hi > n_c {
        None
    } else {
        let q_clean = clean_scores[k_hi - 1];
        if q_clean >= ceil_ppm {
            None
        } else {
            Some(q_clean.saturating_add(1))
        }
    };

    // Mondrian lower quantile: k_lo = floor((n_d + 1) * alpha_defect).
    // `evaluate_gate` already uses strict `< pass_below_eff`, so ties at `d_{(k_lo)}` escalate.
    let k_lo = (((n_d + 1) as f64) * alpha_defect).floor() as usize;
    let mut raw_pass_below: Option<u32> = if k_lo == 0 || k_lo > n_d {
        None
    } else {
        let cand = defect_scores[k_lo - 1];
        if cand.saturating_sub(wobble_ppm) > floor_ppm {
            Some(cand)
        } else {
            None
        }
    };

    // Strict separation (`pass_below_max > flag_at_min`): pick the maximum-margin midpoint inside
    // `[flag_at_min, pass_below_max]`, which satisfies BOTH `score >= mid > q_clean` (FPR <= alpha_c)
    // AND `score < mid <= d_{(k_lo)}` (FNR <= alpha_d).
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

/// Runs the T2 100% Replay Coverage Gate (`D-T4`): verifies every case extracts cleanly through
/// `cerno-extract`, matches its live `request_digest` with a non-failed `Score` observation,
/// and matches every `rule_digest` in the validated `CalibrationManifest`.
pub fn run_t2_coverage_gate(
    cases: &[DatasetCase],
    records: &[EvalRecord],
    manifest: &CalibrationManifest,
    provider: ProviderKind,
    model: &ModelPin,
) -> Result<T2CoverageReport, String> {
    let rules_map = builtin_rules_by_id()?;
    let manifest_bands = parse_manifest_bands(manifest)?;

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
    for ((prov, mod_pin, rule_id), (digest_hex, band)) in &manifest_bands {
        if *prov != provider || mod_pin != model {
            continue;
        }
        let Some(live_rule) = rules_map.get(rule_id.as_str()) else {
            manifest_rule_digest_matches = false;
            continue;
        };
        if *digest_hex != live_rule.rule_digest.to_hex() {
            manifest_rule_digest_matches = false;
        }
        band_by_rule.insert(rule_id.as_str().to_string(), *band);
    }

    let mut total_expected = 0u64;
    let mut matched_digests = 0u64;
    let mut scored_digests = 0u64;
    let mut stale_cases = Vec::new();
    let mut failed_cases = Vec::new();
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
        let (_, expected_digest) = expected_case_request_digest(c, rule, provider, model)?;
        match rec_by_case.get(c.case_id.as_str()) {
            Some(rec) if rec.request_digest == expected_digest => {
                matched_digests += 1;
                match &rec.outcome {
                    EvalObservation::Score { .. } => {
                        scored_digests += 1;
                    }
                    EvalObservation::Failed { cause } => {
                        failed_cases.push(format!("{}: {:?}", c.case_id, cause));
                    }
                }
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
        scored_digests as f64 / total_expected as f64
    };

    Ok(T2CoverageReport {
        provider,
        model: model.clone(),
        total_expected,
        matched_digests,
        scored_digests,
        coverage,
        manifest_rule_digest_matches,
        stale_cases,
        failed_cases,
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
/// Rejects empty inputs, verifies `(provider, requested_model, rule_id, request_digest)` parity,
/// and looks up gate bands strictly by `(provider, requested_model, rule_id)`.
pub fn evaluate_canary_drift(
    baseline: &[EvalRecord],
    candidate: &[EvalRecord],
    band_by_key: &BTreeMap<(ProviderKind, ModelPin, RuleId), GateBand>,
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
    if base_map.is_empty() || cand_map.is_empty() {
        return Err(EvalError::EmptyDataset);
    }

    let mut missing_cases = Vec::new();
    let mut extra_cases = Vec::new();
    let mut request_mismatches = Vec::new();
    let mut deltas: Vec<u32> = Vec::new();
    let mut model_drifted = false;
    let mut boundary_flips = 0u64;

    for &cid in cand_map.keys() {
        if !base_map.contains_key(cid) {
            extra_cases.push(cid.to_string());
        }
    }

    for (cid, b_rec) in &base_map {
        let Some(c_rec) = cand_map.get(cid) else {
            missing_cases.push((*cid).to_string());
            continue;
        };
        if b_rec.provider != c_rec.provider
            || b_rec.requested_model != c_rec.requested_model
            || b_rec.rule_id != c_rec.rule_id
            || b_rec.request_digest != c_rec.request_digest
        {
            request_mismatches.push((*cid).to_string());
            continue;
        }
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
                deltas.push(1_000_000);
            }
        }
        let key = (
            b_rec.provider,
            b_rec.requested_model.clone(),
            b_rec.rule_id.clone(),
        );
        if let Some(band) = band_by_key.get(&key)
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
        || !extra_cases.is_empty()
        || !request_mismatches.is_empty()
        || model_drifted
        || max_abs_delta_ppm > max_delta_threshold_ppm
        || boundary_flips > max_flips_threshold;

    Ok(DriftReport {
        baseline_count: base_map.len() as u64,
        candidate_count: cand_map.len() as u64,
        matched,
        missing_cases,
        extra_cases,
        request_mismatches,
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
    /// Out-of-repo user `Authority` resolved via `cerno::trust::resolve_user_trust` and
    /// monotonically narrowed by CLI ceilings (ADR-0004 §2 / ADR-0005 §5).
    pub authority: Authority,
    pub grant: ModelGrant,
    pub concurrency: usize,
    pub api_key: Secret,
}

/// Records live System 1 evaluations for a `DatasetCase` JSONL file using `cerno-extract`,
/// current compiled rules, and an already-authorized out-of-repo `Authority`.
pub fn record_dataset_live(
    cases: &[DatasetCase],
    out_path: Option<&Path>,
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

    let shared_budget = Mutex::new(BudgetState::new());
    let next_idx = AtomicUsize::new(0);
    let results: Mutex<BTreeMap<usize, EvalRecord>> = Mutex::new(BTreeMap::new());

    enum Adapter {
        Gemini(GeminiDecisionAdapter),
        TypeSafe(SystemOneAdapter),
    }

    let provider = cfg.grant.provider();
    let model = cfg.grant.model().clone();
    let adapter = match provider {
        ProviderKind::Gemini => Adapter::Gemini(GeminiDecisionAdapter::production(cfg.api_key)),
        ProviderKind::TypeSafe => Adapter::TypeSafe(SystemOneAdapter::typesafe(cfg.api_key)),
        _ => return Err("only Gemini and TypeSafe live recording are supported".to_string()),
    };

    let workers = cfg.concurrency.clamp(1, 12).min(cases.len().max(1));
    let rate_micro = match provider {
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
                    let Ok((live_state, req_digest)) =
                        expected_case_request_digest(case, rule, provider, &model)
                    else {
                        if let Ok(mut g) = results.lock() {
                            g.insert(
                                idx,
                                EvalRecord {
                                    schema_version: 1,
                                    case_id: case.case_id.clone(),
                                    rule_id: rule.id.clone(),
                                    request_digest: Digest256::from_parts(
                                        "invalid",
                                        &[case.case_id.as_bytes()],
                                    ),
                                    provider,
                                    requested_model: model.clone(),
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
                    let instructions = rule.format_instructions();
                    let path_denied = is_denied_secret_path(&case.path);
                    let has_secret = contains_suspected_secret(&live_state);

                    let wire_qid = rule.wire_question_id();
                    let mut qs = BTreeMap::new();
                    qs.insert(wire_qid.clone(), instructions);

                    let body_res = match &adapter {
                        Adapter::Gemini(_) => build_gemini_request_body(&model, &live_state, &qs),
                        Adapter::TypeSafe(_) => {
                            build_systemone_request_body(&model, &live_state, &qs)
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
                                    provider,
                                    requested_model: model.clone(),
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
                        cfg.authority.permit(
                            &cfg.grant,
                            body,
                            path_denied,
                            has_secret,
                            est_micro,
                            &mut bg,
                        )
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
                                            cfg.authority.permit(
                                                &cfg.grant,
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
                                provider,
                                requested_model: model.clone(),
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

    if ordered.len() != cases.len() {
        return Err(format!(
            "recorded {} of {} cases",
            ordered.len(),
            cases.len()
        ));
    }

    if let Some(dest) = out_path {
        if let Some(parent) = dest.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let file = File::create(dest).map_err(|e| e.to_string())?;
        let mut writer = BufWriter::new(file);
        for rec in &ordered {
            let line = serde_json::to_string(rec).map_err(|e| e.to_string())?;
            writeln!(writer, "{line}").map_err(|e| e.to_string())?;
        }
        writer.flush().map_err(|e| e.to_string())?;
    }

    Ok(ordered)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::load_jsonl;
    use cerno_kernel::gate::TransientCause;
    use std::path::PathBuf;

    #[test]
    fn all_v1_calibration_and_canary_cases_extract_cleanly_through_cerno_extract() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..");
        for rel in [
            "eval/datasets/v1/calibration.jsonl",
            "eval/canary/v1/canary.jsonl",
        ] {
            let cases: Vec<DatasetCase> = load_jsonl(&root.join(rel)).unwrap();
            let mut errs = Vec::new();
            for c in &cases {
                if let Err(e) = extract_case_live_state(c) {
                    errs.push(e);
                }
            }
            assert!(
                errs.is_empty(),
                "{rel} had {} extraction errors: {:?}",
                errs.len(),
                errs
            );
        }
    }

    #[test]
    fn anchoring_benchmark_achieves_at_least_95_percent_and_counts_unsupported_languages() {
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
        assert!(report.rust_accuracy >= 0.95);
        assert!(report.typescript_accuracy >= 0.95);
        assert_eq!(report.unsupported_total, 0);

        // An unsupported language must count in `total` and `failed`, lowering `accuracy`.
        let mut with_bad = cases;
        with_bad.push(AnchoringCase {
            case_id: "bad-lang".into(),
            language: "cobol".into(),
            path: "src/a.cbl".into(),
            comment_line: 1,
            expected_owner_symbol: "x".into(),
            expected_anchor_contains: "x".into(),
            source: "".into(),
        });
        let bad_rep = evaluate_anchoring(&with_bad);
        assert_eq!(bad_rep.total, 41);
        assert_eq!(bad_rep.failed, 1);
        assert_eq!(bad_rep.unsupported_total, 1);
        assert!(bad_rep.accuracy < 1.0);
    }

    #[test]
    fn mondrian_calibration_enforces_strict_upper_quantile_on_ties_and_rejects_failures() {
        let rules = builtin_comment_rules().unwrap();
        let rule = &rules[0];
        let model = ModelPin::try_new("gemini-decision-1").unwrap();

        let mut cases = Vec::new();
        let mut records = Vec::new();
        // 100 cleans: 99 low at 0.05, 1 high at 0.80; 40 defects at 0.70..0.95.
        for i in 0..100u32 {
            let case = DatasetCase {
                case_id: format!("c-{i:03}"),
                split: "calibration".into(),
                language: "rust".into(),
                path: "src/lib.rs".into(),
                rule_id: rule.id.clone(),
                label: GroundTruth::Clean,
                state: format!("/// Clean doc {i}.\npub fn f{i}() {{}}"),
            };
            let (_, dig) =
                expected_case_request_digest(&case, rule, ProviderKind::Gemini, &model).unwrap();
            let ppm = if i == 99 {
                800_000
            } else {
                50_000
            };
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
                state: format!("/// Defect doc {i}.\npub fn d{i}() {{}}"),
            };
            let (_, dig) =
                expected_case_request_digest(&case, rule, ProviderKind::Gemini, &model).unwrap();
            let ppm = 700_000 + i * 6_000;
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

        // Strict conformal upper bound must be `800_000 + 1 = 800_001` so a tied clean at 800_000 is NOT flagged!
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
        assert_eq!(cal.flag_at_ppm, Some(800_001));
        assert_eq!(cal.empirical_fpr, Some(0.0));

        // Putting even 1 clean at Gemini ceiling 0.99 caps automated Flag (`flag_at = None`).
        records[99].outcome = EvalObservation::Score {
            raw_decimal: "0.99".into(),
            score: Score::try_from_ppm(990_000).unwrap(),
        };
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

        // Any failed observation must fail calibration outright.
        records[0].outcome = EvalObservation::Failed {
            cause: Cause::Transient(TransientCause::Offline),
        };
        assert!(
            mondrian_calibrate_rule(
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
            .is_err()
        );
    }

    #[test]
    fn t2_replay_gate_enforces_100_percent_scored_coverage_on_committed_v1_records() {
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
                rep.scored_digests, 280,
                "stale or failed eval records for {model_str}: stale={:?}, failed={:?}",
                rep.stale_cases, rep.failed_cases
            );
            assert!(rep.failed_cases.is_empty());
            assert!(rep.manifest_rule_digest_matches);
        }

        // Turning one observation into `Failed` keeps digest match but drops `scored_digests` < 280.
        let gemini = ModelPin::try_new("gemini-decision-1").unwrap();
        let mut failed_recs: Vec<EvalRecord> =
            load_jsonl(&root.join("eval/calibration/v1/gemini-decision-1.records.jsonl")).unwrap();
        failed_recs[0].outcome = EvalObservation::Failed {
            cause: Cause::Transient(TransientCause::Unreachable),
        };
        let fail_rep = run_t2_coverage_gate(
            &dataset,
            &failed_recs,
            &manifest,
            ProviderKind::Gemini,
            &gemini,
        )
        .unwrap();
        assert_eq!(fail_rep.scored_digests, 279);
        assert_eq!(fail_rep.failed_cases.len(), 1);
    }

    #[test]
    fn canary_drift_rejects_empty_and_mismatched_requests_and_uses_model_specific_bands() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..");
        let base: Vec<EvalRecord> =
            load_jsonl(&root.join("eval/canary/v1/gemini-decision-1.baseline.records.jsonl"))
                .unwrap();
        assert_eq!(base.len(), 32);

        let man_text =
            fs::read_to_string(root.join("eval/calibration/v1/calibration.json")).unwrap();
        let manifest: CalibrationManifest = serde_json::from_str(&man_text).unwrap();
        let bands: BTreeMap<_, _> = parse_manifest_bands(&manifest)
            .unwrap()
            .into_iter()
            .map(|(k, (_, b))| (k, b))
            .collect();

        // Empty baseline must fail with EmptyDataset.
        assert!(matches!(
            evaluate_canary_drift(&[], &base, &bands, 50_000, 0),
            Err(EvalError::EmptyDataset)
        ));

        let clean = evaluate_canary_drift(&base, &base, &bands, 50_000, 0).unwrap();
        assert!(!clean.drift_detected);
        assert_eq!(clean.matched, 32);

        // Request digest mismatch must trigger drift even if scores match.
        let mut wrong_req = base.clone();
        wrong_req[0].request_digest = Digest256::from_parts("other", &[b"x"]);
        let mis = evaluate_canary_drift(&base, &wrong_req, &bands, 50_000, 0).unwrap();
        assert!(mis.drift_detected);
        assert_eq!(mis.request_mismatches.len(), 1);

        // Verify Gemini band (not Jev band!) detects a small score shift across Gemini's flag boundary.
        let mut boundary_shift = base.clone();
        let gemini_contra_band = bands
            .get(&(
                ProviderKind::Gemini,
                ModelPin::try_new("gemini-decision-1").unwrap(),
                RuleId::try_new("comment/contradicts-code").unwrap(),
            ))
            .unwrap();
        let flag_eff = gemini_contra_band.flag_at_eff().unwrap().ppm();
        // Move a flagged Gemini contradicts-code case just below Gemini's flag_at (delta < 50_000)
        // while staying above Jev's 710_000 flag_at.
        let target_idx = boundary_shift
            .iter()
            .position(|r| {
                r.rule_id.as_str() == "comment/contradicts-code"
                    && matches!(r.outcome, EvalObservation::Score { score, .. } if score.ppm() >= flag_eff && score.ppm() < flag_eff + 45_000)
            })
            .unwrap_or(0);
        let below = flag_eff.saturating_sub(5_000);
        boundary_shift[target_idx].outcome = EvalObservation::Score {
            raw_decimal: format!("0.{below:06}"),
            score: Score::try_from_ppm(below).unwrap(),
        };
        let flip_rep = evaluate_canary_drift(&base, &boundary_shift, &bands, 50_000, 0).unwrap();
        assert!(flip_rep.drift_detected);
        assert!(flip_rep.boundary_flips >= 1);
    }
}

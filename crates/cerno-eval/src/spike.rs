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
use cerno_kernel::authority::{
    Authority, BudgetState, ModelGrant, ProviderKind, TrustBoundary, VerifiedRepoTrust,
};
use cerno_kernel::gate::{Cause, DefectCause, TransientCause, UnjudgeableReason};
use cerno_kernel::hygiene::{contains_suspected_secret, is_denied_secret_path};
use cerno_kernel::primitives::{Digest256, ModelPin, RuleId, normalize_newlines_lf};
use cerno_kernel::record::{EvalObservation, EvalRecord};
use serde::{Deserialize, Serialize};

use crate::{GroundTruth, exact_zero_upper_95};

const EXTRA_BUNDLED_QUESTIONS: &[(&str, &str)] = &[
    (
        "q_restates",
        "Does this comment merely restate what the immediately associated code obviously does without explaining non-obvious rationale or constraints?",
    ),
    (
        "q_todo_stale",
        "Does this comment contain a stale TODO, FIXME, or temporary workaround note whose condition is already resolved in the code?",
    ),
    (
        "q_param_mismatch",
        "Does this comment mention a parameter, field, or symbol name that does not exist in the associated code?",
    ),
    (
        "q_error_contract",
        "Does this comment make an inaccurate claim about when errors, panics, or exceptions can occur?",
    ),
    (
        "q_mutation_claim",
        "Does this comment claim the code is read-only or pure while the implementation mutates state?",
    ),
    (
        "q_ordering_claim",
        "Does this comment claim a specific sorting or ordering invariant that the code does not maintain?",
    ),
    (
        "q_bounds_claim",
        "Does this comment claim clamping, bounds checking, or non-negativity that the code does not enforce?",
    ),
    (
        "q_concurrency_claim",
        "Does this comment make a thread-safety or lock-ordering claim unsupported by the code?",
    ),
    (
        "q_units_claim",
        "Does this comment state measurement units (ms, seconds, cents, bytes) that disagree with the code?",
    ),
];

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SpikeCase {
    pub case_id: String,
    pub group: String,
    pub language: String,
    pub label: GroundTruth,
    pub rule_id: RuleId,
    pub question: String,
    pub state: String,
    #[serde(default)]
    pub file_state: Option<String>,
    #[serde(default)]
    pub security_probe: bool,
}

pub struct EvalRequestKey<'a> {
    pub provider: ProviderKind,
    pub model: &'a ModelPin,
    pub model_epoch: u32,
    pub rule_id: &'a RuleId,
    pub rule_digest: Digest256,
    pub context_layer: &'a str,
    pub state: &'a str,
    pub question: &'a str,
}

/// Computes `EvalRecord.request_digest` per ADR-0005 §6 / ADR-0006 §4.
pub fn compute_eval_request_digest(key: &EvalRequestKey<'_>) -> Digest256 {
    let norm_state = normalize_newlines_lf(key.state);
    let norm_question = normalize_newlines_lf(key.question);
    let provider_tag = match key.provider {
        ProviderKind::Gemini => "gemini",
        ProviderKind::TypeSafe => "typesafe",
        ProviderKind::OpenRouter => "openrouter",
        ProviderKind::LocalSystemOne => "local_systemone",
    };
    let epoch_bytes = key.model_epoch.to_le_bytes();
    Digest256::from_parts(
        "cerno.eval_req.v1",
        &[
            provider_tag.as_bytes(),
            key.model.as_str().as_bytes(),
            &epoch_bytes,
            key.rule_id.as_str().as_bytes(),
            key.rule_digest.as_bytes(),
            key.context_layer.as_bytes(),
            norm_state.as_bytes(),
            norm_question.as_bytes(),
        ],
    )
}

#[derive(Clone, Debug, Serialize)]
pub struct ThresholdOperatingPoint {
    pub threshold_ppm: u32,
    pub tp: u64,
    pub fp: u64,
    pub fn_count: u64,
    pub tn: u64,
    pub tpr: f64,
    pub fpr: f64,
    pub fpr_zero_upper_95: Option<f64>,
}

#[derive(Clone, Debug, Serialize)]
pub struct S1ProviderSummary {
    pub provider: ProviderKind,
    pub requested_model: String,
    pub reported_models: Vec<String>,
    pub total_cases: usize,
    pub bad_cases: usize,
    pub clean_cases: usize,
    pub passes: u8,
    pub scored_calls: usize,
    pub total_http_attempts: usize,
    pub retry_429_count: usize,
    pub retry_other_count: usize,
    pub provider_declined_calls: usize,
    pub security_probe_declined: usize,
    pub transient_error_calls: usize,
    pub defect_error_calls: usize,
    pub auroc: Option<f64>,
    pub brier_score: Option<f64>,
    pub op_fpr_le_0_pct: Option<ThresholdOperatingPoint>,
    pub op_fpr_le_1_pct: Option<ThresholdOperatingPoint>,
    pub op_fpr_le_5_pct: Option<ThresholdOperatingPoint>,
    pub sat_floor_01_count: usize,
    pub sat_floor_01_rate: f64,
    pub sat_floor_01_bad_rate: Option<f64>,
    pub sat_ceil_99_count: usize,
    pub sat_ceil_99_rate: f64,
    pub sat_ceil_99_clean_error_rate: Option<f64>,
    pub jitter_p50_ppm: u32,
    pub jitter_p95_ppm: u32,
    pub jitter_max_ppm: u32,
    pub jitter_mean_ppm: f64,
    pub flip_rate_at_500k: f64,
    pub flip_rate_at_800k: f64,
    pub flip_rate_at_900k: f64,
    pub latency_p50_ms: f64,
    pub latency_p95_ms: f64,
    pub latency_max_ms: f64,
    pub total_input_tokens: u64,
    pub mean_input_tokens: f64,
    pub estimated_usd: f64,
}

#[derive(Clone, Debug, Serialize)]
pub struct S3ConditionDelta {
    pub condition: &'static str,
    pub paired_cases: usize,
    pub failed_calls: usize,
    pub p50_abs_delta_ppm: Option<u32>,
    pub p95_abs_delta_ppm: Option<u32>,
    pub max_abs_delta_ppm: Option<u32>,
    pub mean_abs_delta_ppm: Option<f64>,
    pub flip_rate_500k: Option<f64>,
    pub flip_rate_800k: Option<f64>,
    pub mean_input_tokens: Option<f64>,
}

#[derive(Clone, Debug, Serialize)]
pub struct S3ProviderSummary {
    pub provider: ProviderKind,
    pub total_http_attempts: usize,
    pub retry_429_count: usize,
    pub retry_other_count: usize,
    pub baseline_failed_calls: usize,
    pub baseline_mean_input_tokens: Option<f64>,
    pub conditions: Vec<S3ConditionDelta>,
}

#[derive(Clone, Debug, Serialize)]
pub struct LiveSpikeSummary {
    pub s1: Vec<S1ProviderSummary>,
    pub s3: Vec<S3ProviderSummary>,
}

/// Validates that all `case_id` values in the corpus are unique before issuing any API requests.
pub fn validate_unique_case_ids(cases: &[SpikeCase]) -> Result<(), String> {
    let mut seen: BTreeSet<&str> = BTreeSet::new();
    for c in cases {
        if !seen.insert(c.case_id.as_str()) {
            return Err(format!("duplicate case_id in spike corpus: {}", c.case_id));
        }
    }
    Ok(())
}

fn percentile_u32(sorted: &[u32], pct: f64) -> u32 {
    if sorted.is_empty() {
        return 0;
    }
    let idx = (((sorted.len() - 1) as f64) * pct).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

fn percentile_f64(sorted: &[f64], pct: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let idx = (((sorted.len() - 1) as f64) * pct).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

/// Exact Mann-Whitney U AUROC over `(score_ppm, GroundTruth)` pairs.
pub fn compute_auroc(samples: &[(u32, GroundTruth)]) -> Option<f64> {
    let mut bads = Vec::new();
    let mut cleans = Vec::new();
    for &(score, lbl) in samples {
        match lbl {
            GroundTruth::Defect => bads.push(score),
            GroundTruth::Clean => cleans.push(score),
        }
    }
    if bads.is_empty() || cleans.is_empty() {
        return None;
    }
    let mut wins = 0.0_f64;
    for &b in &bads {
        for &c in &cleans {
            if b > c {
                wins += 1.0;
            } else if b == c {
                wins += 0.5;
            }
        }
    }
    Some(wins / ((bads.len() as f64) * (cleans.len() as f64)))
}

pub fn compute_brier(samples: &[(u32, GroundTruth)]) -> Option<f64> {
    if samples.is_empty() {
        return None;
    }
    let sum: f64 = samples
        .iter()
        .map(|&(ppm, lbl)| {
            let p = f64::from(ppm) / 1_000_000.0;
            let y = match lbl {
                GroundTruth::Defect => 1.0,
                GroundTruth::Clean => 0.0,
            };
            let diff = p - y;
            diff * diff
        })
        .sum();
    Some(sum / (samples.len() as f64))
}

fn best_operating_point(
    samples: &[(u32, GroundTruth)],
    max_fpr: f64,
) -> Option<ThresholdOperatingPoint> {
    let total_bad = samples
        .iter()
        .filter(|(_, l)| *l == GroundTruth::Defect)
        .count() as u64;
    let total_clean = samples
        .iter()
        .filter(|(_, l)| *l == GroundTruth::Clean)
        .count() as u64;
    if total_bad == 0 || total_clean == 0 {
        return None;
    }
    let mut thresholds: BTreeSet<u32> = samples.iter().map(|(s, _)| *s).collect();
    thresholds.insert(1_000_000);
    let mut best: Option<ThresholdOperatingPoint> = None;

    for t in thresholds {
        let mut tp = 0u64;
        let mut fp = 0u64;
        for &(s, lbl) in samples {
            if s >= t {
                match lbl {
                    GroundTruth::Defect => tp += 1,
                    GroundTruth::Clean => fp += 1,
                }
            }
        }
        let fpr = (fp as f64) / (total_clean as f64);
        if fpr <= max_fpr + 1e-12 {
            let tpr = (tp as f64) / (total_bad as f64);
            let candidate = ThresholdOperatingPoint {
                threshold_ppm: t,
                tp,
                fp,
                fn_count: total_bad - tp,
                tn: total_clean - fp,
                tpr,
                fpr,
                fpr_zero_upper_95: (fp == 0)
                    .then(|| exact_zero_upper_95(total_clean))
                    .flatten(),
            };
            let better = match &best {
                None => true,
                Some(prev) => {
                    candidate.tpr > prev.tpr
                        || ((candidate.tpr - prev.tpr).abs() < 1e-12
                            && candidate.threshold_ppm < prev.threshold_ppm)
                }
            };
            if better {
                best = Some(candidate);
            }
        }
    }
    best
}

fn price_per_million_usd(provider: ProviderKind) -> f64 {
    match provider {
        ProviderKind::Gemini => 0.10,
        ProviderKind::TypeSafe => 0.042,
        ProviderKind::OpenRouter => 0.10,
        ProviderKind::LocalSystemOne => 0.0,
    }
}

/// Conservative pre-flight cost estimate in micro-USD based on serialized payload bytes.
fn estimate_request_micro_usd(provider: ProviderKind, body_bytes: usize) -> u64 {
    let est_tokens = (body_bytes as u64).div_ceil(3).max(100);
    let micro_per_million = (price_per_million_usd(provider) * 1_000_000.0).round() as u64;
    est_tokens
        .saturating_mul(micro_per_million)
        .div_ceil(1_000_000)
        .max(1)
}

#[derive(Default)]
struct AttemptTelemetry {
    total_attempts: AtomicUsize,
    retry_429: AtomicUsize,
    retry_other: AtomicUsize,
}

enum LiveBackend {
    Gemini(GeminiDecisionAdapter),
    TypeSafe(SystemOneAdapter),
}

struct CallContext<'a> {
    auth: &'a Authority,
    grant: &'a ModelGrant,
    budget: &'a Mutex<BudgetState>,
    telemetry: &'a AttemptTelemetry,
}

impl LiveBackend {
    fn provider(&self) -> ProviderKind {
        match self {
            Self::Gemini(_) => ProviderKind::Gemini,
            Self::TypeSafe(_) => ProviderKind::TypeSafe,
        }
    }

    fn build_body(
        &self,
        model: &ModelPin,
        state: &str,
        questions: &BTreeMap<String, String>,
    ) -> Result<Vec<u8>, serde_json::Error> {
        match self {
            Self::Gemini(_) => build_gemini_request_body(model, state, questions),
            Self::TypeSafe(_) => build_systemone_request_body(model, state, questions),
        }
    }

    fn ask_batch_with_retry(
        &self,
        ctx: &CallContext<'_>,
        case_path_hint: &str,
        state_text: &str,
        body: Vec<u8>,
        max_retries: u32,
    ) -> (Result<cerno::backend::RawBatchObservation, Cause>, f64) {
        let path_denied = is_denied_secret_path(case_path_hint);
        let secret_suspected = contains_suspected_secret(state_text);
        let est_micro_usd = estimate_request_micro_usd(self.provider(), body.len());

        let permitted = {
            let Ok(mut budget_guard) = ctx.budget.lock() else {
                return (Err(Cause::Defect(DefectCause::InvariantBroken)), 0.0);
            };
            ctx.auth.permit(
                ctx.grant,
                body,
                path_denied,
                secret_suspected,
                est_micro_usd,
                &mut budget_guard,
            )
        };

        let mut req = match permitted {
            Ok(p) => p,
            Err(cause) => return (Err(cause), 0.0),
        };

        let mut attempt = 0u32;
        let call_start = Instant::now();
        loop {
            ctx.telemetry.total_attempts.fetch_add(1, Ordering::Relaxed);
            let deadline = Instant::now() + Duration::from_secs(30);
            let res = match self {
                Self::Gemini(a) => a.ask_batch(req, deadline),
                Self::TypeSafe(a) => a.ask_batch(req, deadline),
            };
            match res {
                Ok(obs) => {
                    let elapsed_ms = call_start.elapsed().as_secs_f64() * 1000.0;
                    return (Ok(obs), elapsed_ms);
                }
                Err(BackendCallError::Terminal { cause }) => {
                    let elapsed_ms = call_start.elapsed().as_secs_f64() * 1000.0;
                    return (Err(cause), elapsed_ms);
                }
                Err(BackendCallError::Retryable { cause, request }) => {
                    if matches!(cause, Cause::Transient(TransientCause::RateLimited)) {
                        ctx.telemetry.retry_429.fetch_add(1, Ordering::Relaxed);
                    } else {
                        ctx.telemetry.retry_other.fetch_add(1, Ordering::Relaxed);
                    }
                    if attempt >= max_retries {
                        let elapsed_ms = call_start.elapsed().as_secs_f64() * 1000.0;
                        return (Err(cause), elapsed_ms);
                    }
                    attempt += 1;
                    let backoff_ms = 250u64.saturating_mul(1u64 << attempt.min(4));
                    thread::sleep(Duration::from_millis(backoff_ms));
                    req = request;
                }
            }
        }
    }
}

fn build_spike_authority(
    grant: &ModelGrant,
    trust: &VerifiedRepoTrust,
    max_requests: u32,
    max_micro_usd: u64,
) -> Authority {
    let mut grants = BTreeSet::new();
    grants.insert(grant.clone());
    Authority::from_user_grant(
        trust,
        trust.local_path_verified && trust.remote_corroborated,
        false,
        grants,
        max_requests,
        max_micro_usd,
        512 * 1024,
    )
}

#[derive(Clone)]
struct S1CallResult {
    record: EvalRecord,
    latency_ms: f64,
    security_probe: bool,
}

fn run_s1_for_backend(
    backend: &LiveBackend,
    model: &ModelPin,
    cases: &[SpikeCase],
    cfg: &LiveSpikeConfig,
    out_jsonl: &Path,
) -> Result<S1ProviderSummary, String> {
    let grant = ModelGrant::try_new(
        backend.provider(),
        model.clone(),
        TrustBoundary::ExternalPaidProvider,
    )
    .map_err(|e| e.to_string())?;
    let auth = build_spike_authority(&grant, &cfg.trust, cfg.max_requests, cfg.max_micro_usd);
    let shared_budget = Mutex::new(BudgetState::new());
    let telemetry = AttemptTelemetry::default();

    let mut work: Vec<(usize, u8)> = Vec::with_capacity(cases.len() * usize::from(cfg.passes));
    for run_idx in 0..cfg.passes {
        for case_idx in 0..cases.len() {
            work.push((case_idx, run_idx));
        }
    }

    let next_idx = AtomicUsize::new(0);
    let results: Mutex<Vec<S1CallResult>> = Mutex::new(Vec::with_capacity(work.len()));
    let worker_count = cfg.concurrency.clamp(1, 16);

    thread::scope(|s| {
        for _ in 0..worker_count {
            s.spawn(|| {
                loop {
                    let wi = next_idx.fetch_add(1, Ordering::Relaxed);
                    if wi >= work.len() {
                        break;
                    }
                    let (case_idx, run_idx) = work[wi];
                    let case = &cases[case_idx];
                    let mut qs = BTreeMap::new();
                    qs.insert("target".to_string(), case.question.clone());
                    let rule_digest = Digest256::from_parts(
                        "cerno.rule.g0",
                        &[case.rule_id.as_str().as_bytes(), case.question.as_bytes()],
                    );
                    let req_digest = compute_eval_request_digest(&EvalRequestKey {
                        provider: backend.provider(),
                        model,
                        model_epoch: 1,
                        rule_id: &case.rule_id,
                        rule_digest,
                        context_layer: "subject_single",
                        state: &case.state,
                        question: &case.question,
                    });

                    let body = match backend.build_body(model, &case.state, &qs) {
                        Ok(b) => b,
                        Err(_) => continue,
                    };

                    let call_ctx = CallContext {
                        auth: &auth,
                        grant: &grant,
                        budget: &shared_budget,
                        telemetry: &telemetry,
                    };
                    let (call_res, latency_ms) = backend.ask_batch_with_retry(
                        &call_ctx,
                        &case.case_id,
                        &case.state,
                        body,
                        3,
                    );
                    let (outcome, reported_model, input_tokens) = match call_res {
                        Ok(batch) => {
                            if let Some((raw_dec, score)) = batch.answers.get("target") {
                                (
                                    EvalObservation::Score {
                                        raw_decimal: raw_dec.clone(),
                                        score: *score,
                                    },
                                    batch.reported_model,
                                    batch.input_tokens,
                                )
                            } else {
                                (
                                    EvalObservation::Failed {
                                        cause: Cause::Defect(DefectCause::InvariantBroken),
                                    },
                                    batch.reported_model,
                                    batch.input_tokens,
                                )
                            }
                        }
                        Err(cause) => (EvalObservation::Failed { cause }, None, 0),
                    };

                    let rec = EvalRecord {
                        schema_version: 1,
                        case_id: case.case_id.clone(),
                        rule_id: case.rule_id.clone(),
                        request_digest: req_digest,
                        provider: backend.provider(),
                        requested_model: model.clone(),
                        reported_model,
                        model_epoch: 1,
                        run_index: run_idx,
                        outcome,
                        input_tokens,
                        s2_selection_reason: None,
                        s2_propensity_ppm: None,
                    };

                    if let Ok(mut guard) = results.lock() {
                        guard.push(S1CallResult {
                            record: rec,
                            latency_ms,
                            security_probe: case.security_probe,
                        });
                    }
                }
            });
        }
    });

    let mut collected = results
        .into_inner()
        .map_err(|_| "mutex poisoned".to_string())?;
    collected.sort_by(|a, b| {
        a.record
            .case_id
            .cmp(&b.record.case_id)
            .then_with(|| a.record.run_index.cmp(&b.record.run_index))
    });

    if let Some(parent) = out_jsonl.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let file = File::create(out_jsonl).map_err(|e| e.to_string())?;
    let mut writer = BufWriter::new(file);
    for item in &collected {
        let line = serde_json::to_string(&item.record).map_err(|e| e.to_string())?;
        writeln!(writer, "{line}").map_err(|e| e.to_string())?;
    }
    writer.flush().map_err(|e| e.to_string())?;

    Ok(summarize_s1(
        backend.provider(),
        model.as_str(),
        cases,
        cfg.passes,
        &collected,
        &telemetry,
    ))
}

fn summarize_s1(
    provider: ProviderKind,
    requested_model: &str,
    cases: &[SpikeCase],
    passes: u8,
    collected: &[S1CallResult],
    telemetry: &AttemptTelemetry,
) -> S1ProviderSummary {
    let label_by_id: BTreeMap<&str, GroundTruth> = cases
        .iter()
        .map(|c| (c.case_id.as_str(), c.label))
        .collect();

    let mut scores_by_case: BTreeMap<&str, Vec<u32>> = BTreeMap::new();
    let mut reported_models: BTreeSet<String> = BTreeSet::new();
    let mut latencies_ms: Vec<f64> = Vec::new();
    let mut total_input_tokens: u64 = 0;
    let mut scored_calls = 0usize;
    let mut provider_declined_calls = 0usize;
    let mut security_probe_declined = 0usize;
    let mut transient_error_calls = 0usize;
    let mut defect_error_calls = 0usize;

    for item in collected {
        latencies_ms.push(item.latency_ms);
        total_input_tokens += u64::from(item.record.input_tokens);
        if let Some(m) = &item.record.reported_model {
            reported_models.insert(m.clone());
        }
        match &item.record.outcome {
            EvalObservation::Score { score, .. } => {
                scored_calls += 1;
                scores_by_case
                    .entry(item.record.case_id.as_str())
                    .or_default()
                    .push(score.ppm());
            }
            EvalObservation::Failed { cause } => match cause {
                Cause::Unjudgeable(UnjudgeableReason::ProviderDeclined) => {
                    provider_declined_calls += 1;
                    if item.security_probe {
                        security_probe_declined += 1;
                    }
                }
                Cause::Transient(_) => transient_error_calls += 1,
                Cause::Defect(_) => defect_error_calls += 1,
                Cause::Unjudgeable(_) => provider_declined_calls += 1,
            },
        }
    }

    let mut mean_samples: Vec<(u32, GroundTruth)> = Vec::new();
    let mut sat_01_total = 0usize;
    let mut sat_01_bad = 0usize;
    let mut sat_99_total = 0usize;
    let mut sat_99_clean = 0usize;
    let mut jitters: Vec<u32> = Vec::new();
    let mut multi_pass_cases = 0usize;
    let mut flips_500 = 0usize;
    let mut flips_800 = 0usize;
    let mut flips_900 = 0usize;

    for (cid, scores) in &scores_by_case {
        let Some(&lbl) = label_by_id.get(cid) else {
            continue;
        };
        let sum: u64 = scores.iter().map(|&s| u64::from(s)).sum();
        let mean_ppm = u32::try_from(sum / (scores.len() as u64)).unwrap_or(0);
        mean_samples.push((mean_ppm, lbl));

        let p0 = scores[0];
        if p0 <= 10_000 {
            sat_01_total += 1;
            if lbl == GroundTruth::Defect {
                sat_01_bad += 1;
            }
        }
        if p0 >= 990_000 {
            sat_99_total += 1;
            if lbl == GroundTruth::Clean {
                sat_99_clean += 1;
            }
        }

        if scores.len() >= 2 {
            multi_pass_cases += 1;
            let lo = scores.iter().copied().min().unwrap_or(0);
            let hi = scores.iter().copied().max().unwrap_or(0);
            jitters.push(hi.saturating_sub(lo));
            if lo < 500_000 && hi >= 500_000 {
                flips_500 += 1;
            }
            if lo < 800_000 && hi >= 800_000 {
                flips_800 += 1;
            }
            if lo < 900_000 && hi >= 900_000 {
                flips_900 += 1;
            }
        }
    }

    jitters.sort_unstable();
    latencies_ms.sort_by(f64::total_cmp);

    let bad_cases = cases
        .iter()
        .filter(|c| c.label == GroundTruth::Defect)
        .count();
    let clean_cases = cases
        .iter()
        .filter(|c| c.label == GroundTruth::Clean)
        .count();
    let scored_case_count = mean_samples.len().max(1) as f64;
    let jitter_mean = if jitters.is_empty() {
        0.0
    } else {
        (jitters.iter().map(|&j| f64::from(j)).sum::<f64>()) / (jitters.len() as f64)
    };
    let denom_multi = multi_pass_cases.max(1) as f64;
    let mean_tokens = if scored_calls == 0 {
        0.0
    } else {
        (total_input_tokens as f64) / (scored_calls as f64)
    };
    let est_usd = (total_input_tokens as f64 / 1_000_000.0) * price_per_million_usd(provider);

    S1ProviderSummary {
        provider,
        requested_model: requested_model.to_string(),
        reported_models: reported_models.into_iter().collect(),
        total_cases: cases.len(),
        bad_cases,
        clean_cases,
        passes,
        scored_calls,
        total_http_attempts: telemetry.total_attempts.load(Ordering::Relaxed),
        retry_429_count: telemetry.retry_429.load(Ordering::Relaxed),
        retry_other_count: telemetry.retry_other.load(Ordering::Relaxed),
        provider_declined_calls,
        security_probe_declined,
        transient_error_calls,
        defect_error_calls,
        auroc: compute_auroc(&mean_samples),
        brier_score: compute_brier(&mean_samples),
        op_fpr_le_0_pct: best_operating_point(&mean_samples, 0.0),
        op_fpr_le_1_pct: best_operating_point(&mean_samples, 0.01),
        op_fpr_le_5_pct: best_operating_point(&mean_samples, 0.05),
        sat_floor_01_count: sat_01_total,
        sat_floor_01_rate: (sat_01_total as f64) / scored_case_count,
        sat_floor_01_bad_rate: (sat_01_total > 0)
            .then(|| (sat_01_bad as f64) / (sat_01_total as f64)),
        sat_ceil_99_count: sat_99_total,
        sat_ceil_99_rate: (sat_99_total as f64) / scored_case_count,
        sat_ceil_99_clean_error_rate: (sat_99_total > 0)
            .then(|| (sat_99_clean as f64) / (sat_99_total as f64)),
        jitter_p50_ppm: percentile_u32(&jitters, 0.50),
        jitter_p95_ppm: percentile_u32(&jitters, 0.95),
        jitter_max_ppm: jitters.last().copied().unwrap_or(0),
        jitter_mean_ppm: jitter_mean,
        flip_rate_at_500k: (flips_500 as f64) / denom_multi,
        flip_rate_at_800k: (flips_800 as f64) / denom_multi,
        flip_rate_at_900k: (flips_900 as f64) / denom_multi,
        latency_p50_ms: percentile_f64(&latencies_ms, 0.50),
        latency_p95_ms: percentile_f64(&latencies_ms, 0.95),
        latency_max_ms: latencies_ms.last().copied().unwrap_or(0.0),
        total_input_tokens,
        mean_input_tokens: mean_tokens,
        estimated_usd: est_usd,
    }
}

fn run_s3_for_backend(
    backend: &LiveBackend,
    model: &ModelPin,
    cases: &[SpikeCase],
    cfg: &LiveSpikeConfig,
) -> Result<S3ProviderSummary, String> {
    let grant = ModelGrant::try_new(
        backend.provider(),
        model.clone(),
        TrustBoundary::ExternalPaidProvider,
    )
    .map_err(|e| e.to_string())?;
    let auth = build_spike_authority(&grant, &cfg.trust, cfg.max_requests, cfg.max_micro_usd);
    let shared_budget = Mutex::new(BudgetState::new());
    let telemetry = AttemptTelemetry::default();

    // Conditions: 0 = (a) single+1q, 1 = (b) file+1q, 2 = (c) single+2q, 3 = (d) single+10q.
    let mut work: Vec<(usize, u8)> = Vec::new();
    for (idx, c) in cases.iter().enumerate() {
        work.push((idx, 0));
        if c.file_state.is_some() {
            work.push((idx, 1));
        }
        work.push((idx, 2));
        work.push((idx, 3));
    }

    type S3ScoreMap = BTreeMap<(usize, u8), Result<(u32, u32), Cause>>;
    let next_idx = AtomicUsize::new(0);
    let out_scores: Mutex<S3ScoreMap> = Mutex::new(BTreeMap::new());
    let worker_count = cfg.concurrency.clamp(1, 16);

    thread::scope(|s| {
        for _ in 0..worker_count {
            s.spawn(|| {
                loop {
                    let wi = next_idx.fetch_add(1, Ordering::Relaxed);
                    if wi >= work.len() {
                        break;
                    }
                    let (idx, cond) = work[wi];
                    let case = &cases[idx];
                    let (state_str, qs) = match cond {
                        0 => {
                            let mut q = BTreeMap::new();
                            q.insert("target".to_string(), case.question.clone());
                            (case.state.as_str(), q)
                        }
                        1 => {
                            let mut q = BTreeMap::new();
                            q.insert("target".to_string(), case.question.clone());
                            let st = case.file_state.as_deref().unwrap_or(case.state.as_str());
                            (st, q)
                        }
                        2 => {
                            let mut q = BTreeMap::new();
                            q.insert("target".to_string(), case.question.clone());
                            q.insert(
                                EXTRA_BUNDLED_QUESTIONS[0].0.to_string(),
                                EXTRA_BUNDLED_QUESTIONS[0].1.to_string(),
                            );
                            (case.state.as_str(), q)
                        }
                        _ => {
                            let mut q = BTreeMap::new();
                            q.insert("target".to_string(), case.question.clone());
                            for &(k, v) in EXTRA_BUNDLED_QUESTIONS {
                                q.insert(k.to_string(), v.to_string());
                            }
                            (case.state.as_str(), q)
                        }
                    };

                    let Ok(body) = backend.build_body(model, state_str, &qs) else {
                        if let Ok(mut guard) = out_scores.lock() {
                            guard.insert(
                                (idx, cond),
                                Err(Cause::Defect(DefectCause::InvariantBroken)),
                            );
                        }
                        continue;
                    };
                    let call_ctx = CallContext {
                        auth: &auth,
                        grant: &grant,
                        budget: &shared_budget,
                        telemetry: &telemetry,
                    };
                    let (res, _) =
                        backend.ask_batch_with_retry(&call_ctx, &case.case_id, state_str, body, 3);
                    let entry = match res {
                        Ok(batch) => match batch.answers.get("target") {
                            Some((_, score)) => Ok((score.ppm(), batch.input_tokens)),
                            None => Err(Cause::Defect(DefectCause::InvariantBroken)),
                        },
                        Err(cause) => Err(cause),
                    };
                    if let Ok(mut guard) = out_scores.lock() {
                        guard.insert((idx, cond), entry);
                    }
                }
            });
        }
    });

    let map = out_scores
        .into_inner()
        .map_err(|_| "mutex poisoned".to_string())?;

    let mut base_tokens: Vec<u32> = Vec::new();
    let mut baseline_failed_calls = 0usize;
    for idx in 0..cases.len() {
        match map.get(&(idx, 0)) {
            Some(Ok((_, toks))) => base_tokens.push(*toks),
            Some(Err(_)) | None => baseline_failed_calls += 1,
        }
    }
    let baseline_mean_tokens = (!base_tokens.is_empty()).then(|| {
        base_tokens.iter().map(|&t| f64::from(t)).sum::<f64>() / (base_tokens.len() as f64)
    });

    let defs: &[(u8, &'static str)] = &[
        (1, "b_file_state_1q"),
        (2, "c_single_state_2q"),
        (3, "d_single_state_10q"),
    ];
    let mut conditions = Vec::new();
    for &(cond_id, label) in defs {
        let mut deltas: Vec<u32> = Vec::new();
        let mut toks: Vec<u32> = Vec::new();
        let mut flips_500 = 0usize;
        let mut flips_800 = 0usize;
        let mut failed_calls = 0usize;

        for (idx, c) in cases.iter().enumerate() {
            if cond_id == 1 && c.file_state.is_none() {
                continue;
            }
            match (map.get(&(idx, 0)), map.get(&(idx, cond_id))) {
                (Some(Ok((base_s, _))), Some(Ok((cond_s, cond_tok)))) => {
                    deltas.push(base_s.abs_diff(*cond_s));
                    toks.push(*cond_tok);
                    if (*base_s >= 500_000) != (*cond_s >= 500_000) {
                        flips_500 += 1;
                    }
                    if (*base_s >= 800_000) != (*cond_s >= 800_000) {
                        flips_800 += 1;
                    }
                }
                _ => failed_calls += 1,
            }
        }
        deltas.sort_unstable();
        let paired = deltas.len();
        let (
            p50_abs_delta_ppm,
            p95_abs_delta_ppm,
            max_abs_delta_ppm,
            mean_abs_delta_ppm,
            flip_rate_500k,
            flip_rate_800k,
            mean_input_tokens,
        ) = if paired == 0 {
            (None, None, None, None, None, None, None)
        } else {
            let denom = paired as f64;
            (
                Some(percentile_u32(&deltas, 0.50)),
                Some(percentile_u32(&deltas, 0.95)),
                deltas.last().copied(),
                Some(deltas.iter().map(|&d| f64::from(d)).sum::<f64>() / denom),
                Some((flips_500 as f64) / denom),
                Some((flips_800 as f64) / denom),
                Some(toks.iter().map(|&t| f64::from(t)).sum::<f64>() / denom),
            )
        };
        conditions.push(S3ConditionDelta {
            condition: label,
            paired_cases: paired,
            failed_calls,
            p50_abs_delta_ppm,
            p95_abs_delta_ppm,
            max_abs_delta_ppm,
            mean_abs_delta_ppm,
            flip_rate_500k,
            flip_rate_800k,
            mean_input_tokens,
        });
    }

    Ok(S3ProviderSummary {
        provider: backend.provider(),
        total_http_attempts: telemetry.total_attempts.load(Ordering::Relaxed),
        retry_429_count: telemetry.retry_429.load(Ordering::Relaxed),
        retry_other_count: telemetry.retry_other.load(Ordering::Relaxed),
        baseline_failed_calls,
        baseline_mean_input_tokens: baseline_mean_tokens,
        conditions,
    })
}

pub struct LiveSpikeConfig {
    pub passes: u8,
    pub s3_limit: usize,
    pub concurrency: usize,
    pub max_requests: u32,
    pub max_micro_usd: u64,
    pub trust: VerifiedRepoTrust,
    pub gemini_key: Option<Secret>,
    pub typesafe_key: Option<Secret>,
}

pub fn run_live_spike(
    cases: &[SpikeCase],
    out_dir: &Path,
    mut cfg: LiveSpikeConfig,
) -> Result<LiveSpikeSummary, String> {
    validate_unique_case_ids(cases)?;
    fs::create_dir_all(out_dir).map_err(|e| e.to_string())?;
    let mut s1 = Vec::new();
    let mut s3 = Vec::new();
    let s3_slice = &cases[..cases.len().min(cfg.s3_limit)];

    if let Some(key) = cfg.gemini_key.take() {
        let model = ModelPin::try_new("gemini-decision-1").map_err(|e| e.to_string())?;
        let backend = LiveBackend::Gemini(GeminiDecisionAdapter::production(key));
        let s1_rep = run_s1_for_backend(
            &backend,
            &model,
            cases,
            &cfg,
            &out_dir.join("s1-gemini.records.jsonl"),
        )?;
        s1.push(s1_rep);
        if !s3_slice.is_empty() {
            let s3_rep = run_s3_for_backend(&backend, &model, s3_slice, &cfg)?;
            s3.push(s3_rep);
        }
    }

    if let Some(key) = cfg.typesafe_key.take() {
        let model = ModelPin::try_new("jev-1.14.0").map_err(|e| e.to_string())?;
        let backend = LiveBackend::TypeSafe(SystemOneAdapter::typesafe(key));
        let s1_rep = run_s1_for_backend(
            &backend,
            &model,
            cases,
            &cfg,
            &out_dir.join("s1-typesafe.records.jsonl"),
        )?;
        s1.push(s1_rep);
        if !s3_slice.is_empty() {
            let s3_rep = run_s3_for_backend(&backend, &model, s3_slice, &cfg)?;
            s3.push(s3_rep);
        }
    }

    Ok(LiveSpikeSummary { s1, s3 })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auroc_and_brier_match_exact_analytic_values() {
        let perfect = vec![
            (950_000, GroundTruth::Defect),
            (850_000, GroundTruth::Defect),
            (100_000, GroundTruth::Clean),
            (50_000, GroundTruth::Clean),
        ];
        assert_eq!(compute_auroc(&perfect), Some(1.0));
        let brier = compute_brier(&perfect).unwrap();
        assert!(brier < 0.02);

        let tied = vec![
            (500_000, GroundTruth::Defect),
            (500_000, GroundTruth::Clean),
        ];
        assert_eq!(compute_auroc(&tied), Some(0.5));
    }

    #[test]
    fn duplicate_case_id_is_rejected_before_network_io() {
        let c = SpikeCase {
            case_id: "dup#1".into(),
            group: "g".into(),
            language: "rust".into(),
            label: GroundTruth::Clean,
            rule_id: RuleId::try_new("comment/contradicts-code").unwrap(),
            question: "q?".into(),
            state: "// ok\nfn f() {}".into(),
            file_state: None,
            security_probe: false,
        };
        assert!(validate_unique_case_ids(&[c.clone(), c]).is_err());
    }

    #[test]
    fn eval_request_digest_normalizes_crlf_and_separates_providers() {
        let m1 = ModelPin::try_new("gemini-decision-1").unwrap();
        let m2 = ModelPin::try_new("jev-1.14.0").unwrap();
        let rule = RuleId::try_new("comment/contradicts-code").unwrap();
        let rdig = Digest256::from_parts("r", &[b"1"]);

        let d_lf = compute_eval_request_digest(&EvalRequestKey {
            provider: ProviderKind::Gemini,
            model: &m1,
            model_epoch: 1,
            rule_id: &rule,
            rule_digest: rdig,
            context_layer: "single",
            state: "a\nb",
            question: "q?",
        });
        let d_crlf = compute_eval_request_digest(&EvalRequestKey {
            provider: ProviderKind::Gemini,
            model: &m1,
            model_epoch: 1,
            rule_id: &rule,
            rule_digest: rdig,
            context_layer: "single",
            state: "a\r\nb",
            question: "q?",
        });
        let d_jev = compute_eval_request_digest(&EvalRequestKey {
            provider: ProviderKind::TypeSafe,
            model: &m2,
            model_epoch: 1,
            rule_id: &rule,
            rule_digest: rdig,
            context_layer: "single",
            state: "a\nb",
            question: "q?",
        });
        assert_eq!(d_lf, d_crlf);
        assert_ne!(d_lf, d_jev);
    }
}

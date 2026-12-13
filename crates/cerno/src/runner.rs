use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use cerno_kernel::authority::{Authority, BudgetState, ProviderKind};
use cerno_kernel::gate::{Cause, DefectCause, GateBand, TransientCause};
use cerno_kernel::primitives::{PpmDelta, Score, ScoreRange};
use serde::Serialize;
use thiserror::Error;

#[derive(Copy, Clone, Debug, PartialEq, Eq, Error)]
pub enum RunnerError {
    #[error("invalid calibration gate band for provider")]
    InvalidBand,
    #[error("internal runner synchronization failure")]
    SyncPoisoned,
}

use crate::backend::BackendCallError;
use crate::backend::gemini::{GeminiDecisionAdapter, build_gemini_request_body};
use crate::backend::secret::Secret;
use crate::backend::systemone::{SystemOneAdapter, build_systemone_request_body};
use crate::trust::AuthorizedTarget;

/// Environment snapshot read once at the CLI boundary (`AGENTS.md` / Edition 2024 safe).
#[derive(Default)]
pub struct RuntimeEnv {
    pub home_dir: Option<PathBuf>,
    pub gemini_api_key: Option<Secret>,
    pub typesafe_api_key: Option<Secret>,
}

impl RuntimeEnv {
    pub fn capture_from_process() -> Self {
        let home_dir = std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .map(PathBuf::from);
        let gemini_api_key = std::env::var("GEMINI_API_KEY")
            .ok()
            .and_then(|v| Secret::try_new(v).ok());
        let typesafe_api_key = std::env::var("TYPESAFE_API_KEY")
            .ok()
            .and_then(|v| Secret::try_new(v).ok());
        Self {
            home_dir,
            gemini_api_key,
            typesafe_api_key,
        }
    }
}

/// Per-subject bundled System 1 work item (ADR-0006 §2: 1 subject per request, all rules bundled).
pub struct SubjectWorkItem {
    pub subject_idx: usize,
    pub state_snippet: String,
    pub path_denied: bool,
    pub secret_suspected: bool,
    pub questions: BTreeMap<String, String>,
}

/// Outcome for one subject's bundled System 1 request.
pub type SubjectScoresResult = Result<BTreeMap<String, Score>, Cause>;

/// Operational telemetry for O4 cacheless monitoring (latency & duplicate input rate).
#[derive(Clone, Debug, Default, Serialize)]
pub struct RunMetrics {
    pub live_requests_sent: u64,
    pub live_attempts: u64,
    pub total_input_tokens: u64,
    pub duplicate_input_subjects: u64,
    pub eval_wall_ms: u64,
    pub p50_request_ms: u64,
    pub p95_request_ms: u64,
    pub auth_circuit_tripped: bool,
}

pub struct LiveBatchOutcome {
    pub band: GateBand,
    pub results: BTreeMap<usize, SubjectScoresResult>,
    pub metrics: RunMetrics,
}

/// Constructs the startup-validated provisional `GateBand` for the active provider.
/// Rules remain `Severity::Advisory` until V3 Mondrian conformal calibration & promotion.
pub fn provisional_band_for(provider: ProviderKind) -> Result<GateBand, RunnerError> {
    let lo = Score::try_from_ppm(200_000).map_err(|_| RunnerError::InvalidBand)?;
    let hi = Score::try_from_ppm(850_000).map_err(|_| RunnerError::InvalidBand)?;
    let (wobble_ppm, range) = match provider {
        // G0 empirical: Gemini 0 ppm jitter across 2,247 calls.
        ProviderKind::Gemini => (0, ScoreRange::GEMINI_DECISION_1),
        // G0 empirical: TypeSafe jev-1.14.0 p95 jitter = 70,000 ppm.
        ProviderKind::TypeSafe => (70_000, ScoreRange::SYSTEM_ONE),
        ProviderKind::OpenRouter | ProviderKind::LocalSystemOne => (50_000, ScoreRange::SYSTEM_ONE),
    };
    let wobble = PpmDelta::try_new(wobble_ppm).map_err(|_| RunnerError::InvalidBand)?;
    GateBand::new(Some(lo), Some(hi), wobble, range).map_err(|_| RunnerError::InvalidBand)
}

fn estimate_micro_usd(provider: ProviderKind, body_bytes: usize) -> u64 {
    let rate_micro_per_million: u64 = match provider {
        ProviderKind::Gemini | ProviderKind::OpenRouter => 100_000,
        ProviderKind::TypeSafe => 42_000,
        ProviderKind::LocalSystemOne => 0,
    };
    if rate_micro_per_million == 0 {
        return 0;
    }
    let est_tokens = (body_bytes as u64).div_ceil(3).max(100);
    est_tokens
        .saturating_mul(rate_micro_per_million)
        .div_ceil(1_000_000)
        .max(1)
}

enum ActiveAdapter {
    Gemini(GeminiDecisionAdapter),
    SystemOne(SystemOneAdapter),
}

impl ActiveAdapter {
    fn build_body(
        &self,
        target: &AuthorizedTarget,
        state: &str,
        questions: &BTreeMap<String, String>,
    ) -> Result<Vec<u8>, serde_json::Error> {
        match self {
            Self::Gemini(_) => build_gemini_request_body(target.grant.model(), state, questions),
            Self::SystemOne(_) => {
                build_systemone_request_body(target.grant.model(), state, questions)
            }
        }
    }

    fn ask_batch(
        &self,
        req: cerno_kernel::authority::PermittedRequest,
        deadline: Instant,
    ) -> Result<crate::backend::RawBatchObservation, BackendCallError> {
        match self {
            Self::Gemini(a) => a.ask_batch(req, deadline),
            Self::SystemOne(a) => a.ask_batch(req, deadline),
        }
    }
}

fn build_adapter(
    target: &AuthorizedTarget,
    env: &RuntimeEnv,
    loopback_override: Option<&str>,
) -> Result<ActiveAdapter, Cause> {
    match target.grant.provider() {
        ProviderKind::Gemini => {
            let key = env
                .gemini_api_key
                .as_ref()
                .and_then(|s| Secret::try_new(s.expose_str()).ok())
                .ok_or(Cause::Transient(TransientCause::AuthRejected))?;
            let adapter = match loopback_override {
                Some(url) => GeminiDecisionAdapter::try_loopback_for_test(url.to_string(), key)
                    .ok_or(Cause::Defect(DefectCause::InvariantBroken))?,
                None => GeminiDecisionAdapter::production(key),
            };
            Ok(ActiveAdapter::Gemini(adapter))
        }
        ProviderKind::TypeSafe => {
            let key = env
                .typesafe_api_key
                .as_ref()
                .and_then(|s| Secret::try_new(s.expose_str()).ok())
                .ok_or(Cause::Transient(TransientCause::AuthRejected))?;
            let adapter = match loopback_override {
                Some(url) => SystemOneAdapter::try_typesafe_loopback_for_test(url.to_string(), key)
                    .ok_or(Cause::Defect(DefectCause::InvariantBroken))?,
                None => SystemOneAdapter::typesafe(key),
            };
            Ok(ActiveAdapter::SystemOne(adapter))
        }
        ProviderKind::LocalSystemOne => {
            let endpoint = target
                .local_endpoint
                .as_deref()
                .ok_or(Cause::Defect(DefectCause::InvariantBroken))?;
            let adapter = SystemOneAdapter::try_local_loopback(endpoint.to_string())
                .ok_or(Cause::Defect(DefectCause::InvariantBroken))?;
            Ok(ActiveAdapter::SystemOne(adapter))
        }
        ProviderKind::OpenRouter => Err(Cause::Transient(TransientCause::Offline)),
    }
}

fn percentile_u64(sorted: &[u64], pct: f64) -> u64 {
    if sorted.is_empty() {
        return 0;
    }
    let idx = (((sorted.len() - 1) as f64) * pct).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

pub struct LiveExecutionParams<'a> {
    pub authority: &'a Authority,
    pub target: &'a AuthorizedTarget,
    pub env: &'a RuntimeEnv,
    pub loopback_override: Option<&'a str>,
    pub concurrency: usize,
    pub max_retries: u32,
    pub deadline: Instant,
    pub duplicate_input_subjects: u64,
}

/// Evaluates all unresolved subjects in parallel with synchronous worker threads, cumulative
/// budget enforcement, and a 401/403 fail-fast circuit breaker.
pub fn execute_live_batch(
    work_items: &[SubjectWorkItem],
    params: &LiveExecutionParams<'_>,
) -> Result<LiveBatchOutcome, RunnerError> {
    let band = provisional_band_for(params.target.grant.provider())?;
    let phase_start = Instant::now();

    if work_items.is_empty() {
        return Ok(LiveBatchOutcome {
            band,
            results: BTreeMap::new(),
            metrics: RunMetrics {
                duplicate_input_subjects: params.duplicate_input_subjects,
                ..RunMetrics::default()
            },
        });
    }

    let adapter = match build_adapter(params.target, params.env, params.loopback_override) {
        Ok(a) => a,
        Err(cause) => {
            let mut results = BTreeMap::new();
            let mut budget = BudgetState::new();
            for item in work_items {
                // Still run Authority::permit so DenyGlob / SecretSuspected / Offline are never
                // masked by a missing API key (Core Invariant 8).
                let effective = match params.authority.permit(
                    &params.target.grant,
                    Vec::new(),
                    item.path_denied,
                    item.secret_suspected,
                    0,
                    &mut budget,
                ) {
                    Ok(_) => cause,
                    Err(c) => c,
                };
                results.insert(item.subject_idx, Err(effective));
            }
            return Ok(LiveBatchOutcome {
                band,
                results,
                metrics: RunMetrics {
                    duplicate_input_subjects: params.duplicate_input_subjects,
                    auth_circuit_tripped: matches!(
                        cause,
                        Cause::Transient(TransientCause::AuthRejected)
                    ),
                    eval_wall_ms: u64::try_from(phase_start.elapsed().as_millis())
                        .unwrap_or(u64::MAX),
                    ..RunMetrics::default()
                },
            });
        }
    };

    let shared_budget = Mutex::new(BudgetState::new());
    let auth_circuit_open = AtomicBool::new(false);
    let next_idx = AtomicUsize::new(0);
    let requests_sent = AtomicU64::new(0);
    let attempts_total = AtomicU64::new(0);
    let input_tokens_total = AtomicU64::new(0);
    let latencies_ms: Mutex<Vec<u64>> = Mutex::new(Vec::with_capacity(work_items.len()));
    let results: Mutex<BTreeMap<usize, SubjectScoresResult>> = Mutex::new(BTreeMap::new());

    let workers = params.concurrency.clamp(1, 16).min(work_items.len());
    let max_retries = params.max_retries.min(3);

    thread::scope(|s| {
        for _ in 0..workers {
            s.spawn(|| {
                loop {
                    let wi = next_idx.fetch_add(1, Ordering::Relaxed);
                    if wi >= work_items.len() {
                        break;
                    }
                    let item = &work_items[wi];

                    let body = match adapter.build_body(
                        params.target,
                        &item.state_snippet,
                        &item.questions,
                    ) {
                        Ok(b) => b,
                        Err(_) => {
                            if let Ok(mut g) = results.lock() {
                                g.insert(
                                    item.subject_idx,
                                    Err(Cause::Defect(DefectCause::InvariantBroken)),
                                );
                            }
                            continue;
                        }
                    };

                    let est_micro_usd =
                        estimate_micro_usd(params.target.grant.provider(), body.len());

                    // Always check Authority::permit BEFORE circuit breaker so DenyGlob / SecretSuspected
                    // are classified deterministically even after a 401/403 trip.
                    let permit_res = {
                        let Ok(mut budget_guard) = shared_budget.lock() else {
                            if let Ok(mut g) = results.lock() {
                                g.insert(
                                    item.subject_idx,
                                    Err(Cause::Defect(DefectCause::InvariantBroken)),
                                );
                            }
                            continue;
                        };
                        if auth_circuit_open.load(Ordering::Acquire) {
                            // Still check secret/deny-glob without consuming budget when circuit is open.
                            let mut dry_budget = BudgetState::new();
                            match params.authority.permit(
                                &params.target.grant,
                                Vec::new(),
                                item.path_denied,
                                item.secret_suspected,
                                0,
                                &mut dry_budget,
                            ) {
                                Err(c @ Cause::Unjudgeable(_)) => Err(c),
                                _ => Err(Cause::Transient(TransientCause::AuthRejected)),
                            }
                        } else if Instant::now() >= params.deadline {
                            let mut dry_budget = BudgetState::new();
                            match params.authority.permit(
                                &params.target.grant,
                                Vec::new(),
                                item.path_denied,
                                item.secret_suspected,
                                0,
                                &mut dry_budget,
                            ) {
                                Err(c @ Cause::Unjudgeable(_)) => Err(c),
                                _ => Err(Cause::Transient(TransientCause::DeadlineExceeded)),
                            }
                        } else {
                            params.authority.permit(
                                &params.target.grant,
                                body,
                                item.path_denied,
                                item.secret_suspected,
                                est_micro_usd,
                                &mut budget_guard,
                            )
                        }
                    };

                    let mut req = match permit_res {
                        Ok(p) => p,
                        Err(cause) => {
                            if let Ok(mut g) = results.lock() {
                                g.insert(item.subject_idx, Err(cause));
                            }
                            continue;
                        }
                    };

                    requests_sent.fetch_add(1, Ordering::Relaxed);
                    let req_start = Instant::now();
                    let mut attempt = 0u32;
                    let outcome: SubjectScoresResult = loop {
                        if auth_circuit_open.load(Ordering::Acquire) {
                            break Err(Cause::Transient(TransientCause::AuthRejected));
                        }
                        if Instant::now() >= params.deadline {
                            break Err(Cause::Transient(TransientCause::DeadlineExceeded));
                        }
                        attempts_total.fetch_add(1, Ordering::Relaxed);
                        match adapter.ask_batch(req, params.deadline) {
                            Ok(batch) => {
                                input_tokens_total
                                    .fetch_add(u64::from(batch.input_tokens), Ordering::Relaxed);
                                let scores = batch
                                    .answers
                                    .into_iter()
                                    .map(|(k, (_, score))| (k, score))
                                    .collect();
                                break Ok(scores);
                            }
                            Err(BackendCallError::Terminal { cause }) => {
                                if matches!(cause, Cause::Transient(TransientCause::AuthRejected)) {
                                    auth_circuit_open.store(true, Ordering::Release);
                                }
                                break Err(cause);
                            }
                            Err(BackendCallError::Retryable { cause, request }) => {
                                if attempt >= max_retries
                                    || auth_circuit_open.load(Ordering::Acquire)
                                {
                                    break Err(cause);
                                }
                                attempt += 1;
                                let backoff = Duration::from_millis(200u64 << attempt.min(3));
                                let remaining = params
                                    .deadline
                                    .checked_duration_since(Instant::now())
                                    .unwrap_or(Duration::ZERO);
                                if remaining.is_zero() {
                                    break Err(Cause::Transient(TransientCause::DeadlineExceeded));
                                }
                                thread::sleep(backoff.min(remaining));
                                req = request;
                            }
                        }
                    };

                    let req_ms = u64::try_from(req_start.elapsed().as_millis()).unwrap_or(u64::MAX);
                    if let Ok(mut lg) = latencies_ms.lock() {
                        lg.push(req_ms);
                    }
                    if let Ok(mut g) = results.lock() {
                        g.insert(item.subject_idx, outcome);
                    }
                }
            });
        }
    });

    let mut lats = latencies_ms
        .into_inner()
        .map_err(|_| RunnerError::SyncPoisoned)?;
    lats.sort_unstable();
    let final_results = results
        .into_inner()
        .map_err(|_| RunnerError::SyncPoisoned)?;

    Ok(LiveBatchOutcome {
        band,
        results: final_results,
        metrics: RunMetrics {
            live_requests_sent: requests_sent.load(Ordering::Relaxed),
            live_attempts: attempts_total.load(Ordering::Relaxed),
            total_input_tokens: input_tokens_total.load(Ordering::Relaxed),
            duplicate_input_subjects: params.duplicate_input_subjects,
            eval_wall_ms: u64::try_from(phase_start.elapsed().as_millis()).unwrap_or(u64::MAX),
            p50_request_ms: percentile_u64(&lats, 0.50),
            p95_request_ms: percentile_u64(&lats, 0.95),
            auth_circuit_tripped: auth_circuit_open.load(Ordering::Acquire),
        },
    })
}

use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::panic;
use std::path::PathBuf;
use std::process::{Command, ExitCode, Stdio};
use std::time::Instant;

use cerno::backend::secret::Secret;
use cerno::git::discover_repo_root_and_origin;
use cerno::output::{emit_diag, write_stdout_line};
use cerno::rules::builtin_comment_rules;
use cerno::runner::RuntimeEnv;
use cerno::trust::resolve_user_trust;
use cerno_eval::spike::{LiveSpikeConfig, SpikeCase, run_live_spike};
use cerno_eval::v3::{
    AnchoringCase, CalibrationManifest, DatasetCase, LiveDatasetConfig, evaluate_anchoring,
    evaluate_canary_drift, mondrian_calibrate_rule, parse_manifest_bands, record_dataset_live,
    run_t2_coverage_gate,
};
use cerno_eval::v4::{
    BOOTSTRAP_RESAMPLES, CompareTestInputs, JevLintCaseRecord, TestDatasetCase,
    calibrate_jev_lint_strict_mondrian, compare_frozen_test,
};
use cerno_eval::{EvalLabel, evaluate_replay, load_jsonl};
use cerno_kernel::authority::{ProviderKind, Restrictions, VerifiedRepoTrust};
use cerno_kernel::diag::DiagCode;
use cerno_kernel::exit::ExitStatus;
use cerno_kernel::gate::GateBand;
use cerno_kernel::primitives::{ModelPin, PpmDelta, Score, ScoreRange};
use cerno_kernel::record::EvalRecord;
use clap::{Parser, Subcommand, ValueEnum};
use serde::Serialize;

#[derive(Debug, Parser)]
#[command(
    name = "cerno-eval",
    version,
    about = "Offline evaluation and benchmark harness for cerno"
)]
struct EvalCli {
    #[command(subcommand)]
    command: EvalCommand,
}

#[derive(Copy, Clone, Debug, ValueEnum)]
enum RangePreset {
    Gemini,
    Systemone,
}

#[derive(Copy, Clone, Debug, ValueEnum)]
enum ProviderPreset {
    Gemini,
    Typesafe,
}

impl From<ProviderPreset> for ProviderKind {
    fn from(p: ProviderPreset) -> Self {
        match p {
            ProviderPreset::Gemini => Self::Gemini,
            ProviderPreset::Typesafe => Self::TypeSafe,
        }
    }
}

#[derive(Debug, Subcommand)]
enum EvalCommand {
    /// Re-evaluate recorded observations against labels and thresholds with zero API calls.
    Metrics {
        #[arg(long)]
        records: PathBuf,
        #[arg(long)]
        labels: PathBuf,
        #[arg(long)]
        pass_below: u32,
        #[arg(long)]
        flag_at: u32,
        #[arg(long, default_value_t = 0)]
        wobble: u32,
        #[arg(long, value_enum, default_value_t = RangePreset::Gemini)]
        range: RangePreset,
    },
    /// Measure direct-launch wall-clock startup latency of a cerno binary.
    Bench {
        #[arg(long)]
        bin: PathBuf,
        #[arg(long, default_value_t = 5)]
        warmup: usize,
        #[arg(long, default_value_t = 100)]
        runs: usize,
        #[arg(last = true)]
        args: Vec<String>,
    },
    /// Run G0 live S1/S3 API spike against a labeled JSONL corpus (requires --allow-live-egress and --paid-tier-confirmed).
    LiveSpike {
        #[arg(long)]
        corpus: PathBuf,
        #[arg(long)]
        out_dir: PathBuf,
        #[arg(long, default_value_t = 3)]
        passes: u8,
        #[arg(long, default_value_t = 300)]
        s3_limit: usize,
        #[arg(long, default_value_t = 6)]
        concurrency: usize,
        #[arg(long, default_value_t = 10_000)]
        max_requests: u32,
        #[arg(long, default_value_t = 5_000_000)]
        max_micro_usd: u64,
        #[arg(long)]
        allow_live_egress: bool,
        #[arg(long)]
        paid_tier_confirmed: bool,
    },
    /// Evaluate 2-language (Rust + TS/TSX) comment anchoring accuracy against ground truth.
    AnchoringEval {
        #[arg(long)]
        dataset: PathBuf,
        #[arg(long, default_value_t = 0.95)]
        min_accuracy: f64,
    },
    /// Record live System 1 scores for a DatasetCase JSONL file using out-of-repo authority.toml.
    RecordDataset {
        #[arg(long)]
        dataset: PathBuf,
        #[arg(long)]
        out: PathBuf,
        #[arg(long, value_enum)]
        provider: ProviderPreset,
        #[arg(long)]
        model: String,
        #[arg(long)]
        authority_config: Option<PathBuf>,
        #[arg(long, default_value_t = 6)]
        concurrency: usize,
        #[arg(long)]
        max_requests: Option<u32>,
        #[arg(long)]
        max_micro_usd: Option<u64>,
        #[arg(long)]
        allow_live_egress: bool,
        #[arg(long)]
        paid_tier_confirmed: bool,
    },
    /// Run Mondrian split-conformal calibration over recorded dataset observations.
    Calibrate {
        #[arg(long)]
        dataset: PathBuf,
        #[arg(long)]
        records: PathBuf,
        #[arg(long, value_enum)]
        provider: ProviderPreset,
        #[arg(long)]
        model: String,
        #[arg(long, default_value_t = 0)]
        wobble: u32,
        #[arg(long, default_value_t = 0.01)]
        alpha_clean: f64,
        #[arg(long, default_value_t = 0.05)]
        alpha_defect: f64,
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// Enforce T2 100% Replay Coverage Gate against current compiled rule digests.
    T2Gate {
        #[arg(long)]
        dataset: PathBuf,
        #[arg(long)]
        records: PathBuf,
        #[arg(long)]
        manifest: PathBuf,
        #[arg(long, value_enum)]
        provider: ProviderPreset,
        #[arg(long)]
        model: String,
    },
    /// Detect silent model version drift against a 32-case canary baseline (offline or live).
    Drift {
        #[arg(long)]
        baseline: PathBuf,
        #[arg(long)]
        candidate: Option<PathBuf>,
        #[arg(long)]
        canary: Option<PathBuf>,
        #[arg(long)]
        out: Option<PathBuf>,
        #[arg(long)]
        manifest: Option<PathBuf>,
        #[arg(long)]
        authority_config: Option<PathBuf>,
        #[arg(long, value_enum)]
        provider: Option<ProviderPreset>,
        #[arg(long)]
        model: Option<String>,
        #[arg(long, default_value_t = 50_000)]
        max_delta_ppm: u32,
        #[arg(long, default_value_t = 0)]
        max_flips: u64,
        #[arg(long)]
        allow_live_egress: bool,
        #[arg(long)]
        paid_tier_confirmed: bool,
    },
    /// Fit strict Mondrian alpha_clean cutoff on jev-lint calibration scores (offline).
    CalibrateJevLint {
        #[arg(long)]
        dataset: PathBuf,
        #[arg(long)]
        records: PathBuf,
        #[arg(long, default_value_t = 0.01)]
        alpha_clean: f64,
    },
    /// Run ADR-0008 frozen test statistical comparison against jev-lint v0.10.0 (offline).
    CompareTest {
        #[arg(long)]
        dataset: PathBuf,
        #[arg(long)]
        cerno_primary: PathBuf,
        #[arg(long)]
        cerno_jev: PathBuf,
        #[arg(long)]
        jev_lint: PathBuf,
        #[arg(long)]
        manifest: PathBuf,
        #[arg(long, default_value = "gemini-decision-1")]
        primary_model: String,
        #[arg(long, default_value = "jev-1.14.0")]
        jev_model: String,
        #[arg(long)]
        jev_recal_cutoff_ppm: u32,
        #[arg(long, default_value_t = BOOTSTRAP_RESAMPLES)]
        resamples: usize,
        #[arg(long)]
        out: Option<PathBuf>,
    },
}

#[derive(Serialize)]
struct BenchReport {
    bin: String,
    args: Vec<String>,
    warmup: usize,
    runs: usize,
    min_ms: f64,
    p50_ms: f64,
    p95_ms: f64,
    max_ms: f64,
}

fn run_bench(
    bin: &PathBuf,
    args: &[String],
    warmup: usize,
    runs: usize,
) -> Result<BenchReport, DiagCode> {
    if runs == 0 {
        return Err(DiagCode::ConfigInvalid);
    }
    let effective_args: Vec<String> = if args.is_empty() {
        vec!["--version".to_string()]
    } else {
        args.to_vec()
    };
    for _ in 0..warmup {
        let status = Command::new(bin)
            .args(&effective_args)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map_err(|_| DiagCode::ConfigInvalid)?;
        if !status.success() {
            return Err(DiagCode::ConfigInvalid);
        }
    }

    let mut samples_ms = Vec::with_capacity(runs);
    for _ in 0..runs {
        let start = Instant::now();
        let status = Command::new(bin)
            .args(&effective_args)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map_err(|_| DiagCode::ConfigInvalid)?;
        let elapsed = start.elapsed().as_secs_f64() * 1000.0;
        if !status.success() {
            return Err(DiagCode::ConfigInvalid);
        }
        samples_ms.push(elapsed);
    }

    samples_ms.sort_by(f64::total_cmp);
    let idx = |pct: f64| -> usize {
        let raw = ((samples_ms.len().saturating_sub(1)) as f64 * pct).round() as usize;
        raw.min(samples_ms.len().saturating_sub(1))
    };

    Ok(BenchReport {
        bin: bin.display().to_string(),
        args: effective_args,
        warmup,
        runs,
        min_ms: samples_ms[0],
        p50_ms: samples_ms[idx(0.50)],
        p95_ms: samples_ms[idx(0.95)],
        max_ms: samples_ms[samples_ms.len() - 1],
    })
}

fn run() -> ExitStatus {
    let cli = match EvalCli::try_parse() {
        Ok(c) => c,
        Err(err) => {
            if err.use_stderr() {
                emit_diag(DiagCode::ConfigInvalid);
                return ExitStatus::UsageOrConfig;
            }
            if write_stdout_line(&err.to_string()).is_err() {
                emit_diag(DiagCode::InternalDefect);
                return ExitStatus::Internal;
            }
            return ExitStatus::Ok;
        }
    };

    match cli.command {
        EvalCommand::Metrics {
            records,
            labels,
            pass_below,
            flag_at,
            wobble,
            range,
        } => {
            let range = match range {
                RangePreset::Gemini => ScoreRange::GEMINI_DECISION_1,
                RangePreset::Systemone => ScoreRange::SYSTEM_ONE,
            };
            let (Ok(lo), Ok(hi), Ok(w)) = (
                Score::try_from_ppm(pass_below),
                Score::try_from_ppm(flag_at),
                PpmDelta::try_new(wobble),
            ) else {
                emit_diag(DiagCode::CalibrationBandInvalid);
                return ExitStatus::UsageOrConfig;
            };
            let Ok(band) = GateBand::new(Some(lo), Some(hi), w, range) else {
                emit_diag(DiagCode::CalibrationBandInvalid);
                return ExitStatus::UsageOrConfig;
            };
            let Ok(recs): Result<Vec<EvalRecord>, _> = load_jsonl(&records) else {
                emit_diag(DiagCode::ConfigInvalid);
                return ExitStatus::UsageOrConfig;
            };
            let Ok(lbls): Result<Vec<EvalLabel>, _> = load_jsonl(&labels) else {
                emit_diag(DiagCode::ConfigInvalid);
                return ExitStatus::UsageOrConfig;
            };
            let Ok(metrics) = evaluate_replay(&recs, &lbls, &band) else {
                emit_diag(DiagCode::ConfigInvalid);
                return ExitStatus::UsageOrConfig;
            };
            match serde_json::to_string_pretty(&metrics) {
                Ok(json) if write_stdout_line(&json).is_ok() => ExitStatus::Ok,
                _ => {
                    emit_diag(DiagCode::InternalDefect);
                    ExitStatus::Internal
                }
            }
        }
        EvalCommand::Bench {
            bin,
            warmup,
            runs,
            args,
        } => match run_bench(&bin, &args, warmup, runs) {
            Ok(rep) => match serde_json::to_string_pretty(&rep) {
                Ok(json) if write_stdout_line(&json).is_ok() => ExitStatus::Ok,
                _ => {
                    emit_diag(DiagCode::InternalDefect);
                    ExitStatus::Internal
                }
            },
            Err(code) => {
                emit_diag(code);
                ExitStatus::UsageOrConfig
            }
        },
        EvalCommand::LiveSpike {
            corpus,
            out_dir,
            passes,
            s3_limit,
            concurrency,
            max_requests,
            max_micro_usd,
            allow_live_egress,
            paid_tier_confirmed,
        } => {
            if !allow_live_egress || !paid_tier_confirmed {
                emit_diag(DiagCode::OfflineModeActive);
                return ExitStatus::Incomplete;
            }
            let Ok(canon_corpus) = fs::canonicalize(&corpus) else {
                emit_diag(DiagCode::ConfigInvalid);
                return ExitStatus::UsageOrConfig;
            };
            let Ok(cases): Result<Vec<SpikeCase>, _> = load_jsonl(&canon_corpus) else {
                emit_diag(DiagCode::ConfigInvalid);
                return ExitStatus::UsageOrConfig;
            };
            if cases.is_empty() || passes == 0 {
                emit_diag(DiagCode::ConfigInvalid);
                return ExitStatus::UsageOrConfig;
            }
            let gemini_key = env::var("GEMINI_API_KEY")
                .ok()
                .and_then(|v| Secret::try_new(v).ok());
            let typesafe_key = env::var("TYPESAFE_API_KEY")
                .ok()
                .and_then(|v| Secret::try_new(v).ok());
            if gemini_key.is_none() && typesafe_key.is_none() {
                emit_diag(DiagCode::ProviderCredentialsRejected);
                return ExitStatus::Incomplete;
            }
            let trust = VerifiedRepoTrust {
                repo_label: canon_corpus.display().to_string(),
                local_path_verified: canon_corpus.is_file(),
                remote_corroborated: paid_tier_confirmed,
            };
            let cfg = LiveSpikeConfig {
                passes,
                s3_limit,
                concurrency,
                max_requests,
                max_micro_usd,
                trust,
                gemini_key,
                typesafe_key,
            };
            match run_live_spike(&cases, &out_dir, cfg) {
                Ok(summary) => match serde_json::to_string_pretty(&summary) {
                    Ok(json) if write_stdout_line(&json).is_ok() => ExitStatus::Ok,
                    _ => {
                        emit_diag(DiagCode::InternalDefect);
                        ExitStatus::Internal
                    }
                },
                Err(_) => {
                    emit_diag(DiagCode::ConfigInvalid);
                    ExitStatus::UsageOrConfig
                }
            }
        }
        EvalCommand::AnchoringEval {
            dataset,
            min_accuracy,
        } => {
            let Ok(cases): Result<Vec<AnchoringCase>, _> = load_jsonl(&dataset) else {
                emit_diag(DiagCode::ConfigInvalid);
                return ExitStatus::UsageOrConfig;
            };
            let report = evaluate_anchoring(&cases);
            let ok = report.accuracy >= min_accuracy
                && report.rust_accuracy >= min_accuracy
                && report.typescript_accuracy >= min_accuracy;
            match serde_json::to_string_pretty(&report) {
                Ok(json) if write_stdout_line(&json).is_ok() => {
                    if ok {
                        ExitStatus::Ok
                    } else {
                        ExitStatus::Findings
                    }
                }
                _ => {
                    emit_diag(DiagCode::InternalDefect);
                    ExitStatus::Internal
                }
            }
        }
        EvalCommand::RecordDataset {
            dataset,
            out,
            provider,
            model,
            authority_config,
            concurrency,
            max_requests,
            max_micro_usd,
            allow_live_egress,
            paid_tier_confirmed,
        } => {
            if !allow_live_egress || !paid_tier_confirmed {
                emit_diag(DiagCode::OfflineModeActive);
                return ExitStatus::Incomplete;
            }
            let Ok(canon) = fs::canonicalize(&dataset) else {
                emit_diag(DiagCode::ConfigInvalid);
                return ExitStatus::UsageOrConfig;
            };
            let Ok(cases): Result<Vec<DatasetCase>, _> = load_jsonl(&canon) else {
                emit_diag(DiagCode::ConfigInvalid);
                return ExitStatus::UsageOrConfig;
            };
            let Ok(model_pin) = ModelPin::try_new(model) else {
                emit_diag(DiagCode::ConfigInvalid);
                return ExitStatus::UsageOrConfig;
            };
            let kind: ProviderKind = provider.into();
            let runtime_env = RuntimeEnv::capture_from_process();
            let discover_dir = canon.parent().unwrap_or(&canon);
            let Ok((repo_root, origin_url)) = discover_repo_root_and_origin(discover_dir) else {
                emit_diag(DiagCode::ConfigInvalid);
                return ExitStatus::UsageOrConfig;
            };
            let Ok(resolved) = resolve_user_trust(
                &repo_root,
                origin_url.as_deref(),
                authority_config.as_deref(),
                runtime_env.home_dir.as_deref(),
                Some(kind),
            ) else {
                emit_diag(DiagCode::ConfigInvalid);
                return ExitStatus::UsageOrConfig;
            };
            let Some(active) = resolved
                .active_target
                .filter(|t| t.grant.provider() == kind && *t.grant.model() == model_pin)
            else {
                emit_diag(DiagCode::OfflineModeActive);
                return ExitStatus::Incomplete;
            };
            let authority = resolved.authority.narrowed_by(&Restrictions {
                force_offline: false,
                disable_local_models: true,
                max_requests,
                max_micro_usd,
                max_input_bytes: None,
            });
            if !authority.egress_enabled() {
                emit_diag(DiagCode::OfflineModeActive);
                return ExitStatus::Incomplete;
            }
            let api_key_opt = match kind {
                ProviderKind::Gemini => runtime_env.gemini_api_key,
                ProviderKind::TypeSafe => runtime_env.typesafe_api_key,
                _ => None,
            };
            let Some(api_key) = api_key_opt else {
                emit_diag(DiagCode::ProviderCredentialsRejected);
                return ExitStatus::Incomplete;
            };
            match record_dataset_live(
                &cases,
                Some(&out),
                LiveDatasetConfig {
                    authority,
                    grant: active.grant,
                    concurrency,
                    api_key,
                },
            ) {
                Ok(recs) => {
                    let summary = serde_json::json!({
                        "recorded": recs.len(),
                        "out": out.display().to_string(),
                    });
                    if write_stdout_line(&summary.to_string()).is_ok() {
                        ExitStatus::Ok
                    } else {
                        emit_diag(DiagCode::InternalDefect);
                        ExitStatus::Internal
                    }
                }
                Err(_) => {
                    emit_diag(DiagCode::ConfigInvalid);
                    ExitStatus::UsageOrConfig
                }
            }
        }
        EvalCommand::Calibrate {
            dataset,
            records,
            provider,
            model,
            wobble,
            alpha_clean,
            alpha_defect,
            out,
        } => {
            let Ok(cases): Result<Vec<DatasetCase>, _> = load_jsonl(&dataset) else {
                emit_diag(DiagCode::ConfigInvalid);
                return ExitStatus::UsageOrConfig;
            };
            let Ok(recs): Result<Vec<EvalRecord>, _> = load_jsonl(&records) else {
                emit_diag(DiagCode::ConfigInvalid);
                return ExitStatus::UsageOrConfig;
            };
            let Ok(model_pin) = ModelPin::try_new(model) else {
                emit_diag(DiagCode::ConfigInvalid);
                return ExitStatus::UsageOrConfig;
            };
            let Ok(rules) = builtin_comment_rules() else {
                emit_diag(DiagCode::InternalDefect);
                return ExitStatus::Internal;
            };
            let kind: ProviderKind = provider.into();
            let range = match kind {
                ProviderKind::Gemini => ScoreRange::GEMINI_DECISION_1,
                _ => ScoreRange::SYSTEM_ONE,
            };
            let mut calibrated = Vec::new();
            for rule in &rules {
                let Ok(band) = mondrian_calibrate_rule(
                    rule,
                    &cases,
                    &recs,
                    kind,
                    &model_pin,
                    range,
                    wobble,
                    alpha_clean,
                    alpha_defect,
                ) else {
                    emit_diag(DiagCode::CalibrationBandInvalid);
                    return ExitStatus::UsageOrConfig;
                };
                calibrated.push(band);
            }
            let manifest = CalibrationManifest {
                schema: "cerno.calibration.v1".to_string(),
                dataset_split: cases
                    .first()
                    .map_or_else(|| "calibration".to_string(), |c| c.split.clone()),
                rules: calibrated,
            };
            let Ok(json) = serde_json::to_string_pretty(&manifest) else {
                emit_diag(DiagCode::InternalDefect);
                return ExitStatus::Internal;
            };
            if let Some(out_path) = out {
                if let Some(parent) = out_path.parent()
                    && fs::create_dir_all(parent).is_err()
                {
                    emit_diag(DiagCode::ConfigInvalid);
                    return ExitStatus::UsageOrConfig;
                }
                if fs::write(&out_path, format!("{json}\n")).is_err() {
                    emit_diag(DiagCode::ConfigInvalid);
                    return ExitStatus::UsageOrConfig;
                }
            }
            if write_stdout_line(&json).is_ok() {
                ExitStatus::Ok
            } else {
                emit_diag(DiagCode::InternalDefect);
                ExitStatus::Internal
            }
        }
        EvalCommand::T2Gate {
            dataset,
            records,
            manifest,
            provider,
            model,
        } => {
            let Ok(cases): Result<Vec<DatasetCase>, _> = load_jsonl(&dataset) else {
                emit_diag(DiagCode::ConfigInvalid);
                return ExitStatus::UsageOrConfig;
            };
            let Ok(recs): Result<Vec<EvalRecord>, _> = load_jsonl(&records) else {
                emit_diag(DiagCode::ConfigInvalid);
                return ExitStatus::UsageOrConfig;
            };
            let Ok(man_text) = fs::read_to_string(&manifest) else {
                emit_diag(DiagCode::ConfigInvalid);
                return ExitStatus::UsageOrConfig;
            };
            let Ok(man): Result<CalibrationManifest, _> = serde_json::from_str(&man_text) else {
                emit_diag(DiagCode::ConfigInvalid);
                return ExitStatus::UsageOrConfig;
            };
            let Ok(model_pin) = ModelPin::try_new(model) else {
                emit_diag(DiagCode::ConfigInvalid);
                return ExitStatus::UsageOrConfig;
            };
            let Ok(report) = run_t2_coverage_gate(&cases, &recs, &man, provider.into(), &model_pin)
            else {
                emit_diag(DiagCode::ConfigInvalid);
                return ExitStatus::UsageOrConfig;
            };
            let passed = report.total_expected > 0
                && report.matched_digests == report.total_expected
                && report.scored_digests == report.total_expected
                && report.failed_cases.is_empty()
                && report.manifest_rule_digest_matches;
            match serde_json::to_string_pretty(&report) {
                Ok(json) if write_stdout_line(&json).is_ok() => {
                    if passed {
                        ExitStatus::Ok
                    } else {
                        ExitStatus::Findings
                    }
                }
                _ => {
                    emit_diag(DiagCode::InternalDefect);
                    ExitStatus::Internal
                }
            }
        }
        EvalCommand::Drift {
            baseline,
            candidate,
            canary,
            out,
            manifest,
            authority_config,
            provider,
            model,
            max_delta_ppm,
            max_flips,
            allow_live_egress,
            paid_tier_confirmed,
        } => {
            let Ok(base_recs): Result<Vec<EvalRecord>, _> = load_jsonl(&baseline) else {
                emit_diag(DiagCode::ConfigInvalid);
                return ExitStatus::UsageOrConfig;
            };
            let cand_recs: Vec<EvalRecord> = if let Some(cand_path) = candidate {
                let Ok(recs) = load_jsonl(&cand_path) else {
                    emit_diag(DiagCode::ConfigInvalid);
                    return ExitStatus::UsageOrConfig;
                };
                recs
            } else if let Some(canary_path) = canary {
                if !allow_live_egress || !paid_tier_confirmed {
                    emit_diag(DiagCode::OfflineModeActive);
                    return ExitStatus::Incomplete;
                }
                let (Some(prov), Some(mod_str)) = (provider, model) else {
                    emit_diag(DiagCode::ConfigInvalid);
                    return ExitStatus::UsageOrConfig;
                };
                let Ok(canon) = fs::canonicalize(&canary_path) else {
                    emit_diag(DiagCode::ConfigInvalid);
                    return ExitStatus::UsageOrConfig;
                };
                let Ok(cases): Result<Vec<DatasetCase>, _> = load_jsonl(&canon) else {
                    emit_diag(DiagCode::ConfigInvalid);
                    return ExitStatus::UsageOrConfig;
                };
                let Ok(model_pin) = ModelPin::try_new(mod_str) else {
                    emit_diag(DiagCode::ConfigInvalid);
                    return ExitStatus::UsageOrConfig;
                };
                let kind: ProviderKind = prov.into();
                let runtime_env = RuntimeEnv::capture_from_process();
                let discover_dir = canon.parent().unwrap_or(&canon);
                let Ok((repo_root, origin_url)) = discover_repo_root_and_origin(discover_dir)
                else {
                    emit_diag(DiagCode::ConfigInvalid);
                    return ExitStatus::UsageOrConfig;
                };
                let Ok(resolved) = resolve_user_trust(
                    &repo_root,
                    origin_url.as_deref(),
                    authority_config.as_deref(),
                    runtime_env.home_dir.as_deref(),
                    Some(kind),
                ) else {
                    emit_diag(DiagCode::ConfigInvalid);
                    return ExitStatus::UsageOrConfig;
                };
                let Some(active) = resolved
                    .active_target
                    .filter(|t| t.grant.provider() == kind && *t.grant.model() == model_pin)
                else {
                    emit_diag(DiagCode::OfflineModeActive);
                    return ExitStatus::Incomplete;
                };
                let authority = resolved.authority.narrowed_by(&Restrictions {
                    force_offline: false,
                    disable_local_models: true,
                    max_requests: Some(128),
                    max_micro_usd: Some(500_000),
                    max_input_bytes: None,
                });
                if !authority.egress_enabled() {
                    emit_diag(DiagCode::OfflineModeActive);
                    return ExitStatus::Incomplete;
                }
                let api_key_opt = match kind {
                    ProviderKind::Gemini => runtime_env.gemini_api_key,
                    ProviderKind::TypeSafe => runtime_env.typesafe_api_key,
                    _ => None,
                };
                let Some(api_key) = api_key_opt else {
                    emit_diag(DiagCode::ProviderCredentialsRejected);
                    return ExitStatus::Incomplete;
                };
                match record_dataset_live(
                    &cases,
                    out.as_deref(),
                    LiveDatasetConfig {
                        authority,
                        grant: active.grant,
                        concurrency: 4,
                        api_key,
                    },
                ) {
                    Ok(r) => r,
                    Err(_) => {
                        emit_diag(DiagCode::ConfigInvalid);
                        return ExitStatus::UsageOrConfig;
                    }
                }
            } else {
                emit_diag(DiagCode::ConfigInvalid);
                return ExitStatus::UsageOrConfig;
            };

            let mut band_by_key = BTreeMap::new();
            if let Some(man_path) = manifest {
                let Ok(man_text) = fs::read_to_string(&man_path) else {
                    emit_diag(DiagCode::ConfigInvalid);
                    return ExitStatus::UsageOrConfig;
                };
                let Ok(man): Result<CalibrationManifest, _> = serde_json::from_str(&man_text)
                else {
                    emit_diag(DiagCode::ConfigInvalid);
                    return ExitStatus::UsageOrConfig;
                };
                let Ok(parsed_bands) = parse_manifest_bands(&man) else {
                    emit_diag(DiagCode::CalibrationBandInvalid);
                    return ExitStatus::UsageOrConfig;
                };
                for (k, (_, b)) in parsed_bands {
                    band_by_key.insert(k, b);
                }
            }

            let Ok(report) = evaluate_canary_drift(
                &base_recs,
                &cand_recs,
                &band_by_key,
                max_delta_ppm,
                max_flips,
            ) else {
                emit_diag(DiagCode::ConfigInvalid);
                return ExitStatus::UsageOrConfig;
            };
            match serde_json::to_string_pretty(&report) {
                Ok(json) if write_stdout_line(&json).is_ok() => {
                    if report.drift_detected {
                        ExitStatus::Findings
                    } else {
                        ExitStatus::Ok
                    }
                }
                _ => {
                    emit_diag(DiagCode::InternalDefect);
                    ExitStatus::Internal
                }
            }
        }
        EvalCommand::CalibrateJevLint {
            dataset,
            records,
            alpha_clean,
        } => {
            let Ok(cases): Result<Vec<DatasetCase>, _> = load_jsonl(&dataset) else {
                emit_diag(DiagCode::ConfigInvalid);
                return ExitStatus::UsageOrConfig;
            };
            let Ok(recs): Result<Vec<JevLintCaseRecord>, _> = load_jsonl(&records) else {
                emit_diag(DiagCode::ConfigInvalid);
                return ExitStatus::UsageOrConfig;
            };
            let Ok(cutoff_ppm) = calibrate_jev_lint_strict_mondrian(&cases, &recs, alpha_clean)
            else {
                emit_diag(DiagCode::CalibrationBandInvalid);
                return ExitStatus::UsageOrConfig;
            };
            let payload = serde_json::json!({
                "alpha_clean": alpha_clean,
                "jev_recal_cutoff_ppm": cutoff_ppm,
            });
            match serde_json::to_string_pretty(&payload) {
                Ok(json) if write_stdout_line(&json).is_ok() => ExitStatus::Ok,
                _ => {
                    emit_diag(DiagCode::InternalDefect);
                    ExitStatus::Internal
                }
            }
        }
        EvalCommand::CompareTest {
            dataset,
            cerno_primary,
            cerno_jev,
            jev_lint,
            manifest,
            primary_model,
            jev_model,
            jev_recal_cutoff_ppm,
            resamples,
            out,
        } => {
            let Ok(cases): Result<Vec<TestDatasetCase>, _> = load_jsonl(&dataset) else {
                emit_diag(DiagCode::ConfigInvalid);
                return ExitStatus::UsageOrConfig;
            };
            let Ok(primary_recs): Result<Vec<EvalRecord>, _> = load_jsonl(&cerno_primary) else {
                emit_diag(DiagCode::ConfigInvalid);
                return ExitStatus::UsageOrConfig;
            };
            let Ok(jev_recs): Result<Vec<EvalRecord>, _> = load_jsonl(&cerno_jev) else {
                emit_diag(DiagCode::ConfigInvalid);
                return ExitStatus::UsageOrConfig;
            };
            let Ok(jl_recs): Result<Vec<JevLintCaseRecord>, _> = load_jsonl(&jev_lint) else {
                emit_diag(DiagCode::ConfigInvalid);
                return ExitStatus::UsageOrConfig;
            };
            let Ok(man_text) = fs::read_to_string(&manifest) else {
                emit_diag(DiagCode::ConfigInvalid);
                return ExitStatus::UsageOrConfig;
            };
            let Ok(man): Result<CalibrationManifest, _> = serde_json::from_str(&man_text) else {
                emit_diag(DiagCode::ConfigInvalid);
                return ExitStatus::UsageOrConfig;
            };
            let (Ok(p_pin), Ok(j_pin)) = (
                ModelPin::try_new(primary_model),
                ModelPin::try_new(jev_model),
            ) else {
                emit_diag(DiagCode::ConfigInvalid);
                return ExitStatus::UsageOrConfig;
            };
            let Ok(report) = compare_frozen_test(&CompareTestInputs {
                cases: &cases,
                cerno_primary_recs: &primary_recs,
                cerno_jev_recs: &jev_recs,
                jev_lint_recs: &jl_recs,
                manifest: &man,
                primary_model: &p_pin,
                jev_model: &j_pin,
                jev_recal_cutoff_ppm,
                resamples,
            }) else {
                emit_diag(DiagCode::ConfigInvalid);
                return ExitStatus::UsageOrConfig;
            };
            let Ok(json) = serde_json::to_string_pretty(&report) else {
                emit_diag(DiagCode::InternalDefect);
                return ExitStatus::Internal;
            };
            if let Some(out_path) = out {
                if let Some(parent) = out_path.parent()
                    && fs::create_dir_all(parent).is_err()
                {
                    emit_diag(DiagCode::ConfigInvalid);
                    return ExitStatus::UsageOrConfig;
                }
                if fs::write(&out_path, format!("{json}\n")).is_err() {
                    emit_diag(DiagCode::ConfigInvalid);
                    return ExitStatus::UsageOrConfig;
                }
            }
            if write_stdout_line(&json).is_ok() {
                ExitStatus::Ok
            } else {
                emit_diag(DiagCode::InternalDefect);
                ExitStatus::Internal
            }
        }
    }
}

fn main() -> ExitCode {
    panic::set_hook(Box::new(|_| {
        emit_diag(DiagCode::InternalPanic);
    }));
    let status = match panic::catch_unwind(run) {
        Ok(s) => s,
        Err(_) => ExitStatus::Internal,
    };
    ExitCode::from(status.code())
}

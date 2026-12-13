use std::env;
use std::fs;
use std::panic;
use std::path::PathBuf;
use std::process::{Command, ExitCode, Stdio};
use std::time::Instant;

use cerno::backend::secret::Secret;
use cerno::output::{emit_diag, write_stdout_line};
use cerno_eval::spike::{LiveSpikeConfig, SpikeCase, run_live_spike};
use cerno_eval::{EvalLabel, evaluate_replay, load_jsonl};
use cerno_kernel::authority::VerifiedRepoTrust;
use cerno_kernel::diag::DiagCode;
use cerno_kernel::exit::ExitStatus;
use cerno_kernel::gate::GateBand;
use cerno_kernel::primitives::{PpmDelta, Score, ScoreRange};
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

use std::env;
use std::panic;
use std::process::ExitCode;

use cerno::check::run_check;
use cerno::cli::{Cli, Command};
use cerno::output::{emit_diag, write_stdout_line};
use cerno::resolve::run_resolve;
use cerno_kernel::authority::Authority;
use cerno_kernel::diag::DiagCode;
use cerno_kernel::exit::ExitStatus;
use clap::Parser;
use serde::Serialize;

#[derive(Serialize)]
struct InfoReport {
    name: &'static str,
    version: &'static str,
    default_offline: bool,
    persistent_s1_cache: bool,
}

fn run() -> ExitStatus {
    let cli = match Cli::try_parse() {
        Ok(c) => c,
        Err(err) => {
            // Let `--help` / `--version` exit 0 cleanly; usage errors exit 2.
            if err.use_stderr() {
                emit_diag(DiagCode::ConfigInvalid);
                return ExitStatus::UsageOrConfig;
            }
            if write_stdout_line(&err.to_string()).is_err() {
                return ExitStatus::Internal;
            }
            return ExitStatus::Ok;
        }
    };

    match cli.command {
        Some(Command::Info) | None => {
            let auth = Authority::offline_default();
            let report = InfoReport {
                name: "cerno",
                version: env!("CARGO_PKG_VERSION"),
                default_offline: !auth.egress_enabled(),
                persistent_s1_cache: false,
            };
            let Ok(json) = serde_json::to_string(&report) else {
                emit_diag(DiagCode::InternalDefect);
                return ExitStatus::Internal;
            };
            if write_stdout_line(&json).is_err() {
                emit_diag(DiagCode::InternalDefect);
                return ExitStatus::Internal;
            }
            ExitStatus::Ok
        }
        Some(Command::Check(args)) => {
            let Some(opts) = args.into_options() else {
                emit_diag(DiagCode::ConfigInvalid);
                return ExitStatus::UsageOrConfig;
            };
            let Ok(cwd) = env::current_dir() else {
                emit_diag(DiagCode::InternalDefect);
                return ExitStatus::Internal;
            };
            let exec = run_check(&cwd, &opts);
            if let Some(code) = exec.diag {
                emit_diag(code);
            }
            if let Some(line) = exec.stdout
                && write_stdout_line(&line).is_err()
            {
                emit_diag(DiagCode::InternalDefect);
                return ExitStatus::Internal;
            }
            exec.status
        }
        Some(Command::Resolve(args)) => {
            let Some(opts) = args.into_options() else {
                emit_diag(DiagCode::ConfigInvalid);
                return ExitStatus::UsageOrConfig;
            };
            let Ok(cwd) = env::current_dir() else {
                emit_diag(DiagCode::InternalDefect);
                return ExitStatus::Internal;
            };
            let exec = run_resolve(&cwd, &opts);
            if let Some(code) = exec.diag {
                emit_diag(code);
            }
            if let Some(line) = exec.stdout
                && write_stdout_line(&line).is_err()
            {
                emit_diag(DiagCode::InternalDefect);
                return ExitStatus::Internal;
            }
            exec.status
        }
    }
}

fn main() -> ExitCode {
    // Replace default panic hook so panic payloads (which might reference untrusted input)
    // never leak to stderr; emit only static DiagCode::InternalPanic.
    panic::set_hook(Box::new(|_| {
        emit_diag(DiagCode::InternalPanic);
    }));

    let status = match panic::catch_unwind(run) {
        Ok(s) => s,
        Err(_) => ExitStatus::Internal,
    };

    ExitCode::from(status.code())
}

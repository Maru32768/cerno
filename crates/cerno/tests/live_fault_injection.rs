use std::fs;
use std::io::{Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::path::Path;
use std::process::{Command, Output};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use cerno::backend::secret::Secret;
use cerno::check::{CheckOptions, CheckTarget, OutputFormat, run_check_with_env};
use cerno::runner::RuntimeEnv;
use cerno_kernel::authority::ProviderKind;
use cerno_kernel::diag::DiagCode;
use cerno_kernel::exit::{ExitStatus, UnjudgeablePolicy};
use serde_json::{Value, json};
use tempfile::TempDir;

#[expect(clippy::expect_used, reason = "integration test helper")]
fn git(dir: &Path, args: &[&str]) -> Output {
    Command::new("git")
        .current_dir(dir)
        .env("GIT_AUTHOR_NAME", "cerno-test")
        .env("GIT_AUTHOR_EMAIL", "test@cerno.invalid")
        .env("GIT_COMMITTER_NAME", "cerno-test")
        .env("GIT_COMMITTER_EMAIL", "test@cerno.invalid")
        .args(args)
        .output()
        .expect("git command should execute")
}

fn git_ok(dir: &Path, args: &[&str]) -> String {
    let out = git(dir, args);
    assert!(
        out.status.success(),
        "git {args:?} failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

#[expect(clippy::expect_used, reason = "integration test helper")]
fn init_repo_at(dir: &Path, origin_url: Option<&str>) {
    fs::create_dir_all(dir).expect("create repo dir");
    git_ok(dir, &["init", "-b", "main"]);
    git_ok(dir, &["config", "commit.gpgsign", "false"]);
    git_ok(dir, &["config", "user.name", "cerno-test"]);
    git_ok(dir, &["config", "user.email", "test@cerno.invalid"]);
    if let Some(url) = origin_url {
        git_ok(dir, &["remote", "add", "origin", url]);
    }
}

#[expect(clippy::expect_used, reason = "mock HTTP server test helper")]
fn drain_http_request(stream: &mut TcpStream) -> String {
    stream
        .set_read_timeout(Some(Duration::from_secs(2)))
        .expect("read timeout");
    let mut raw = Vec::new();
    let mut chunk = [0u8; 4096];
    let mut expected_total: Option<usize> = None;
    loop {
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                raw.extend_from_slice(&chunk[..n]);
                if expected_total.is_none()
                    && let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n")
                {
                    let hdr_end = pos + 4;
                    let hdr_text = String::from_utf8_lossy(&raw[..hdr_end]);
                    let cl = hdr_text
                        .lines()
                        .find_map(|l| {
                            let (k, v) = l.split_once(':')?;
                            k.eq_ignore_ascii_case("content-length")
                                .then(|| v.trim().parse::<usize>().ok())
                                .flatten()
                        })
                        .unwrap_or(0);
                    expected_total = Some(hdr_end + cl);
                }
                if let Some(total) = expected_total
                    && raw.len() >= total
                {
                    break;
                }
            }
            Err(_) => break,
        }
    }
    String::from_utf8_lossy(&raw).into_owned()
}

struct ScriptedServer {
    url: String,
    requests: Arc<Mutex<Vec<String>>>,
    count: Arc<AtomicUsize>,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl ScriptedServer {
    #[expect(clippy::expect_used, reason = "mock HTTP server test helper")]
    fn start<F>(handler: F) -> Self
    where
        F: Fn(usize, &str) -> (String, String, Duration) + Send + 'static,
    {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        listener.set_nonblocking(true).expect("nonblocking");
        let addr = listener.local_addr().expect("local addr");
        let requests = Arc::new(Mutex::new(Vec::new()));
        let count = Arc::new(AtomicUsize::new(0));
        let stop = Arc::new(AtomicBool::new(false));

        let reqs_bg = Arc::clone(&requests);
        let cnt_bg = Arc::clone(&count);
        let stop_bg = Arc::clone(&stop);

        let handle = thread::spawn(move || {
            while !stop_bg.load(Ordering::Acquire) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        stream.set_nonblocking(false).expect("blocking stream");
                        let raw_req = drain_http_request(&mut stream);
                        let idx = cnt_bg.fetch_add(1, Ordering::SeqCst);
                        if let Ok(mut g) = reqs_bg.lock() {
                            g.push(raw_req.clone());
                        }
                        let (status_line, body, delay) = handler(idx, &raw_req);
                        if !delay.is_zero() {
                            thread::sleep(delay);
                        }
                        let resp = format!(
                            "HTTP/1.1 {status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        );
                        drop(stream.write_all(resp.as_bytes()));
                        drop(stream.flush());
                        drop(stream.shutdown(Shutdown::Write));
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });

        Self {
            url: format!("http://{addr}/v1beta/decisions"),
            requests,
            count,
            stop,
            handle: Some(handle),
        }
    }

    #[expect(clippy::expect_used, reason = "mock HTTP server test helper")]
    fn start_raw<F>(handler: F) -> Self
    where
        F: Fn(usize, &str, &mut TcpStream) + Send + 'static,
    {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        listener.set_nonblocking(true).expect("nonblocking");
        let addr = listener.local_addr().expect("local addr");
        let requests = Arc::new(Mutex::new(Vec::new()));
        let count = Arc::new(AtomicUsize::new(0));
        let stop = Arc::new(AtomicBool::new(false));

        let reqs_bg = Arc::clone(&requests);
        let cnt_bg = Arc::clone(&count);
        let stop_bg = Arc::clone(&stop);

        let handle = thread::spawn(move || {
            while !stop_bg.load(Ordering::Acquire) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        stream.set_nonblocking(false).expect("blocking stream");
                        let raw_req = drain_http_request(&mut stream);
                        let idx = cnt_bg.fetch_add(1, Ordering::SeqCst);
                        if let Ok(mut g) = reqs_bg.lock() {
                            g.push(raw_req.clone());
                        }
                        handler(idx, &raw_req, &mut stream);
                        drop(stream.flush());
                        drop(stream.shutdown(Shutdown::Write));
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });

        Self {
            url: format!("http://{addr}/v1beta/decisions"),
            requests,
            count,
            stop,
            handle: Some(handle),
        }
    }

    fn request_count(&self) -> usize {
        self.count.load(Ordering::SeqCst)
    }

    fn captured_requests(&self) -> Vec<String> {
        self.requests.lock().map(|g| g.clone()).unwrap_or_default()
    }
}

impl Drop for ScriptedServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(h) = self.handle.take() {
            drop(h.join());
        }
    }
}

#[expect(clippy::expect_used, reason = "integration test helper")]
fn write_personal_authority(cfg_path: &Path, trusted_root: &Path, owner: &str) {
    let root_esc = trusted_root.display().to_string().replace('\\', "/");
    fs::write(
        cfg_path,
        format!(
            r#"
[defaults]
max_requests = 100
max_micro_usd = 500000
max_input_bytes = 65536

[[personal_workspaces]]
root_dir = "{root_esc}"
remote_host = "github.com"
remote_owner = "{owner}"
provider = "gemini"
model = "gemini-decision-1"
paid_tier_confirmed = true
"#
        ),
    )
    .expect("write authority.toml");
}

#[expect(clippy::expect_used, reason = "integration test helper")]
fn env_with_gemini_key() -> RuntimeEnv {
    RuntimeEnv {
        home_dir: None,
        gemini_api_key: Some(Secret::try_new("test-gemini-secret-key").expect("secret")),
        typesafe_api_key: None,
    }
}

fn gemini_two_rule_response(contradicts: &str, restates: &str) -> String {
    format!(
        r#"{{"answers":{{"comment__contradicts-code":{{"type":"noul","noul":{contradicts}}},"comment__restates-code":{{"type":"noul","noul":{restates}}}}},"usage":{{"total_input_tokens":120}}}}"#
    )
}

#[test]
fn remote_url_spoofing_outside_trusted_root_blocks_egress_with_zero_requests() {
    let trusted_root = TempDir::new().unwrap();
    let outside_dir = TempDir::new().unwrap();
    let repo_dir = outside_dir.path().join("spoofed-repo");
    init_repo_at(&repo_dir, Some("https://github.com/Maru32768/spoofed.git"));

    fs::create_dir_all(repo_dir.join("src")).unwrap();
    fs::write(repo_dir.join("src/lib.rs"), "pub fn init() {}\n").unwrap();
    git_ok(&repo_dir, &["add", "."]);
    git_ok(&repo_dir, &["commit", "-m", "init"]);

    fs::write(
        repo_dir.join("src/lib.rs"),
        "/// Returns 42.\npub fn init() -> i32 { 0 }\n",
    )
    .unwrap();
    git_ok(&repo_dir, &["add", "src/lib.rs"]);

    let cfg_dir = TempDir::new().unwrap();
    let cfg_path = cfg_dir.path().join("authority.toml");
    write_personal_authority(&cfg_path, trusted_root.path(), "Maru32768");

    let server = ScriptedServer::start(|_, _| {
        (
            "200 OK".into(),
            gemini_two_rule_response("0.05", "0.05"),
            Duration::ZERO,
        )
    });

    let mut opts = CheckOptions::offline_defaults(CheckTarget::Staged, OutputFormat::Json);
    opts.authority_config = Some(cfg_path);
    opts.retries = 0;
    opts.loopback_endpoint_override = Some(server.url.clone());

    let exec = run_check_with_env(&repo_dir, &opts, &env_with_gemini_key());
    assert_eq!(exec.status, ExitStatus::Incomplete);
    assert_eq!(exec.diag, Some(DiagCode::OfflineModeActive));
    assert_eq!(server.request_count(), 0);
}

#[test]
fn secret_canary_zero_leak_while_normal_subject_is_judged() {
    let trusted_root = TempDir::new().unwrap();
    let repo_dir = trusted_root.path().join("cerno-canary");
    init_repo_at(&repo_dir, Some("git@github.com:Maru32768/cerno.git"));

    fs::create_dir_all(repo_dir.join("src")).unwrap();
    fs::write(repo_dir.join("src/lib.rs"), "pub fn base() {}\n").unwrap();
    git_ok(&repo_dir, &["add", "."]);
    git_ok(&repo_dir, &["commit", "-m", "init"]);

    let canary = "AKIAIOSFODNN7EXAMPLE";
    let src = format!(
        "/// Safe function returns 1.\npub fn safe_fn() -> i32 {{ 1 }}\n\n\
         /// Fallback credential.\npub fn ghp_canary_fn() -> &'static str {{ \"{canary}\" }}\n"
    );
    fs::write(repo_dir.join("src/lib.rs"), src).unwrap();
    git_ok(&repo_dir, &["add", "src/lib.rs"]);

    let cfg_dir = TempDir::new().unwrap();
    let cfg_path = cfg_dir.path().join("authority.toml");
    write_personal_authority(&cfg_path, trusted_root.path(), "Maru32768");

    let packet_dir = TempDir::new().unwrap();
    let packet_path = packet_dir.path().join("packets.json");

    let server = ScriptedServer::start(|_, _| {
        (
            "200 OK".into(),
            gemini_two_rule_response("0.05", "0.05"),
            Duration::ZERO,
        )
    });

    let mut opts = CheckOptions::offline_defaults(CheckTarget::Staged, OutputFormat::Json);
    opts.authority_config = Some(cfg_path);
    opts.blind_packets = Some(packet_path.clone());
    opts.retries = 0;
    opts.loopback_endpoint_override = Some(server.url.clone());

    let exec = run_check_with_env(&repo_dir, &opts, &env_with_gemini_key());
    assert_eq!(exec.status, ExitStatus::Ok);
    // Only the normal subject hit the mock server; secret subject never left the process.
    assert_eq!(server.request_count(), 1);

    for wire_req in server.captured_requests() {
        assert!(!wire_req.contains(canary), "secret canary leaked to wire");
        assert!(
            !wire_req.contains("ghp_canary_fn"),
            "secret symbol leaked to wire"
        );
    }

    let stdout = exec.stdout.unwrap();
    assert!(!stdout.contains(canary));
    assert!(!stdout.contains("ghp_canary_fn"));

    let report: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(report["case_tally"]["pass"], 2);
    assert_eq!(report["case_tally"]["unjudgeable"], 2);
    assert_eq!(report["metrics"]["live_requests_sent"], 1);

    let packets_raw = fs::read_to_string(&packet_path).unwrap();
    assert!(!packets_raw.contains(canary));
    assert!(packets_raw.contains("[REDACTED:"));
}

#[test]
fn live_judgments_cover_pass_flag_escalate_risk_veto_and_duplicate_metrics() {
    let trusted_root = TempDir::new().unwrap();
    let repo_dir = trusted_root.path().join("cerno-judgments");
    init_repo_at(&repo_dir, Some("git@github.com:Maru32768/cerno.git"));

    fs::create_dir_all(repo_dir.join("src")).unwrap();
    fs::write(repo_dir.join("src/lib.rs"), "pub fn base() {}\n").unwrap();
    git_ok(&repo_dir, &["add", "."]);
    git_ok(&repo_dir, &["commit", "-m", "init"]);

    let src = r#"/// Clean low-score doc.
pub fn low_fn() -> i32 { 1 }

/// Contradicts code strongly.
pub fn high_fn() -> i32 { 0 }

/// Borderline uncertain comment.
pub fn mid_fn() -> i32 { 2 }

/// Workaround per https://example.com/issue/123.
pub fn ext_ref_fn() -> i32 { 3 }
"#;
    fs::write(repo_dir.join("src/lib.rs"), src).unwrap();
    // Add a second file with an identical comment+anchor snippet to test duplicate_input_subjects.
    fs::write(
        repo_dir.join("src/dup.rs"),
        "/// Clean low-score doc.\npub fn low_fn() -> i32 { 1 }\n",
    )
    .unwrap();
    git_ok(&repo_dir, &["add", "."]);

    let cfg_dir = TempDir::new().unwrap();
    let cfg_path = cfg_dir.path().join("authority.toml");
    write_personal_authority(&cfg_path, trusted_root.path(), "Maru32768");

    let packet_dir = TempDir::new().unwrap();
    let packet_path = packet_dir.path().join("blind.json");

    let server = ScriptedServer::start(|_, req| {
        if req.contains("low_fn") {
            (
                "200 OK".into(),
                gemini_two_rule_response("0.05", "0.05"),
                Duration::ZERO,
            )
        } else if req.contains("high_fn") || req.contains("ext_ref_fn") {
            (
                "200 OK".into(),
                gemini_two_rule_response("0.95", "0.05"),
                Duration::ZERO,
            )
        } else {
            // 0.81 lies inside Gemini's V3 Mondrian escalation band [0.790846, 0.837115).
            (
                "200 OK".into(),
                gemini_two_rule_response("0.81", "0.05"),
                Duration::ZERO,
            )
        }
    });

    let mut opts = CheckOptions::offline_defaults(CheckTarget::Staged, OutputFormat::Json);
    opts.authority_config = Some(cfg_path);
    opts.blind_packets = Some(packet_path.clone());
    opts.retries = 0;
    opts.loopback_endpoint_override = Some(server.url.clone());

    let exec = run_check_with_env(&repo_dir, &opts, &env_with_gemini_key());
    // Built-in rules are Advisory -> Exit 0 even with Flag/Escalate.
    assert_eq!(exec.status, ExitStatus::Ok);
    assert_eq!(server.request_count(), 5);

    let report: Value = serde_json::from_str(exec.stdout.as_deref().unwrap()).unwrap();
    assert_eq!(report["case_tally"]["pass"], 7);
    assert_eq!(report["case_tally"]["flag_advisory"], 1);
    // `mid_fn` (Band Escalate) + `ext_ref_fn` (RiskVeto(ExternalAuthorityRef) demoted from Flag to Escalate).
    assert_eq!(report["case_tally"]["escalate"], 2);
    assert_eq!(report["metrics"]["live_requests_sent"], 5);
    assert_eq!(report["metrics"]["total_input_tokens"], 600);
    assert_eq!(report["metrics"]["duplicate_input_subjects"], 1);

    let ext_case = report["cases"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["owner_symbol"] == "ext_ref_fn" && c["rule_id"] == "comment/contradicts-code")
        .unwrap();
    assert_eq!(ext_case["outcome"]["Judged"]["judgment"], "Escalate");
    assert_eq!(
        ext_case["outcome"]["Judged"]["basis"]["RiskVeto"],
        "ExternalAuthorityRef"
    );

    // Blind packets must exist ONLY for the 2 Escalate cases and contain zero S1 leakage.
    let packets_raw = fs::read_to_string(&packet_path).unwrap();
    let packets: Vec<Value> = serde_json::from_str(&packets_raw).unwrap();
    assert_eq!(packets.len(), 2);
    for forbidden in [
        "\"score\"",
        "\"judgment\"",
        "\"flag_at\"",
        "\"pass_below\"",
        "\"implementer\"",
        "\"objection\"",
    ] {
        assert!(!packets_raw.contains(forbidden));
    }
}

#[test]
fn auth_401_circuit_breaker_halts_remaining_subjects_with_zero_false_pass() {
    let trusted_root = TempDir::new().unwrap();
    let repo_dir = trusted_root.path().join("cerno-401");
    init_repo_at(&repo_dir, Some("git@github.com:Maru32768/cerno.git"));

    fs::create_dir_all(repo_dir.join("src")).unwrap();
    fs::write(repo_dir.join("src/lib.rs"), "pub fn base() {}\n").unwrap();
    git_ok(&repo_dir, &["add", "."]);
    git_ok(&repo_dir, &["commit", "-m", "init"]);

    let src = "/// One.\npub fn f1() {}\n/// Two.\npub fn f2() {}\n/// Three.\npub fn f3() {}\n/// Four.\npub fn f4() {}\n";
    fs::write(repo_dir.join("src/lib.rs"), src).unwrap();
    git_ok(&repo_dir, &["add", "src/lib.rs"]);

    let cfg_dir = TempDir::new().unwrap();
    let cfg_path = cfg_dir.path().join("authority.toml");
    write_personal_authority(&cfg_path, trusted_root.path(), "Maru32768");

    let server = ScriptedServer::start(|_, _| {
        (
            "401 Unauthorized".into(),
            r#"{"error":{"code":401}}"#.into(),
            Duration::ZERO,
        )
    });

    let mut opts = CheckOptions::offline_defaults(CheckTarget::Staged, OutputFormat::Json);
    opts.authority_config = Some(cfg_path);
    opts.concurrency = 1;
    opts.retries = 0;
    opts.loopback_endpoint_override = Some(server.url.clone());

    let exec = run_check_with_env(&repo_dir, &opts, &env_with_gemini_key());
    assert_eq!(exec.status, ExitStatus::Incomplete);
    assert_eq!(exec.diag, Some(DiagCode::ProviderCredentialsRejected));
    // Circuit tripped on request #1 -> remaining 3 subjects never touched the network!
    assert_eq!(server.request_count(), 1);

    let report: Value = serde_json::from_str(exec.stdout.as_deref().unwrap()).unwrap();
    assert_eq!(report["case_tally"]["pass"], 0);
    assert_eq!(report["case_tally"]["transient"], 8);
    assert_eq!(report["metrics"]["auth_circuit_tripped"], true);
}

#[test]
fn fault_injection_matrix_produces_zero_false_pass() {
    let trusted_root = TempDir::new().unwrap();
    let repo_dir = trusted_root.path().join("cerno-faults");
    init_repo_at(&repo_dir, Some("git@github.com:Maru32768/cerno.git"));

    fs::create_dir_all(repo_dir.join("src")).unwrap();
    fs::write(repo_dir.join("src/lib.rs"), "pub fn base() {}\n").unwrap();
    git_ok(&repo_dir, &["add", "."]);
    git_ok(&repo_dir, &["commit", "-m", "init"]);

    fs::write(
        repo_dir.join("src/lib.rs"),
        "/// Returns 42.\npub fn answer() -> i32 { 0 }\n",
    )
    .unwrap();
    git_ok(&repo_dir, &["add", "src/lib.rs"]);

    let cfg_dir = TempDir::new().unwrap();
    let cfg_path = cfg_dir.path().join("authority.toml");
    write_personal_authority(&cfg_path, trusted_root.path(), "Maru32768");

    struct FaultCase {
        name: &'static str,
        status: &'static str,
        body: &'static str,
        delay: Duration,
        deadline_ms: u64,
        on_unjudgeable: UnjudgeablePolicy,
        expected_exit: ExitStatus,
        expected_diag: Option<DiagCode>,
        expected_cause: Value,
    }

    let cases = [
        FaultCase {
            name: "403_forbidden",
            status: "403 Forbidden",
            body: r#"{"error":{"code":403}}"#,
            delay: Duration::ZERO,
            deadline_ms: 5_000,
            on_unjudgeable: UnjudgeablePolicy::ReportOnly,
            expected_exit: ExitStatus::Incomplete,
            expected_diag: Some(DiagCode::ProviderCredentialsRejected),
            expected_cause: json!({"Transient": "AuthRejected"}),
        },
        FaultCase {
            name: "429_rate_limited",
            status: "429 Too Many Requests",
            body: r#"{"error":"rate"}"#,
            delay: Duration::ZERO,
            deadline_ms: 5_000,
            on_unjudgeable: UnjudgeablePolicy::ReportOnly,
            expected_exit: ExitStatus::Incomplete,
            expected_diag: Some(DiagCode::ProviderRateLimited),
            expected_cause: json!({"Transient": "RateLimited"}),
        },
        FaultCase {
            name: "503_unreachable",
            status: "503 Service Unavailable",
            body: r#"{"error":"overloaded"}"#,
            delay: Duration::ZERO,
            deadline_ms: 5_000,
            on_unjudgeable: UnjudgeablePolicy::ReportOnly,
            expected_exit: ExitStatus::Incomplete,
            expected_diag: Some(DiagCode::ProviderTransportFailed),
            expected_cause: json!({"Transient": "Unreachable"}),
        },
        FaultCase {
            name: "400_safety_report_only",
            status: "400 Bad Request",
            body: r#"{"error":{"code":"prohibited_content"}}"#,
            delay: Duration::ZERO,
            deadline_ms: 5_000,
            on_unjudgeable: UnjudgeablePolicy::ReportOnly,
            expected_exit: ExitStatus::Ok,
            expected_diag: None,
            expected_cause: json!({"Unjudgeable": "ProviderDeclined"}),
        },
        FaultCase {
            name: "400_safety_fail_policy",
            status: "400 Bad Request",
            body: r#"{"error":{"code":"prohibited_content"}}"#,
            delay: Duration::ZERO,
            deadline_ms: 5_000,
            on_unjudgeable: UnjudgeablePolicy::Fail,
            expected_exit: ExitStatus::Findings,
            expected_diag: None,
            expected_cause: json!({"Unjudgeable": "ProviderDeclined"}),
        },
        FaultCase {
            name: "400_invalid_argument_defect",
            status: "400 Bad Request",
            body: r#"{"error":{"code":400,"status":"INVALID_ARGUMENT","message":"bad safety field"}}"#,
            delay: Duration::ZERO,
            deadline_ms: 5_000,
            on_unjudgeable: UnjudgeablePolicy::ReportOnly,
            expected_exit: ExitStatus::Internal,
            expected_diag: Some(DiagCode::InternalDefect),
            expected_cause: json!({"Defect": "RequestRejected"}),
        },
        FaultCase {
            name: "200_corrupt_json_defect",
            status: "200 OK",
            body: r#"{"answers": {"comment__contradicts-code": "#,
            delay: Duration::ZERO,
            deadline_ms: 5_000,
            on_unjudgeable: UnjudgeablePolicy::ReportOnly,
            expected_exit: ExitStatus::Internal,
            expected_diag: Some(DiagCode::InternalDefect),
            expected_cause: json!({"Defect": "InvariantBroken"}),
        },
        FaultCase {
            name: "200_unknown_answer_type_defect",
            status: "200 OK",
            body: r#"{"answers":{"comment__contradicts-code":{"type":"abstain","noul":0.05},"comment__restates-code":{"type":"noul","noul":0.05}},"usage":{"total_input_tokens":50}}"#,
            delay: Duration::ZERO,
            deadline_ms: 5_000,
            on_unjudgeable: UnjudgeablePolicy::ReportOnly,
            expected_exit: ExitStatus::Internal,
            expected_diag: Some(DiagCode::InternalDefect),
            expected_cause: json!({"Defect": "InvariantBroken"}),
        },
        FaultCase {
            name: "200_out_of_range_gemini_score_defect",
            status: "200 OK",
            body: r#"{"answers":{"comment__contradicts-code":{"type":"noul","noul":1.0},"comment__restates-code":{"type":"noul","noul":0.05}},"usage":{"total_input_tokens":50}}"#,
            delay: Duration::ZERO,
            deadline_ms: 5_000,
            on_unjudgeable: UnjudgeablePolicy::ReportOnly,
            expected_exit: ExitStatus::Internal,
            expected_diag: Some(DiagCode::InternalDefect),
            expected_cause: json!({"Defect": "InvariantBroken"}),
        },
        FaultCase {
            name: "hang_past_deadline",
            status: "200 OK",
            body: r#"{"answers":{}}"#,
            delay: Duration::from_millis(600),
            deadline_ms: 150,
            on_unjudgeable: UnjudgeablePolicy::ReportOnly,
            expected_exit: ExitStatus::Incomplete,
            expected_diag: Some(DiagCode::DeadlineReached),
            expected_cause: json!({"Transient": "DeadlineExceeded"}),
        },
    ];

    for fc in cases {
        let status_s = fc.status.to_string();
        let body_s = fc.body.to_string();
        let delay = fc.delay;
        let server = ScriptedServer::start(move |_, _| (status_s.clone(), body_s.clone(), delay));

        let mut opts = CheckOptions::offline_defaults(CheckTarget::Staged, OutputFormat::Json);
        opts.authority_config = Some(cfg_path.clone());
        opts.on_unjudgeable = fc.on_unjudgeable;
        opts.retries = 0;
        opts.deadline_ms = fc.deadline_ms;
        opts.loopback_endpoint_override = Some(server.url.clone());

        let exec = run_check_with_env(&repo_dir, &opts, &env_with_gemini_key());
        assert_eq!(exec.status, fc.expected_exit, "fault case {}", fc.name);
        assert_eq!(exec.diag, fc.expected_diag, "fault case {}", fc.name);

        let report: Value = serde_json::from_str(exec.stdout.as_deref().unwrap()).unwrap();
        assert_eq!(
            report["case_tally"]["pass"], 0,
            "false Pass observed in fault case {}",
            fc.name
        );
        let report_cases = report["cases"].as_array().unwrap();
        assert_eq!(report_cases.len(), 2, "fault case {}", fc.name);
        for c in report_cases {
            assert_eq!(
                c["outcome"]["Indeterminate"]["cause"], fc.expected_cause,
                "unexpected cause in fault case {}",
                fc.name
            );
        }
    }
}

#[test]
fn repo_cerno_toml_narrows_budget_and_deny_paths_monotonically() {
    let trusted_root = TempDir::new().unwrap();
    let repo_dir = trusted_root.path().join("cerno-narrow");
    init_repo_at(&repo_dir, Some("git@github.com:Maru32768/cerno.git"));

    fs::create_dir_all(repo_dir.join("src")).unwrap();
    fs::create_dir_all(repo_dir.join("internal")).unwrap();
    fs::write(repo_dir.join("src/lib.rs"), "pub fn base() {}\n").unwrap();
    git_ok(&repo_dir, &["add", "."]);
    git_ok(&repo_dir, &["commit", "-m", "init"]);

    // Repo cerno.toml narrows max_requests from 100 down to 1 and denies `internal/*`.
    fs::write(
        repo_dir.join("cerno.toml"),
        "max_requests = 1\ndeny_paths = [\"internal/*\"]\n",
    )
    .unwrap();
    fs::write(
        repo_dir.join("src/lib.rs"),
        "/// First.\npub fn f1() {}\n/// Second.\npub fn f2() {}\n",
    )
    .unwrap();
    fs::write(
        repo_dir.join("internal/vault.rs"),
        "/// Private helper.\npub fn vault_op() {}\n",
    )
    .unwrap();
    git_ok(&repo_dir, &["add", "."]);

    let cfg_dir = TempDir::new().unwrap();
    let cfg_path = cfg_dir.path().join("authority.toml");
    write_personal_authority(&cfg_path, trusted_root.path(), "Maru32768");

    let server = ScriptedServer::start(|_, _| {
        (
            "200 OK".into(),
            gemini_two_rule_response("0.05", "0.05"),
            Duration::ZERO,
        )
    });

    let mut opts = CheckOptions::offline_defaults(CheckTarget::Staged, OutputFormat::Json);
    opts.authority_config = Some(cfg_path);
    opts.concurrency = 1;
    opts.retries = 0;
    opts.loopback_endpoint_override = Some(server.url.clone());

    let exec = run_check_with_env(&repo_dir, &opts, &env_with_gemini_key());
    assert_eq!(exec.status, ExitStatus::Incomplete);
    assert_eq!(exec.diag, Some(DiagCode::BudgetLimitReached));
    assert_eq!(server.request_count(), 1);

    let report: Value = serde_json::from_str(exec.stdout.as_deref().unwrap()).unwrap();
    assert_eq!(report["case_tally"]["pass"], 2);
    assert_eq!(report["case_tally"]["unjudgeable"], 2);
    assert_eq!(report["case_tally"]["transient"], 2);
}

#[test]
fn cli_rejects_in_repo_authority_and_supports_local_loopback_without_cloud_key() {
    let repo_dir = TempDir::new().unwrap();
    init_repo_at(repo_dir.path(), None);
    fs::create_dir_all(repo_dir.path().join("src")).unwrap();
    fs::write(repo_dir.path().join("src/lib.rs"), "pub fn init() {}\n").unwrap();
    git_ok(repo_dir.path(), &["add", "."]);
    git_ok(repo_dir.path(), &["commit", "-m", "init"]);

    fs::write(
        repo_dir.path().join("src/lib.rs"),
        "/// Returns 1.\npub fn init() -> i32 { 1 }\n",
    )
    .unwrap();
    git_ok(repo_dir.path(), &["add", "src/lib.rs"]);

    // 1. In-repo authority.toml is strictly rejected (Exit 2).
    let in_repo_cfg = repo_dir.path().join("authority.toml");
    fs::write(&in_repo_cfg, "").unwrap();
    let bad = Command::new(env!("CARGO_BIN_EXE_cerno"))
        .current_dir(repo_dir.path())
        .env_remove("HOME")
        .env_remove("USERPROFILE")
        .env_remove("GEMINI_API_KEY")
        .env_remove("TYPESAFE_API_KEY")
        .args([
            "check",
            "--staged",
            "--format",
            "json",
            "--authority-config",
            in_repo_cfg.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert_eq!(bad.status.code(), Some(2));
    assert_eq!(
        String::from_utf8_lossy(&bad.stderr).trim(),
        "cerno[E200]: invalid configuration or arguments"
    );

    // 2. Out-of-repo authority.toml with `[local_models]` works via real CLI without any cloud API key.
    let server = ScriptedServer::start(|_, _| {
        (
            "200 OK".into(),
            r#"{"model":"clef-flash-q4","answers":{"comment__contradicts-code":{"type":"noul","noul":0.05},"comment__restates-code":{"type":"noul","noul":0.08}},"usage":{"input_tokens":95}}"#.into(),
            Duration::ZERO,
        )
    });
    let cfg_dir = TempDir::new().unwrap();
    let local_cfg = cfg_dir.path().join("authority.toml");
    fs::write(
        &local_cfg,
        format!(
            r#"
[local_models]
enabled = true
loopback_only = true
endpoint = "{}"
model = "clef-flash-q4"
"#,
            server.url
        ),
    )
    .unwrap();

    let ok = Command::new(env!("CARGO_BIN_EXE_cerno"))
        .current_dir(repo_dir.path())
        .env_remove("HOME")
        .env_remove("USERPROFILE")
        .env_remove("GEMINI_API_KEY")
        .env_remove("TYPESAFE_API_KEY")
        .args([
            "check",
            "--staged",
            "--format",
            "json",
            "--retries",
            "0",
            "--authority-config",
            local_cfg.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert_eq!(ok.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&ok.stderr).is_empty());
    assert_eq!(server.request_count(), 1);

    let report: Value = serde_json::from_slice(&ok.stdout).unwrap();
    assert_eq!(report["case_tally"]["pass"], 2);
    assert_eq!(report["metrics"]["live_requests_sent"], 1);
    assert_eq!(report["metrics"]["total_input_tokens"], 95);
}

#[test]
fn retry_enforces_budget_cap_and_succeeds_within_headroom() {
    let trusted_root = TempDir::new().unwrap();
    let repo_dir = trusted_root.path().join("cerno-retry-budget");
    init_repo_at(&repo_dir, Some("git@github.com:Maru32768/cerno.git"));

    fs::create_dir_all(repo_dir.join("src")).unwrap();
    fs::write(repo_dir.join("src/lib.rs"), "pub fn base() {}\n").unwrap();
    git_ok(&repo_dir, &["add", "."]);
    git_ok(&repo_dir, &["commit", "-m", "init"]);

    fs::write(
        repo_dir.join("src/lib.rs"),
        "/// Returns 1.\npub fn one() -> i32 { 1 }\n",
    )
    .unwrap();
    git_ok(&repo_dir, &["add", "src/lib.rs"]);

    let cfg_dir = TempDir::new().unwrap();
    let root_esc = trusted_root.path().display().to_string().replace('\\', "/");

    // Case A: max_requests = 1, retries = 1 -> 503 on call 0 MUST NOT fire call 1.
    let cfg_cap1 = cfg_dir.path().join("cap1.toml");
    fs::write(
        &cfg_cap1,
        format!(
            r#"
[[personal_workspaces]]
root_dir = "{root_esc}"
remote_host = "github.com"
remote_owner = "Maru32768"
provider = "gemini"
model = "gemini-decision-1"
paid_tier_confirmed = true
max_requests = 1
"#
        ),
    )
    .unwrap();

    let server_a = ScriptedServer::start(|idx, _| {
        if idx == 0 {
            (
                "503 Service Unavailable".into(),
                r#"{"error":"overloaded"}"#.into(),
                Duration::ZERO,
            )
        } else {
            (
                "200 OK".into(),
                gemini_two_rule_response("0.05", "0.05"),
                Duration::ZERO,
            )
        }
    });

    let mut opts_a = CheckOptions::offline_defaults(CheckTarget::Staged, OutputFormat::Json);
    opts_a.authority_config = Some(cfg_cap1);
    opts_a.retries = 1;
    opts_a.loopback_endpoint_override = Some(server_a.url.clone());

    let exec_a = run_check_with_env(&repo_dir, &opts_a, &env_with_gemini_key());
    assert_eq!(exec_a.status, ExitStatus::Incomplete);
    assert_eq!(exec_a.diag, Some(DiagCode::BudgetLimitReached));
    assert_eq!(server_a.request_count(), 1);
    let report_a: Value = serde_json::from_str(exec_a.stdout.as_deref().unwrap()).unwrap();
    assert_eq!(report_a["case_tally"]["pass"], 0);
    assert_eq!(report_a["case_tally"]["transient"], 2);
    for c in report_a["cases"].as_array().unwrap() {
        assert_eq!(
            c["outcome"]["Indeterminate"]["cause"],
            json!({"Transient": "BudgetExhausted"})
        );
    }

    // Case B: max_requests = 2, retries = 1 -> 503 then 200 succeeds within budget cap.
    let cfg_cap2 = cfg_dir.path().join("cap2.toml");
    fs::write(
        &cfg_cap2,
        format!(
            r#"
[[personal_workspaces]]
root_dir = "{root_esc}"
remote_host = "github.com"
remote_owner = "Maru32768"
provider = "gemini"
model = "gemini-decision-1"
paid_tier_confirmed = true
max_requests = 2
"#
        ),
    )
    .unwrap();

    let server_b = ScriptedServer::start(|idx, _| {
        if idx == 0 {
            (
                "503 Service Unavailable".into(),
                r#"{"error":"overloaded"}"#.into(),
                Duration::ZERO,
            )
        } else {
            (
                "200 OK".into(),
                gemini_two_rule_response("0.05", "0.05"),
                Duration::ZERO,
            )
        }
    });

    let mut opts_b = CheckOptions::offline_defaults(CheckTarget::Staged, OutputFormat::Json);
    opts_b.authority_config = Some(cfg_cap2);
    opts_b.retries = 1;
    opts_b.loopback_endpoint_override = Some(server_b.url.clone());

    let exec_b = run_check_with_env(&repo_dir, &opts_b, &env_with_gemini_key());
    assert_eq!(exec_b.status, ExitStatus::Ok);
    assert_eq!(server_b.request_count(), 2);
    let report_b: Value = serde_json::from_str(exec_b.stdout.as_deref().unwrap()).unwrap();
    assert_eq!(report_b["case_tally"]["pass"], 2);
    assert_eq!(report_b["metrics"]["live_attempts"], 2);
}

#[test]
fn truncated_body_slow_body_deadline_and_model_drift_produce_zero_false_pass() {
    let trusted_root = TempDir::new().unwrap();
    let repo_dir = trusted_root.path().join("cerno-wire-faults");
    init_repo_at(&repo_dir, Some("git@github.com:Maru32768/cerno.git"));

    fs::create_dir_all(repo_dir.join("src")).unwrap();
    fs::write(repo_dir.join("src/lib.rs"), "pub fn base() {}\n").unwrap();
    git_ok(&repo_dir, &["add", "."]);
    git_ok(&repo_dir, &["commit", "-m", "init"]);

    fs::write(
        repo_dir.join("src/lib.rs"),
        "/// Returns 1.\npub fn one() -> i32 { 1 }\n",
    )
    .unwrap();
    git_ok(&repo_dir, &["add", "src/lib.rs"]);

    let cfg_dir = TempDir::new().unwrap();
    let cfg_path = cfg_dir.path().join("authority.toml");
    write_personal_authority(&cfg_path, trusted_root.path(), "Maru32768");

    // 1. Mid-stream truncated body (Content-Length 200, closes after partial JSON).
    let trunc_server = ScriptedServer::start_raw(|_, _, stream| {
        let partial = r#"{"answers":{"comment__contradicts-code":{"type":"noul","noul":0.05}"#;
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 200\r\nConnection: close\r\n\r\n{partial}"
        );
        drop(stream.write_all(resp.as_bytes()));
    });
    let mut opts = CheckOptions::offline_defaults(CheckTarget::Staged, OutputFormat::Json);
    opts.authority_config = Some(cfg_path.clone());
    opts.retries = 0;
    opts.loopback_endpoint_override = Some(trunc_server.url.clone());

    let exec_trunc = run_check_with_env(&repo_dir, &opts, &env_with_gemini_key());
    assert!(matches!(
        exec_trunc.status,
        ExitStatus::Incomplete | ExitStatus::Internal
    ));
    let report_trunc: Value = serde_json::from_str(exec_trunc.stdout.as_deref().unwrap()).unwrap();
    assert_eq!(report_trunc["case_tally"]["pass"], 0);

    // 2. Headers arrive immediately, body completes past deadline -> DeadlineExceeded, NOT Pass.
    let slow_body_server = ScriptedServer::start_raw(|_, _, stream| {
        let body = gemini_two_rule_response("0.05", "0.05");
        let hdrs = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        drop(stream.write_all(hdrs.as_bytes()));
        drop(stream.flush());
        thread::sleep(Duration::from_millis(260));
        drop(stream.write_all(body.as_bytes()));
    });
    let mut opts_slow = CheckOptions::offline_defaults(CheckTarget::Staged, OutputFormat::Json);
    opts_slow.authority_config = Some(cfg_path);
    opts_slow.retries = 0;
    opts_slow.deadline_ms = 120;
    opts_slow.loopback_endpoint_override = Some(slow_body_server.url.clone());

    let exec_slow = run_check_with_env(&repo_dir, &opts_slow, &env_with_gemini_key());
    assert_eq!(exec_slow.status, ExitStatus::Incomplete);
    assert_eq!(exec_slow.diag, Some(DiagCode::DeadlineReached));
    let report_slow: Value = serde_json::from_str(exec_slow.stdout.as_deref().unwrap()).unwrap();
    assert_eq!(report_slow["case_tally"]["pass"], 0);
    for c in report_slow["cases"].as_array().unwrap() {
        assert_eq!(
            c["outcome"]["Indeterminate"]["cause"],
            json!({"Transient": "DeadlineExceeded"})
        );
    }

    // 3. Mismatched `reported_model` from TypeSafe with low score -> InternalDefect, NOT Pass.
    let ts_cfg = cfg_dir.path().join("typesafe.toml");
    let root_esc = trusted_root.path().display().to_string().replace('\\', "/");
    fs::write(
        &ts_cfg,
        format!(
            r#"
[[personal_workspaces]]
root_dir = "{root_esc}"
remote_host = "github.com"
remote_owner = "Maru32768"
provider = "typesafe"
model = "jev-1.14.0"
paid_tier_confirmed = true
"#
        ),
    )
    .unwrap();
    let drift_server = ScriptedServer::start(|_, _| {
        (
            "200 OK".into(),
            r#"{"model":"jev-1.13.0-unexpected","answers":{"comment__contradicts-code":{"type":"noul","noul":0.05},"comment__restates-code":{"type":"noul","noul":0.05}},"usage":{"input_tokens":50}}"#.into(),
            Duration::ZERO,
        )
    });
    let ts_env = RuntimeEnv {
        home_dir: None,
        gemini_api_key: None,
        typesafe_api_key: Some(Secret::try_new("test-typesafe-secret").unwrap()),
    };
    let mut opts_ts = CheckOptions::offline_defaults(CheckTarget::Staged, OutputFormat::Json);
    opts_ts.authority_config = Some(ts_cfg);
    opts_ts.provider = Some(ProviderKind::TypeSafe);
    opts_ts.retries = 0;
    opts_ts.loopback_endpoint_override = Some(drift_server.url.clone());

    let exec_ts = run_check_with_env(&repo_dir, &opts_ts, &ts_env);
    assert_eq!(exec_ts.status, ExitStatus::Internal);
    assert_eq!(exec_ts.diag, Some(DiagCode::InternalDefect));
    let report_ts: Value = serde_json::from_str(exec_ts.stdout.as_deref().unwrap()).unwrap();
    assert_eq!(report_ts["case_tally"]["pass"], 0);
    for c in report_ts["cases"].as_array().unwrap() {
        assert_eq!(
            c["outcome"]["Indeterminate"]["cause"],
            json!({"Defect": "InvariantBroken"})
        );
    }
}

#[test]
fn concurrent_budget_allocation_is_deterministic_in_input_order() {
    let trusted_root = TempDir::new().unwrap();
    let repo_dir = trusted_root.path().join("cerno-concurrent-budget");
    init_repo_at(&repo_dir, Some("git@github.com:Maru32768/cerno.git"));

    fs::create_dir_all(repo_dir.join("src")).unwrap();
    fs::write(repo_dir.join("src/lib.rs"), "pub fn base() {}\n").unwrap();
    git_ok(&repo_dir, &["add", "."]);
    git_ok(&repo_dir, &["commit", "-m", "init"]);

    fs::write(
        repo_dir.join("src/lib.rs"),
        "/// First.\npub fn f1() {}\n/// Second.\npub fn f2() {}\n/// Third.\npub fn f3() {}\n/// Fourth.\npub fn f4() {}\n",
    )
    .unwrap();
    git_ok(&repo_dir, &["add", "src/lib.rs"]);

    let cfg_dir = TempDir::new().unwrap();
    let cfg_path = cfg_dir.path().join("authority.toml");
    let root_esc = trusted_root.path().display().to_string().replace('\\', "/");
    fs::write(
        &cfg_path,
        format!(
            r#"
[[personal_workspaces]]
root_dir = "{root_esc}"
remote_host = "github.com"
remote_owner = "Maru32768"
provider = "gemini"
model = "gemini-decision-1"
paid_tier_confirmed = true
max_requests = 1
"#
        ),
    )
    .unwrap();

    let server = ScriptedServer::start(|_, _| {
        (
            "200 OK".into(),
            gemini_two_rule_response("0.05", "0.05"),
            Duration::from_millis(20),
        )
    });

    let mut opts = CheckOptions::offline_defaults(CheckTarget::Staged, OutputFormat::Json);
    opts.authority_config = Some(cfg_path);
    opts.concurrency = 4;
    opts.retries = 0;
    opts.loopback_endpoint_override = Some(server.url.clone());

    let exec = run_check_with_env(&repo_dir, &opts, &env_with_gemini_key());
    assert_eq!(exec.status, ExitStatus::Incomplete);
    assert_eq!(exec.diag, Some(DiagCode::BudgetLimitReached));
    assert_eq!(server.request_count(), 1);

    let report: Value = serde_json::from_str(exec.stdout.as_deref().unwrap()).unwrap();
    for c in report["cases"].as_array().unwrap() {
        if c["owner_symbol"] == "f1" {
            assert_eq!(c["outcome"]["Judged"]["judgment"], "Pass");
        } else {
            assert_eq!(
                c["outcome"]["Indeterminate"]["cause"],
                json!({"Transient": "BudgetExhausted"})
            );
        }
    }
}

#[test]
fn base_mode_reads_worktree_policy_and_rejects_oversized_or_non_file_cerno_toml() {
    let trusted_root = TempDir::new().unwrap();
    let repo_dir = trusted_root.path().join("cerno-base-policy");
    init_repo_at(&repo_dir, Some("git@github.com:Maru32768/cerno.git"));

    fs::create_dir_all(repo_dir.join("src")).unwrap();
    fs::create_dir_all(repo_dir.join("internal")).unwrap();
    fs::write(repo_dir.join("src/lib.rs"), "pub fn base() {}\n").unwrap();
    git_ok(&repo_dir, &["add", "."]);
    git_ok(&repo_dir, &["commit", "-m", "init"]);

    // Unstaged worktree changes + worktree `cerno.toml` with trailing-slash directory deny pattern.
    fs::write(
        repo_dir.join("cerno.toml"),
        "deny_paths = [\"internal/\"]\n",
    )
    .unwrap();
    fs::write(
        repo_dir.join("src/lib.rs"),
        "/// Safe.\npub fn ok_fn() -> i32 { 1 }\n",
    )
    .unwrap();
    fs::write(
        repo_dir.join("internal/vault.rs"),
        "/// Internal.\npub fn vault_fn() -> i32 { 2 }\n",
    )
    .unwrap();

    let cfg_dir = TempDir::new().unwrap();
    let cfg_path = cfg_dir.path().join("authority.toml");
    write_personal_authority(&cfg_path, trusted_root.path(), "Maru32768");

    let server = ScriptedServer::start(|_, _| {
        (
            "200 OK".into(),
            gemini_two_rule_response("0.05", "0.05"),
            Duration::ZERO,
        )
    });

    let mut opts =
        CheckOptions::offline_defaults(CheckTarget::Base("HEAD".to_string()), OutputFormat::Json);
    opts.authority_config = Some(cfg_path);
    opts.retries = 0;
    opts.loopback_endpoint_override = Some(server.url.clone());

    let exec = run_check_with_env(&repo_dir, &opts, &env_with_gemini_key());
    assert_eq!(exec.status, ExitStatus::Ok);
    assert_eq!(server.request_count(), 1);
    let report: Value = serde_json::from_str(exec.stdout.as_deref().unwrap()).unwrap();
    assert_eq!(report["case_tally"]["pass"], 2);
    assert_eq!(report["case_tally"]["unjudgeable"], 2);

    // Oversized `cerno.toml` (> 1 MiB) must fail as UsageOrConfig (Exit 2), not Internal (Exit 4).
    fs::write(repo_dir.join("cerno.toml"), vec![b'#'; 1024 * 1024 + 16]).unwrap();
    let oversized = run_check_with_env(&repo_dir, &opts, &env_with_gemini_key());
    assert_eq!(oversized.status, ExitStatus::UsageOrConfig);
    assert_eq!(oversized.diag, Some(DiagCode::ConfigInvalid));

    // Directory in place of `cerno.toml` must fail as UsageOrConfig (Exit 2), not be ignored as None.
    fs::remove_file(repo_dir.join("cerno.toml")).unwrap();
    fs::create_dir(repo_dir.join("cerno.toml")).unwrap();
    let non_file = run_check_with_env(&repo_dir, &opts, &env_with_gemini_key());
    assert_eq!(non_file.status, ExitStatus::UsageOrConfig);
    assert_eq!(non_file.diag, Some(DiagCode::ConfigInvalid));
}

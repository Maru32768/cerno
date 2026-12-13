use std::fs;
use std::io::{Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::path::Path;
use std::process::{Command, Output};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

use cerno::backend::secret::Secret;
use cerno::check::{CheckOptions, CheckTarget, OutputFormat, run_check_with_env};
use cerno::runner::RuntimeEnv;
use cerno_kernel::exit::ExitStatus;
use serde_json::Value;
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
fn run_cerno(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_cerno"))
        .current_dir(dir)
        .env_remove("HOME")
        .env_remove("USERPROFILE")
        .env_remove("GEMINI_API_KEY")
        .env_remove("TYPESAFE_API_KEY")
        .args(args)
        .output()
        .expect("cerno binary should execute")
}

#[expect(clippy::expect_used, reason = "integration test helper")]
fn init_repo_at(dir: &Path, origin: Option<&str>) {
    fs::create_dir_all(dir).expect("create dir");
    git_ok(dir, &["init", "-b", "main"]);
    git_ok(dir, &["config", "commit.gpgsign", "false"]);
    git_ok(dir, &["config", "user.name", "cerno-test"]);
    git_ok(dir, &["config", "user.email", "test@cerno.invalid"]);
    if let Some(url) = origin {
        git_ok(dir, &["remote", "add", "origin", url]);
    }
}

#[expect(clippy::expect_used, reason = "mock HTTP server test helper")]
fn drain_http(stream: &mut TcpStream) {
    stream
        .set_read_timeout(Some(Duration::from_secs(2)))
        .expect("timeout");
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
                    let hdr = String::from_utf8_lossy(&raw[..hdr_end]);
                    let cl = hdr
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
}

struct MockGemini {
    url: String,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl MockGemini {
    #[expect(clippy::expect_used, reason = "mock HTTP server test helper")]
    fn start(contradicts: &'static str, restates: &'static str) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        listener.set_nonblocking(true).expect("nonblocking");
        let addr = listener.local_addr().expect("addr");
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop);
        let body = format!(
            r#"{{"answers":{{"comment_scontradicts-code":{{"type":"noul","noul":{contradicts}}},"comment_srestates-code":{{"type":"noul","noul":{restates}}}}},"usage":{{"total_input_tokens":80}}}}"#
        );
        let handle = thread::spawn(move || {
            while !stop_bg.load(Ordering::Acquire) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        stream.set_nonblocking(false).expect("blocking");
                        drain_http(&mut stream);
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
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
            stop,
            handle: Some(handle),
        }
    }
}

impl Drop for MockGemini {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(h) = self.handle.take() {
            drop(h.join());
        }
    }
}

#[test]
fn resolve_command_handoff_is_idempotent_and_rejects_implementer_and_conflicts() {
    let repo = TempDir::new().unwrap();
    init_repo_at(repo.path(), None);
    fs::create_dir_all(repo.path().join("src")).unwrap();
    fs::write(repo.path().join("src/lib.rs"), "pub fn a() {}\n").unwrap();
    git_ok(repo.path(), &["add", "."]);
    git_ok(repo.path(), &["commit", "-m", "init"]);

    fs::write(
        repo.path().join("src/lib.rs"),
        "/// Explains invariant.\npub fn a() -> i32 { 1 }\n",
    )
    .unwrap();
    git_ok(repo.path(), &["add", "src/lib.rs"]);

    // 1. Offline check emits 2 blind packets (one per built-in rule) and exits 3.
    let artifacts = TempDir::new().unwrap();
    let packets_path = artifacts.path().join("blind-packets.json");
    let check1 = run_cerno(
        repo.path(),
        &[
            "check",
            "--staged",
            "--format",
            "json",
            "--blind-packets",
            packets_path.to_str().unwrap(),
        ],
    );
    assert_eq!(check1.status.code(), Some(3));

    // 2. `implementer` reviewer is rejected at CLI parse time (Exit 2).
    let bad_role = run_cerno(
        repo.path(),
        &[
            "resolve",
            "--from-packet",
            packets_path.to_str().unwrap(),
            "--packet-index",
            "0",
            "--kind",
            "dismissed",
            "--reviewer",
            "implementer",
            "--rationale",
            "self override",
        ],
    );
    assert_eq!(bad_role.status.code(), Some(2));

    // 3. Empty rationale is rejected (Exit 2).
    let empty_rat = run_cerno(
        repo.path(),
        &[
            "resolve",
            "--from-packet",
            packets_path.to_str().unwrap(),
            "--packet-index",
            "0",
            "--kind",
            "dismissed",
            "--reviewer",
            "independent-agent",
            "--rationale",
            "   ",
        ],
    );
    assert_eq!(empty_rat.status.code(), Some(2));

    // 4. Resolve both packets via `--from-packet` as `independent-agent`.
    for idx in ["0", "1"] {
        let res = run_cerno(
            repo.path(),
            &[
                "resolve",
                "--from-packet",
                packets_path.to_str().unwrap(),
                "--packet-index",
                idx,
                "--kind",
                "dismissed",
                "--reviewer",
                "independent-agent",
                "--rationale",
                "Verified directly against function body.",
                "--evidence",
                "src/lib.rs:2",
            ],
        );
        assert_eq!(res.status.code(), Some(0));
        let out: Value = serde_json::from_slice(&res.stdout).unwrap();
        assert_eq!(out["schema"], "cerno.resolve.v1");
        assert_eq!(out["status"], "recorded");
    }

    // 5. Re-running identical resolution is idempotent (`already_present`).
    let dup = run_cerno(
        repo.path(),
        &[
            "resolve",
            "--from-packet",
            packets_path.to_str().unwrap(),
            "--packet-index",
            "0",
            "--kind",
            "dismissed",
            "--reviewer",
            "independent-agent",
            "--rationale",
            "Verified directly against function body.",
        ],
    );
    assert_eq!(dup.status.code(), Some(0));
    let dup_json: Value = serde_json::from_slice(&dup.stdout).unwrap();
    assert_eq!(dup_json["status"], "already_present");

    // 6. Conflicting resolution kind for the same premise+rule is rejected (Exit 2) without mutating ledger.
    let before_ledger = fs::read_to_string(repo.path().join(".cerno/resolutions.jsonl")).unwrap();
    let conflict = run_cerno(
        repo.path(),
        &[
            "resolve",
            "--from-packet",
            packets_path.to_str().unwrap(),
            "--packet-index",
            "0",
            "--kind",
            "confirmed",
            "--reviewer",
            "human",
            "--rationale",
            "Contradicts existing dismissal.",
        ],
    );
    assert_eq!(conflict.status.code(), Some(2));
    let after_ledger = fs::read_to_string(repo.path().join(".cerno/resolutions.jsonl")).unwrap();
    assert_eq!(before_ledger, after_ledger);

    // 7. Re-running offline `cerno check --base HEAD` now passes (Exit 0) with 2 Resolved(Dismissed).
    let check2 = run_cerno(
        repo.path(),
        &["check", "--base", "HEAD", "--format", "json"],
    );
    assert_eq!(check2.status.code(), Some(0));
    let report: Value = serde_json::from_slice(&check2.stdout).unwrap();
    assert_eq!(report["case_tally"]["resolved_dismissed"], 2);
}

#[test]
fn sarif_places_pr_changed_line_as_primary_and_stale_comment_as_related_location() {
    let trusted_root = TempDir::new().unwrap();
    let repo_dir = trusted_root.path().join("cerno-sarif");
    init_repo_at(&repo_dir, Some("git@github.com:Maru32768/cerno.git"));

    fs::create_dir_all(repo_dir.join("src")).unwrap();
    fs::write(
        repo_dir.join("src/lib.rs"),
        "/// Retries 3 times on failure.\npub fn run_task() -> u32 {\n    let retries = 3;\n    retries\n}\n",
    )
    .unwrap();
    git_ok(&repo_dir, &["add", "."]);
    git_ok(&repo_dir, &["commit", "-m", "init"]);

    // L2 edit: comment line 1 is UNCHANGED, line 3 inside the function body changed!
    fs::write(
        repo_dir.join("src/lib.rs"),
        "/// Retries 3 times on failure.\npub fn run_task() -> u32 {\n    let retries = 0;\n    retries\n}\n",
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
"#
        ),
    )
    .unwrap();

    // `comment/contradicts-code` -> 0.95 (Flag/warning), `comment/restates-code` -> 0.05 (Pass -> omitted from SARIF).
    let server = MockGemini::start("0.95", "0.05");
    let out_dir = TempDir::new().unwrap();
    let sarif_path = out_dir.path().join("cerno.sarif");

    let mut opts = CheckOptions::offline_defaults(CheckTarget::Staged, OutputFormat::Sarif);
    opts.authority_config = Some(cfg_path);
    opts.output = Some(sarif_path.clone());
    opts.retries = 0;
    opts.loopback_endpoint_override = Some(server.url.clone());

    let env = RuntimeEnv {
        home_dir: None,
        gemini_api_key: Some(Secret::try_new("test-key").unwrap()),
        typesafe_api_key: None,
    };

    let exec = run_check_with_env(&repo_dir, &opts, &env);
    assert_eq!(exec.status, ExitStatus::Ok);
    assert!(exec.stdout.is_none(), "--output must suppress stdout");

    let sarif_text = fs::read_to_string(&sarif_path).unwrap();
    // D-27: never embed raw source code in SARIF.
    assert!(!sarif_text.contains("let retries = 0"));
    assert!(!sarif_text.contains("Retries 3 times on failure"));

    let sarif: Value = serde_json::from_str(&sarif_text).unwrap();
    assert_eq!(sarif["version"], "2.1.0");
    assert_eq!(
        sarif["runs"][0]["invocations"][0]["executionSuccessful"],
        true
    );

    let rules = sarif["runs"][0]["tool"]["driver"]["rules"]
        .as_array()
        .unwrap();
    assert_eq!(rules.len(), 2);
    for r in rules {
        assert!(r["shortDescription"]["text"].is_string());
        assert!(r["fullDescription"]["text"].is_string());
        assert!(r["help"]["text"].is_string());
        assert!(r["properties"]["precision"].is_string());
    }

    // Only the Flagged contradicts-code rule is emitted; Pass is omitted.
    let results = sarif["runs"][0]["results"].as_array().unwrap();
    assert_eq!(results.len(), 1);
    let res = &results[0];
    assert_eq!(res["ruleId"], "comment/contradicts-code");
    assert_eq!(res["level"], "warning");
    assert!(res["partialFingerprints"]["cernoSubject/v1"].is_string());

    // Primary location is PR changed line 3 (not untouched comment line 1); comment is in relatedLocations!
    let primary_region = &res["locations"][0]["physicalLocation"]["region"];
    assert_eq!(primary_region["startLine"], 3);
    assert_eq!(primary_region["endLine"], 3);

    let related = res["relatedLocations"].as_array().unwrap();
    assert_eq!(related.len(), 1);
    assert_eq!(related[0]["physicalLocation"]["region"]["startLine"], 1);
    assert_eq!(related[0]["physicalLocation"]["region"]["endLine"], 1);

    // Offline incomplete run must mark `executionSuccessful: false` with an error notification (D-28).
    let mut offline_opts = CheckOptions::offline_defaults(CheckTarget::Staged, OutputFormat::Sarif);
    offline_opts.offline = true;
    let offline_exec = run_check_with_env(&repo_dir, &offline_opts, &RuntimeEnv::default());
    assert_eq!(offline_exec.status, ExitStatus::Incomplete);
    let offline_sarif: Value =
        serde_json::from_str(offline_exec.stdout.as_deref().unwrap()).unwrap();
    assert_eq!(
        offline_sarif["runs"][0]["invocations"][0]["executionSuccessful"],
        false
    );
    let notifs = offline_sarif["runs"][0]["invocations"][0]["toolExecutionNotifications"]
        .as_array()
        .unwrap();
    assert_eq!(notifs.len(), 1);
    assert_eq!(notifs[0]["level"], "error");
    assert_eq!(notifs[0]["descriptor"]["id"], "E300");

    // `--output` targeting `.cerno/resolutions.jsonl` or `cerno.toml` is rejected (Exit 2).
    let bad_out = run_cerno(
        &repo_dir,
        &[
            "check",
            "--staged",
            "--format",
            "sarif",
            "--output",
            "cerno.toml",
        ],
    );
    assert_eq!(bad_out.status.code(), Some(2));

    // `--output` and `--blind-packets` pointing to the same file is rejected (Exit 2).
    let collide_dir = TempDir::new().unwrap();
    let shared_path = collide_dir.path().join("shared.json");
    let collide = run_cerno(
        &repo_dir,
        &[
            "check",
            "--staged",
            "--format",
            "json",
            "--output",
            shared_path.to_str().unwrap(),
            "--blind-packets",
            shared_path.to_str().unwrap(),
        ],
    );
    assert_eq!(collide.status.code(), Some(2));
}

#[test]
fn statement_comment_inheriting_secret_owner_symbol_is_redacted_across_all_outputs() {
    let repo = TempDir::new().unwrap();
    init_repo_at(repo.path(), None);
    fs::create_dir_all(repo.path().join("src")).unwrap();
    fs::write(repo.path().join("src/lib.rs"), "pub fn init() {}\n").unwrap();
    git_ok(repo.path(), &["add", "."]);
    git_ok(repo.path(), &["commit", "-m", "init"]);

    // Statement-level comment inherits enclosing function name into `owner_symbol`;
    // the secret-shaped token is only in the enclosing symbol name, not in the comment or anchor line.
    let secret_symbol = "ghp_0123456789abcdef0123456789abcdef0123";
    let src = format!(
        "pub fn {secret_symbol}() -> i32 {{\n    // Keeps retry count bounded.\n    let retries = 3;\n    retries\n}}\n"
    );
    fs::write(repo.path().join("src/lib.rs"), src).unwrap();
    git_ok(repo.path(), &["add", "src/lib.rs"]);

    let artifacts = TempDir::new().unwrap();
    let packets_path = artifacts.path().join("packets.json");

    for format in [OutputFormat::Json, OutputFormat::Human, OutputFormat::Sarif] {
        let mut opts = CheckOptions::offline_defaults(CheckTarget::Staged, format);
        opts.offline = true;
        opts.blind_packets = Some(packets_path.clone());
        let exec = run_check_with_env(repo.path(), &opts, &RuntimeEnv::default());
        assert_eq!(exec.status, ExitStatus::Ok);
        let stdout = exec.stdout.unwrap_or_default();
        assert!(
            !stdout.contains(secret_symbol),
            "secret-shaped owner_symbol leaked into {format:?} stdout"
        );
        if format == OutputFormat::Json {
            assert!(
                stdout.contains("SecretSuspected"),
                "expected SecretSuspected classification for secret-named enclosing symbol"
            );
        } else if format == OutputFormat::Human {
            assert!(
                stdout.contains("Unjudgeable::SecretSuspected"),
                "expected human output to report Unjudgeable::SecretSuspected"
            );
        }
        let packets_raw = fs::read_to_string(&packets_path).unwrap_or_default();
        assert!(
            !packets_raw.contains(secret_symbol),
            "secret-shaped owner_symbol leaked into blind packets"
        );
    }
}

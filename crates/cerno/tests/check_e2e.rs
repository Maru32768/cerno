use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use cerno_kernel::gate::ResolutionKind;
use cerno_kernel::primitives::{Digest256, RepoRelPath, RuleId};
use cerno_kernel::review::{ResolutionRecord, ReviewerRole};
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
fn init_repo() -> TempDir {
    let tmp = TempDir::new().expect("tempdir");
    git_ok(tmp.path(), &["init", "-b", "main"]);
    git_ok(tmp.path(), &["config", "commit.gpgsign", "false"]);
    git_ok(tmp.path(), &["config", "user.name", "cerno-test"]);
    git_ok(tmp.path(), &["config", "user.email", "test@cerno.invalid"]);
    tmp
}

#[expect(clippy::expect_used, reason = "integration test helper")]
fn run_cerno(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_cerno"))
        .current_dir(dir)
        // Isolate offline E2E tests from any developer `~/.config/cerno/authority.toml` or API keys.
        .env_remove("HOME")
        .env_remove("USERPROFILE")
        .env_remove("GEMINI_API_KEY")
        .env_remove("TYPESAFE_API_KEY")
        .args(args)
        .output()
        .expect("cerno binary should execute")
}

#[test]
fn staged_zero_changes_exits_zero_with_empty_stderr_and_immutable_worktree() {
    let repo = init_repo();
    fs::create_dir_all(repo.path().join("src")).unwrap();
    fs::write(
        repo.path().join("src/lib.rs"),
        "/// Stable.\npub fn a() {}\n",
    )
    .unwrap();
    git_ok(repo.path(), &["add", "."]);
    git_ok(repo.path(), &["commit", "-m", "initial"]);

    let status_before = git_ok(repo.path(), &["status", "--porcelain"]);
    let out = run_cerno(repo.path(), &["check", "--staged", "--format", "json"]);
    let status_after = git_ok(repo.path(), &["status", "--porcelain"]);

    assert_eq!(out.status.code(), Some(0));
    assert_eq!(status_before, status_after);
    assert!(String::from_utf8_lossy(&out.stderr).is_empty());

    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(report["schema"], "cerno.check.v1");
    assert_eq!(report["complete"], true);
    assert_eq!(report["comment_tally"]["enumerated"], 0);
    assert_eq!(report["case_tally"]["expected_cases"], 0);
}

#[test]
fn staged_closes_l1_l2_l3_and_excludes_pure_line_shift() {
    let repo = init_repo();
    fs::create_dir_all(repo.path().join("src")).unwrap();
    let v1 = r#"/// Retries 3 times on failure.
#[inline]
pub fn fn_deleted_body() {
    retry(3);
}

/// Unchanged doc comment.
pub fn fn_shifted(x: i32) -> i32 {
    x
}

/// Old comment claim.
pub fn fn_comment_only() {}
"#;
    fs::write(repo.path().join("src/lib.rs"), v1).unwrap();
    git_ok(repo.path(), &["add", "."]);
    git_ok(repo.path(), &["commit", "-m", "v1"]);

    // L2: pure deletion inside fn_deleted_body (with #[inline] attribute — L3).
    // Line shift only on fn_shifted.
    // L1: comment-only edit on fn_comment_only.
    let v2 = r#"/// Retries 3 times on failure.
#[inline]
pub fn fn_deleted_body() {
}




/// Unchanged doc comment.
pub fn fn_shifted(x: i32) -> i32 {
    x
}

/// Updated comment claim.
pub fn fn_comment_only() {}
"#;
    fs::write(repo.path().join("src/lib.rs"), v2).unwrap();
    git_ok(repo.path(), &["add", "src/lib.rs"]);

    let out = run_cerno(repo.path(), &["check", "--staged", "--format", "json"]);
    assert_eq!(out.status.code(), Some(3));
    assert_eq!(
        String::from_utf8_lossy(&out.stderr).trim(),
        "cerno[E300]: offline mode active; external egress skipped"
    );

    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(report["comment_tally"]["enumerated"], 3);
    assert_eq!(report["comment_tally"]["selected"], 2);
    assert_eq!(report["comment_tally"]["excluded"]["Unchanged"], 1);
    assert_eq!(report["case_tally"]["expected_cases"], 4);
    assert_eq!(report["case_tally"]["transient"], 4);

    let symbols: Vec<&str> = report["cases"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|c| c["owner_symbol"].as_str())
        .collect();
    assert!(symbols.contains(&"fn_deleted_body"));
    assert!(symbols.contains(&"fn_comment_only"));
    assert!(!symbols.contains(&"fn_shifted"));
}

#[test]
fn staged_reads_index_blob_only_and_ignores_unstaged_worktree_edits() {
    let repo = init_repo();
    fs::create_dir_all(repo.path().join("src")).unwrap();
    fs::write(repo.path().join("src/lib.rs"), "pub fn base() {}\n").unwrap();
    git_ok(repo.path(), &["add", "."]);
    git_ok(repo.path(), &["commit", "-m", "base"]);

    // Stage version A into Git index.
    let staged_src = "/// Staged index comment alpha.\npub fn staged_fn() {}\n";
    fs::write(repo.path().join("src/lib.rs"), staged_src).unwrap();
    git_ok(repo.path(), &["add", "src/lib.rs"]);

    // Overwrite working tree with unstaged version B (must NOT be seen by `--staged`).
    let worktree_src =
        "/// Unstaged worktree comment BETA_SENTINEL.\npub fn worktree_only_fn() {}\n";
    fs::write(repo.path().join("src/lib.rs"), worktree_src).unwrap();

    let packet_dir = TempDir::new().unwrap();
    let packet_path = packet_dir.path().join("packets.json");

    let out = run_cerno(
        repo.path(),
        &[
            "check",
            "--staged",
            "--format",
            "json",
            "--blind-packets",
            packet_path.to_str().unwrap(),
        ],
    );
    assert_eq!(out.status.code(), Some(3));

    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    let symbols: Vec<&str> = report["cases"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|c| c["owner_symbol"].as_str())
        .collect();
    assert!(symbols.contains(&"staged_fn"));
    assert!(!symbols.contains(&"worktree_only_fn"));

    let packets_raw = fs::read_to_string(&packet_path).unwrap();
    assert!(packets_raw.contains("Staged index comment alpha."));
    assert!(!packets_raw.contains("BETA_SENTINEL"));

    // Verify structurally blind ReviewPacket never leaks System 1 fields.
    for forbidden in [
        "\"score\"",
        "\"judgment\"",
        "\"flag_at\"",
        "\"pass_below\"",
        "\"implementer\"",
        "\"objection\"",
    ] {
        assert!(
            !packets_raw.contains(forbidden),
            "blind packet leaked {forbidden}"
        );
    }
}

#[test]
fn base_mode_enumerates_non_ignored_untracked_files_and_keeps_worktree_immutable() {
    let repo = init_repo();
    fs::create_dir_all(repo.path().join("src")).unwrap();
    fs::write(repo.path().join(".gitignore"), "ignored/\n").unwrap();
    fs::write(repo.path().join("src/lib.rs"), "pub fn init() {}\n").unwrap();
    git_ok(repo.path(), &["add", "."]);
    git_ok(repo.path(), &["commit", "-m", "init"]);

    // Create a non-ignored untracked TypeScript file and an ignored Rust file.
    fs::write(
        repo.path().join("src/untracked.ts"),
        "/** Computes total sum. */\nexport function computeTotal(a: number, b: number) { return a + b; }\n",
    )
    .unwrap();
    fs::create_dir_all(repo.path().join("ignored")).unwrap();
    fs::write(
        repo.path().join("ignored/skip.rs"),
        "/// Ignored file doc.\npub fn should_not_appear() {}\n",
    )
    .unwrap();

    let status_before = git_ok(repo.path(), &["status", "--porcelain"]);
    let out = run_cerno(
        repo.path(),
        &["check", "--base", "HEAD", "--format", "json"],
    );
    let status_after = git_ok(repo.path(), &["status", "--porcelain"]);

    assert_eq!(status_before, status_after);
    assert_eq!(out.status.code(), Some(3));

    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    let cases = report["cases"].as_array().unwrap();
    assert_eq!(cases.len(), 2);
    assert!(cases.iter().all(|c| c["path"] == "src/untracked.ts"));
    assert!(cases.iter().all(|c| c["owner_symbol"] == "computeTotal"));
}

#[test]
fn resolution_ledger_reuses_valid_premise_invalidates_on_edit_and_rejects_conflicts() {
    let repo = init_repo();
    fs::create_dir_all(repo.path().join("src")).unwrap();
    fs::write(repo.path().join("src/lib.rs"), "pub fn init() {}\n").unwrap();
    git_ok(repo.path(), &["add", "."]);
    git_ok(repo.path(), &["commit", "-m", "init"]);

    let src_v1 = "/// Always returns 42.\npub fn answer() -> i32 { 42 }\n";
    fs::write(repo.path().join("src/lib.rs"), src_v1).unwrap();
    git_ok(repo.path(), &["add", "src/lib.rs"]);

    // First run: offline with no resolutions -> Exit 3, obtain premise digests.
    let first = run_cerno(repo.path(), &["check", "--staged", "--format", "json"]);
    assert_eq!(first.status.code(), Some(3));
    let first_report: Value = serde_json::from_slice(&first.stdout).unwrap();
    let cases = first_report["cases"].as_array().unwrap();
    assert_eq!(cases.len(), 2);

    // Write valid `.cerno/resolutions.jsonl` authored by an independent agent.
    let mut lines = Vec::new();
    for c in cases {
        let digest: Digest256 = serde_json::from_value(c["premise_digest"].clone()).unwrap();
        let rule_id = RuleId::try_new(c["rule_id"].as_str().unwrap()).unwrap();
        let rec = ResolutionRecord::try_new(
            digest,
            rule_id,
            RepoRelPath::try_new("src/lib.rs").unwrap(),
            ResolutionKind::Dismissed,
            ReviewerRole::IndependentAgent,
            "Verified function returns literal 42.".into(),
            vec!["src/lib.rs:2".into()],
        )
        .unwrap();
        lines.push(serde_json::to_string(&rec).unwrap());
    }
    fs::create_dir_all(repo.path().join(".cerno")).unwrap();
    fs::write(
        repo.path().join(".cerno/resolutions.jsonl"),
        format!("{}\n", lines.join("\n")),
    )
    .unwrap();
    git_ok(repo.path(), &["add", ".cerno/resolutions.jsonl"]);

    // Second run: all cases match ledger -> Exit 0 completely offline!
    let second = run_cerno(repo.path(), &["check", "--staged", "--format", "json"]);
    assert_eq!(second.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&second.stderr).is_empty());
    let second_report: Value = serde_json::from_slice(&second.stdout).unwrap();
    assert_eq!(second_report["complete"], true);
    assert_eq!(second_report["case_tally"]["resolved_dismissed"], 2);
    assert_eq!(second_report["case_tally"]["transient"], 0);

    // Third run: edit 1 byte in anchor code (`42` -> `43`) -> premise invalidated -> Exit 3!
    let src_v2 = "/// Always returns 42.\npub fn answer() -> i32 { 43 }\n";
    fs::write(repo.path().join("src/lib.rs"), src_v2).unwrap();
    git_ok(repo.path(), &["add", "src/lib.rs"]);
    let third = run_cerno(repo.path(), &["check", "--staged", "--format", "json"]);
    assert_eq!(third.status.code(), Some(3));
    let third_report: Value = serde_json::from_slice(&third.stdout).unwrap();
    assert_eq!(third_report["case_tally"]["resolved_dismissed"], 0);
    assert_eq!(third_report["case_tally"]["transient"], 2);

    // Fourth run: conflicting rows in `.cerno/resolutions.jsonl` -> Exit 2!
    let first_case = &cases[0];
    let digest: Digest256 = serde_json::from_value(first_case["premise_digest"].clone()).unwrap();
    let rule_id = RuleId::try_new(first_case["rule_id"].as_str().unwrap()).unwrap();
    let conflict = ResolutionRecord::try_new(
        digest,
        rule_id,
        RepoRelPath::try_new("src/lib.rs").unwrap(),
        ResolutionKind::Confirmed,
        ReviewerRole::Human,
        "Actually contradicts code.".into(),
        vec![],
    )
    .unwrap();
    lines.push(serde_json::to_string(&conflict).unwrap());
    fs::write(
        repo.path().join(".cerno/resolutions.jsonl"),
        format!("{}\n", lines.join("\n")),
    )
    .unwrap();
    git_ok(repo.path(), &["add", ".cerno/resolutions.jsonl"]);

    let fourth = run_cerno(repo.path(), &["check", "--staged", "--format", "json"]);
    assert_eq!(fourth.status.code(), Some(2));
    assert_eq!(
        String::from_utf8_lossy(&fourth.stderr).trim(),
        "cerno[E200]: invalid configuration or arguments"
    );
}

#[test]
fn secret_bearing_subject_is_unjudgeable_and_redacted_in_blind_packets() {
    let repo = init_repo();
    fs::create_dir_all(repo.path().join("src")).unwrap();
    fs::write(repo.path().join("src/lib.rs"), "pub fn init() {}\n").unwrap();
    git_ok(repo.path(), &["add", "."]);
    git_ok(repo.path(), &["commit", "-m", "init"]);

    let secret_token = "AKIAIOSFODNN7EXAMPLE";
    let src = format!(
        "/// Uses fallback key.\npub fn aws_key() -> &'static str {{ \"{secret_token}\" }}\n"
    );
    fs::write(repo.path().join("src/lib.rs"), src).unwrap();
    git_ok(repo.path(), &["add", "src/lib.rs"]);

    let packet_dir = TempDir::new().unwrap();
    let packet_path = packet_dir.path().join("secret-packets.json");

    // Default `--on-unjudgeable report` -> Exit 0 with unjudgeable counted and secret redacted.
    let report_out = run_cerno(
        repo.path(),
        &[
            "check",
            "--staged",
            "--format",
            "json",
            "--blind-packets",
            packet_path.to_str().unwrap(),
        ],
    );
    assert_eq!(report_out.status.code(), Some(0));
    let rep: Value = serde_json::from_slice(&report_out.stdout).unwrap();
    assert_eq!(rep["case_tally"]["unjudgeable"], 2);
    assert_eq!(rep["case_tally"]["transient"], 0);

    let packets_raw = fs::read_to_string(&packet_path).unwrap();
    assert!(!packets_raw.contains(secret_token));
    assert!(packets_raw.contains("[REDACTED:"));

    // Strict `--on-unjudgeable fail` -> Exit 1.
    let fail_out = run_cerno(
        repo.path(),
        &[
            "check",
            "--staged",
            "--format",
            "json",
            "--on-unjudgeable",
            "fail",
        ],
    );
    assert_eq!(fail_out.status.code(), Some(1));
}

#[test]
fn base_mode_still_enumerates_untracked_files_when_show_untracked_files_is_no() {
    let repo = init_repo();
    fs::create_dir_all(repo.path().join("src")).unwrap();
    fs::write(repo.path().join("src/lib.rs"), "pub fn init() {}\n").unwrap();
    git_ok(repo.path(), &["add", "."]);
    git_ok(repo.path(), &["commit", "-m", "init"]);
    git_ok(repo.path(), &["config", "status.showUntrackedFiles", "no"]);

    fs::write(
        repo.path().join("src/new_untracked.ts"),
        "// Computes price.\nexport function price() { return 10; }\n",
    )
    .unwrap();

    let out = run_cerno(
        repo.path(),
        &["check", "--base", "HEAD", "--format", "json"],
    );
    assert_eq!(out.status.code(), Some(3));
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    let cases = report["cases"].as_array().unwrap();
    assert_eq!(cases.len(), 2);
    assert!(cases.iter().all(|c| c["path"] == "src/new_untracked.ts"));
}

#[test]
fn secret_named_symbol_never_leaks_to_stdout_and_human_shows_unjudgeable_reason() {
    let repo = init_repo();
    fs::create_dir_all(repo.path().join("src")).unwrap();
    fs::write(repo.path().join("src/lib.rs"), "pub fn init() {}\n").unwrap();
    git_ok(repo.path(), &["add", "."]);
    git_ok(repo.path(), &["commit", "-m", "init"]);

    let secret_sym = "ghp_secret_token_identifier";
    let src = format!("/// Key helper.\npub fn {secret_sym}() {{}}\n");
    fs::write(repo.path().join("src/lib.rs"), src).unwrap();
    git_ok(repo.path(), &["add", "src/lib.rs"]);

    let json_out = run_cerno(repo.path(), &["check", "--staged", "--format", "json"]);
    assert_eq!(json_out.status.code(), Some(0));
    let json_text = String::from_utf8_lossy(&json_out.stdout);
    assert!(!json_text.contains(secret_sym));

    let human_out = run_cerno(repo.path(), &["check", "--staged", "--format", "human"]);
    assert_eq!(human_out.status.code(), Some(0));
    let human_text = String::from_utf8_lossy(&human_out.stdout);
    assert!(!human_text.contains(secret_sym));
    assert!(human_text.contains("Unjudgeable::SecretSuspected"));
}

#[test]
fn blind_packets_refuses_to_overwrite_resolution_ledger() {
    let repo = init_repo();
    fs::create_dir_all(repo.path().join(".cerno")).unwrap();
    let ledger_path = repo.path().join(".cerno/resolutions.jsonl");
    let original = "";
    fs::write(&ledger_path, original).unwrap();
    fs::write(repo.path().join("README.md"), "# cerno\n").unwrap();
    git_ok(repo.path(), &["add", "."]);
    git_ok(repo.path(), &["commit", "-m", "init"]);

    let out = run_cerno(
        repo.path(),
        &[
            "check",
            "--base",
            "HEAD",
            "--blind-packets",
            ".cerno/resolutions.jsonl",
        ],
    );
    assert_eq!(out.status.code(), Some(2));
    assert_eq!(fs::read_to_string(&ledger_path).unwrap(), original);
}

#[test]
fn unsupported_file_change_does_not_inflate_comment_tally() {
    let repo = init_repo();
    fs::write(repo.path().join("README.md"), "# initial\n").unwrap();
    git_ok(repo.path(), &["add", "."]);
    git_ok(repo.path(), &["commit", "-m", "init"]);

    fs::write(repo.path().join("README.md"), "# updated\n").unwrap();
    git_ok(repo.path(), &["add", "README.md"]);

    let out = run_cerno(repo.path(), &["check", "--staged", "--format", "json"]);
    assert_eq!(out.status.code(), Some(0));
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(report["comment_tally"]["enumerated"], 0);
    assert_eq!(report["skipped_files"]["UnsupportedLanguage"], 1);
    assert_eq!(report["case_tally"]["expected_cases"], 0);
}

#[test]
fn merge_conflict_index_stage_exits_two_with_static_diag() {
    let repo = init_repo();
    fs::create_dir_all(repo.path().join("src")).unwrap();
    fs::write(repo.path().join("src/lib.rs"), "pub fn v() -> i32 { 1 }\n").unwrap();
    git_ok(repo.path(), &["add", "."]);
    git_ok(repo.path(), &["commit", "-m", "base"]);

    git_ok(repo.path(), &["checkout", "-b", "branch-a"]);
    fs::write(repo.path().join("src/lib.rs"), "pub fn v() -> i32 { 2 }\n").unwrap();
    git_ok(repo.path(), &["commit", "-am", "a"]);

    git_ok(repo.path(), &["checkout", "main"]);
    fs::write(repo.path().join("src/lib.rs"), "pub fn v() -> i32 { 3 }\n").unwrap();
    git_ok(repo.path(), &["commit", "-am", "main-change"]);

    let merge = git(repo.path(), &["merge", "branch-a"]);
    assert!(!merge.status.success(), "expected merge conflict");

    let out = run_cerno(repo.path(), &["check", "--staged", "--format", "json"]);
    assert_eq!(out.status.code(), Some(2));
    assert_eq!(
        String::from_utf8_lossy(&out.stderr).trim(),
        "cerno[E200]: invalid configuration or arguments"
    );
}

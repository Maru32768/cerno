use std::process::Command;

#[test]
fn eval_cli_invalid_path_exits_two_and_does_not_leak_untrusted_path_to_stderr() {
    let canary = "command not found CERNO_EVAL_CANARY";
    let out = Command::new(env!("CARGO_BIN_EXE_cerno-eval"))
        .args([
            "metrics",
            "--records",
            canary,
            "--labels",
            canary,
            "--pass-below",
            "200000",
            "--flag-at",
            "850000",
        ])
        .output()
        .expect("spawn cerno-eval");
    assert_eq!(out.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!stderr.contains("CERNO_EVAL_CANARY"));
    assert!(!stderr.to_ascii_lowercase().contains("command not found"));
    assert!(stderr.contains("cerno[E200]"));
}

#[test]
fn eval_record_dataset_requires_out_of_repo_authority_even_with_cli_flags() {
    let unique = format!("cerno-eval-empty-home-{}", std::process::id());
    let empty_home = std::env::temp_dir().join(unique);
    drop(std::fs::remove_dir_all(&empty_home));
    std::fs::create_dir_all(&empty_home).expect("create temp dir");
    let out_file = empty_home.join("out.jsonl");
    let out = Command::new(env!("CARGO_BIN_EXE_cerno-eval"))
        .env("HOME", &empty_home)
        .env("USERPROFILE", &empty_home)
        .env("GEMINI_API_KEY", "dummy-key-should-never-send")
        .args([
            "record-dataset",
            "--dataset",
            "../../eval/canary/v1/canary.jsonl",
            "--out",
            out_file.to_str().expect("utf8 path"),
            "--provider",
            "gemini",
            "--model",
            "gemini-decision-1",
            "--allow-live-egress",
            "--paid-tier-confirmed",
        ])
        .output()
        .expect("spawn cerno-eval");
    let exists_after = out_file.exists();
    drop(std::fs::remove_dir_all(&empty_home));
    assert_eq!(out.status.code(), Some(3));
    assert!(!exists_after);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("cerno[E300]"));
}

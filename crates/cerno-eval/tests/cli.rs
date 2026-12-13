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

use std::process::Command;

#[test]
fn cli_info_exits_zero_with_offline_default_json_and_empty_stderr() {
    let out = Command::new(env!("CARGO_BIN_EXE_cerno"))
        .arg("info")
        .output()
        .expect("spawn cerno");
    assert!(out.status.success());
    assert!(
        out.stderr.is_empty(),
        "expected empty stderr, got {:?}",
        String::from_utf8_lossy(&out.stderr)
    );
    let val: serde_json::Value = serde_json::from_slice(&out.stdout).expect("valid JSON stdout");
    assert_eq!(val["name"], "cerno");
    assert_eq!(val["default_offline"], true);
    assert_eq!(val["persistent_s1_cache"], false);
}

#[test]
fn cli_usage_error_exits_two_and_does_not_echo_untrusted_argv_to_stderr() {
    let canary = "command not found CERNO_ARGV_CANARY";
    let out = Command::new(env!("CARGO_BIN_EXE_cerno"))
        .arg("--unknown-flag-xyz")
        .arg(canary)
        .output()
        .expect("spawn cerno");
    assert_eq!(out.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!stderr.contains("CERNO_ARGV_CANARY"));
    assert!(!stderr.to_ascii_lowercase().contains("command not found"));
    assert!(stderr.contains("cerno[E200]"));
}

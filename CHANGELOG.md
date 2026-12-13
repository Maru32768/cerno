# Changelog

All notable changes to `cerno` are documented in this file.

The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [0.1.0] - 2026-12-14

### Added
- **Pure deterministic kernel (`cerno-kernel`)**: `#![no_std]` + `alloc` core (`x86_64-unknown-none` verified) owning integer ppm `Score`, startup-validated `GateBand`, `evaluate_gate`, orthogonal `Severity` x `Judgment` (`Flag` / `Pass` / `Escalate`) x `Cause`, blind `ReviewPacket`, `ResolutionRecord`, 2-level accounting (`CommentTally` / `CaseTally`), static `DiagCode`, monotonic `Authority`, and `EvalRecord`.
- **AST extraction & change attribution (`cerno-extract`)**: Full `tree-sitter` enumeration for Rust and TypeScript/TSX with attribute-transparent doc attachment, enclosing symbol inheritance for statement comments, before/after AST comparison closing L1/L2/L3/L4 coverage gaps, and 40/40 (100%) 2-language anchoring accuracy.
- **Offline-default CLI (`cerno`)**:
  - `cerno check` (`--staged`, `--base <ref>`, `--format json|human|sarif`, `--output`, `--blind-packets`, `--offline`, `--provider`, `--model`) with worktree immutability and pure `gix` index blob reading.
  - `cerno resolve` (`--from-packet`, `--packet-index`, `--kind`, `--reviewer`, `--rationale`, `--evidence`) with `implementer` rejection, lock-protected atomic ledger replacement, idempotency, and conflict detection.
  - `cerno info` for deterministic trust and configuration inspection.
  - Out-of-repo `~/.config/cerno/authority.toml` trust boundary with monotonic repo-level narrowing (`cerno.toml`), secret redaction, fixed provider hosts, and local loopback `/v1/systemone` support.
  - SARIF 2.1.0 output placing PR changed lines as primary locations and stale comments in `relatedLocations`.
- **Evaluation & calibration harness (`cerno-eval`)**:
  - Independent Rust + TS/TSX calibration dataset (`eval/datasets/v1/calibration.jsonl`, 280 cases), strict Mondrian split-conformal calibration (`eval/calibration/v1/calibration.json`), T2 100% extractor-coupled replay gate (`mise run eval-t2`), and 32-case canary drift detection (`eval/canary/v1/`).
  - Pre-registered frozen `test` comparison harness (`cerno-eval compare-test`, exact two-sided McNemar test + 10,000-resample paired cluster bootstrap) and published quantitative evaluation ([ADR-0008](docs/adr/0008-v4-test-protocol-and-hypothesis.md), [Research 07](docs/research/07-v4-frozen-test-comparison.md)).
- **3-OS distribution**: GitHub Releases pipeline for `x86_64-unknown-linux-gnu`, `aarch64-apple-darwin`, and `x86_64-pc-windows-msvc` (`+crt-static`, verified CRT-independent via `dumpbin /dependents`), installable via `mise use github:Maru32768/cerno`.

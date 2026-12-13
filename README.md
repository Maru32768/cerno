# cerno

**Discern what matters.**

[日本語版(README.ja.md)](README.ja.md)

`cerno` is a Rust single-binary CLI for checking semantic software quality rules that deterministic linters alone cannot express. It combines full static AST enumeration (zero silent coverage drops), Decision models (System 1), pure Mondrian-calibrated gating, and blind-context agent handoff (System 2).

## Installation

Install the prebuilt binary for Linux (`x86_64`), macOS (`arm64`), or Windows (`x86_64`, CRT-static) via [mise](https://mise.jdx.dev/):

```bash
mise use github:Maru32768/cerno
cerno --version
```

## Quickstart

`cerno` runs offline by default and never sends source code externally without explicit out-of-repo user authorization.

```bash
# Inspect built-in offline defaults and runtime metadata as JSON (offline, exit 0)
cerno info

# Check staged changes offline (exit 0 when no comments changed; exit 3 when System 1 is required)
cerno check --staged --format human

# Emit SARIF 2.1.0 for GitHub Code Scanning
cerno check --base HEAD --format sarif --output cerno.sarif

# Record an independent System 2 resolution from a blind review packet
cerno resolve \
  --from-packet /tmp/blind-packets.json \
  --packet-index 0 \
  --kind dismissed \
  --reviewer independent-agent \
  --rationale "Verified directly against the function body." \
  --evidence src/lib.rs:12
```

To enable live System 1 evaluation, create an out-of-repo authorization file at `~/.config/cerno/authority.toml` and supply credentials through environment variables (`GEMINI_API_KEY` or `TYPESAFE_API_KEY`):

```toml
[[personal_workspaces]]
root_dir = "/path/to/your/work"
remote_host = "github.com"
remote_owner = "your-github-handle"
provider = "gemini"
model = "gemini-decision-1"
paid_tier_confirmed = true
```

## Architecture

The workspace enforces a strict unidirectional dependency DAG:

```text
cerno-eval ──▶ cerno ──▶ cerno-extract ──▶ cerno-kernel
```

- `crates/cerno-kernel`: `#![no_std]` + `alloc` pure deterministic core (verified via `x86_64-unknown-none`). Owns integer ppm `Score`, startup-validated `GateBand`, `evaluate_gate`, orthogonal `Severity` x `Judgment` (`Flag` / `Pass` / `Escalate`) x `Cause`, blind `ReviewPacket`, `ResolutionRecord`, 2-level accounting (`CommentTally` / `CaseTally`), `DiagCode`, `Authority`, and `EvalRecord`.
- `crates/cerno-extract`: Pure extraction and before/after AST subject comparison for Rust and TypeScript/TSX (`&[u8] -> Subject`).
- `crates/cerno`: Single-binary CLI shell (`check`, `resolve`, `info`), Git reader (`gix`), external provider adapters (`gemini-decision-1`, `jev-1.14.0`, local loopback `/v1/systemone`), SARIF 2.1.0 emitter, and resolution ledger.
- `crates/cerno-eval`: Independent offline Record/Replay evaluation, Mondrian calibration, canary drift, and benchmark harness (`publish = false`).

## Quantitative Evaluation

On the pre-registered frozen `test` dataset (`comment/contradicts-code`: 200 defects, 1,000 clean subjects across 200 Rust and TypeScript/TSX clusters; [ADR-0008](docs/adr/0008-v4-test-protocol-and-hypothesis.md), [Research 07](docs/research/07-v4-frozen-test-comparison.md)), the pre-registered primary hypothesis H1 (`cerno-primary` superiority over `jev-lint` v0.10.0) was **not met** (`claim_superiority_allowed: false`). Accordingly, `cerno` v0.1.0 does not claim overall superiority and ships built-in rules at `Advisory` severity.

| System | Recall (95% Wilson) | FPR (95% CI / 0-FP upper) | Silent Unmatched (Defect / Clean) | AUROC |
|---|---:|---:|---:|---:|
| `cerno` + `gemini-decision-1` | 81.5% (75.5–86.3%) | 0.50% (0.21–1.17%) | 0 / 0 | 0.9985 |
| `cerno` + `jev-1.14.0` | 89.5% (84.5–93.0%) | 0.00% (upper 0.30%) | 0 / 0 | 0.9978 |
| `jev-lint` v0.10.0 (shipped) | 88.0% (82.8–91.8%) | 5.50% (4.25–7.09%) | 20 / 100 | 0.9021 |
| `jev-lint` v0.10.0 (re-calibrated) | 78.0% (71.8–83.2%) | 0.00% (upper 0.30%) | 20 / 100 | 0.9021 |

## Development

Requires [mise](https://mise.jdx.dev/) (installs Rust 1.99.1, `x86_64-unknown-none`, `cargo-nextest`, and `cargo-deny`). See [docs/development.md](docs/development.md) for details.

```bash
mise install
mise run lint
mise run test
mise run eval-anchoring
mise run eval-t2
mise run bench
```

## Documentation

- [AGENTS.md](AGENTS.md) — workspace commands, architecture invariants, and security rules
- [GLOSSARY.md](GLOSSARY.md) — canonical domain vocabulary and avoided terms
- [CHANGELOG.md](CHANGELOG.md) — release history
- [docs/agent-integration.md](docs/agent-integration.md) — blank-context System 2 handoff, `jigu` gate, hooks, and SARIF CI
- [docs/development.md](docs/development.md) — local workflow, testing tiers, and offline evaluation gates
- [docs/release.md](docs/release.md) — 3-OS release pipeline and verification procedure
- [docs/adr/](docs/adr/) — immutable architectural decision records
- [docs/research/](docs/research/) — primary-source research and empirical benchmarks

## License

MIT. See [LICENSE](LICENSE) and [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).

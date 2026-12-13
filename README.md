# cerno

**Discern what matters.**

`cerno` is a Rust single-binary CLI for measuring and enforcing semantic software quality rules that deterministic linters alone cannot express. It combines full static enumeration (zero silent coverage drops), Decision models (System 1), pure calibration-backed gating, and blind-context agent handoff (System 2).

## Architecture

The workspace enforces a strict unidirectional dependency DAG:

```text
cerno-eval ──▶ cerno ──▶ cerno-extract ──▶ cerno-kernel
```

- `crates/cerno-kernel`: `#![no_std]` + `alloc` pure deterministic core (verified via `x86_64-unknown-none`). Owns integer ppm `Score`, startup-validated `GateBand`, `evaluate_gate`, orthogonal `Severity` x `Judgment` (`Flag` / `Pass` / `Escalate`) x `Cause`, blind `ReviewPacket`, `ResolutionRecord`, 2-level accounting (`CommentTally` / `CaseTally`), `DiagCode`, `Authority`, and `EvalRecord`.
- `crates/cerno-extract`: Pure extraction and before/after AST subject comparison (`&[u8] -> Subject`).
- `crates/cerno`: Single-binary CLI shell (offline by default; no persistent System 1 runtime cache in MVP).
- `crates/cerno-eval`: Independent offline Record/Replay evaluation, calibration, and benchmark harness (`publish = false`).

## Development

Requires [mise](https://mise.jdx.dev/) (installs Rust 1.99.1, `x86_64-unknown-none`, `cargo-nextest`, and `cargo-deny`).

```bash
mise install
mise run lint
mise run test
mise run eval-smoke
mise run bench
```

## Documentation

- [AGENTS.md](AGENTS.md) — workspace commands, architecture invariants, and security rules
- [GLOSSARY.md](GLOSSARY.md) — canonical domain vocabulary and avoided terms
- [docs/adr/](docs/adr/) — immutable architectural decision records
- [docs/research/](docs/research/) — primary-source research and empirical benchmarks

## License

MIT. See [LICENSE](LICENSE) and [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).

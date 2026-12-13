# cerno

**本当に重要なものを見極める。**

[English (README.md)](README.md)

`cerno`は、決定論リンタだけでは表現できない意味的なソフトウェア品質ルールを計測･強制するRust製の単一バイナリCLIである。AST全数計上(無音脱落ゼロ)、Decisionモデル(System 1)、純粋なMondrian較正ゲート、および白紙コンテキストのエージェント連携(System 2)を組み合わせる。

## インストール

[mise](https://mise.jdx.dev/)を使ってLinux(`x86_64`)･macOS(`arm64`)･Windows(`x86_64`、CRT静的リンク)のビルド済みバイナリを導入できる。

```bash
mise use github:Maru32768/cerno
cerno --version
```

## クイックスタート

`cerno`は既定でオフライン動作し、リポジトリ外の明示的なユーザー許可なしにソースコードを外部送信しない。

```bash
# 組み込みのオフライン既定設定とランタイム情報をJSONで確認する(オフライン、終了コード0)
cerno info

# ステージ済み差分をオフライン検査する(対象コメント0件なら終了コード0、System 1必要時は3)
cerno check --staged --format human

# GitHub Code Scanning向けにSARIF 2.1.0を出力する
cerno check --base HEAD --format sarif --output cerno.sarif

# 盲検精査パケットから独立System 2の解決記録を書き戻す
cerno resolve \
  --from-packet /tmp/blind-packets.json \
  --packet-index 0 \
  --kind dismissed \
  --reviewer independent-agent \
  --rationale "Verified directly against the function body." \
  --evidence src/lib.rs:12
```

ライブのSystem 1評価を有効にするには、リポジトリ外の`~/.config/cerno/authority.toml`に送信権限を記述し、APIキーを環境変数(`GEMINI_API_KEY`または`TYPESAFE_API_KEY`)で渡す。

```toml
[[personal_workspaces]]
root_dir = "/path/to/your/work"
remote_host = "github.com"
remote_owner = "your-github-handle"
provider = "gemini"
model = "gemini-decision-1"
paid_tier_confirmed = true
```

## アーキテクチャ

ワークスペースは厳格な単方向DAGを強制する。

```text
cerno-eval ──▶ cerno ──▶ cerno-extract ──▶ cerno-kernel
```

- `crates/cerno-kernel`: `#![no_std]`+`alloc`の純粋決定論コア(`x86_64-unknown-none`で検証)。整数ppmの`Score`、起動時検証済みの`GateBand`、`evaluate_gate`、直交する`Severity`×`Judgment`(`Flag`/`Pass`/`Escalate`)×`Cause`、盲検`ReviewPacket`、`ResolutionRecord`、2段会計(`CommentTally`/`CaseTally`)、`DiagCode`、`Authority`、`EvalRecord`を所有する。
- `crates/cerno-extract`: RustおよびTypeScript/TSX向けの純粋抽出器と前後AST照合(`&[u8] -> Subject`)。
- `crates/cerno`: 単一バイナリCLIシェル(`check`/`resolve`/`info`)、Git読取(`gix`)、外部プロバイダアダプタ(`gemini-decision-1`、`jev-1.14.0`、ローカルloopback `/v1/systemone`)、SARIF 2.1.0出力、解決台帳。
- `crates/cerno-eval`: 独立したオフラインRecord/Replay評価･Mondrian較正･カナリアドリフト･ベンチマークハーネス(`publish = false`)。

## 定量評価

事前登録した凍結`test`データセット(`comment/contradicts-code`: 欠陥200件･正常1,000件、RustおよびTypeScript/TSXの200クラスタ。[ADR-0008](docs/adr/0008-v4-test-protocol-and-hypothesis.md)、[Research 07](docs/research/07-v4-frozen-test-comparison.md))において、事前登録した主仮説H1(`cerno-primary`の`jev-lint` v0.10.0に対する優越)は**未達**(`claim_superiority_allowed: false`)となった。これに従い、`cerno` v0.1.0では総合優越を標榜せず、組み込みルールの既定重大度を`Advisory`のまま出荷する。

| 系統 | Recall(95% Wilson) | FPR(95% CI / 0件上限) | 無音脱落(欠陥 / 正常) | AUROC |
|---|---:|---:|---:|---:|
| `cerno` + `gemini-decision-1` | 81.5%(75.5–86.3%) | 0.50%(0.21–1.17%) | 0 / 0 | 0.9985 |
| `cerno` + `jev-1.14.0` | 89.5%(84.5–93.0%) | 0.00%(上限0.30%) | 0 / 0 | 0.9978 |
| `jev-lint` v0.10.0(出荷時) | 88.0%(82.8–91.8%) | 5.50%(4.25–7.09%) | 20 / 100 | 0.9021 |
| `jev-lint` v0.10.0(再較正) | 78.0%(71.8–83.2%) | 0.00%(上限0.30%) | 20 / 100 | 0.9021 |

## 開発

[mise](https://mise.jdx.dev/)が必要(Rust 1.99.1、`x86_64-unknown-none`、`cargo-nextest`、`cargo-deny`を導入)。詳細は[docs/development.md](docs/development.md)を参照。

```bash
mise install
mise run lint
mise run test
mise run eval-anchoring
mise run eval-t2
mise run bench
```

## ドキュメント

- [AGENTS.md](AGENTS.md) — ワークスペースコマンド･アーキテクチャ不変条件･セキュリティ規則
- [GLOSSARY.md](GLOSSARY.md) — 正本ドメイン用語集と回避語彙
- [CHANGELOG.md](CHANGELOG.md) — 変更履歴
- [docs/agent-integration.md](docs/agent-integration.md) — 白紙System 2連携･`jigu`ゲート･フック･SARIF CI
- [docs/development.md](docs/development.md) — ローカル開発手順･テスト層･オフライン評価ゲート
- [docs/release.md](docs/release.md) — 3 OSリリース手順と検証手順
- [docs/adr/](docs/adr/) — 不可逆なアーキテクチャ決定記録
- [docs/research/](docs/research/) — 一次資料調査と実測ベンチマーク

## ライセンス

MIT。詳細は[LICENSE](LICENSE)および[THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md)を参照。

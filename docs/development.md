# 開発ガイド(`docs/development.md`)

`cerno`ワークスペースの日常開発･テスト層･評価ゲートの実行手順をまとめる。アーキテクチャ不変条件とセキュリティ規則の正本は[AGENTS.md](../AGENTS.md)を参照。

## 1. ツールチェーンの導入

ツールバージョンは[mise.toml](../mise.toml)と[mise.lock](../mise.lock)で固定する(`rust = "1.99.1"`, `x86_64-unknown-none`, `cargo-nextest`, `cargo-deny`)。

```bash
mise install
```

## 2. 日常コマンド

| コマンド | 内容 | ネットワーク / APIキー |
|---|---|---|
| `mise run lint` | `cargo fmt --check`、`clippy --workspace --all-targets -- -D warnings`、`cerno-kernel`の`x86_64-unknown-none`ビルド、`cargo deny check bans licenses sources` | 不要 |
| `mise run test` | `cargo nextest run --workspace` + `cargo test --workspace --doc` | 不要 |
| `mise run eval-smoke` | 同梱スモークフィクスチャに対するオフラインReplay評価 | 不要 |
| `mise run eval-anchoring` | 2言語(Rust+TS/TSX)40件の対応づけ正答率検査($\ge 95\%$) | 不要 |
| `mise run eval-t2` | `eval/calibration/v1/`のT2網羅率100%ゲート(抽出器+`context_digest`+`rule_digest`照合) | 不要 |
| `mise run bench` | releaseバイナリの壁時計起動計測(5予熱+100回) | 不要 |
| `jigu gate` | コミット･push前の決定論ゲート実行 | 不要 |

## 3. テストと評価の分離

- **Software Tests(`mise run test`)**: すべて完全オフライン･リトライ0回で完結し、実APIキーや外部ネットワークに依存しない。HTTPエラー注入やタイムアウト検証はローカルloopbackの台本付きモックサーバで行う。
- **Replay Evaluation(`mise run eval-t2`)**: 組み込みルールの質問文･基準･抽出器(`cerno-extract`)を変更すると`request_digest`が変化して網羅率が100%未満になり、再較正が必要であることを自動で検知する。
- **Live Evaluation(`cerno-eval record-dataset` / `drift`)**: リポジトリ外の`authority.toml`(`--authority-config`)、明示フラグ(`--allow-live-egress --paid-tier-confirmed`)、および環境変数APIキー(`op-run cerno -- ...`)のすべてが揃った手動実行時のみ外部通信を行う。

## 4. `README.md`と`README.ja.md`の対維持

`crates/cerno/tests/readme_pair.rs`が`README.md`と`README.ja.md`の見出し階層･コードブロック言語･表の列数･リンク先の一致および`GLOSSARY.md`の回避語彙不在を自動検証する。片方を更新したら、必ずもう片方も同じ構造で更新する。

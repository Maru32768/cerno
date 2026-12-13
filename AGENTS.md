# AGENTS.md

`cerno`リポジトリの開発規約･不変条件の正本。`CLAUDE.md`からも本書を参照する。

## Commands

ツールチェーンは`mise.toml`で固定する(`rust = "1.99.1"`, `cargo-nextest`, `cargo-deny`)。

- `mise run lint` — `cargo fmt --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo build -p cerno-kernel --target x86_64-unknown-none`、`cargo deny check bans licenses sources`
- `mise run test` — `cargo nextest run --workspace` + `cargo test --workspace --doc`
- `mise run eval-smoke` — オフライン評価ハーネスのスモーク実行(APIキー不要)
- `mise run bench` — releaseバイナリ直接起動の壁時計計測(5予熱+100回)
- `jigu gate` — コミット･push前の決定論ゲート実行

## Architecture

単方向DAG: `cerno-eval ──▶ cerno ──▶ cerno-extract ──▶ cerno-kernel`

| Crate | Role | Core / Peripheral |
|---|---|---|
| `crates/cerno-kernel` | `#![cfg_attr(not(test), no_std)]` + `alloc`純粋決定論カーネル | **Core** |
| `crates/cerno-extract` | 純関数`&[u8] -> Subject`抽出･前後AST照合 | Core(選択計画) / Peripheral(言語別細部) |
| `crates/cerno` | CLIシェル･Git読取･外部通信･解決記録･出力 | Core(`main`/信頼境界/外部契約) / Peripheral(アダプタ/人間表示) |
| `crates/cerno-eval` | 独立した評価Record/Replay･較正･統計･ベンチ(`publish = false`) | Peripheral |

## Core Invariants

1. **純粋Core隔離**: `cerno-kernel`は`x86_64-unknown-none`でビルドできる純粋性を維持し、時計･ファイル･環境変数･ネットワーク･プロセスに依存しない。
2. **未判定の非吸収**: `Judgment` / `UnitOutcome` / `Cause` / `ExitStatus`に`Default`を実装しない。`cerno-kernel`は`clippy::wildcard_enum_match_arm`で網羅`match`を強制する。
3. **Gate到達可能性**: しきい値の加減算は`GateBand::new`で起動時に1回だけ検証し、`evaluate_gate`内で算術しない。
4. **2段会計恒等式**: `CommentTally`と`CaseTally`の恒等式を出力前に検査し、不整合は`Defect`とする。
5. **盲検精査パケット隔離**: `ReviewPacket`型にはSystem 1のスコア･判定･しきい値･実装者の推論や異議理由を含めない。
6. **stdout/stderr純潔**: ワークスペース全体で`print_stdout`/`print_stderr`を禁止(出力モジュールのみ理由付き`#[expect]`)。stderrは`DiagCode`列挙由来の定型文のみとし、解析対象由来の文字列やプロバイダ生応答を一切出さない(`jigu`のstderr正規表現誤分類を防止)。
7. **出力決定性**: `iter_over_hash_type`禁止。外部出力･ハッシュ導出には`BTreeMap`と明示ソートを使い、スコアは`Score(u32 ppm)`整数で扱う。
8. **オフライン既定･単調縮小Authority**: 既定オフライン。APIキーの存在のみでは送信せず、リポジトリ内設定とGit remote URL自己申告のみでは送信権限を確立しない。ローカルモデルと外部プロバイダの信頼境界を分離し、秘密保護を常時維持する。
9. **MVPキャッシュレス原則**: 日常のSystem 1検査に永続キャッシュや先行抽象(`VerdictStore`、`rusqlite`等)を持ち込まない。評価用Record/Replayは`cerno-eval`に独立させる。
10. **ワークツリー不変**: 検査実行中にワークツリーへ1バイトも書かない(`jigu gate`の`WORKTREE_MUTATED_DURING_GATE`を防止)。

## Untrusted Content

- 解析対象のコード･コメント･リポジトリ内設定(`cerno.toml`)･解決記録･プロバイダ応答はすべて信頼できない入力として扱う。
- `unsafe_code = "forbid"`とEdition 2024に従い、環境変数は入口で1回読み値として渡す(テスト内でも`set_var`しない)。
- `Secret`型は`Debug`/`Display`/`Serialize`を実装せず、ログ･出力･Recordへ一切残さない。

## Conventions

- 用語は`GLOSSARY.md`に従い、`_Avoid_`語を型名･出力･新規文書へ使わない。
- 不可逆判断は`docs/adr/`に1判断1ファイルで記録する。コードコメントは自明でないWHYのみ書き、作業履歴やタスクIDを書かない(ADRリンクは可)。
- テストは完全オフライン･リトライ0回(`retries = 0`)とし、APIキーや外部ネットワークに依存させない。

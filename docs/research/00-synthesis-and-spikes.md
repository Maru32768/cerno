# Phase 0共通調査パック統合インデックス･Neon事実スパイク結果

- 確定日: 2026-12-12
- 役割: Phase 1(独立設計コンペ: `Fable` / `Astra` / `Carbon`)へ渡す共通入力の索引、Neonによる追加事実スパイク結果、および4調査間の横断的な張力の整理。

## 1. 共通調査パックの構成

Phase 1の設計案は、必ず`PROMPT.md`と以下の4文書(および本書)を一次入力として参照すること。

1. `docs/research/01-decision-models-and-eval.md` — Decisionモデル/API一次仕様(Gemini Decision 1 / TypeSafe Jev / OpenRouter / Cloudflare Clef / ローカル`/v1/systemone`)、確率較正･Mondrian分割共形･検出力、S1→S2 Record/Replayの選択バイアス
2. `docs/research/02-jev-lint-and-rust-static-analysis.md` — `mizchi/jev-lint`のv0.10.0ソース分析と3つの致命的見逃し(L1〜L3)、`tree-sitter`と`ast-grep`、`gix`/`git2`/外部`git`のWindows MSVC実測、キャッシュキー設計
3. `docs/research/03-domains-system12-and-workflows.md` — ローカル`jigu`(実測スパイク含む)･`pstack`系スキルの実態、7品質ドメインのマトリクス、System 1/2境界と解決台帳、終了コード0〜4、SARIF 2.1.0とGitHub Code Scanning制約
4. `docs/research/04-rust-architecture-ops-and-security.md` — `lattice`規約の純Rust最小翻訳、Workspace/同期HTTP/SQLite(WAL)のWindows実測、Software Test / Replay Eval / Live Evalの3層分離、障害マトリクス、脅威モデル

## 2. NeonによるPhase 0事実スパイク結果(2026-12-12実測)

4本の調査で挙がった｢Phase 1の前に確定すべき構造的リスク｣のうち、ローカルでAPI課金なしに検証できる4点を実測確認した。

### F1. `cerno-core`のcrates.io名前衝突の実態(R04 U14)
- **[事実]** `https://github.com/cebor/cerno`(2026-09-23作成、2026-12-09更新、MIT、スター1)が、まさに同領域のプロジェクト(説明: `Typed decisions from a locally hosted model: noul, choice and score read from one token's logprobs.`)として`cerno-core` 0.1.4をcrates.ioに公開済み。
- **[事実]** crates.ioに`cerno`と`cerno-cli`は未登録。
- **[設計への制約]** Workspace内の純粋Coreクレートを`cerno-core`と命名する場合、`publish = false`に留めるなら衝突しないが、将来crates.ioへ公開する可能性がある場合は名前衝突が確定する(公開はバイナリクレート`cerno`のみとするか、内部クレート名を別名にするか、`cerno`プロジェクト自体の公開名を含めPhase 2のトレードオフ論点として扱う)。

### F2. crate別`clippy.toml`はルートの`clippy.toml`を継承せず上書きする(R04 U7)
- **[実測]** rustc/clippy 1.99.1で2クレート検証を実行。ワークスペースルートに`allow-unwrap-in-tests = true`を置き、`crates/core/clippy.toml`に`disallowed-methods`のみを書いたところ、`crates/core`の`#[test]`内で`clippy::unwrap_used`が発火して失敗(`CLIPPY_EXIT=101`)した。
- **[設計への制約]** `cerno-core`の純粋性をcrate専用`clippy.toml`で強制するなら、テスト許可キー(`allow-unwrap-in-tests`等)も`crates/cerno-core/clippy.toml`に明示複製する必要がある(またはテスト許可を保った同期テストを置く)。

### F3. `.git/index`末尾20バイトチェックサムは`index.skipHash=true`で常に全ゼロになる(R02 U2)
- **[実測]** Git for Windows 2.53.0で`git config index.skipHash true`を設定すると、ステージ内容を変えて`git add`しても`.git/index`末尾20バイトは常に`00-00-...-00`になった(既定では内容に応じたSHA-1)。
- **[設計への制約]** R02が提案した｢`.git/index`末尾チェックサムをそのままP1スタンプに使う｣方式は、`index.skipHash=true`のリポジトリで**無音の偽キャッシュヒット(見逃し)**を起こすため危険。P1高速終了を導入するなら、末尾20バイトに頼らず`.git/index`ファイル全体(通常100KB前後、BLAKE3/SHA-256で0.1ms未満)をハッシュするか、`[Post-MVP]`(R04 D-P3)として先に正確な`gix`経路を固めるべきである。

### F4. ローカル環境のGit hookはグローバル`core.hooksPath`経由で必ず`bash`を通る(R02 U15 / R03 U11 / R04 U2)
- **[実測]** `C:\Users\maru3\.config\git\hooks\chain-local`は`#!/usr/bin/env bash`で書かれており、`$common_dir/hooks/$hook_name`に転送する。したがって本環境では`.exe`直置きで`sh.exe`の46〜77msを消すことはグローバル設定を変えない限りできない。
- **[設計への制約]** 性能予算は｢`cerno`プロセス内の滞在時間｣と｢`cerno`直接起動の壁時計(Windows下限約14ms)｣で定義し、hookラッパーや`mise` shim(+250〜310ms)は外部コストとして分離する。

### F5. ライブAPIスパイク(R01 S1 / S2 / S3、R02 U8)の現状
- **[事実]** 本環境には現在`GEMINI_API_KEY` / `GOOGLE_API_KEY` / `OPENROUTER_API_KEY` / `TYPESAFE_API_KEY` / `CLOUDFLARE_API_TOKEN`のいずれも未設定。
- **[設計への制約]** Gemini Decision 1のコード判定精度･0.99張り付き誤り率(S1)、月$40クレジットの実効相殺(S2)、state内同居/質問同居によるスコア変動(S3/U8)は**未検証のままPhase 1へ進む**。したがってPhase 1の設計は、｢S1でGemini Decision 1が目標精度に届かなかった場合に、`POST /v1/systemone`互換バックエンド(TypeSafe Jev / OpenRouter)へ無痛で第一級を切り替えられる構成｣と｢S1/S2/S3をBootstrap直後の最初のゲートとして実行する検証計画｣を必ず組み込むこと。

## 3. 4調査間で調整すべき横断的論点(Phase 1で明確に決断すること)

Phase 1の各設計案は、以下の6つの張力に対して曖昧さを残さず明確な設計判断を下すこと。

1. **System 2失敗･予算切れ時の状態遷移(R03 D-18 vs R04 §3.11)**:
   - R03は｢System 1のVerdictは有効なので`ESCALATE`のまま残す(未判定にしない)｣とし、R04は｢`Indeterminate(System2Aborted)`｣とする。どちらを採り、終了コード･SARIF･再実行挙動がどう整合するかを型と状態遷移表で明示せよ。
2. **設定の信頼階層と`jigu`指紋の整合(R03 C-4/D-29 vs R04 S12)**:
   - R03は｢判定に効く設定はリポジトリ設定かCLIのみ(ユーザー設定･環境変数不可)｣とし、R04は｢リポジトリ設定は信頼できない入力(接続先変更･閾値緩和の攻撃面)｣とする。｢エンドポイント/鍵/送信許可/予算上限(信頼境界)｣と｢ルール/ポリシー/しきい値(再現性･`jigu`保護対象)｣を型と設定層でどう分離するか。
3. **終了コード4(内部エラー)とRust `panic`(R03 D-13/U-5 vs R04 D-A5/§3.11)**:
   - `panic = "unwind"`を採る場合、解析単位の`catch_unwind`→`Indeterminate(Internal)`(終了コード3)と、トップレベル未捕捉panic→終了コード4(vs Rust既定101)をどう設計するか。
4. **キャッシュ/Record(ワークツリー外SQLite)と解決台帳(リポジトリ内JSONL)と評価Record(JSONL)の3ストア整理**:
   - `cerno check`がワークツリーへ一切書かない制約(R03 C-2)と、並列8プロセス同時書込耐性(R04 M4)、キャッシュにソース本文を持たない制約(R04 S15)、Replay評価の完全性(R01 3.5)を同時に満たす永続化アーキテクチャ。
5. **`KILL` / `KEEP`の語彙と汎用ドメイン拡張(R03 4.4)**:
   - コメント領域固有の動詞(`KILL`/`KEEP`)をCoreの型名として維持するか、より汎用な判定語彙(例: `Flag`/`Pass`/`Escalate`等)を採り、ドメイン別表示名で翻訳するか。
6. **1対象1要求(R01 D15 / R02 D26)と較正キーの粒度**:
   - 1対象(comment+code)を1 stateとし、該当ルール群を複数質問で束ねる形を既定にするか。S3/U8で質問同居のスコア変動が有意だった場合にスキーマを壊さず対応できるか。

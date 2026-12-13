# ADR-0005: CLI外部契約、重大度×停止マトリクス、解決記録、信頼設定の詳細仕様

- ステータス: 承認済み(2026-12-13)
- 範囲: `[MVP]`(V1〜V4の実装契約正本)

## コンテキスト

ADR-0002〜0004で骨格を定めた6つの詳細契約(重大度区分、終了コード詳細、解決記録書式、盲検精査パケット連携、リポジトリ外信頼設定スキーマ、評価用Record識別キー)を、V1実装着手に先立ち曖昧さなく確定する。

## 決定

### 1. 重大度区分と停止マトリクス

`Severity`は`Advisory` / `Standard` / `High`の3段階とし、`Judgment` / `ResolutionKind` / `Cause`と直交させる。

| 状態 | `Advisory` | `Standard` | `High` |
|---|---|---|---|
| `Judged(Pass)` / `Resolved(Dismissed)` | 通過(0) | 通過(0) | 通過(0) |
| `Judged(Flag)` / `Resolved(Confirmed)` | 警告通過(0) | 停止(1) | 停止(1) |
| `Judged(Escalate)` | 報告+盲検パケット(0) | 報告+盲検パケット(0) | 報告+盲検パケット(0) |
| `Resolved(Unresolved)` | 警告通過(0) | 警告通過(0) | 人間判断待ち停止(1) |
| `Indeterminate(Unjudgeable)` | `on_unjudgeable`に従う | `on_unjudgeable`に従う | `on_unjudgeable`に従う |
| `Indeterminate(Transient)` | 未完了(3) | 未完了(3) | 未完了(3) |
| `Indeterminate(Defect)` | 内部欠陥(4) | 内部欠陥(4) | 内部欠陥(4) |

- 出荷時の既定ルールは較正完了･昇格承認まで`Advisory`とする。
- `on_unjudgeable`の既定値は`ReportOnly`(0で件数と理由を報告)とし、`jigu`等の厳格ゲートでは`Fail`(1)を選択できる。

### 2. 終了コード体系(0〜4)

- `0`: 全Case完了かつ停止対象なし(変更対象0件を含む)
- `1`: 停止対象の`Flag` / `Resolved(Confirmed)` / 高重大度`Resolved(Unresolved)` / `on_unjudgeable=Fail`時の`Unjudgeable`
- `2`: CLI引数不正、設定不正、較正不一致、解決台帳の破損または相反する解決行、Gitコンフリクトステージ検出
- `3`: 停止対象は無いが`Transient`が1件以上(`jigu`の`envBlockedExitCodes: [3]`対象)
- `4`: `Defect`(単位panic･最上位panic･2段会計恒等式破綻･HTTP 400 InvalidArgument)
- 優先順位: `2 > 4 > 1 > 3 > 0`。

### 3. 解決記録(`.cerno/resolutions.jsonl`)と前提失効

- 配置: `<repo>/.cerno/resolutions.jsonl`(1解決1行JSONL、`cerno check`はRead-Only)。
- 前提digest: `BLAKE3("cerno.premise.v1", [rule_id, rule_digest, normalized_comment, normalized_anchor, context_digest])`。対象･関連文脈･ルールのいずれかが1バイトでも変化すれば一致せず自動再検査となる。
- 競合検査: 同一`(premise_digest, rule_id)`に異なる`ResolutionKind`が並んだ場合、後勝ちで黙殺せず終了コード`2`で停止する。同一内容の重複行は冪等に統合する。
- 自己上書き禁止: `reviewer`は`independent_agent`または`human`のみ受理し、`implementer`はデシリアライズ時に拒絶する。

### 4. 盲検精査パケット(`ReviewPacket`)連携プロトコル

- `cerno check`は既定でワークツリーへ一切書かない。`--blind-packets <path>`を明示指定した場合のみ、精査対象(`Escalate`、代替検査可能な`Unjudgeable`等)の`ReviewPacket`配列JSONを指定パス(例: `jigu`の`{artifacts_dir}/blind-packets.json`)へ書き出す。
- `ReviewPacket`型には`score` / `judgment` / `flag_at` / `pass_below` / `implementer` / `objection`を含めない。

### 5. リポジトリ外ユーザー信頼設定スキーマ(`~/.config/cerno/authority.toml`)

- リポジトリ内の`cerno.toml`やCLI引数では送信権限を拡大できない。
- 個人アカウント一括許可(`[[personal_workspaces]]`): 正規化ローカル基準ディレクトリ`root_dir`の包含**かつ**Git remote URLのアカウント一致を両方必須とする(remote URL単独の自己申告では許可しない)。
- 業務リポジトリ許可(`[[repo_grants]]`): 正規化ローカルリポジトリ経路`repo_path` + `provider` + 版固定`model` + `paid_tier_confirmed = true`を明示指定する。
- ローカルモデル境界(`[local_models]`): 外部プロバイダとは独立した`enabled`フラグと`loopback_only = true`で管理する。

### 6. 評価用Record識別キー(`EvalRecord.request_digest`)

- 暫定第1候補として、正規化した推論リクエスト要素のBLAKE3ハッシュ`BLAKE3("cerno.eval_req.v1", [provider, requested_model, model_epoch, rule_id, rule_digest, context_layer, normalized_state, normalized_question])`を採用し、G0で妥当性を確認して確定する。

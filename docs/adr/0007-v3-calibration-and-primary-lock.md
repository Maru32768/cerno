# ADR-0007: V3独立較正による主系最終確定･Mondrianしきい値固定･ワイヤ質問ID規約

- ステータス: 承認済み(2026-12-13)
- 根拠データ: `eval/datasets/v1/calibration.jsonl`(280件)、`eval/calibration/v1/calibration.json`、`eval/canary/v1/`(32件)、`eval/datasets/v1/anchoring.jsonl`(40件)
- 関連: ADR-0001〜0006

## コンテキスト

ADR-0006ではG0(`fit`749件)に基づき`gemini-decision-1`を暫定主系、`jev-1.14.0`を対等副系とした。V3では`fit`と独立したRust+TypeScript/TSX較正データセットv1(各ルール正常100件･欠陥40件、計280件)を構築し、Mondrian分割共形較正($\alpha_c = 0.01$、$\alpha_d = 0.05$)によりしきい値を確定し、主系モデルの最終決定、32件カナリアベースライン、および実APIで判明したワイヤ質問ID制約を固定する。

## 決定

### 1. 2言語対応づけ正答率と抽出器改善

- `eval/datasets/v1/anchoring.jsonl`(Rust 20件+TS/TSX 20件=40件)に対し、`cerno-extract`は**40/40 (100.0%、Rust 100.0%･TS/TSX 100.0%)**を達成した(完了条件$\ge 95\%$を充足)。
- 関数内文(`let`/`if`等)のコメントについても囲む関数･クラス名を`owner_symbol`へ継承し、未変更コメントのスキップ精度と診断表示を向上させた。

### 2. Mondrian分割共形較正結果と主系モデルの最終確定

独立`calibration`280件の実測スコアに対するMondrian分割共形較正($\alpha_c = 0.01$、$\alpha_d = 0.05$)結果は以下の通り(`eval/calibration/v1/calibration.json`):

| モデル | `wobble` | ルール | `pass_below` | `flag_at` | 0.99飽和汚染 | 実測FPR | 実測Recall | 昇格候補 |
|---|---|---|---|---|---|---|---|---|
| `gemini-decision-1` | `0 ppm` | `comment/contradicts-code` | `0.790846` | `0.837116` | `0.0%` | `0.0%` (0/100) | `92.5%` (37/40) | `Standard` |
| `gemini-decision-1` | `0 ppm` | `comment/restates-code` | `0.558137` | `0.558137` | `0.0%` | `0.0%` (0/100) | `100.0%` (40/40) | `Standard` |
| `jev-1.14.0` | `70,000 ppm` | `comment/contradicts-code` | `0.595` (実効`0.525`) | `0.595` (実効`0.665`) | `0.0%` | `0.0%` (0/100) | `100.0%` (40/40) | `Standard` |
| `jev-1.14.0` | `70,000 ppm` | `comment/restates-code` | `0.620` (実効`0.550`) | `0.620` (実効`0.690`) | `0.0%` | `0.0%` (0/100) | `100.0%` (40/40) | `Standard` |

- **主系最終確定**: G0(`fit`749件でのAUROC 0.9859 vs 0.9558、FPR$\le 1\%$揃い再現率83.3% vs 69.2%、McNemar $p=0.00049$、揺らぎ`0 ppm`)とV3独立較正(両ルールで目標FPR･高再現率を達成、0.99飽和汚染0%)を総合し、**`gemini-decision-1`を第一級主系、`jev-1.14.0`を対等副系として最終確定**する。
- **既定重大度の維持(ADR-0005 §1)**: `cerno`ランタイムはV3較正バンド(`calibration.json`)を`(provider, model, rule_id, rule_digest)`完全一致で適用する一方、組み込みルールの出荷時既定重大度はV4凍結`test`検証の完了まで`Advisory`を維持する。`rule_digest`が一致しない未較正ルール･ローカルモデルは自動的に暫定バンド(`Advisory`)へフォールバックする。

### 3. Gemini Decisions APIのワイヤ質問ID制約の構造的封じ込め

- 実API較正で、Gemini Decisions APIが`questions`マップのキーに対し`1-64 characters matching [A-Za-z0-9_-]+`を強制し、`/`を含む`RuleId`(`comment/contradicts-code`)をHTTP 400(`invalid_request`)で拒絶することが判明した。
- **単射ワイヤ質問ID変換**: 対策として、`RuleSpec`の内部ID(`comment/contradicts-code`)とワイヤ送信キー(`_`→`__`、`/`→`_s`の単射変換で`comment_scontradicts-code`、64文字超または非ASCII時は予約接頭辞`q_0<32hex>`)を通信境界で決定論的に往復変換し、さらに`validate_request_envelope`で送信前に`[A-Za-z0-9_-]{1,64}`を検査して不正キー送信および衝突を構造的に不可能にする。

### 4. T2網羅率100%ゲートと32件カナリア(`drift`)

- `cerno-eval t2-gate`は全ケースを`cerno-extract::extract_file`と`format_subject_state`に通して`context_digest`込みの`request_digest`を再計算し、`eval/calibration/v1/`の記録との網羅率100%(280/280、`Failed`件数0)および`calibration.json`の`rule_digest`一致を強制する。抽出器･アンカー･プロンプトの変更時に記録が古ければ即座に検出し、不要なPRでは完全オフラインで通過する。
- `eval/canary/v1/`の32件カナリアベースラインに対し、`cerno-eval drift`でスコア変動(`max_abs_delta_ppm`)･境界反転(`boundary_flips`)･`reported_model`変更を検知する。`record-dataset`とライブ`drift`も`cerno`本体と同じリポジトリ外`authority.toml`による送信権限チェック(`resolve_user_trust`+`Authority::narrowed_by`)を必須とする。

## 結果と影響

- `cerno check`は起動時に埋め込み較正マニフェストを検証し、較正済みの`GateBand`をルール別に適用する。
- V4([Issue #6](https://github.com/Maru32768/cerno/issues/6))では本ADRのしきい値と主系設定を凍結したまま独立`test`セットを開封し、`jev-lint` v0.10.0との定量比較を行う。

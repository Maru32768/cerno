# Research 06: V3独立較正･2言語対応づけ･`jigu`実測･SARIF U-6検証結果

- 実施日: 2026-12-13
- 関連Issue: [Issue #5 (V3)](https://github.com/Maru32768/cerno/issues/5)、[ADR-0007](../adr/0007-v3-calibration-and-primary-lock.md)

## 1. 2言語対応づけ正答率ベンチマーク(`anchoring-eval`)

Rust 20件+TypeScript/TSX 20件の計40件(`eval/datasets/v1/anchoring.jsonl`)で`cerno-extract`のコメント抽出･シンボル帰属･アンカー範囲を検証した。

- 初回測定で40件中40件のアンカーコード範囲は一致した一方、関数内の文コメント(`let`/`if`)5件で`owner_symbol`が`None`になっていた。
- `crates/cerno-extract/src/parser.rs`で関数内文アンカーが囲む関数･メソッド･クラス名を`owner_symbol`へ継承するよう改善した結果、最終成績は**40/40 (100.0%、Rust 20/20･TS/TSX 20/20)**となり、完了条件($\ge 95\%$)を満たした。

## 2. Gemini Decisions APIの質問ID制約の実測発見

V3独立較正の初回ライブ実行で、全280件がGemini Decisions APIからHTTP 400(`RequestRejected`)を返した。最小プローブで生応答を確認したところ、以下の未文書化制約が判明した:

```text
comment/contradicts-code -> 400 {"error":{"message":"* CreateDecisionRequest.questions[comment/contradicts-code]: question IDs must be 1-64 characters matching [A-Za-z0-9_-]+\n","code":"invalid_request"}}
comment_contradicts_code -> 200 {"answers":{"comment_contradicts_code":{"confidence":0.99,"noul":0.01,"type":"noul"}},...}
```

- 構造対策として、`rules.rs`に単射の決定論ワイヤキー変換(`encode_wire_question_id`: `_`→`__`、`/`→`_s`、64文字超は`q_0<32hex>`)を追加し、`http.rs::validate_request_envelope`で送信前に全キーの`[A-Za-z0-9_-]{1,64}`を強制検証するよう変更した。

## 3. 独立較正データセットv1(280件)のMondrian分割共形較正

G0の`fit`(749件)と完全に独立したRust+TS/TSXデータセット(`eval/datasets/v1/calibration.jsonl`: 2ルール×[正常100件+欠陥40件]=280件)を全件`cerno-extract::extract_file`+`format_subject_state`経由で実API記録し、同点安全上限(`q_clean + 1`)のMondrian分割共形較正($\alpha_c=0.01$･$\alpha_d=0.05$)を適用した。

| プロバイダ | モデル | `wobble` | ルール | `pass_below` | `flag_at` | AUROC | Brier | 実測FPR | 実測Recall | 0.99汚染 |
|---|---|---|---|---|---|---|---|---|---|---|
| Gemini | `gemini-decision-1` | `0 ppm` | `comment/contradicts-code` | `790,846` | `837,116` | `0.9992` | `0.0391` | `0.0%` (0/100) | `92.5%` (37/40) | `0.0%` |
| Gemini | `gemini-decision-1` | `0 ppm` | `comment/restates-code` | `558,137` | `558,137` | `1.0000` | `0.0072` | `0.0%` (0/100) | `100.0%` (40/40) | `0.0%` |
| TypeSafe | `jev-1.14.0` | `70,000 ppm` | `comment/contradicts-code` | `595,000` (実効`525,000`) | `595,000` (実効`665,000`) | `1.0000` | `0.0181` | `0.0%` (0/100) | `100.0%` (40/40) | `0.0%` |
| TypeSafe | `jev-1.14.0` | `70,000 ppm` | `comment/restates-code` | `620,000` (実効`550,000`) | `620,000` (実効`690,000`) | `1.0000` | `0.0232` | `0.0%` (0/100) | `100.0%` (40/40) | `0.0%` |

- T2網羅率ゲート(`cerno-eval t2-gate`): Gemini 280/280 (100%)、TypeSafe 280/280 (100%)、`manifest_rule_digest_matches: true`。
- 32件カナリア(`eval/canary/v1/`): Gemini 32/32、TypeSafe 32/32のベースラインを記録し、`cerno-eval drift`でスコア変動･境界反転･モデル版ドリフトの検知を単体テストおよびCLIで検証した。

## 4. `jigu`実測再現(`ENV_BLOCKED`･実Gemini `PASS`･`FLAKY_WARNING`)

一時Gitリポジトリで実際の`jigu gate --json`から`cerno check --base HEAD --format json --output {artifacts_dir}/cerno.json`を起動し、3シナリオを実測した。

| シナリオ | 条件 | `cerno`終了コード | `jigu`結果(`outcome`) | 所要時間 | 確認事項 |
|---|---|---|---|---|---|
| A | `--offline` | `3` | `ENV_BLOCKED` | `1211 ms` | `envBlockedExitCodes: [3]`で環境障害へ正しく分類。ワークツリー不変 |
| B | `op-run cerno`+実Gemini | `0` | `PASS` (`verified: true`) | `666 ms` | 実API呼出+`--output`/`--blind-packets`出力で`WORKTREE_MUTATED_DURING_GATE`ゼロ、`FLAKY_WARNING`ゼロ |
| C1→C2 | 同一ツリー(`04f8e2ad`)で応答がExit 1→Exit 0へ揺らぐモック | `1`→`0` | `TEST_FAILED`→`FLAKY_WARNING` | `49 ms` / `53 ms` | 同一入力での非決定性反転を`jigu`が`FLAKY_WARNING`として捕捉することを実測確認 |

この実測により、Geminiの実行間揺らぎ`0 ppm`が`jigu`の決定論ゲート運用で`FLAKY_WARNING`を避ける上で本質的であることが確認された。

## 5. SARIF 2.1.0とU-6確認結果

- GitHub Code Scanning(`github/codeql-action/upload-sarif@v3`)の公式仕様では、`kind: "fail"`(既定)かつ`level`が`error`/`warning`/`note`のresultをアラートとして表示し、`kind: "review"`と`level: "none"`の組み合わせは通常のアラートとして表示されない(U-6)。
- これに基づき`crates/cerno/src/sarif.rs`は`Escalate`を`level: "note"`(既定`kind: "fail"`、`properties.cernoOutcome: "Escalate"`)で出力し、`Pass`と`Resolved(Dismissed)`を除外する。
- さらにL2(コメント未変更･直下コード変更)ケースで主位置をPR変更行、コメント本体を`relatedLocations[0]`に配置し、ソース本文を含めないこと、および未完了実行時に`invocations[0].executionSuccessful: false`とエラー通知を出すことをE2Eテスト(`resolve_and_sarif_e2e.rs`)で固定した。

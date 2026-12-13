# ADR-0006: G0ライブ実測に基づく暫定主系モデル･束ね方針･評価Record正規化キーの確定

- ステータス: 承認済み(2026-12-13)
- 根拠データ: [Research 05: G0ライブAPI実測結果(S1/S2/S3)](../research/05-live-spike-results.md)
- 関連: ADR-0001〜0005

## コンテキスト

V2以降のライブSystem 1統合および較正(V3)へ進む前に、Gemini Decision 1とTypeSafe `jev-1.14.0`の実精度･揺らぎ･飽和･束ね干渉･コストを実APIで検証し、暫定主系モデル、リクエスト束ね方針、評価Record識別キー、およびMVPキャッシュレス運用の成否を確定する必要があった。

## 決定

### 1. 暫定主系モデルと副系モデルの役割

- **第一級主系モデル**: `Gemini` (`gemini-decision-1`、`POST https://generativelanguage.googleapis.com/v1beta/decisions`)を採用する。
  - 根拠: `fit`749件(欠陥120/正常629)でAUROC 0.9859(対Jev 0.9558)、FPR≤1%揃いの再現率83.3%(対Jev 69.2%、McNemar `p = 0.00049`)、3パス揺らぎ0 ppm、0.99飽和率0.27%(誤混入0%)、セキュリティプローブ拒否0件。
- **対等な副系モデル**: `TypeSafe` (`jev-1.14.0`、`SystemOneAdapter`経由)を維持する。
  - 根拠: レイテンシ優位(p50 190ms vs 333ms)、レスポンス`model`版返却あり、および将来の`OpenRouter`/`llama.cpp`/`Ollama`への共通経路として必須。

### 2. リクエスト束ね方針(`PackingPolicy`)

- **採用**: **1対象(`CommentSubject`)1リクエストとし、その対象へ適用する全ルールを`questions`マップに束ねて送信する(Per-Subject Rule Bundling)**。
- **禁止**: 複数対象の同一`state`同居、およびファイル全文の無アンカー送信。
  - 根拠: S3(300件、うち複数対象ファイル260件)でファイル全体渡しは両モデルとも43%超が0.50をまたいで反転した一方、単一対象+2問/10問束ねはGeminiで全300件`0 ppm`差、TypeSafeでも**p95では**単問揺らぎ(`70,000ppm`)以下の`60,000ppm`に収まった(ただしTypeSafeの最大差は`240,000ppm`で単問最大`180,000ppm`を上回るため、Jev系で束ねる際は較正時の`wobble`に反映する)。

### 3. 日常実行のパス数とキャッシュレス運用(O4追認)

- Geminiの日常実行は**1パス(`passes = 1`)･永続S1キャッシュなし**とする。
  - 根拠: 2,247呼出で実行間揺らぎが`0 ppm`であり、2ルール束ねの単価が$0.0000239/対象と十分低いため、キャッシュの複雑性と失効バグリスクを導入する正当性が無い。
- `jev-1.14.0`等の非決定論モデルには、`GateBand`の`wobble`(実測p95 = 70,000 ppm)を較正時に明示組み込みする。

### 4. `EvalRecord.request_digest`の正式確定

ADR-0005 §6の暫定案を正式仕様として確定する:

```text
BLAKE3("cerno.eval_req.v1", [
  provider, requested_model, model_epoch,
  rule_id, rule_digest, context_layer,
  normalized_state, normalized_question
])
```

- 根拠: S3により、同一対象へのルール束ねはGeminiで0 ppm独立、TypeSafeでもp95水準で単問揺らぎの範囲内であることが確認されたため、同居ルール一覧を`request_digest`へ含める必要はなく、ルール単位のRecord/Replay再利用性を最大化できる。

### 5. 版検知と有料枠確認の維持

- Geminiはレスポンス本文･HTTPヘッダのいずれにもモデル版と課金枠を返さないことが実測で確定した。
- したがって、リポジトリ外信頼設定の`paid_tier_confirmed = true`必須要件(ADR-0005 §5)と、固定カナリア標本による版ドリフト検知(V3/V4)を維持する。

## 結果と影響

- V2([Issue #4](https://github.com/Maru32768/cerno/issues/4))では、`GeminiDecisionAdapter`と`SystemOneAdapter`をそのまま`cerno check`のライブ経路へ接続し、1対象1リクエスト･全ルール束ねで実行する。
- V3では、本実験の`fit`結果と独立に新規`calibration`/`test`分割を構築し、Mondrian共形較正の正式しきい値を確定する。

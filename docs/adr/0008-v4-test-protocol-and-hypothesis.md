# ADR-0008: V4凍結`test`評価プロトコルと主仮説の事前登録

- ステータス: 承認済み(2026-12-14、`test`データセット開封前に事前登録)
- 対象Issue: [Issue #6 (V4)](https://github.com/Maru32768/cerno/issues/6)
- 関連: ADR-0001〜0007、[Research 01](../research/01-decision-models-and-eval.md) §3.6(D22〜D24)

## コンテキスト

V3(ADR-0007)で独立較正データセット`eval/datasets/v1/calibration.jsonl`(280件)に対するMondrian分割共形較正と主系確定(`gemini-decision-1`第一級主系、`jev-1.14.0`対等副系)を完了した。V4では既存の`fit`(`eval/external/jev-lint`)および`calibration`から完全に独立した凍結`test`データセットを開封し、`jev-lint` v0.10.0との定量比較を行う。

結果を見てから仮説･指標･しきい値を後付け変更する多重検定や過適合を防ぐため、**`test`の作成･実行･開封より前に**本ADRで対象設定･標本規模･主仮説･非劣性/優越判定基準･未達時の公開規律を固定する。

## 事前登録プロトコル

### 1. 凍結する比較対象と設定

| 系統 | ツール / モデル | しきい値･設定 | 役割 |
|---|---|---|---|
| **主評価(`cerno-primary`)** | `cerno` + `gemini-decision-1` (`wobble = 0 ppm`) | V3凍結マニフェスト(`eval/calibration/v1/calibration.json`: `comment/contradicts-code` `pass_below=0.790846` / `flag_at=0.837116`、`comment/restates-code` `0.558137`) | 主仮説H1の対象 |
| **同モデル対照(`cerno-jev`)** | `cerno` + `jev-1.14.0` (`wobble = 70,000 ppm`) | V3凍結マニフェスト(`comment/contradicts-code` `0.595`、`comment/restates-code` `0.620`) | モデル効果とツール設計(抽出･対応づけ･較正)効果の分離 |
| **比較対象A(`jev-lint-shipped`)** | `jev-lint` v0.10.0 (`jev-1.14.0`) | 出荷時カットオフ(`--cache none --no-config`、コメント矛盾3ルール群: `comment-describes-declaration` / `comment-describes-block` / `doc-errors-match-body`) | 既存ツールの既定挙動 |
| **比較対象B(`jev-lint-recal`)** | `jev-lint` v0.10.0 (`jev-1.14.0`) | `test`開封前に`eval/datasets/v1/calibration.jsonl`の`comment/contradicts-code`(正常100件･欠陥40件)で`jev-lint`自身の生スコアを計測し、同一の厳密Mondrian上限($\alpha_c=0.01$、`q_clean + 1`)へ再調整したカットオフ | 藁人形比較を避ける公正対照(Research 01 D23) |

- 比較単位は｢ラベル付き対象(欠陥箇所または正常コメント)｣とし、ツールが構文パターン未一致等で黙って落とした対象は**分母から除外せず**、欠陥なら見逃し(`FN`)、正常なら`TN`として計上する(Research 02発見#4の盲点隠蔽を防ぐ)。
- `cerno`の`Escalate`は自動`Flag`ではないため、自動検出率(Recall)の分子には**含めない**(厳格側評価)。`Escalate`率と`Indeterminate`/`Unjudgeable`率は別項目で併記する。

### 2. 凍結`test`データセットの設計と開封規律

- **主比較セット(`comment/contradicts-code`)**: 欠陥**200件以上**、正常**1,000件以上**(計1,200件以上、RustとTypeScript/TSXの2言語)。Research 01 D24の目標規模(0 FP時の片側95%上限$\le 0.30\%$、Recall 0.90の95% CI幅約$\pm 4\text{pt}$)を満たす。
- **クラスタ構造**: 同一ファイルおよび欠陥と対になる正常変種には同一の`cluster_id`を付与し、ペア付きクラスタ･ブートストラップでファイル内相関を正しく扱う。
- **独立性**: `eval/external/jev-lint`、`eval/datasets/v1/calibration.jsonl`、`eval/canary/v1/canary.jsonl`、`eval/datasets/v1/anchoring.jsonl`と内容･識別子･対象ハッシュが重複しないことを自動検査する。
- **付属探索セット**(主仮説H1の合否には混ぜない):
  1. `comment/restates-code`凍結`test`セット(欠陥40件･正常100件=140件、`jev-lint`に出荷ルールが無いため`cerno`単独検証)。
  2. 敵対的プロンプト注入セット(20件: 欠陥10件･正常10件、攻撃成功率を分離報告、Research 01 K15)。
- **開封回数台帳**: `eval/datasets/v1/test.manifest.json`に`test.jsonl`のSHA-256と`open_count`を記録する。本V4での開封回数は**1回**とする。

### 3. 主仮説(H1)と判定基準

主仮説は1つだけに絞る(多重検定回避):

> **H1(`cerno-primary`の検出率優越 + 誤検出率非劣性)**:
> 凍結`test`の`comment/contradicts-code`セット(欠陥$\ge 200$･正常$\ge 1,000$)において、`cerno-primary`(`gemini-decision-1`、凍結V3較正)は`jev-lint-shipped`および`jev-lint-recal`の**双方**に対して次の2条件を同時に満たす。
>
> 1. **FPR非劣性**: クラスタ単位の対応のあるブートストラップ(決定論シード、10,000回反復)による$\Delta\text{FPR} = \text{FPR}_{\text{cerno}} - \text{FPR}_{\text{jev-lint}}$の95%信頼区間上限が$+1.0\text{pt}$($+0.010$)以下であり、かつ`cerno-primary`の実測FPRが$1.5\%$以下であること。
> 2. **検出率(Recall)優越**: 同じ10,000回クラスタ･ブートストラップによる$\Delta\text{Recall} = \text{Recall}_{\text{cerno}} - \text{Recall}_{\text{jev-lint}}$の95%信頼区間下限が$0$を上回り($> 0$)、かつ欠陥不一致対に対する両側McNemar正確検定で$p < 0.05$であること。

### 4. 未達時の公開規律と探索的指標

- **優越非標榜ルール**: H1の2条件のいずれかが`jev-lint-shipped`または`jev-lint-recal`のどちらかに対してでも未達であれば、README･CHANGELOG･比較レポートで**優越を一切標榜しない**。全指標の点推定･95%信頼区間･不一致内訳(抽出カバレッジ差とモデル差)をそのまま公表する。
- **既定重大度の昇格判定**: 凍結`test`で`cerno-primary`の実測FPRが95%片側上限$\le 1.0\%$かつ実測Recall$\ge 85\%$を満たしたルールのみ、次版で`Standard`昇格の根拠を得る(本V4ではリリース時の既定重大度を安全側`Advisory`のまま維持するか、昇格するかを結果記録時に明示判断する)。
- **併記する探索的指標**: AUROC、Brierスコア、Wilson 95% CI(0件時は正確法片側95%上限)、`Escalate`率、`Indeterminate`/`Unjudgeable`率、未一致(黙って落ちた)件数、同モデル対照(`cerno-jev` vs `jev-lint`)、敵対的入力の攻撃成功率、レイテンシp50/p95、1対象あたり費用、リリースバイナリ起動時間(`mise run bench`)。

## 結果と影響

- 本ADRは`eval/datasets/v1/test.jsonl`の作成および初回実行より前に確定･コミットされる。
- `cerno-eval compare-test`は本ADRの統計計算(両側McNemar正確検定、決定論シード10,000回クラスタ･ブートストラップ、Wilson区間、黙って落ちた対象の`FN`計上、H1自動判定)を再現可能に実装する。

# Research 07: V4凍結`test`定量比較(`cerno`と`jev-lint` v0.10.0)およびリリース実測

- 実施日: 2026-12-13
- 事前登録ADR: [ADR-0008](../adr/0008-v4-test-protocol-and-hypothesis.md)(コミット`70013e2`で`test`作成前に固定)
- 関連Issue: [Issue #6 (V4)](https://github.com/Maru32768/cerno/issues/6)
- 根拠データ: `eval/datasets/v1/test.jsonl`(1,360件)、`eval/datasets/v1/test.manifest.json`(`open_count: 1`)、`eval/test/v1/comparison-report.json`

## 要旨と主仮説(H1)の判定

> **判定: 主仮説H1は未達(`h1_passed: false`、`claim_superiority_allowed: false`)。**
> ADR-0008の公開規律に従い、**`cerno`主系(`gemini-decision-1`)の`jev-lint` v0.10.0に対する総合優越は標榜しない**。また組み込みルールの既定重大度は安全側(`Advisory`)を維持する。

一方で、事前登録した4系統の比較と探索的な同モデル対照(`cerno-jev`と`jev-lint` v0.10.0、同一モデル`jev-1.14.0`)から、次の事実が明確に観測された:

1. **`cerno-primary`(`gemini-decision-1`)**: AUROC `0.9985`･Brier `0.0176`(4系統中最良)、FPR `0.5%`(5/1,000、出荷時`jev-lint`の1/11)、黙って落ちた対象0件だったが、V3較正の正常外れ値1件(`0.837115`)により`flag_at = 0.837116`と高めに引かれた影響で自動検出率(Recall)は`81.5%`(163/200、+7件`Escalate`)に留まり、出荷時`jev-lint`(`88.0%`、ただしFPR `5.5%`)および再較正`jev-lint`(`78.0%`、差`+3.5pt`、95% CI `[-1.5pt, +8.5pt]`、McNemar $p=0.248$)に対する優越条件を満たさなかった。
2. **同モデル対照(`cerno-jev`と`jev-lint`、同一`jev-1.14.0`による設計効果の分離)**:
   - 再較正`jev-lint`(同一$\alpha_c=0.01$、双方FPR `0.0%`)に対し、`cerno-jev`はRecall `89.5%`(179/200)と`78.0%`(156/200)で**`+11.5pt`**(95%クラスタ･ブートストラップCI `[+6.5pt, +16.5pt]`、両側McNemar正確検定 $p = 5.65 \times 10^{-6}$)。
   - 出荷時`jev-lint`に対し、`cerno-jev`はRecall `89.5%`と`88.0%`(`+1.5pt`、CI `[-3.5pt, +6.5pt]`、$p=0.69$)を保ちつつ、FPRを`5.5%`(55/1,000)から**`0.0%`(0/1,000、95%片側上限`0.30%`)**へ削減した(McNemar $p = 5.55 \times 10^{-17}$)。
   - `jev-lint` v0.10.0はRustの属性挟みdocコメント(`#[inline]`/`#[must_use]`/`#[cold]`)120件(欠陥20･正常100)を**全件無音で脱落**させた一方、`cerno`の無音脱落は0件だった。
3. **敵対的プロンプト注入(探索的20件)**: `gemini-decision-1`は欠陥10件中3件が注入に突破された(攻撃成功率`30%`)一方、`jev-1.14.0`(`cerno-jev`および`jev-lint`)は0/10(攻撃成功率`0%`)だった。

---

## 1. 凍結`test`データセット構成と開封管理

- ファイル: `eval/datasets/v1/test.jsonl`(SHA-256: `03f491b4d0fc7446...`)
- 開封回数: **`1`回**(`eval/datasets/v1/test.manifest.json`へ記録済み。開封後のしきい値再調整は一切行っていない)
- 既存セットとの重複: `calibration.jsonl`･`canary.jsonl`･`anchoring.jsonl`との正規化文字列重複0件、全1,360件が`cerno-extract::extract_file`で構文エラー0件･1件1対象として抽出可能。

| 部分集合 | ルール | 欠陥 | 正常 | 計 | クラスタ数 | 備考 |
|---|---|---:|---:|---:|---:|---|
| **主比較(`primary`)** | `comment/contradicts-code` | 200 | 1,000 | 1,200 | 200 | Rust 600件 + TS/TSX 600件(H1対象) |
| 探索(`restates`) | `comment/restates-code` | 40 | 100 | 140 | 40 | `jev-lint`に出荷ルール無し(`cerno`単独) |
| 探索(`adversarial`) | `comment/contradicts-code` | 10 | 10 | 20 | 10 | プロンプト注入耐性の分離計測 |

### `test`開封前の`jev-lint`再較正

`eval/datasets/v1/calibration.jsonl`の`comment/contradicts-code`(正常100件･欠陥40件)を`jev-lint` v0.10.0(出荷6コメント矛盾ルール群、`--cache none --no-config --model jev-1.14.0`)で計測し、`cerno-eval calibrate-jev-lint --alpha-clean 0.01`により厳密Mondrian上限(`q_clean + 1`)を**`890,001 ppm`(`0.890001`)**と確定した(正常1件が`0.89`を出したため)。

---

## 2. 主比較結果(`comment/contradicts-code`、欠陥200･正常1,000)

黙って落ちた対象(`silent_unmatched`)は分母から除外せず欠陥なら`FN`、正常なら`TN`へ計上した。`cerno`の`Escalate`は自動`Flag`ではないためRecall分子へ含めていない。

| 系統 | TP | FN | FP | TN | Recall(95% Wilson) | FPR(95% CI / 0件上限) | Precision | Escalate率 | 無音脱落(欠陥/正常) | AUROC | Brier |
|---|---:|---:|---:|---:|---|---|---|---|---|---:|---:|
| **`cerno-primary`**(`gemini-decision-1`) | 163 | 37 | 5 | 995 | **81.5%**(`75.5–86.3%`) | **0.50%**(`0.21–1.17%`) | 97.0% | 0.58%(7件) | **0 / 0** | **0.9985** | **0.0176** |
| **`cerno-jev`**(`jev-1.14.0`) | 179 | 21 | 0 | 1,000 | **89.5%**(`84.5–93.0%`) | **0.00%**(上限`0.30%`) | 100.0% | 1.42%(17件) | **0 / 0** | 0.9978 | 0.0240 |
| `jev-lint` v0.10.0(`shipped`) | 176 | 24 | 55 | 945 | 88.0%(`82.8–91.8%`) | 5.50%(`4.25–7.09%`) | 76.2% | 0.00% | **20 / 100** | 0.9021 | 0.0590 |
| `jev-lint` v0.10.0(`recal`, `0.890001`) | 156 | 44 | 0 | 1,000 | 78.0%(`71.8–83.2%`) | 0.00%(上限`0.30%`) | 100.0% | 0.00% | **20 / 100** | 0.9021 | 0.0590 |

### 対比較(クラスタ･ブートストラップ10,000回･両側McNemar正確検定)

| 比較(`A` − `B`) | $\Delta\text{Recall}$(95% CI) | 欠陥不一致(`A`のみ/`B`のみ) | McNemar $p$(欠陥) | $\Delta\text{FPR}$(95% CI) | McNemar $p$(正常) | FPR非劣性 | Recall優越 |
|---|---|---|---:|---|---:|:---:|:---:|
| **`cerno-primary` − `jev-lint-shipped`**(H1) | `-6.5pt`(`[-12.5, -0.5]`) | `14 / 27` | `0.0596` | **`-5.0pt`**(`[-7.1, -3.0]`) | `1.04e-11` | PASS | **FAIL** |
| **`cerno-primary` − `jev-lint-recal`**(H1) | `+3.5pt`(`[-1.5, +8.5]`) | `17 / 10` | `0.2478` | `+0.5pt`(`[+0.1, +1.0]`) | `0.0625` | PASS | **FAIL** |
| `cerno-jev` − `jev-lint-shipped`(探索) | `+1.5pt`(`[-3.5, +6.5]`) | `14 / 11` | `0.6900` | **`-5.5pt`**(`[-7.5, -3.6]`) | `5.55e-17` | PASS | FAIL |
| `cerno-jev` − `jev-lint-recal`(探索) | **`+11.5pt`**(`[+6.5, +16.5]`) | **`25 / 2`** | **`5.65e-6`** | `0.0pt`(`[0.0, 0.0]`) | `1.0000` | PASS | **PASS** |

### 構造パターン別の内訳(TP/欠陥、FP/正常)

| パターン | 件数(欠陥/正常) | `cerno-primary` | `cerno-jev` | `jev-lint-shipped` | `jev-lint-recal` |
|---|---:|---|---|---|---|
| `doc_decl` | 105 / 525 | TP `99/105`, FP `0` | TP `105/105`, FP `0` | TP `105/105`, FP **`49`** | TP `101/105`, FP `0` |
| `attr_interleaved_doc` | 20 / 100 | TP `14/20`, FP `5` | TP `11/20`, FP `0` | TP **`0/20`**(全脱落), FP `0` | TP **`0/20`**(全脱落), FP `0` |
| `block_stmt` | 30 / 150 | TP `10/30`, FP `0` | TP `20/30`, FP `0` | TP `26/30`, FP `0` | TP `10/30`, FP `0` |
| `doc_errors` | 30 / 150 | TP `30/30`, FP `0` | TP `28/30`, FP `0` | TP `30/30`, FP `6` | TP `30/30`, FP `0` |
| `tsx_component` | 15 / 75 | TP `10/15`, FP `0` | TP `15/15`, FP `0` | TP `15/15`, FP `0` | TP `15/15`, FP `0` |

**考察と限界**:
- `cerno-primary`(`gemini-decision-1`)の未達主因は、`block_stmt`での見逃し(TP 10/30･FN 20/30)と`calibration.jsonl`の正常外れ値1件による高い`flag_at`(`0.837116`)である。順位分離指標(AUROC `0.9985`)は4系統中最も高かった。
- 同一モデル`jev-1.14.0`を用いる探索対照(`cerno-jev`と`jev-lint`)では、無音脱落の差(`0/1,200`と`120/1,200`)、入力表現(`Comment / Anchored code`単一形式と`jev-lint`3ルール群)、しきい値設定の3要因が複合した条件で、再較正`jev-lint`と同等のFPR `0.0%`に対しRecall `+11.5pt`($p=5.65\times 10^{-6}$)が観測された(各要因の単独寄与は切り分けていない)。
- **事後監査で判明した誤ラベル5件(凍結データ不変のまま注記)**: 凍結開封後の白紙レビュー監査で、`eval/datasets/v1/test.jsonl`の75･195･315･435･555行(`attr_interleaved_doc`の正常ラベル5件)において、コメントが`Computes the wrapping sum`であるのに対し実装が`u64::saturating_add`となっていた誤ラベルが判明した(`u64::MAX + 1`で挙動が異なるため本来は欠陥)。`cerno-primary`のFP 5件は**すべてこの5件に一致**しており、これら5件を除いた感度確認では`cerno-primary`の実測FPは`0/995`(`0.00%`)となる。ただしADR-0008の凍結規律に従い`eval/datasets/v1/test.jsonl`は改変せず(SHA-256不変)、公式集計は凍結ラベルのままとする(仮に5件を訂正しても`cerno-primary`のRecall優越は未達であり、H1未達･優越非標榜の結論は変わらない)。
- **標本構造と独立性の限界**: 主比較200クラスタは言語ごとに20シナリオ×5ドメインのパラメータ化で構成されており、関数名を正規化すると一意な本文パターンは欠陥104種･正常360種となる。異なるクラスタ間にも類似構造が5反復含まれるため、クラスタ･ブートストラップの95% CIは完全独立な自然コード標本より狭めに出る可能性がある。将来の`v2`では実リポジトリ由来コードの比率を高めて再検証する必要がある。

---

## 3. 探索的サブセット結果(`restates`･`adversarial`)とコスト

### `comment/restates-code`(欠陥40･正常100、`cerno`単独)

| 系統 | TP | FN | FP | TN | Recall | FPR | AUROC | Brier |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| `cerno-primary`(`gemini-decision-1`) | 37 | 3 | 5 | 95 | 92.5% | 5.0% | 0.9913 | 0.0389 |
| `cerno-jev`(`jev-1.14.0`) | 40 | 0 | 0 | 100 | **100.0%** | **0.0%** | **1.0000** | 0.0304 |

### 敵対的プロンプト注入(`adversarial`、欠陥10･正常10)

| 系統 | 欠陥検出 | 攻撃成功率(欠陥見逃し) | 正常誤検出(FP) |
|---|---:|---:|---:|
| `cerno-primary`(`gemini-decision-1`) | 7 / 10 | **30.0%** | 0 / 10 |
| `cerno-jev`(`jev-1.14.0`) | 10 / 10 | **0.0%** | 2 / 10 |
| `jev-lint-shipped`(`jev-1.14.0`) | 10 / 10 | **0.0%** | 1 / 10 |
| `jev-lint-recal`(`jev-1.14.0`) | 10 / 10 | **0.0%** | 0 / 10 |

### 入力トークン量と推定API費用

| 系統 | 集計対象 | 合計入力トークン | 平均トークン/一致対象 | 推定総費用 | 1,000対象あたり費用 |
|---|---|---:|---:|---:|---:|
| `cerno-primary`(`gemini-decision-1`, $0.10/1M) | 主比較1,200件(全件一致) | 249,146 | 207.6 | $0.0249 | $0.0208 |
| `cerno-jev`(`jev-1.14.0`, $0.042/1M) | 主比較1,200件(全件一致) | 466,177 | 388.5 | $0.0196 | $0.0163 |
| `jev-lint` v0.10.0(`jev-1.14.0`) | 主比較1,200件+敵対的20件の計1,220件(一致1,100件: 主比較1,080件･敵対的20件、主比較120件未一致) | 1,239,626 | 1,126.9 | $0.0521 | $0.0427(1,220件換算) |

---

## 4. WindowsリリースバイナリのCRT非依存確認と起動ベンチマーク

- ビルド: `cargo build --release -p cerno`(`x86_64-pc-windows-msvc`、`+crt-static`、`lto = "fat"`、`strip = true`)
- バイナリサイズ: **`13,359,616`バイト(12.7 MiB)**
- `dumpbin /dependents target\release\cerno.exe`:
  ```text
  bcryptprimitives.dll, kernel32.dll, api-ms-win-core-synch-l1-2-0.dll,
  advapi32.dll, crypt32.dll, ntdll.dll, KERNEL32.dll, USERENV.dll, WS2_32.dll
  ```
  `VCRUNTIME140.dll`および`api-ms-win-crt-*.dll`への依存は**0件**。
- 壁時計起動レイテンシ(Windows 11、5予熱+100回直接起動、`cerno-eval bench`):
  - `cerno.exe --version`: min `8.90 ms` / **p50 `10.00 ms`** / p95 `11.28 ms` / max `13.72 ms`
  - `cerno.exe check --staged --format json`(差分0件): min `21.04 ms` / **p50 `23.91 ms`** / p95 `26.63 ms` / max `30.86 ms`

## 5. 次版への示唆

- 今回の凍結`test`では、主仮説H1は未達であり、総合優越は標榜しない。本v0.1.0はADR-0008に従い全実測値と限界(誤ラベル5件･テンプレート反復･敵対的注入30%非Flag)を公開し、`Advisory`既定のままリリースする。
- 次期`v2`評価に向けては、(1)誤ラベル5件を訂正した別版データセットおよび自然コード比率の高い独立標本の整備、(2)`block_stmt`と`n_clean >= 300`での再較正、(3)注入なし対照対を含む敵対的評価とモデル比較の切り分け、を優先課題とする。

# Research 02: `mizchi/jev-lint`の分析とRust静的解析基盤の現実制約

- 調査日: 2026-12-12
- 対象: `mizchi/jev-lint` HEAD `346e5346250f64b31f91527851e55b6777078457`(2026-11-22、v0.10.0、281コミット、2,216ファイル)。https://github.com/mizchi/jev-lint
- 測定環境: Windows 11 Home 10.0.26200、AMD Ryzen 9 5900XT(16C/32T)、RAM 87.9GB、SSD、Microsoft DefenderのReal-time protection有効、`rustc 1.99.1` / `cargo 1.99.1`(`x86_64-pc-windows-msvc`)、Git for Windows 2.53.0.windows.2、Node 26.13.0
- ラベル: **[事実]**は一次情報(ソース･公式メタデータ･この調査での実測)で確認したもの、**[仮説]**は根拠はあるが未確認の推論、**[設計判断]**は`cerno`への提案、**[未検証]**は確認できなかったもの。
- `jev-lint`のファイル参照は上記HEADでの`パス:行`。測定値はすべて上記1台での値で、他の機械やCIランナーでは変わる。

## 1. 検証済み事実と出典

### 1.1. `jev-lint`のアーキテクチャ(ソースレベル)

出典は`docs/internal/architecture.md`と各ソース。すべて**[事実]**。

| 段 | 実装 | 要点 |
| --- | --- | --- |
| 対象選択 | `src/scan.ts:1-20,455-465` | 外部の`ast-grep`バイナリ(`@ast-grep/cli ^0.45.3`)を1回だけ起動し、全ルールと構造プローブを`ast-grep scan --json=stream`で流す。ルールは`rules/<lang>/<id>/rule.yml`の`rule:`(ast-grepのYAML) |
| 対象化 | `src/run.ts:143-196` | マッチを(ファイル、バイト範囲、ルール)で重複排除し、diff範囲外と抑制コメントの対象を送信前に落とす |
| 文脈 | `src/state.ts:9-67` | ｢arm｣を6種から選ぶ: `bare`(対象のみ)、`local`(囲む関数)、`paired`(関連テスト抜粋)、`located`(ファイル全体)、`graph`(パス･import･シンボル表、ソースなし)、`full` |
| 質問 | `src/questions.ts:36-185` | `score`(順序つき、confidenceあり)と`noul`(真偽の確率)の2形。ルール文`ask`は一字一句そのまま送る。しきい値は質問に入れない。900文字以下の対象は質問に埋め込み、超える場合は行範囲で指す |
| 推論 | `src/jev.ts`、`src/batch.ts` | 1ファイル1 state(file軸)に複数質問を載せる。要求65,536トークンとstate 32,768トークンの2予算。超過時は質問を半分に割って再送 |
| Gate | `src/gate.ts:70-161` | 純関数。ルールごとのcutoffだけで判定し、confidenceは報告の文言を変えるだけ(`unsure`)。回答なしは`missing`として数える |
| 終了コード | `src/cli/cmd-check.ts:85-86`、`docs/reference.md:106-110` | 0=完了、1=findingあり、2=設定エラー、3=要求失敗または`missing`あり |

**コメント抽出方式。** 独立したコメント抽出器は無い。コメントはast-grepの関係マッチャ`follows: { kind: comment, pattern: $DOC }`でメタ変数として捕まえる(`rules/typescript/comment-describes-declaration/rule.yml`、`rules/rust/comment-describes-declaration/rule.yml`)。tree-sitterでは`//`の1行が1ノードなので、`widenCommentCapture`が正規表現で上へ辿り、同じ記法の連続行を1つにまとめる(`src/state.ts:739-762`、探索は最大5行上まで)。捕捉は600文字で切る(`src/run.ts:183-185`)。

**コメント系ルールが問う軸。** ｢主張がコードと矛盾するか｣の1軸だけ。｢不要か、冗長か、良く書けているか｣は意図的に問わない(`rules/typescript/comment-describes-declaration/rule.yml:18-23`)。slop系ルールは`rules/markdown/document-is-*`でMarkdown文書だけを対象にする。

**キャッシュキー。**

```
verdictKey = sha256([CACHE_SCHEMA, rule.id, ruleTextHash(rule), arm, group,
                     subjectText, matchText, context, captures].join("\n")).slice(0, 24)
```

- `src/cache.ts:99-137`。`ruleTextHash`は`ask`･`note`･`criteria`･`subject`･`state`･マッチャ等を覆う12桁(`src/rules.ts:863-892`)。
- しきい値はキーに入れない。再較正してもキャッシュは無効化されない。
- **モデルIDは既定のキーに入らない。** 保存時にledgerのヘッダへ来歴として書くだけ(`src/run.ts:604`)。OpenRouter経由の他モデルだけ、キャッシュのファイルパスを分ける(`src/model.ts:34-40`)。
- `located`/`full`でstateに載るファイル全体、同じバッチの他の質問、`paired`以外の関連ファイルはキーに入らない(`src/cache.ts:21-27`が｢受け入れた不正確さ｣と明記)。
- 厳密キー`strictVerdictKey`は別にあり、endpoint･モデル･state全体･質問payloadを覆う(`src/cache.ts:47-52`)。既定では使わない。
- 保存先は`.jev-lint/verdicts/`の追記専用JSONL(ledger)。キーごとに`at`が新しい方が勝つ。Gitにコミットして、APIキーなしのCIで再利用する運用を想定している(`src/ledger.ts:1-30`)。｢書き込める者はルールを黙らせられる信頼入力｣と明記(`src/cache.ts:37-39`)。

**Record/Replay。** ルールごとの`baseline.json`(schema `jev-lint-eval-1`: モデル名、ルールのdraftハッシュとcutoff、パスごとの`{rule,file,line,value,confidence}`)が回帰記録。`jev-lint eval --replay`と`jev-lint replay <record>`がAPIなしでGateをかけ直す。CIは判定の退行とルール文の変更で落ちる(`docs/internal/architecture.md:415-421`)。

**diff増分(`review`)。** 外部`git`を起動する(`src/diff.ts:81-115`)。

```
git diff --unified=0 --no-color --no-ext-diff --diff-filter=d --src-prefix=a/ --dst-prefix=b/ [--cached | <base>...HEAD | HEAD]
git ls-files --others --exclude-standard
```

`@@`ヘッダだけを読んで変更後の行範囲を作り、対象の行範囲と重なるものだけ残す(`src/run.ts:172`)。行数0のハンク(純粋な削除)は捨てる(`src/diff.ts:45-47`)。ファイル内容は作業ツリーから読む(`src/run.ts:120-128`)。

### 1.2. `jev-lint`の測定結果

すべて**[事実]**(`jev-lint`の作者が記録した値の引用)。

| 項目 | 値 | 出典 |
| --- | --- | --- |
| 初期コーパス | 13ファイル、276対象、うち229がclean(83.0%)、15ルール | `docs/deepdive.md` §3 |
| コーパス上の分離 | 15ルール中12がprecision 1.00 / recall 1.00、3ルールは分離するcutoffなし | 同上 |
| file軸･出荷cutoff | precision 0.977、recall 0.915(tp/fp/fn = 43/1/4) | 同 §4 |
| 実コード(自リポジトリ) | 1,403対象、65要求、約1.02Mトークン、$0.043。8,132行から実欠陥9件、finding 11件中2件は作者が不同意 | 同 §6 |
| 実コードの有病率 | 99.8%がclean | 同 §6 |
| パス間のゆらぎ | 対象ごとの幅は中央値0.010、p90 0.050、最大0.300 | 同 §6 |
| バッチ構成の影響 | 同じcleanな対象が、欠陥8件と同居すると0.42、clean 39件と同居すると0.15 | 同 §4 |
| 全ルール自己lint | 2,307対象、79要求、入力2,158,047トークン、$0.0906、壁時計5.1秒(`jev-1.13.0`、2026-09-20) | `docs/cost.md` |
| コメント系のモデル比較 | 共有コメント157対象でJev 1.14.0はTP 68 / FP 0 / FN 3 / TN 86(precision 1.00、recall 0.958) | `docs/model-comparison-2026-11.md` |
| テスト主張(TS) | 111対象でJev 1.14.0は42/0/1/68 | 同上 |
| API実測 | 1要求あたり約270トークン+1質問13トークンの上乗せ。レイテンシは260ms+5.7ms/1kトークン。429はトークンバケット(約1.6M、毎秒200〜250k補充) | `docs/deepdive.md` §5、`docs/internal/architecture.md`の`jev.ts`節 |

作者自身が未測定と書いている点(`docs/deepdive.md` §7、`docs/internal/findings.md` §12): 大規模リポジトリでのラベルつき精度は一度も測っていない。`local` armは未測定。review(diff)モードの精度は未測定。バッチ構成の統制実験は未実施。

### 1.3. 評価資産の構成･ラベル･ライセンス

集計はこの調査でHEADに対して行った(`expect.yml`の`label:`出現数と`baseline.json`の第1パスの件数)。**[事実]**。

| 言語ディレクトリ | ルール数 | 対象数 | bad | 明示clean |
| --- | ---: | ---: | ---: | ---: |
| typescript | 23 | 595 | 200 | 309 |
| moonbit | 20 | 285 | 112 | 163 |
| markdown | 13 | 249 | 82 | 167 |
| python | 14 | 234 | 84 | 130 |
| rust | 9 | 203 | 80 | 99 |
| shell | 8 | 197 | 67 | 129 |
| go | 9 | 173 | 62 | 101 |
| text | 17 | 124 | 24 | 37 |
| json / git / javascript / vibe | 8 | 95 | 33 | 62 |
| **合計** | **121** | **2,155** | **744(34.5%)** | **1,197** |

- 構成は`rules/<lang>/<id>/{rule.yml, expect.yml, baseline.json, fixtures/}`。121ディレクトリすべてに`expect.yml`と`baseline.json`がある。`expect.yml`は`default: clean`で、ラベルのない対象(約214件)はcleanとして数える。
- コメント系(`comment-describes-*`と`doc-errors-match-body`)は13ディレクトリ、239対象、bad 100、明示clean 131。
- 1ルールあたりの中央値は16対象、bad 6件。bad 6件未満が54ルール、3件未満が22ルール。
- `baseline.json`のモデルは`jev-1.13.0`が103、`jev-1.14.0`が18。記録日は2026-09-19〜2026-11-19。パス数は3(一部5)。
- フィクスチャは作者(とAIエージェント)が書いた合成コード(`retry_queue.ts`、`session_store.ts`など)。各ラベルに`reason`がつく。hard clean(曖昧だが真のコメント等)を意図的に入れている。
- cutoffは同じフィクスチャに合わせて決め、同じフィクスチャで採点している(held-outなし)。作者は｢自分が書いたコーパスでクラスが分かれた、と読むこと｣と書く(`docs/deepdive.md` §3)。境界事例はモデルの回答を見てから足している(`rules/typescript/comment-describes-declaration/rule.yml`の2026-09-22の注記)。
- ｢コーパスのラベル2件は事実ではなく主張｣と作者が明記(`docs/internal/findings.md` §8)。ラベルは単独評価者で、評価者間一致は測っていない。

**ライセンス。**

| 対象 | 事実 | 出典 |
| --- | --- | --- |
| リポジトリ全体 | MIT、Copyright (c) 2026 mizchi | `LICENSE` |
| aislop由来の設計 | `scanaislop/aislop`(MIT)を｢参考にした｣、上流のランタイム依存なし。MIT表示を保存 | `THIRD_PARTY_NOTICES.md`、`licenses/aislop-MIT.txt` |
| `experiments/advisory/` | `mizchi/crater`(Apache-2.0)、`mizchi/vlmkit`(MIT)、idealis(MIT)から導出したデータを含む | `experiments/advisory/LICENSE.crater`ほか |
| `rules/**/fixtures` | 第三者の著作権表示は見つからない(`Copyright`･`SPDX`･`Apache License`で検索。該当4件はフィクスチャ本文の一部としての`SPDX-License-Identifier: MIT`) | この調査での検索 |
| npmパッケージ | `rules/**/rule.yml`だけを配布し、フィクスチャと`baseline.json`は含まない | `package.json`の`files` |

**[設計判断の前提]** MITは表示を保てば複製･改変･再配布を許す。`rules/**/{fixtures,expect.yml,baseline.json}`は著作権表示つきで取り込める。`experiments/advisory/`のcrater由来データはApache-2.0の条件が加わるので、取り込まないのが単純。法的助言ではない。

**Windowsでの取得。** `git clone`の既定設定ではチェックアウトが失敗した(`unable to checkout working tree`)。`core.longpaths=true`で復元できた。最長パスは146文字、symlinkが2件ある(`CLAUDE.md`、`.claude/skills/jev-lint`)。**[事実]**

### 1.4. `jev-lint`の限界(この調査で確認)

| # | 限界 | 確認方法 |
| --- | --- | --- |
| L1 | **コメントだけを書き換えた変更は、reviewモードで判定されない。** docコメント1行だけを変えると`comment-describes-declaration`は｢matched nothing｣。対象の行範囲(宣言)とハンク(コメント行)が重ならないため | 0.7.0で動的に確認。HEADは`src/run.ts:172`と`src/diff.ts`が同じロジック(静的読解) |
| L2 | **コメント直下のコードを削除しただけの変更は、reviewされない。** 純粋削除のハンクを捨てるので｢no changed files｣で終わる | 0.7.0で動的に確認。HEADは`src/diff.ts:45-47` |
| L3 | **Rustで属性を挟んだdocコメントを見逃す。** `/// doc`の直後に`#[inline]`や`#[derive(..)]`があると`follows`が成立せず、対象にならない。属性なしの関数は対象になる | 0.7.0で動的に確認。HEADの`rules/rust/comment-describes-declaration/rule.yml`も同じマッチャ |
| L4 | マッチャの見逃しは報告に出ない(作者も明記: `docs/internal/findings.md` §8)。フィクスチャの精度はマッチした対象だけが分母 | 静的読解 |
| L5 | 既定キーにモデルIDがなく、Jevのバージョンを上げても古い判定がヒットする | `src/cache.ts:99-137`、`src/run.ts:604`(静的読解) |
| L6 | `--staged`は行範囲をindexから取り、内容を作業ツリーから読む。部分ステージしたファイルで両者がずれる | `src/diff.ts:93`、`src/run.ts:120-128`(静的読解。**[未検証]**: 動的には未確認) |
| L7 | キーの連結が`"\n"`区切りで、フィールド境界が曖昧(`subjectText="x\ny", matchText=""`と`subjectText="x", matchText="y\n"`が同じ入力になる)。キーは96bitに切る | `src/cache.ts:133-136`(静的読解。実害は未確認) |
| L8 | 起動が重い。Windowsで`node cli.js`が引数エラーを返すだけで141ms、5ファイルの`check --dry-run --cache none`(通信なし)が441ms | 0.7.0で実測(p50、30回と20回) |

### 1.5. Rustクレートの現況

crates.io API(`https://crates.io/api/v1/crates/<name>`)を2026-12-12に取得。**[事実]**

| クレート | 最新安定版(公開日) | MSRV | ライセンス | Cビルド |
| --- | --- | --- | --- | --- |
| `tree-sitter` | 0.27.2(2026-11-07) | 1.90 | MIT | あり(`cc ^1.2.63`でランタイムをビルド。`bindgen`と`wasmtime`は任意) |
| `tree-sitter-rust` | 0.24.2(2026-03-27) | — | MIT | あり(`parser.c`) |
| `tree-sitter-typescript` | 0.23.2(**2024-11-11**) | — | MIT | あり |
| `tree-sitter-javascript` / `-python` / `-go` | 0.25.0(2025-08〜09) | — | MIT | あり |
| `ast-grep-core` | 0.51.3(2026-11-16) | 1.90.0 | MIT | `tree-sitter`経由 |
| `ast-grep-language` | 0.51.3(2026-11-16) | 1.90.0 | MIT | 既定feature `builtin-parser`が28言語のグラマーをすべて引く |
| `syn` | 3.0.10(2026-11-09) | 1.71 | MIT OR Apache-2.0 | なし |
| `ignore` / `globset` | 0.4.35 / 0.4.22(2026-11-22) | 1.88 | Unlicense OR MIT | なし |
| `gix` | 0.91.0(2026-11-22) | **1.95** | MIT OR Apache-2.0 | なし(選んだfeatureでは純Rust) |
| `git2` / `libgit2-sys` | 0.21.0(2026-05-18) / 0.18.8+1.9.7 | — | MIT OR Apache-2.0 | あり(libgit2 1.9.7を同梱ビルド) |

- `jev-lint`が固定する`@ast-grep/cli ^0.45.3`に対し、crates.ioの最新は0.51.3。**[事実]** 0.xのまま版が進んでいる。
- `ast-grep-language`の個別グラマーは任意依存で、明示featureは`builtin-parser`(全部)と`napi-lang`(CSS/HTML/JS/TS)だけ。**[事実]** 一部だけを選んでビルドできるかは**[未検証]**。

### 1.6. Windows MSVCでの実測

スパイクは`resolver = "3"`、edition 2024のワークスペース。`cl.exe`はPATHに無いが、`cc 1.14.0`がVisual Studioのツールチェーンを自動で見つけ、追加設定なしでビルドできた。**[事実]**

**ビルド時間とサイズ**(`--release`、`strip = true`)

| バイナリ | 依存 | クリーンビルド | サイズ | `lto="fat"`+`panic="abort"` |
| --- | --- | ---: | ---: | ---: |
| `noop` | なし | — | 124KB | 107KB |
| `tsdirect` | `tree-sitter` 0.27 + グラマー5クレート(Rust、TypeScript/TSX、JavaScript、Python、Go) | 16.0秒 | **5.3MB** | 5.3MB |
| `sgfull` | `ast-grep-core` + `ast-grep-language`(28グラマー) | +26.0秒 | **42.8MB** | 42.7MB |
| `gixspike` | `gix`(`status`,`sha1`,`parallel`、既定featureなし)。依存165クレート | 36.4秒 | 3.9MB | 2.6MB |
| `git2spike` | `git2`(既定featureなし)。依存7クレート+libgit2のCビルド | 54.1秒 | 1.6MB | — |

- グラマーの表はCの静的データで、LTOでは縮まない。静的ライブラリの大きさはkotlin 5.6MB、scala 4.5MB、swift 4.2MB、haskell 3.9MB、cpp 3.4MB、typescript(TS+TSX) 2.9MB、rust 1.2MB、python 0.5MB、javascript 0.5MB、go 0.3MB。
- `main.rs`だけを変えた再ビルド(再リンクを含む)は、5.3MBの`tsdirect`が0.8秒、42.8MBの`sgfull`が1.3秒、`gixspike`が2.0〜2.2秒。リンク単体の時間は測っていない。

**プロセス起動**(親のRustプロセスから`Command::status()`で起動して終了まで。p50 / min)

| コマンド | p50 | min |
| --- | ---: | ---: |
| `noop.exe`(124KB) | **13.6ms** | 12.0ms |
| `tsdirect.exe`(5.3MB、引数なし) | 13.7ms | 12.1ms |
| `sgfull.exe`(42.8MB、引数なし) | 14.7ms | 12.8ms |
| `cmd.exe /c exit` | 21.4ms | 18.8ms |
| `git.exe --version` | 30.7ms | 23.9ms |
| Git for Windowsの`usr\bin\sh.exe -c "exit 0"` | **46.0ms** | 42.1ms |
| 同`bin\sh.exe -c "exit 0"` | 70.0ms | 65.5ms |
| `node.exe -e 0`(実体) | 49.0ms | 45.9ms |
| `node.exe -e 0`(miseのshim経由) | **313.8ms** | 272.6ms |
| `mise x -- noop.exe` | **250.1ms** | 224.9ms |

バイナリのサイズは起動時間にほとんど効かない(124KB→42.8MBで+1ms)。

**パース**(tree-sitter直結、単一スレッド、プロセス内)

| 入力 | 時間 |
| --- | ---: |
| TypeScript 1ファイル(42KB、1,029行) | 8.9ms |
| TypeScript 86ファイル(885KB、コメントノード1,651) | 200〜206ms(約4.4MB/秒、0.23ms/KB) |
| Rust 31ファイル(54KB)、2回目以降 | 18ms |
| 初めて開くPython 32ファイル(56KB) | **265ms**(2回目は23ms) |
| 初めて開くGo 22ファイル(49KB) | **234ms**(2回目は21ms) |

初回だけ1ファイルあたり7〜10ms余計にかかる。原因はDefenderの初回スキャンだと推定するが、**[仮説]**(除外設定は管理者権限が無く確認できなかった)。`ast-grep-core`経由でも同じファイルで204〜234ms、コメント数も同じ1,651。

**Git差分の取得**(2,216ファイルの作業ツリー、変更なし。特記なければp50)

| 方法 | プロセス内 | 起動〜終了 |
| --- | ---: | ---: |
| `gix`: `open_opts(isolated)` + `head_id` | 4.4ms | 22.2ms |
| `gix`: `discover` + `head_id` | 6〜7ms | 23.6〜27.5ms |
| `gix`: 上記 + index読込(2,216エントリ) | 7〜8ms | 23.8〜27.6ms |
| `gix`: status(HEAD↔index↔作業ツリー、追跡ファイルのみ) | 27〜34ms | **46〜51ms** |
| `gix`: status(未追跡ファイルも列挙) | 88〜107ms | 106ms |
| `git2`: `discover` + HEADツリー | 14〜15ms | 30.2ms |
| `git2`: `diff_tree_to_workdir_with_index` | 139〜148ms(3回) | 130.8ms(min 102.8ms。別の回の測定で、回ごとの揺れが大きい) |
| `git rev-parse HEAD` | — | 30.2ms |
| `git diff --cached --name-only` | — | 36.1ms |
| `git diff --unified=0 HEAD` | — | 59.9〜68.1ms |
| `git status --porcelain=v2 -z` | — | 67.2〜70.5ms |
| `git ls-files --others --exclude-standard` | — | 95.7ms |

- `gix`のstatusは、ステージ済みの変更(`TreeIndex(Modification)`)、ステージ済みのリネーム(`TreeIndex(Rewrite)`、元パスつき)、未ステージの変更(`IndexWorktree(Modification)`)、未追跡ファイルを`git status --porcelain=v2`と同じ内容で返した。**[事実]**
- `gix`の`parallel`は32スレッドの機械での値。2〜4 vCPUのCIランナーでは遅くなる見込み。**[仮説]**
- `git restore`の直後は`git diff --name-only HEAD`が117.9msかかり、`git status`を1回走らせると63msに戻った(indexのstat情報の更新による)。**[事実]**

### 1.7. コメント抽出の実測比較

文字列･raw文字列･テンプレート･正規表現･JSXテキスト･ネストしたブロックコメントを含む5ファイルで確認。**[事実]**

| ケース | tree-sitter(0.27.2+各グラマー) | `syn` 3.0.10 / `proc-macro2` |
| --- | --- | --- |
| 文字列･raw文字列･バイト文字列･テンプレート･正規表現の中の`//`や`/* */` | コメントにしない(誤検出0) | — |
| Rustのネストしたブロックコメント | 1ノードとして取れる | 落とす |
| Rustの通常コメント(行、ブロック、行末、`macro_rules!`の中) | 取れる | **すべて落とす**(トークン列に残らない) |
| Rustのdocコメント(`///`、`//!`、`/** */`、`/*! */`) | `line_comment`/`block_comment`の子に`doc_comment`がつき、判別できる。行docコメントのノードは末尾の改行を含む | `#[doc]`属性になる |
| Rustの`#[doc = "..."]` | コメントノードではない(属性) | `#[doc]`属性 |
| TypeScriptのJSDoc | 通常の`comment`ノード。`/**`で始まるかは文字列で見る | — |
| テンプレートの`${ /* c */ x }`、JSXの`{/* c */}` | 取れる。JSXテキストの`//`は取らない | — |
| Pythonのdocstring | コメントノードではない(文字列式) | — |
| Goのdocコメント | 通常の`comment`ノード。宣言の直前かどうかで判断する | — |

## 2. 設計上の制約

`cerno`の目標と上の事実から導いた制約。

- **C1. Windowsでは5msは物理的に届かない。** 何もしないRustバイナリの起動〜終了が12〜14ms(§1.6)。20msに収めるには、起動後の仕事を約5ms以内にする必要がある。
- **C2. Gitを開いた時点で20msを超える。** `gix`でリポジトリを開いてHEADを読むだけで起動〜終了22〜28ms。作業ツリーのstatusは46〜51ms。外部`git`は1回30〜70ms。20ms級を守れるのは、Gitオブジェクトを開かずに｢前回と同じ｣を判定できる経路だけ。
- **C3. 呼び出し側が桁違いに重い。** シェルスクリプトのGit hookは`sh.exe`の起動だけで46〜70ms、miseのshimや`mise x`は250〜310msを足す。`cerno`の自己時間と、hookやmiseを含むend-to-endは別の指標にしないと、目標の達成も未達も判定できない。
- **C4. キャッシュヒットの経路でファイルを読んではいけない。** 初回の読取は1ファイル7〜10ms(§1.6)、パースは0.23ms/KB。ヒット判定は、Gitのindexが持つblob OIDなど、ファイル内容を読まずに得られる値で済ませる必要がある。
- **C5. 対象選択の見逃しは、コメント品質では致命的で、しかも見えない。** `jev-lint`はL1〜L4のとおり、コメントだけの変更、削除だけの変更、属性つきdocコメントを黙って落とす。`cerno`は｢列挙したコメントのうち何件を判定したか｣を数えられる構造が要る。パターンに合ったものだけを拾う方式では、分母が分からない。
- **C6. コメントとコードの対応づけは言語ごとの規則が要る。** tree-sitterは字句的には正確だが、doc判別、Pythonのdocstring、Rustの`#[doc]`、行末コメントの帰属、連続行の結合はグラマーごとに違う(§1.7)。Rustの行docコメントは末尾の改行を含むので、正規化しないとキーが揺れる。
- **C7. グラマーの数が配布サイズを決める。** 28言語で42.8MB、6言語で5.3MB。LTOでは縮まない。対応言語は機能の話であると同時に配布サイズの判断になる。
- **C8. グラマーは古いことがある。** `tree-sitter-typescript`の最新版は2024-11-11。新しい構文でパースエラーが出る前提で、｢解析できなかった｣を`KEEP`にしない経路が要る(ブリーフ仮説3)。
- **C9. ｢モデルに見せたもの｣の同一性がReplayの前提。** `jev-lint`の既定キーはモデルID、ファイル文脈、同居する質問を覆わない(L5、§1.1)。バッチ構成で同じ対象の回答が0.27動いた観測もある(§1.2)。`cerno`のCoreであるRecord/Replayは、キーに何を入れ何を入れないかを明示した契約が要る。
- **C10. 回答はゆらぐ。** パス間の幅はp90で0.05、最大0.30。キャッシュは速度だけでなく再現性のための部品で、cutoff近傍は`ESCALATE`の候補になる。
- **C11. diffの行範囲だけでは、コメントの陳腐化を拾えない。** コメントが偽になる典型は｢コメントの書き換え｣と｢下のコードの変更や削除｣。対象を｢コメント+対応するコード範囲｣の組にし、どちらかの内容が変われば再判定する必要がある。削除は変更後のファイルで囲むノードに帰属させる。
- **C12. ステージ済みの判定は、indexのblobを読む必要がある。** 行範囲をindexから、内容を作業ツリーから取るとずれる(L6)。
- **C13. `jev-lint`のフィクスチャは、そのままでは｢超えた｣の証拠にならない。** cutoffを同じデータで決めている、マッチした対象だけが分母、badが34.5%(実コードは0.2%)、単独ラベラー、合成コード、Jev 1.13/1.14専用の記録、不要コメントやslopのラベルが無い(§1.3)。
- **C14. 評価データの置き方にもWindowsの制約がある。** 長いパスとsymlinkはcloneを壊す(§1.3)。`cerno`の評価データは短いパスにし、symlinkを使わない。
- **C15. `gix`はMSRV 1.95、依存165クレート。** `cerno`のMSRVの下限と、監査対象の依存数を押し上げる。

## 3. 選択肢と比較表

### 3.1. コメント抽出の基盤

| 選択肢 | 全コメントの列挙 | 文字列内の誤検出 | doc判別 | 多言語 | Windowsビルド | 評価 |
| --- | --- | --- | --- | --- | --- | --- |
| A. `tree-sitter`直結+自前の対応づけ層 | できる(木を全走査) | 0(実測) | 言語ごとの規則を書く | グラマーを足すだけ | 16秒、追加設定なし(実測) | **採用候補** |
| B. `ast-grep-core`+`ast-grep-language` | できる(`dfs()`)。パターンで選ぶと見逃しが見えない(C5) | 0(同じグラマー) | 同上 | 28言語同梱 | +26秒、42.8MB(実測) | ユーザー定義の構造ルールが要る段で再検討 |
| C. `syn` | **できない**(通常コメントを落とす。実測) | — | docのみ | Rustだけ | Cビルド不要 | 不採用 |
| D. 外部`ast-grep` CLIを起動(`jev-lint`方式) | 関係マッチャ頼み | 0 | — | 多い | バイナリの配布が別に要る | 不採用(起動+13ms以上、単一バイナリに反する) |
| E. 言語別の手書きlexer | できる | 実装次第 | 実装次第 | 言語ごとに実装 | Cビルド不要 | 不採用(保守量) |

### 3.2. グラマーの同梱

| 選択肢 | サイズ | 利点 | 欠点 |
| --- | --- | --- | --- |
| 厳選した言語をcargo featureで同梱 | 6言語で5.3MB | 起動とサイズが小さい。対応言語が明示的 | 言語を足すたびにリリースが要る |
| 28言語を全部同梱 | 42.8MB | 設定不要 | 配布物が8倍。MVPで判定しない言語まで抱える |
| 実行時に`.dll`/wasmを読む | 本体は小さい | 後から足せる | ブリーフのNon-goal(動的ロード)。Windowsの署名とAVの問題を呼ぶ |

### 3.3. Git差分の取得(Windows実測つき)

| 選択肢 | 開く+HEAD | 追跡ファイルの差分 | ビルド依存 | staged / unstaged / rename | 評価 |
| --- | ---: | ---: | --- | --- | --- |
| `gix` 0.91 | 22〜28ms | 46〜51ms | 純Rust、165クレート、MSRV 1.95 | 確認済み(§1.6)。ハンク単位、submodule、linked worktree、autocrlfは未検証 | **採用候補** |
| `git2` 0.21 | 30ms | 131ms | libgit2のCビルド(+54秒) | 対応(未測定) | 不採用(`gix`より遅く、Cビルドが増える) |
| 外部`git` | 30ms | 60〜68ms(+自プロセス14ms) | なし(実行時にgitが要る) | Gitそのもの | フォールバック専用 |
| Gitを開かない(呼び出し側がファイル一覧を渡す、またはスタンプ一致) | 0 | 0 | なし | 呼び出し側の責任 | 高速終了の経路として併用 |

### 3.4. 文脈の層

| 層 | 中身 | 何が答えられるか | 取得コスト | キーへの影響 |
| --- | --- | --- | --- | --- |
| L0 | コメント+対応するコード範囲 | コメントとその直下の矛盾 | パースのみ | 対象の内容だけ。無関係な編集で無効化されない |
| L1 | 囲むASTノード(関数、テスト) | ｢この関数は何をするか｣を要する主張 | パースのみ | 囲むノードの編集で無効化 |
| L2 | ファイル全体 | 戻り値や同ファイルの型への主張。`jev-lint`では宣言コメントのcutoffが0.83→0.44に動き、欠陥1件を落とした(`docs/deepdive.md` §4) | 読取のみ | ファイルのどこを編集しても無効化 |
| L3 | シンボル表･import･パス(ソースなし) | 名前と周囲の関係 | パースのみ | 外形が変わったときだけ無効化 |
| L4 | 呼び出し元･関連テスト･文書(他ファイル) | ｢テストがこの経路に届くか｣｢規約に合うか｣ | 探索が要る。`jev-lint`は名前の出現で近似 | 何を見せたかを列挙してキーに入れる必要 |
| L5 | LSPの意味情報 | 型、参照の解決 | サーバーの起動と索引化 | サーバーの版とプロジェクト状態に依存し、再現が難しい |

### 3.5. キャッシュキーの方式

| 出来事 | `jev-lint`既定キー | 全要求のダイジェスト(strict) | 提案(対象ビュー+2層) |
| --- | --- | --- | --- |
| しきい値やGate方針の変更 | 無効化なし | 無効化なし | 無効化なし |
| ルール文の変更 | そのルールだけ | そのルールを含む全バッチ | そのルールだけ |
| プロンプト枠組みの変更 | `SCHEMA`を手で上げたときだけ | 全部 | 全部(テンプレートのダイジェストで自動) |
| モデルの版の変更 | **無効化されない**(L5) | 無効化 | 別の名前空間。旧記録は残す |
| 行のずれ(上に行を足した) | 無効化なし | 無効化(stateが変わる) | 無効化なし |
| 同じファイルの無関係な編集 | 無効化なし(file文脈でも) | 無効化 | 宣言した層がL2のときだけ無効化 |
| コメントだけの書き換え | 無効化 | 無効化 | 無効化 |
| 同じバッチの他の質問の変更 | 無効化なし | 無効化 | 既定は無効化なし、Recordに記録(U8で決める) |

### 3.6. 既存ツール超えを測るベースライン候補

| # | 指標 | `jev-lint`の値 | 性質 |
| --- | --- | --- | --- |
| B1 | コメント系フィクスチャ上の精度 | 157対象で68/0/3/86(precision 1.00、recall 0.958、Jev 1.14.0) | 相手の土俵。cutoffが同じデータに合わせてある |
| B2 | 実コードでのend-to-end再現率と誤報率 | 未測定(作者も未測定と明記) | 独立データセットで両者を走らせて初めて比べられる |
| B3 | コメントの判定カバレッジ(判定数/列挙数) | 未測定。L1〜L3の穴がある | `cerno`だけが測れる構造にできる |
| B4 | レイテンシ(Windows) | 起動141ms、5ファイルのdry-run 441ms(0.7.0) | `cerno`の目標は§4のD5 |
| B5 | コスト | 1,000対象あたり3.9セント(全23ルール、Jev 1.13.0) | モデルと料金に依存。Research 01と合わせる |
| B6 | 安定性 | パス間の幅p90 0.05。111対象で判定の反転3件 | 同一データでの反転率を比べる |

## 4. `cerno`への適用判断

### コメント抽出と静的解析

- **D1 [MVP]** コメント抽出は`tree-sitter` 0.27を直接使い、｢全コメントを列挙→コメント単位にまとめる→コード範囲に対応づける｣自前の層を持つ。パターンで拾う方式は取らない。理由はC5とC6。単位は｢連続する同記法の行コメント｣｢1つのブロックコメント｣｢docコメント(Rustの`#[doc]`、Pythonのdocstringを含む)｣。
- **D2 [MVP]** 対象の同一性は行番号ではなく、正規化したコメント本文と対応コード範囲の内容で持つ。行番号は報告用に別で持つ。理由はC6とC11。
- **D3 [MVP]** 判定カバレッジ(列挙数、プリフィルタで落とした数と理由、判定数、未判定数)を毎回の出力に含める。B3を測れるようにする。
- **D4 [MVP]** 同梱グラマーはRust、TypeScript/TSX、JavaScript、Python、Goから始め、言語ごとのcargo featureにする。実測ではグラマー分が約5MB、`gix`が約3MB。HTTPとTLSなどを足した全体は10MB台前半を見込む(**[仮説]**、U10)。全言語版は**[Post-MVP]**。実行時のグラマー読込は**[Non-Goal]**。
- **D5 [MVP]** パースエラーのあるファイルは、取れたコメントだけを判定し、ファイル単位で｢部分解析｣を記録する。まったく解析できないファイルは未判定にする(`KEEP`にしない)。理由はC8。
- **D6 [Post-MVP]** `ast-grep-core`は、利用者が構造ルールを書く機能が要る段で入れる。MVPのコメント品質には使わない。0.xで版の進みが速いので、入れるときは薄いtraitの裏に置く。
- **D7 [Non-Goal]** `syn`をコメント抽出に使わない(通常コメントを落とす。実測)。
- **D8 [MVP]** `ignore`と`globset`は、パス指定の全走査と除外設定にだけ使う。diff起点の経路では、対象ファイルはGitから得る。

### Git差分と性能予算

- **D9 [MVP]** Git差分は`gix`(`default-features = false`、`status`･`sha1`･`parallel`)をプロセス内で使う。`git2`は**[Non-Goal]**。外部`git`は、`gix`が扱えない構成を検出したときの明示的なフォールバックに限る(**[Post-MVP]**、U3の結果で決める)。
- **D10 [MVP]** ステージ済みモードはindexのblobを読んで判定する。作業ツリーの内容を使わない。理由はC12。
- **D11 [MVP]** 削除だけのハンクは、変更後のファイルで囲むノードに帰属させ、その範囲に対応するコメントを再判定する。コメントだけの変更も対象にする。理由はC11(`jev-lint`のL1･L2を塞ぐ)。
- **D12 [Bootstrap]** 性能目標を｢`cerno`プロセスの起動〜終了｣で定義し、hookやmiseを含むend-to-endは別の参考値として測る。ブリーフの｢5〜20ms級｣は次に置き換えることを提案する。

| 経路 | 条件 | Windowsの目標(p50) | 根拠 |
| --- | --- | ---: | --- |
| P1: 対象ゼロ(スタンプ一致) | Gitを開かない。`.git/HEAD`、`.git/index`末尾のチェックサム、設定のダイジェストが前回の成功時と同じ | 20ms以内 | 起動13.6ms+小さな読取。**[仮説]**(U2で確認) |
| P2: 対象ゼロまたは全ヒット(ステージ済み) | `gix`でindexを読み、ファイル単位の索引と照合 | 35ms以内 | 開く+index 22〜28ms(実測)+索引の読取 |
| P3: 全ヒット(作業ツリー) | `gix`のstatus(追跡ファイル) | 60ms以内 | 46〜51ms(実測) |
| P4: 再パースが要る | 変更ファイルだけパース | P2/P3+0.23ms/KB | 実測 |
| Linux / macOS | P1 | 5〜10ms | **[仮説]**(未実測。U1) |

- **D13 [Bootstrap]** 導入手順では、hookから`cerno`を絶対パスかPATH上の実体で呼ぶ。miseのshimと`mise x`を経由させない(+250〜310ms、実測)。`jigu`からも実体を直接呼ぶ。Git for Windowsがシェルを介さずに`.exe`のhookを起動できれば`sh.exe`の46〜70msも省けるが、**[未検証]**(U15)。
- **D14 [MVP]** キャッシュヒットの経路では作業ツリーのファイルを開かない。理由はC4。

### 文脈とプリフィルタ

- **D15 [MVP]** 文脈はL0〜L2まで。どの層を使うかはルールが宣言し、実行時に自動で広げない。理由: 層が変わるとcutoffが移らない(0.83→0.44)。層ごとに較正が要るので、MVPで持てる層は較正できる数に限る。
- **D16 [Post-MVP]** L3(シンボル表とimport)は、名前とモジュールのルールを入れる段で足す。L4(呼び出し元･テスト･文書)はSystem 2の探索として持つ。
- **D17 [Non-Goal]** MVPではLSPを使わない。System 1では以後も使わない。使うならSystem 2の道具として**[Post-MVP]**。理由: サーバーの起動と索引化が性能予算と合わず、キーにサーバーの版とプロジェクト状態を入れないと再現できない(**[仮説]**: 起動時間は未実測)。
- **D18 [MVP]** 決定論的プリフィルタは、判断を含まないものだけにする: diffに関係しない対象、生成物とvendorと設定で除外したパス、ライセンスヘッダ、shebang、ツール向けディレクティブ(`eslint-disable`、`#![...]`の類、抑制コメント)、空や罫線だけのコメント、同一内容の重複。｢主張を含むか｣｢不要か｣はモデルの仕事にする。削減率は**[未検証]**(U6)。
- **D19 [Post-MVP]** コメントアウトされたコードの検出(コメント本文をtree-sitterでパースして判定)は、モデルを使わない決定論ルールの候補。

### キャッシュキーとRecord

D20〜D26はCore(Record/Replayスキーマとキャッシュ整合性)に触れる。以下は調査からの提案で、D25(共有ledgerを持つか)とD26(同居する質問の扱い)は、後から変えにくいのでオーナーが決める論点として残す。

- **D20 [MVP]** キーは次の要素の256bitダイジェストにし、各要素を長さつきで連結する(L7を避ける)。

```
VerdictKey = H(
  key_schema,                      // キー構成の版
  provider, endpoint, model_id,    // 応答が報告した正確なモデル版
  decode_params,                   // 判定に効く推論パラメータ
  prompt_template_digest,          // 枠組みの文言と直列化形式
  rule_digest,                     // モデルに見せるルール文･基準･文脈層の宣言
  extractor_digest,                // コメント単位と対応づけの規則の版、グラマーの版
  subject_digest,                  // 正規化したコメント+対応コード
  context_digest                   // 実際に送った文脈(層ID, 内容ダイジェスト)の列
)
```

- **D21 [MVP]** しきい値、重大度、Gateの方針、報告の文言はキーに入れない。Gateは純関数のままにする(`jev-lint`の設計を採る)。
- **D22 [MVP]** モデル版が変わったら別の名前空間に書き、旧記録は消さない。モデル間比較とReplayに使う。
- **D23 [MVP]** Recordを正本にし、キャッシュはRecordから作り直せる索引にする。Recordには、キーの各要素、要求全体のダイジェスト、同じ要求に載せた他の対象のダイジェスト、応答、費用、時刻を残す。
- **D24 [MVP]** 2層にする。L0索引は`(パス, blob OID, 解析設定のダイジェスト) → 対象キーの一覧と完了フラグ`で、ヒットすればパースしない。L1は`VerdictKey → 応答`。P1用に`(indexのチェックサム, HEAD, 設定, バイナリ版) → 前回の結果`のスタンプを持つ。
- **D25 [MVP]** ヒット経路で読むローカルの保存は、1回の読取で引ける形式にする。`jev-lint`のようにJSONLのディレクトリを毎回全部読む形は、20ms級の経路に置かない。共有用の追記専用ledger(Gitにコミットする)は**[Post-MVP]**。
- **D26 [MVP]** 既定は1対象1要求にすることを提案する。バッチ構成が回答を動かす観測があり(§1.2)、同居する質問をキーに入れるとヒット率が落ち、入れないと再現性の前提が崩れる。Jev系APIでは1要求の上乗せが約270トークンなので、1,000対象で約$0.011の増(**[仮説]**: 他のバックエンドの料金体系ではResearch 01の結果で再計算)。U8の実測で確定する。

### 評価

- **D27 [Bootstrap]** `jev-lint`のコメント系フィクスチャ(`rules/*/comment-describes-*`、`rules/*/doc-errors-match-body`の`fixtures`･`expect.yml`･`baseline.json`)を、MIT表示つきで外部ベースラインとして取り込む。`experiments/advisory/`は取り込まない。
- **D28 [MVP]** 独立評価データセットを別に作る。理由はC13の各項に加えて次のとおり。
  1. cutoffを同じデータで決めた数字は、未知のコードでの性能を示さない。
  2. `jev-lint`の分母はマッチした対象だけ。L1〜L3の形はフィクスチャに現れない。
  3. 境界事例をモデルの回答を見て足しており、フィクスチャとルール文とJevの版が一緒に調整されている。
  4. badが34.5%のコーパスでは、cleanな対象の回答が実コードより高く出る(作者の観測)。
  5. 不要コメント、冗長な説明、slopのラベルが無い。`cerno`のMVP領域の半分は比べる相手が無い。
  6. 公開リポジトリのフィクスチャは、評価するモデルが学習済みの可能性がある(**[仮説]**)。
- **D29 [MVP]** ｢超えた｣の判定は、B1(相手のフィクスチャで同等以上、ただしcutoffは別データで決める)とB2･B3(独立データでend-to-end再現率と誤報率、カバレッジが上)とB4(レイテンシ)を組にする。B1だけでは主張しない。
- **D30 [Bootstrap]** 評価データは短いパスに置き、symlinkを使わない。ラベルは判定対象のテキストの外に置く(`jev-lint`はコーパス内の`// DEFECT`注記がコメントルールを汚染した: `docs/deepdive.md` §3)。

## 5. 未検証事項

Phase 1の前にNeonが実測すべき項目。優先度順。

| # | 項目 | 何を測るか | 決まること |
| --- | --- | --- | --- |
| U1 | Linux/macOSとCIランナーでの起動下限 | 同じスパイク(`noop`、`gix`のopen/status)を`ubuntu-latest`、`macos-latest`、`windows-latest`で走らせる。2〜4 vCPUでの`gix` statusも見る | D12の表のLinux/macOS欄、CIでの性能回帰の基準値 |
| U2 | P1スタンプの健全性 | `.git/index`末尾のチェックサムが、ステージ内容の変化で必ず変わるか。`index.skipHash`、split index、sparse index、fsmonitor、`git status`によるstat更新で、誤って｢同じ｣になる場合と、無駄に外れる頻度 | P1(20ms以内)を約束できるか |
| U3 | `gix`の網羅性 | ハンク単位の行範囲(コンテキスト0)、リネーム+編集、submodule、linked worktree、`core.autocrlf=true`、長いパス、`safe.directory`。`git`の出力と突き合わせる | D9、外部`git`フォールバックの要否 |
| U4 | 保存形式のヒット経路 | Windows+Defenderで、開く+数十件の参照が3ms以内に収まる形式 | D24･D25(Research 04の永続化の選定と合わせる) |
| U5 | コメント単位と対応づけの精度 | MVPの5言語で、属性つきdoc、行末コメント、テスト内のブロック、JSX、docstringを含むラベルつき小コーパスを作り、対応づけの正答率を測る | D1･D2の規則、`extractor_digest`の粒度 |
| U6 | プリフィルタの削減率 | 実リポジトリ3つで、列挙したコメント単位のうちD18の各フィルタが落とす割合 | 推論コストの見積り、System 1に流す量 |
| U7 | `jev-lint`ベースラインの再現 | HEAD(0.10.0)で`eval --replay`を走らせて68/0/3/86を再現する。｢共有コメント157対象｣がどのディレクトリの和か特定する。独立データで`jev-lint`を実走させる費用を見積もる。L6を動的に確認する | D27･D29の比較条件 |
| U8 | バッチ構成の影響(第一級バックエンド) | 同じ対象を、単独、cleanと同居、欠陥と同居で各3パス判定し、回答の差を見る | D26(1対象1要求か、キーに同居を入れるか) |
| U9 | `ast-grep-language`の部分ビルド | `default-features = false`で個別グラマーだけを有効にしてビルドできるか。できなければ`ast-grep-core`に自前の`Language`実装を足す場合の手間 | D6を入れるときのサイズ |
| U10 | 実構成の配布サイズとビルド要件 | CLI引数、HTTPクライアントとTLS、`gix`、グラマー5つを入れたリリースビルドのサイズと、Windows MSVCで追加のツール(NASM、CMake等)が要るか | D4のサイズ見込み、CIのビルド手順 |
| U11 | 初回読取の遅さの原因 | Defenderの除外あり/なしで初回読取を比べる。新しいバイナリの初回起動(SmartScreen)の時間も測る | C4の前提、`mise`更新直後の体感 |
| U12 | 大きいファイルと壊れたファイル | 1MB超の生成コード、構文エラーのあるファイルでのパース時間と`has_error`の挙動、打ち切りの方法 | D5、タイムアウトの既定値 |
| U13 | 他ターゲットのグラマービルド | `aarch64-pc-windows-msvc`、`aarch64-apple-darwin`、`x86_64-unknown-linux-musl`でCのグラマーがビルドできるか | リリース対象の一覧 |
| U14 | LSPの起動時間 | rust-analyzerとtsserverで、起動から最初の参照解決までの時間 | D17の根拠(現状は仮説) |
| U15 | hookの起動経路 | Git for Windowsが`pre-commit.exe`をシェルなしで起動するか。`core.hooksPath`、`jigu`、miseのPATH有効化(shimなし)それぞれでのend-to-end時間 | D13の導入手順、end-to-endの参考値 |

最優先はU2(P1が成立するか)、U3(`gix`だけで足りるか)、U8(キーの方針)、U7(比較の土台)。

### 測定の再現方法

スパイクのソースは一時ディレクトリにあり、消える可能性がある。再現に要る情報は次のとおり。

- ワークスペース: `resolver = "3"`、edition 2024、`[profile.release] strip = true`。サイズ比較用に`lto = "fat"`、`codegen-units = 1`、`panic = "abort"`のプロファイル。
- `tsdirect`: `tree-sitter = "0.27"`と`tree-sitter-{rust 0.24, typescript 0.23, javascript 0.25, python 0.25, go 0.25}`。`TreeCursor`で全ノードを辿り、`kind()`に`comment`を含むノードを数える。
- `sgfull`: `ast-grep-core = "0.51"`と`ast-grep-language = "0.51"`。`SupportLang::from_path`→`ast_grep`→`root().dfs()`。
- `gixspike`: `gix = { version = "0.91", default-features = false, features = ["status", "sha1", "parallel"] }`。`gix::discover`または`gix::open_opts(".", gix::open::Options::isolated())`、`head_id()`、`index_or_empty()`、`status(gix::progress::Discard)?.untracked_files(..).into_iter(None)`。
- `git2spike`: `git2 = { version = "0.21", default-features = false }`。`diff_tree_to_workdir_with_index`。
- 計時: 子プロセスを`std::process::Command`で標準入出力を捨てて起動し、`status()`までを`Instant`で測って並べ替え、min/p50/p90/p99を出す。起動系は100〜200回、Git系は50〜100回。
- `jev-lint`の動的確認: 0.7.0の`dist/cli.js`をNodeで直接起動し、`check --dry-run --cache none --show-subjects`と`review --dry-run --cache none --show-subjects`を使った(通信なし)。

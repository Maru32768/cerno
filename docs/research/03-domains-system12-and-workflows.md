# Research 03: 品質ドメイン･System 1/2･ワークフロー統合

調査日: 2026-12-12。対象: `PROMPT.md` 6節のResearch 03(品質ドメイン整理、System 1→2ハイブリッド、`pstack`系スキル･`jigu`･Git hooks･CI･SARIF連携)。

## 読み方

- 主張の種類: **[事実]**(出典つき) / **[仮説]** / **[設計判断]** / **[未検証]**。1節は断りが無い限り事実、2節は事実から導いた制約、3節は選択肢と仮説、4節は設計判断、5節は未検証事項。
- 出典の種類:
  - `[実読]`: このマシンのファイルを自分で読んだ
  - `[実行]`: このマシンでコマンドを実行して出力を見た
  - `[取得]`: Web取得用サブエージェントが原文を逐語で読んだと報告した(私は原文を直接読んでいない)
  - `[要約]`: 取得時にページ後半が切り詰められ、モデル要約にしか現れなかった(確度が低い)
- この文書での用語: **Verdict**はモデルが返した生の値(スコア)、**判定**はGateの出力(`KILL` / `KEEP` / `ESCALATE`)、**未判定**は`INDETERMINATE`。｢Decisionモデル｣はSystem 1の推論バックエンドを指す(仕様はResearch 01の担当)。

## 要旨

1. `jigu`はゲートの失敗を、終了コードとstderr末尾20行の正規表現で｢コードの失敗｣と｢環境の失敗｣に分ける。指摘をstderrへ出すと、本文に`command not found`等が入っただけで環境障害に誤分類される(実測)。cernoは結果をstdout、診断をstderrに分け、stderrに解析対象由来の文字列を出さない。
2. `jigu`はゲート実行の前後でワークツリーの指紋を比べ、変われば終了コード0でも失敗にする(実測)。cernoはチェック中にワークツリーへ書かない。
3. `pstack`系スキルはすべてエージェントが解釈するプロンプトで、機械可読の入出力を持たない。疎結合の向きは｢スキル(エージェント)がcernoを呼び、JSONを読む｣の一方向になる。
4. 3値分類はモデルの責務にせず、Pure Gateが(スコア、2つのしきい値、決定論のリスク特徴)から導く。調べたカスケードの一次文献は、しきい値をモデルの外で、ラベルつきデータで決めている。
5. `ESCALATE`(判定はできたが確信が足りない)と`INDETERMINATE`(判定できなかった)は、再実行の意味･キャッシュ･終了コード･SARIFでの表現がすべて違う。SARIF 2.1.0には両方に対応する別々の語彙がある。
6. System 2は`cerno check`の同期経路に入れない。MVPでは型とエスカレーション要求の出力、解決を記録する台帳までを作り、内蔵の深掘りやツールループは、System 2がSystem 1より正しいと測ってから決める。
7. 終了コードは0 / 1 / 2 / 3 / 4の5つ。0〜3はjev-lintと同じ意味で、比較評価のアダプタが要らない。3(未完了)は`jigu`の`envBlockedExitCodes`へ対応づける。
8. GitHub Code Scanningは位置の無い結果を表示せず、PRには｢アラートの全行が差分に含まれる｣ものだけを出す。コードの変更で古くなったコメントは、コメント行ではなく変更行を主位置にしないとPRに現れない。

---

## 1. 検証済み事実と出典

### 1.1. `jigu`の実態

実行環境(`[実行]`): Windows 11、`git version 2.53.0.windows.2`、Node `v26.13.0`、`jigu`のバンドルは2026-12-11付け。

| ID | 事実 | 出典 |
|---|---|---|
| J-1 | `jigu`は決定論CLI。ソースは`C:\Users\maru3\dotfiles\home\.jigu-src\`のTypeScript、`esbuild`の単一バンドル`~/.local/bin/jigu.mjs`をNode 26で動かす。LLM呼び出しと自動修正を内蔵しないことを非目標に明記している | `[実読]` `C:\Users\maru3\dotfiles\docs\jigu.md` |
| J-2 | サブコマンドは`init` / `gate` / `check` / `guard` / `check-push` / `status` / `state` / `skip` / `setup` / `doctor` / `friction` / `finding` / `report`。`zones`というサブコマンドは無い | `[実行]` `jigu -h` |
| J-3 | `jigu gate`の終了コード: `0`=`GATED`、`1`=`TEST_FAILED`(リトライ上限未満)、`2`=`ENV_BLOCKED`のみ、または引数･設定･排他エラー、`3`=リトライ上限到達か`ENV_BLOCKED`が5回連続、`4`=保護テストの変更か`.jigu/gates.json`の弱体化(人の承認待ち) | `[実読]` `docs/jigu.md`、`src/commands/gate.ts:376-379` |
| J-4 | `jigu check`はゲートを実行せず、通過`0` / 未達`1`。未知のオプションやサブコマンドは`2` | `[実読]` `src/commands/check.ts:75-105`、`src/cli.ts:274-287`。`[実行]` `jigu gate -h` → 2 |
| J-5 | ゲートの失敗分類(`classifyFailure`)の順序: (1)タイムアウト･バッファ超過は`TEST_FAILED`、(2)終了コードが`envBlockedExitCodes`にあれば`ENV_BLOCKED`、(3)終了コード126 / 127は`ENV_BLOCKED`、(4)**stderr末尾20行**が正規表現に一致すれば`ENV_BLOCKED`、(5)それ以外は`TEST_FAILED` | `[実読]` `src/gates.ts:310-325` |
| J-6 | その正規表現(大文字小文字を区別しない): `ECONNREFUSED`、`EADDRINUSE`、`ETIMEDOUT`、`ENOTFOUND`、`EAI_AGAIN`、`Cannot connect to the Docker daemon`、`docker daemon is not running`、`not recognized as an internal or external command`、`command not found`、`ENV_BLOCKED:`、`auth(entication)? expired`、`token expired` | `[実読]` `src/gates.ts:10-11` |
| J-7 | ゲートの実行前後とゲート間でワークツリーの指紋(追跡済みの変更と、無視されない未追跡ファイル)が開始時と違えば、終了コードが0でも`TEST_FAILED`にし、`WORKTREE_MUTATED_DURING_GATE`を記録する | `[実読]` `src/commands/gate.ts:208-245`、`docs/jigu.md` |
| J-8 | 同じ入力指紋で過去に`TEST_FAILED`が出たゲートが0で通ると`FLAKY_WARNING`。`GATED`には進むが`FRICTION`イベントが残り、月次の見直しでそのゲートは検疫の候補になる | `[実読]` `src/commands/gate.ts:228-239`、`docs/jigu.md`｢月次の振り返り｣ |
| J-9 | 入力指紋は5要素: 作業ツリー全体と`base_sha`、`--spec`の中身、`.jigu/gates.json`と解決済みゲート、主要ロックファイル(`Cargo.lock`と`mise.lock`を含む)、実行環境(OS･アーキテクチャ･Nodeのバージョン)。ワークツリー外のファイル、環境変数、ユーザー設定は入らない | `[実読]` `docs/jigu.md`｢入力指紋｣ |
| J-10 | ゲートの`cmd`は配列。要素が2つ以上ならシェルを介さず直接実行、1つならシェル経由。`{artifacts_dir}`(ワークツリー外の`~/.local/state/jigu/runs/<run_id>/artifacts`)と`{base_sha}`を展開する。既定タイムアウトは1コマンド10分(`JIGU_GATE_TIMEOUT_MS`)、出力バッファ上限は64 MiBで、どちらを超えても`TEST_FAILED` | `[実読]` `src/gates.ts:252-308`、`docs/jigu.md` |
| J-11 | `protected_acceptance_tests`のglobに一致するファイルの変更は、人が`--approve-acceptance-change`で承認するまで終了コード4。弱体化の検出は`.jigu/gates.json`自身(ゲートの削除、`cmd`の変更、`envBlockedExitCodes`の変更、パターンの削除)に限られ、ゲートの入口のファイルは保護パターンに入れる運用 | `[実読]` `src/gates.ts:135-177`、`docs/jigu.md` |
| J-12 | 設定スキーマ(`zod`の厳格検証): `default_gates` / `path_addons` / `protected_acceptance_tests`。未知のキーと空配列は終了コード2。ゲート名の重複も2 | `[実読]` `src/types.ts:18-44` |
| J-13 | `--json`は1つのJSON文書をstdoutに出す。ブロック時も`{"ok": false, "exit_code": ..., "reason": ...}`を出す | `[実読]` `src/cli.ts:277-284`。`[実行]` `jigu check --json` → `{"ok": false, "reason": "no_run", "next": "jigu gate"}`、終了コード1 |
| J-14 | `jigu finding add`の引数: `--severity <must\|should\|refactor>`と`--summary`が必須。任意で`--stage`(既定`review`)、`--origin <start\|pre-existing\|post-landing>`、`--outcome <fixed\|handed-off\|rejected\|deferred>`、`--file`、`--class`、`--missed-by`、`--idea`、`--fix-commit`、`--run-id`、`--repo`、`--host`、`--json` | `[実行]` `jigu finding -h`。`[実読]` `src/commands/finding.ts:46-112` |
| J-15 | 指摘レコード(v1)は追記専用JSONL。`scope=personal`は`~/.local/state/harness/findings/<repo>.<host>.jsonl`、それ以外は`~/.local/state/harness-work/`。IDは`f_`+`sha256(repo\|run_id\|stage\|severity\|file\|summary)`の先頭12桁で、同じIDは追記しない。用途は｢レビューで裏取りした`must` / `should`｣の記録 | `[実読]` `src/findings.ts:23-46, 105-122, 192-205`、`docs/jigu.md` |
| J-16 | `jigu finding triage`の昇格トリガー: `immediate`(着地後の欠陥、実機検証だけが捕まえた`must`)、`recurring-class`(同じリポジトリの同じ`defect_class`が、窓(既定60日)の中で2件以上かつ2つ以上のrunか日にまたがる)、`area-gap`、`cross-repo-class`。`--check`は`OK (...)`か`TRIGGERED (...) -> run /correct`を出し、終了コードはどちらも0 | `[実読]` `src/findings.ts:227-339`、`src/commands/finding.ts:165-214`。`[実行]` cernoで`OK (no harness promotion triggers; open=0)` |
| J-17 | **`zones`は`jigu`の機能ではない。** `src/`と`test/`に`zone`の文字列は無い。`~/.config/jigu/zones/<owner>__<repo>.json`は`core`と`generated`のglobを持つJSONで、`ship-task`の`references/comprehension.md`に従ってエージェントが読み、変更を`Core` / `Peripheral` / `Generated`に分ける。cadence、lattice、noodlemapの3つがあり、cerno用はまだ無い | `[実行]` `grep -rn -i zone src test`(一致なし)、`ls ~/.config/jigu/zones`。`[実読]` `C:\Users\maru3\.agents\skills\ship-task\references\comprehension.md` |
| J-18 | `jigu guard pre-push`は、設定済みリポジトリへのデフォルトブランチpush、Draftでない`gh pr create`、`pr-ready`、`pr-merge`、`--no-verify`を、通過済みの`verified_tree`と照合して止める(終了コード1)。`--fail-open`を付けると、`jigu`自身の障害は警告だけにして0を返す | `[実読]` `src/commands/guard.ts:137-436` |
| J-19 | cernoリポジトリの現状: `jigu status --brief`は`jigu: not configured (.jigu/gates.json missing; optional: jigu setup)`。`jigu guard pre-push --json`は`UNGATED_PUSH`で0。リポジトリのslugは`maru32768__cerno`、`scope`は`personal` | `[実行]` |
| J-20 | グローバルに`core.hooksPath=~/.config/git/hooks`が設定されている。`pre-commit`は`docs/review-*`と`findings.tsv`のステージを止め、`chain-local`で`$GIT_COMMON_DIR/hooks/<name>`が実行可能なら転送する。`pre-push`は`jigu guard pre-push --stdin --fail-open`を呼び、終了コード1だけを止める | `[実読]` `C:\Users\maru3\.config\git\hooks\pre-commit`、`chain-local`、`pre-push`。`[実行]` `git config --global core.hooksPath` |
| J-21 | `commit.gpgsign=true`(`openpgp`)。署名の迂回を止めるフック(`block-signing-bypass`)がある | `[実行]` `git config --global commit.gpgsign`、`ls ~/dotfiles/home/.hooks-src` |

#### スパイク: cernoを`jigu`のゲートにしたときの分類(実測)

cernoのクローンをスクラッチ領域に作り、`JIGU_STATE_DIR`と`JIGU_CONFIG_DIR`をスクラッチへ向けて本物の状態DBから隔離した。cernoの代わりに、終了コードと出力先だけを再現するNodeスクリプトをゲートにした(コミットは作っていない)。

| # | 偽cernoの挙動 | `jigu`が記録した結果 | `jigu gate`の終了コード |
|---|---|---|---|
| S1 | 終了コード1。指摘をstderrへ出す。本文は`... comment says 'command not found' is handled ...` | `ENV_BLOCKED` → `BLOCKED`(リトライを消費しない) | 2 |
| S2 | 終了コード1。同じ指摘をstdoutへ出す | `TEST_FAILED` | 1 |
| S3 | 終了コード75、`envBlockedExitCodes`なし | `TEST_FAILED`(リトライを消費) | 1 |
| S4 | 終了コード0。ワークツリー内の無視されないパス`.cerno-cache/`へ書く | `TEST_FAILED` | 1 |
| S5 | S4と同じ書き込み。パスは`.git/info/exclude`で無視 | `PASS` → `GATED`。続く`jigu check`は0 | 0 |
| S6 | 同じツリーで1回目は終了コード1、2回目は0 | 2回目が`FLAKY_WARNING`(`GATED`には進む) | 1 → 0 |
| S7 | 終了コード75、`.jigu/gates.json`に`"envBlockedExitCodes": [75]` | `ENV_BLOCKED` → `BLOCKED` | 2 |

S1は、指摘が実在するのに｢環境障害を解消して再実行｣と案内され、5回続くと`WAITING_HUMAN`で止まる誤分類である。

### 1.2. `pstack`系スキルの実態

すべて`C:\Users\maru3\.agents\skills\<名前>\SKILL.md`を`[実読]`した(`~/.claude/skills/`にも同じものが展開されている)。

| スキル | 入力(スコープ) | 出力 | 判定の語彙と基準 | cernoとの接点 |
|---|---|---|---|---|
| `no-comments`+`comment-sicko` | 呼び出し側が渡すファイルかdiff。無ければ、ベースブランチ(既定`main`)との差分(作業ツリーを含む) | 報告(削除数、復元したコメント、`HOLD`、`MUST KILL`の旗、未解決の制約) | 残す例外は5つ: ライセンスヘッダ、外部の依存･プラットフォーム･ベンダー･プロトコルが強いる自明でない挙動、`prettier-ignore`と規則に欠陥があるlint抑制、公開APIの契約を定めるdocコメント、コードで表せない制約を説明するissue / RFCのリンク。**迷ったら消す。**外部の規則を述べていて裏が取れないものだけ`HOLD` | 領域1･2の後段。`HOLD`は｢未解決の`ESCALATE`｣と同じ意味 |
| `no-prose` | 既定はリポジトリルート。`AGENTS.md`、`CLAUDE.md`、`.claude/rules/**`、`.claude/skills/**`、設計文書 | 主張ごとの分類、型･lint･テストへの置き換え、目隠しアブレーションの採点表 | 主張を3つに分ける: コードや型の言い直し、機械的に強制できる、還元できない判断 | 領域4。cernoが扱うのは3つ目だけ |
| `unslop` | 文章 | 書き直した文章 | 番号つきの規則28本(3〜33、欠番あり)。｢Rule numbers are stable ids that other skills cite. A removed rule leaves a gap.｣ | 領域2。語彙や文字の一致だけで候補を出せる規則がある(7、13、18、19、20、23、26、31) |
| `interrogate` | 利用者が指すもの。無ければmerge-baseから作業ツリーまでの差分 | Intent / Findings / Dropped | ｢A finding survives only when a run proves it｣。実行していない指摘は捨てる。指摘0件は有効な結果 | 領域3･6･7のSystem 2の実例。修正は適用しない |
| `correct` | 最近のコミット、revert、レビューコメント、エージェント向け指示 | ミスの類ごとの対処と、規則と強制手段の対応表 | 2回起きたら類。対処の順は、アーキテクチャ → 型 → lint → テスト → 文書 | `jigu finding triage`の`TRIGGERED`が起動の候補。対応表の｢強制手段｣にcernoのルールIDが入りうる |
| `ship-task` | issueか依頼 | スライス表、着地、着地カード | 下流は`jigu`。レビューは白紙コンテキストの読取専用1回で、`Must` / `Should`だけを再現してから直す。通常リスクでは修正後のLLM再レビューをせず、`jigu gate`の決定論的検証で締める | cernoは`jigu gate`の1ゲートとして入る |
| `review-loop` | base SHAからHEADまで | 台帳(`~/.local/state/review-loop/`)と報告 | 重大度は`Must` / `Should` / `Could`。根拠は実証済み / 静的に根拠あり / 未検証 / 反証済み。直す前に親が再現する | cernoの`KILL`は、再現するまでは｢静的に根拠あり｣止まり |
| `verification-harness` | 変更対象の性質 | ハーネスとRedの確認 | Tier 0(10秒未満、編集のたび)、Tier 1(10秒〜5分、`jigu gate`)、Tier 2(5分以上)。`mutate.sh`の終了コードは0=Killed、1=Survived、3=Timeout、4=Invalid、5=復元の失敗 | 領域3の検出力の証明は、ここの実行ベースの手法が担う |

共通する事実:

- **機械可読のインターフェースが無い。** 8つとも本体はMarkdownのプロンプトで、エージェントハーネス(Claude Code、Codex、Antigravity等)が解釈して動く。実行ファイルは補助スクリプト(`review-loop/scripts/evidence.sh`、`verification-harness/scripts/mutate.sh`、`check-tier0-guards.sh`)だけ(`[実読]`)。
- `review-loop`は｢出力が空で、指摘も『指摘が無い』という言明も無ければ、指摘0件と数えず失敗として飛ばす。ツールの許可が拒否されると`agy`は何も出さずに終了コード0で終わる｣と定めている。未判定を0件と混同しない規則が、既にこのワークフローにある(`review-loop/SKILL.md`の5節、`[実読]`)。
- `verification-harness/templates/gates.json`は、環境障害を表す終了コードとして`"envBlockedExitCodes": [75]`を使っている(`[実読]`)。
- `check-tier0-guards.sh`は、差分で`eslint-disable`、`#[allow(`、`@ts-ignore`等の抑制が純増すると終了コード1にする(`[実読]`)。

### 1.3. jev-lintの外部契約(比較対象)

内部の構造はResearch 02の担当。ここでは外部契約とルール表現だけを見た。出典はすべて`https://raw.githubusercontent.com/mizchi/jev-lint/main/`配下の`README.md`、`docs/reference.md`、`docs/writing-rules.md`、`docs/use-hooks.md`、`docs/adoption.md`、`docs/deepdive.md` `[取得]`。

- **ルール**: 1ルール1ファイルのYAML。必須は`rule`(ast-grepのマッチャ)、`ask`(1文の述語)、`language(s)`。ほかに`kind`、`criteria`、`threshold`、`loose`、`subject`、`split`、`extensions`、`state`、`note`、`axis`、`category`、`nextCheck`、`severity`、`levels`、`explain`、`extends`、`context`、`inconclusive`があり、欄は20を超える。
- **判定の対象と文脈**: `subject`は`node` / `enclosing` / `file` / `commit` / `block`。`state`(モデルへ送る文脈)は`bare` / `local` / `paired`(囲む関数と関連テストの抜粋) / `located`(ファイル全体、既定) / `graph`(import、シンボル表、呼び出し辺。ソースなし) / `full`。
- **しきい値**: ルールファイルの`threshold`。設定と`--threshold <rule=n>`で上書きできる。｢Cutoffs are per rule, never shared｣。しきい値を変えてもキャッシュは無効にならない(`[要約]`)。出荷時の値は｢fitted to this package's corpus, not yours｣。
- **モデルの固定**: 既定は`jev-1.14.0`に固定。｢so a moving alias cannot silently change answers at fitted cutoffs｣。
- **ルールの版**: evalのベースラインがルールのドラフトのハッシュを記録し、文･基準･マッチャ･subject･stateが変わると失敗する。
- **終了コード**: `0`=完了してブロック対象の指摘なし、`1`=`--fail-on`以上の指摘、`2`=設定エラー、`3`=リクエストの失敗かVerdictの欠落(ブロック対象の指摘なし)。
- **失敗の扱い**: ｢Invalid verdicts are missing, not clamped to zero or cached as clean.｣(`[要約]`)出荷されるフックは終了コード3を通す(オフラインや鍵の期限切れでコミットを止めない)。1と2は止める。出荷ルールに`severity: error`は無く、フックは既定では何も止めない。
- **抑制とベースライン**: `// jev-lint-ignore-next-line <rule>`と`// jev-lint-ignore-file`。別に、受け入れ済みの指摘の台帳がある。継続性のキーは｢rule, path and exact subject text without line numbers｣、状態は`accepted` / `new` / `recheck` / `resolved` / `unassessed`。｢Never let PR-controlled configuration accept its own findings.｣
- **SARIF**: 未完了のレビューは｢an unsuccessful execution and a fixed notification｣。｢No-verdict observations are notes.｣｢Full source quotes are not embedded by the SARIF exporter.｣`partialFingerprints`と`level`の対応は記載なし。
- **出力**: `--json`は1つのJSON文書をstdoutへ出す。キーに`silentRules`、`idleLanguages`、`ignored`、`unpaired`があり、｢何も尋ねなかった｣ことを報告する。
- **得意と不得意**(deepdive 1節): 得意は｢code that contradicts a contract it declares about itself: a name against a body, a comment against the lines under it, a test title against its assertions｣。不得意は｢defects requiring knowledge of a specific API's behaviour｣。
- **誤り率**: READMEは｢about one finding in five was wrong, and a score near a cutoff can move by a few hundredths between runs｣。実コードでの実測は、1,403対象 / 65リクエスト / 入力約1.02Mトークン / $0.043 / リクエスト時間18秒で、11件中2件が誤り。1関数の差分のレビューは2リクエスト / $0.00015 / 0.6秒。
- **2段目**: 大きいLLMへのエスカレーションは無い。エージェント連携は、スキルとClaude Codeプラグインが`jev-lint`を呼ぶ向き。

Decisionモデル一般について、Amplitudeの記事(`https://amplitude.com/blog/jev-analysis`、`[取得]`)は次を述べる。筆者は自社製品を解決策として勧めており、利害がある。

- ｢a second stage catches uncertain decisions, but confident errors are not uncertain｣
- 791件の研究で、Decisionモデルは正解ラベルより、フロンティアモデルと6〜8ポイント多く一致した(誤りが相関する)
- 77件の試行で、平均確信度87.4%に対し実精度75.3%(約12ポイントの過信)
- ｢the public evidence for decision models is a few dozen cases in one study and a few hundred in another｣

### 1.4. System 1→2ハイブリッドの一次文献

| 出典 | エスカレーションを決める信号 | しきい値の持ち主 | 委譲と棄権の区別 | 注意点 |
|---|---|---|---|---|
| FrugalGPT `https://arxiv.org/abs/2305.05176` `[取得]` | 回答の正しさを予測する別の小さな学習済みスコアラ | モデルの外。学習用の分割で、費用制約つきの最適化で決める(例: 0.96、0.37) | 区別しない | HEADLINESで費用98.3%減。全モデルが同意すると確信が持てず、最後まで問い合わせる |
| AutoMix `https://arxiv.org/abs/2310.12963` `[取得]` | 小さいモデル自身のfew-shot自己検証(k回のサンプル) | しきい値は外。POMDPは50例から学べるとする | 明示的な棄権は無い | 自己検証は｢often noisy and ill-calibrated｣ |
| Cost-Saving LLM Cascades with Early Abstention `https://arxiv.org/abs/2502.09054` `[取得]` | トークン確率をロジスティック回帰で較正した確信度 | モデルの外。約300例で、委譲しきい値と棄権しきい値(棄権のほうが低い)を最適化する | **区別する。**確信が低ければ委譲、非常に低ければ棄権 | 平均で損失2.2%減だが、TriviaQAは悪化。｢cannot simply be added on later to a black-box cascade｣ |
| Dynamic Model Routing and Cascading: A Survey `https://arxiv.org/abs/2603.04445` `[要約]` | 学習スコアラ、自己検証、トークン確率、事前ルータ | 事前に、ホールドアウトで較正 | 定義しない | 失敗モードの節見出しは、Distribution shift、Router staleness、Cost of router errors、Routing collapse。言語化した確信度は正しさとの整合が低い |
| Evaluating Escalation Signals for LLM Routing `https://arxiv.org/abs/2610.07354` `[取得]`(Discussion本文は未読) | 意味エントロピー(k=10)、トークン負対数確率 | 既定の0.5を引き継がず、パレート掃引で選ぶ | 区別しない(3値は今後の課題) | 質問だけを見る難易度ベースラインが、合成ベンチで意味エントロピーに並んだ。k=10のサンプリングは、エスカレーション率が10%でも、費用比が11.1倍を超えないと常時大モデルに負ける |

コード解析の実運用:

- **Google(Software Engineering at Google 20章)** `https://abseil.io/resources/swe-book/html/ch20.html` `[取得]`: ｢effective false positive｣は、開発者が指摘を見て肯定的な行動を取らなかったもの。レビュー時のチェック(Tricorder)の新規追加は実効誤検知10%未満が条件で、全体では5%弱。コンパイラエラーにするチェックは実効誤検知ゼロ、直しやすい、正しさだけ(スタイルは除く)。結果は変更されたファイルか行にだけ出す。
- **AutoCommenter(Google)** `https://arxiv.org/abs/2405.13565` `[取得]`: モデルは0〜1の確信度を返し、規則(URL)ごとのしきい値を検証データセットで決める。最初のしきい値0.98は厳しすぎた(しきい値未満の約80%が正しかった)。変更されていない行へのコメントは消す。消さなければコメントの80%が未変更行に付いていた。有用率は54%で頭打ち、展開の目標は80%。
- **Semgrep Multimodal** `https://docs.semgrep.dev/semgrep-assistant/overview` `[取得]`: ルールエンジンが候補を作り、LLMが真陽性かを判定する。自動分析は重大度と確信度の両方が高い新規の指摘だけ。差分スキャンでは1回10件まで。誤検知の判定精度95%超はベンダーの主張で、方法は未確認。
- **IRIS** `https://arxiv.org/abs/2405.17238` `[取得]`: LLMが仕様(source / sink)を作り、CodeQLが解析し、LLMが経路を絞る。検出は27件から55件へ増えたが、誤発見率の推定はなお46%(50件の手検査)。
- **LLift** `https://arxiv.org/abs/2308.00245` `[取得]`: 決定論の解析がタイムアウトした残りだけをLLMへ渡す。関数の定義は必要になったときだけ渡す。適合率50%。

5つの文献を並べると:

- しきい値は、モデルの外で、ラベルつきのデータで決める(AutoMixは、信号だけがモデル自身の自己検証)。
- 1点ではなく、費用と品質の曲線全体で評価する。
- 常時大モデルと無作為エスカレーションを対照に置くのは、AutoMixとEscalation Signals。
- 委譲と棄権を分けるのは、Early Abstentionだけ。

### 1.5. SARIF 2.1.0とGitHub Code Scanning

**SARIF 2.1.0仕様**(`https://docs.oasis-open.org/sarif/sarif/v2.1.0/os/sarif-v2.1.0-os.html`)とスキーマ(`https://docs.oasis-open.org/sarif/sarif/v2.1.0/errata01/os/schemas/sarif-schema-2.1.0.json`)、`[取得]`

- `result.kind`は`notApplicable` / `pass` / `fail` / `review` / `open` / `informational`、既定`fail`。`review`は｢The result requires review by a human user to decide if it represents a problem.｣`open`は情報が足りず判断できなかった場合(証明ベースのツール向けと注記)。`notApplicable`は対象に当てはまらず評価しなかった場合(3.27.9)。
- `result.level`は`none` / `note` / `warning` / `error`。｢If kind has any value other than "fail", then if level is absent, it SHALL default to "none", and if it is present, it SHALL have the value "none".｣(3.27.10)
- `invocation.executionSuccessful`は必須。`toolExecutionNotifications`に`level: "error"`の通知が1つでもあれば、そのrunは失敗を意味する。｢A SARIF consumer SHALL NOT assume that a failed run contains a complete set of analysis results.｣(3.20.21)。通知は`associatedRule`と`locations`を持てる。
- `suppressions`: 無い(null)は情報なし、空配列は抑制されていない。1つのrunの中では全resultで揃える。`kind`は`inSource` / `external`、`status`は`accepted` / `underReview` / `rejected`(3.27.23、3.35)。
- `partialFingerprints`は、結果の安定した同一性に寄与する文字列。キーは版つきの階層名(例: `prohibitedWordHash/v3`)で、算出方法を変えたら新しい名前にする。`fingerprints`は結果管理システムが埋めるもので、直接の生成器は埋めるべきでない(3.27.16、3.27.17)。
- `reportingDescriptor.id`は｢A stable, opaque identifier｣。以前のIDは`deprecatedIds`に入れる。
- トップレベルの必須は`version`(`"2.1.0"`)と`runs`。`tool.driver.name`が必須。

**GitHub Code Scanning** `https://docs.github.com/en/code-security/reference/code-scanning/sarif-files/sarif-support`、`https://docs.github.com/en/code-security/code-scanning/integrating-with-code-scanning/uploading-a-sarif-file-to-github` `[取得]`

- 読むresultのプロパティは、`ruleId`、`ruleIndex`、`rule`、`level`、`message.text`(必須。狭い場所では最初の1文だけ)、`locations[]`(必須。最初の1つだけを使う)、`partialFingerprints`、`codeFlows`、`relatedLocations`。**｢At least one location is required for code scanning to display a result.｣**
- `partialFingerprints`は`primaryLocationLineHash`だけを使う。無いとき、`upload-sarif`アクションはソースがリポジトリにあれば算出する。REST APIで直接上げると重複アラートが出うる。
- `ruleId`とファイルパスが解析の間で変わると、新しいアラートができて古いものが閉じる。
- ルール側は、`id`、`shortDescription.text`、`fullDescription.text`、`help.text`が必須。`defaultConfiguration.level`の既定は`warning`。`properties.precision`(`very-high` / `high` / `medium` / `low`)と`level`で並び順が決まる。`properties.security-severity`が0より大きいとセキュリティの結果として扱う。
- 上限: gzip後10 MB、1ファイル20 run、1 runの結果25,000件(重大度順の上位5,000件だけが残る)、ルール25,000、1結果の位置1,000(表示100)、ルールのタグ20(表示10)。
- `runAutomationDetails.id`は`category/run-id`と解釈される。同じコミット･同じツール･同じカテゴリの2回目のアップロードは、前の結果を上書きする。
- `artifactLocation.uri`はリポジトリルートからの相対パスが推奨。
- アラートがPRのチェック結果に出るのは、｢when all the lines of code identified by the alert exist in the pull request diff｣。
- **記載が無いもの**: result側の`kind`、`level: none`、`suppressions`、`baselineState`、`rank`、`invocations`、`toolExecutionNotifications`の扱い。
- PRのチェック(`https://docs.github.com/en/code-security/code-scanning/managing-code-scanning-alerts/triaging-code-scanning-alerts-in-pull-requests`、`[取得]`): 重大度が`error` / `critical` / `high`の問題があるとチェックが失敗する(リポジトリ設定で変更できる)。PRで変更された行の新しいアラートが、注釈として出る。ルールセットの｢Require code scanning results｣は、ツールごとにAlertsを`None` / `Errors` / `Errors and Warnings` / `All`から選ぶ。

### 1.6. Git hooks

出典は`https://git-scm.com/docs/githooks`、`https://git-scm.com/docs/git-config`、`https://git-scm.com/docs/git-commit`(`[取得]`)と、このマシンの`git push -h`、`git commit -h`(`[実行]`)。

- `pre-commit`: 引数なし。0以外でコミットを中止する。`--no-verify`で迂回できる。
- `commit-msg`: 引数はメッセージファイルのパス1つ。ファイルをその場で編集してよい。0以外で中止する。`--no-verify`で迂回できる。
- `pre-push`: 引数はリモートの名前とURL。stdinの各行は`<local-ref> SP <local-object-name> SP <remote-ref> SP <remote-object-name> LF`。リモートのrefがまだ無いとき、リモート側のオブジェクト名は全ゼロ。0以外で、何もpushせずに中止する。`git push --no-verify`は｢bypass pre-push hook｣。
- `git commit --no-verify`が迂回するのは`pre-commit`と`commit-msg`。`prepare-commit-msg`は迂回されない。
- フックは、作業ツリーのルートを作業ディレクトリにして呼ばれる。`GIT_DIR`と`GIT_WORK_TREE`等が環境変数に出る。
- `core.hooksPath`を設定すると、gitはそのディレクトリでフックを探す(`$GIT_DIR/hooks`の代わり)。
- 実行ビットの無いフックは無視される。
- このマシンのグローバルフックは、bashスクリプトで書かれている(J-20)。Windowsでの動作は、この調査では実行して確かめていない。

### 1.7. 既存ツールの終了コード

| ツール | 0 | 1 | 2 | その他 | 出典 |
|---|---|---|---|---|---|
| ESLint | エラーなし | lintエラーあり、または`--max-warnings`超過 | 設定の問題か内部エラー | – | `https://eslint.org/docs/latest/use/command-line-interface` `[取得]` |
| Ruff | 違反なし | 違反あり | 不正な設定･CLIオプション、内部エラー | `--exit-zero`で違反時も0 | `https://docs.astral.sh/ruff/linter/` `[取得]` |
| Semgrep(`scan`) | OK | 指摘あり(`--error`のときだけ) | 致命的エラー | 4=不正なパターン、5=YAML、7=設定なし、13=APIキー | `https://docs.semgrep.dev/cli-reference` `[取得]` |
| ShellCheck | 問題なし | 問題あり | 処理できないファイルがあった | 3=構文、4=オプション | `https://github.com/koalaman/shellcheck/blob/master/shellcheck.1.md` `[取得]` |
| jev-lint | 完了･ブロック対象なし | `--fail-on`以上の指摘 | 設定エラー | 3=リクエスト失敗･Verdict欠落 | 1.3 |
| `jigu gate` | `GATED` | `TEST_FAILED` | `ENV_BLOCKED`か引数･設定エラー | 3、4=人の確認待ち | J-3 |

- `sysexits`(64〜78)は｢This interface has been deprecated and is retained only for compatibility. Its use is discouraged.｣(`https://man.freebsd.org/cgi/man.cgi?query=sysexits`、`[取得]`)
- 調べた範囲で、一時的な失敗や依存先の不通に専用のコードを持つのはjev-lint(3)と`sysexits`(75)だけ。ESLintとRuffは、設定エラーと内部エラーが同じ2に入る。

### 1.8. エージェントハーネスのフック(Claude Code)

`https://code.claude.com/docs/en/hooks` `[取得]`

- 終了コード0は成功。**終了コード2はブロックするエラー**で、stderrがClaudeへ渡る。それ以外の0以外は、ブロックしないエラー。
- `PostToolUse`はブロックできない(｢Shows stderr to Claude; the tool already ran｣)。
- 構造化した制御は、終了コード0でstdoutにJSONを出す。｢Choose one approach per hook｣。
- `command`フックの既定タイムアウトは600秒で、フックごとに`timeout`で変えられる。

---

## 2. 設計上の制約

1節の事実から導いた、cerno固有の制約。括弧の中は根拠。

| ID | 制約 | 根拠 | 破ったときの失敗 |
|---|---|---|---|
| C-1 | 結果(指摘、報告)はstdoutだけに出す。stderrにはcernoが書いた定型の診断だけを出し、解析対象のコード、コメント本文、ファイルパス、プロバイダの応答本文を出さない | J-5、J-6、スパイクS1 / S2 | 指摘があるのに`jigu`が`ENV_BLOCKED`と分類する。エージェントは環境を疑って5回再実行し、人の確認で止まる |
| C-2 | チェック中にワークツリーへ何も書かない。キャッシュ、Record、ロック、レポートの既定の置き場はワークツリーの外にする | J-7、スパイクS4 / S5 | 指摘0件でも`jigu gate`が`TEST_FAILED`になる。`.gitignore`に頼ると、利用側リポジトリの設定しだいで壊れる |
| C-3 | 同じツリー、同じ設定、同じモデルなら、同じ判定を返す。キャッシュがある限りモデルを呼び直さない | J-8、スパイクS6、jev-lintの｢a score near a cutoff can move by a few hundredths between runs｣ | しきい値の近くの対象が実行ごとに`KILL`と`KEEP`を行き来し、`FLAKY_WARNING`が積もってゲートが検疫の候補になる |
| C-4 | 判定に効く設定(ルール、しきい値、モデルの固定、除外)は、リポジトリ内の設定かコマンド行だけから読む。ユーザー設定と環境変数で判定を変えられない | J-9(指紋はワークツリー外と環境変数を見ない)、J-11(`cmd`の変更は弱体化として検出される) | マシンやエージェントごとに判定が変わる。設定を緩めても`jigu check`は新鮮なまま通る |
| C-5 | ｢未判定が残った｣を表す終了コードを1つ、専用に持つ。指摘あり(1)、設定エラー(2)と共有しない | J-3、J-5、スパイクS3 / S7 | `envBlockedExitCodes`へ対応づけられない。プロバイダ障害がリトライ上限(既定3回)を消費するか、逆に本物の指摘が環境障害扱いになる |
| C-6 | 全体の実行期限を`jigu`のゲートタイムアウト(既定10分)より十分に短くし、出力を64 MiB未満に保つ | J-10 | タイムアウトとバッファ超過は`TEST_FAILED`としてリトライを消費する |
| C-7 | ブロックする権限は、ルールごとに測った適合率で得る。出荷時は全ルールを助言(advisory)にする | 1.4のGoogleの基準(レビュー時10%未満、ビルドを止めるならゼロ)、1.3のjev-lintの約2割の誤り、J-3(`TEST_FAILED`が3回で人の確認) | 誤った`KILL`がゲートを止め、エージェントが正しいコメントを消すか、リトライを使い切る |
| C-8 | しきい値はモデルの外に置き、ラベルつきの較正データで決め、Recordの再生だけで動かせる。有効なのは、較正したモデルの版に対してだけ | 1.4の共通点、1.3(モデルの固定、｢fitted to this package's corpus, not yours｣) | モデルの別名が動くと、黙って判定が変わる。しきい値を変えるたびに課金が要る |
| C-9 | System 2は、System 1の｢確信した誤り｣を捕まえない。別に監査の抜き取りが要る。System 2の効果は、エスカレーション帯で測ってから採否を決める | 1.3のAmplitudeの引用、1.4の難易度ベースライン･費用比 | エスカレーションに費用を払い、精度が上がらない |
| C-10 | cernoのバイナリからスキルは呼べない。連携は、エージェント(スキル)がcernoを呼んでJSONを読む向きと、その結果をcernoの台帳へ書き戻す向きになる | 1.2(機械可読のインターフェースが無い)、J-1(`jigu`もLLMを内蔵しない方針) | 特定のハーネスと認証に結合し、Windowsでの起動、費用の上限、再現性を失う |
| C-11 | `ESCALATE`と誤った`KILL`は、内容が同じ限り毎回同じ結果で再発する(C-3の帰結)。解決を記録する仕組みが無いと、無視されるようになる | C-3、1.3のjev-lintの受け入れ済み台帳 | 警告疲れ。ゲートに入れた瞬間に行き止まりになる |
| C-12 | コメント領域の抑制を、行内コメントで表さない | 1.2(`comment-sicko`はlint抑制コメントも狩る、`check-tier0-guards.sh`は抑制の純増を止める) | コメントを残すためのコメントが、次の`no-comments`で消される |
| C-13 | コードの変更で古くなったコメントの指摘は、主位置を変更行に置き、コメントを`relatedLocations`に置く | 1.5(PRには全行が差分にあるアラートだけ)、1.4(AutoCommenter、Google) | 差分起点で最も価値のある指摘が、PRに表示されない |
| C-14 | コミット単位の指摘(領域5)はSARIFでGitHubに出せない。別の出力経路が要る | 1.5(位置が必須) | アップロードは通るが、表示されない |
| C-15 | SARIFの`ruleId`は安定させ、ルールの改訂や較正の版を埋め込まない。パスはリポジトリ相対で、区切りは`/`(Windowsの`\`を変換する) | 1.5 | 改訂のたびに全アラートが閉じて開き直る。Windowsで作ったSARIFの位置が合わない |
| C-16 | Gitフックは、`core.hooksPath`が設定された環境で`.git/hooks`が読まれないことを前提にする。フックは迂回できるので、強制の層にしない | 1.6、J-20、J-18(`jigu`が止めるのは`git push --no-verify`で、`git commit --no-verify`は止めない) | フックを入れたつもりで動いていない。フックを唯一の防衛線にすると、迂回で抜ける |
| C-17 | APIキーは環境変数からだけ読む。設定ファイルとコマンド行引数に置かせない | オーナーの規則(`~/.claude/rules/secrets.md`: `op-run <vault> -- <コマンド>`で外から渡す)、1.3(jev-lintも環境変数だけ) | 鍵がリポジトリ、シェル履歴、`jigu`の`cmd_json`に残る |
| C-18 | エージェントハーネスのフックとして直接は使えない。終了コード2の意味が衝突する(cernoでは設定エラー、Claude Codeではブロック) | 1.8 | 指摘(1)は無視され、設定エラー(2)だけがモデルへ返る |
| C-19 | cernoの指摘を、そのまま`jigu finding add`へ流さない | J-15(用途は裏取りした指摘)、1.2(`review-loop`は直す前に親が再現する) | 未検証の指摘で`recurring-class`が発火し、`/correct`の起動候補が誤って出る |
| C-20 | 報告ファイルをリポジトリに書くなら、`docs/review-*`と`findings.tsv`の名前を避ける | J-20(グローバル`pre-commit`が止める) | コミットが止まる |

---

## 3. 選択肢と比較表

### 3.1. 品質ドメインのマトリクス

｢解析単位｣は、判定に必要な最小の文脈の範囲。｢トリガ｣は、差分起点でその対象を選ぶ条件。System 1 / 2の適性は、1.3のjev-lintの実測と1.4の事例からの**[仮説]**で、cernoでの実測はまだ無い。

| # | 領域 | 判定の対象と解析単位 | 差分起点のトリガ | 決定論プリフィルタ | System 1の適性 | System 2が要る場面 | 表示の制約 | 時制 |
|---|---|---|---|---|---|---|---|---|
| 1 | コメントとコードの矛盾 | コメントと、それが説明するコード(直後の文、囲む関数)。**シンボル単位** | コメント行、**または**そのコメントが説明するコードに触れたハンク。コメント行は未変更のことが多い | できる。コメントノードの抽出、ライセンスヘッダ･ディレクティブ･生成物の除外 | 高い。jev-lintが最も強いとする｢自分が宣言した契約との矛盾｣ | 主張が、送った文脈の外(呼び出し先、外部API、ベンダーの規則)に依存するとき。`comment-sicko`の`HOLD`と同じ | C-13 | `[MVP]` |
| 2 | 不要コメント / slop | コメント単体と直後のコード。**ハンク単位** | 追加か変更されたコメント | できる。語彙の規則(`unslop`の7、13、18、19、20、23、26、31)は、文字列の一致だけで候補を出せる | 高い(コードの言い直しかどうか) | `IMPORTANT`や`do not remove`等の制約の主張。`comment-sicko`はシンボルの追跡か`/why`を求める | なし | `[MVP]` |
| 3 | テスト品質 | テスト関数(題名、アサーション)と被テストコード。**クロスファイル**(名前の語幹かimportで1ホップ) | テストか、その被テストコードに触れたハンク | できる。テストの判定はパスと属性。アサーションなし、`skip`、スナップショット更新フラグはASTと差分で決まる | 題名とアサーションの不一致は高い。期待値が実装の写し、モックだけを確かめている、は中くらい | 検出力の証明。これは推論ではなく**実行**(mutation)が要る | なし | `[Post-MVP]` |
| 4 | 規約準拠 | (規約の主張1つ)×(変更ハンクかファイル)。**クロスファイル**(文書とコード) | パスが規約の適用範囲に入る変更 | 部分的。パスの限定とキーワードで、規約と対象の組を絞る。機械的に強制できる主張は対象外(lintと型の責務) | 中くらい。規約の文を文脈として添える(jev-lintの`context`は最大40,000字) | リポジトリ全体の慣習と照らすとき | なし | `[Post-MVP]` |
| 5 | コミットとdiffの整合 | コミットメッセージ(対象)とdiff(文脈)。**コミット単位** | 新しいコミット | できる。マージと空コミットの除外、diffの大きさの上限、書式 | 小さいdiffでは高い。大きいdiffは文脈の上限を超える | まれ | C-14 | `[Post-MVP]` |
| 6 | セキュリティ / 危険操作 | 危険な操作の文(ハンク単位)と、テイントの経路(クロスファイル) | 候補のパターンに一致した変更 | 強くできる。候補の生成は決定論側(sinkのパターン、秘密の正規表現) | 候補のトリアージに限る。誤った`KEEP`の費用が大きく、判定対象のコードが判定器を狙える | 経路の検証 | `security-severity`を付けるとセキュリティ扱いになる | `[Post-MVP]`(プログラム全体の解析は`[Non-Goal]`) |
| 7 | 設計 / アーキテクチャ違反 | モジュールと依存の辺。**クロスファイル**(importグラフ) | 依存の辺が増えた変更 | 層の違反は決定論だけで判定できる(既存ツールの責務) | 低い。グラフの文脈が要る | 意味的な責務の不整合。探索そのものが本体 | なし | `[Post-MVP]`(意味的な判定は`[Non-Goal]`寄り) |

マトリクスから読めること:

- 7領域が共有するのは、(a)対象の抽出、(b)文脈の組み立て、(c)質問、(d)スコア、(e)Gate、(f)位置の決定の6段。違うのは(a)(b)(f)の中身で、(d)(e)と記録の形式は同じ。
- 領域3の検出力、領域6の経路、領域7の意味的な違反は、System 2の中身が｢もう少し賢い推論｣ではなく、**実行**か**探索**になる。ここは既存のスキル(`verification-harness`、`interrogate`、`architect`)とツール(Semgrep、CodeQL、`claude-security`)の領分で、cernoに内蔵する理由が弱い。
- 決定論だけで判定できる部分(語彙のslop、アサーションなしのテスト、層の違反)は、どの領域にもある。

### 3.2. ルールとポリシーの表現

| 案 | 内容 | 新しい領域の追加 | しきい値を変えたとき | 先行抽象化の量 | 評価 |
|---|---|---|---|---|---|
| A | jev-lint型。1ファイルに、マッチャ、質問、文脈、しきい値、重大度、継承(`extends`)を全部書く | YAMLを足す | キャッシュのキーから、しきい値を除く実装が要る | 中。欄が20を超えるまで育った実例がある | 棄却。観測と政策が1ファイルに混ざる |
| B | **ルール(何を観測するか)とポリシー(どう判定するか)を分ける。**ルールは`select`(対象と決定論マッチャ)、`ask`(質問)、`context`(文脈の段階)。ポリシーはしきい値、強制の水準、エスカレーションの条件。対象の種類と文脈の段階は、コードの中の閉じたenum | enumに値を足し、抽出器のモジュールを足す(コンパイル時) | ポリシーだけが変わる。Verdictはそのまま再生できる | 小 | **採用**(4節のD-2) |
| C | Rustのtraitで解析器をプラグインにする(動的ロードかレジストリ) | crateを足す | 実装による | 大。`PROMPT.md` 2.6のNon-goalに当たる | 棄却 |
| D | 条件式や合成を持つ汎用のルールDSL | DSLで書く | 実装による | 大。DSLそのものが製品になる | 棄却 |

案Bの最小表現(形式と欄の名前は例。確定はPhase 1):

```toml
# ルール: 観測を決める。この内容のハッシュ(rule_digest)がキャッシュのキーに入る
id = "comment/restates-code"      # 安定。再利用しない。SARIFのruleId
[select]
subject = "comment"               # 閉じたenum。MVPはcommentだけ
[ask]
question = "This comment only restates what the code under it already says."   # スコア = 主張が成り立つ確率
context = "adjacent"              # 閉じたenum。MVPはadjacentとenclosing

# ポリシー: 判定を決める。キャッシュのキーに入らない
[policy."comment/restates-code"]
kill_at = 0.90                    # これ以上はKILL
keep_below = 0.20                 # これ未満はKEEP。間はESCALATE
enforcement = "advisory"          # blockingは較正の証拠があるときだけ
```

版の管理は3つに分ける。

| 対象 | 識別 | 変わったときの効果 |
|---|---|---|
| ルールの同一性 | `id`(人が付ける。改名は`deprecated_ids`へ) | SARIFのアラートと台帳の継続性が切れる。だから変えない |
| 観測の内容 | `rule_digest`(`select`、`ask`、`context`の正規化ハッシュ。自動) | キャッシュと較正が無効になる。エージェントが版の上げ忘れをしない |
| 判定の内容 | `policy_digest`(しきい値と強制の水準。自動)と、較正の出自(`rule_digest`、モデルID、データセットのハッシュ) | 再生で判定を導き直す。課金は発生しない |

### 3.3. 3値分類の責務

| 案 | 内容 | 再生で調整できるか | エスカレーション率を制御できるか | モデルを替えられるか | 確信した誤りへの耐性 |
|---|---|---|---|---|---|
| A | モデルが3値のラベルを返す | できない(ラベルしか残らない) | できない | 替えるたびに挙動が変わる | 無い |
| B | モデルはスコアだけを返す。Gateが2つのしきい値で3つの帯に分ける | できる | できる(帯の幅) | しきい値を較正し直せば替えられる | 無い(確信した誤りは帯の外) |
| C | Bに加えて、Gateが決定論のリスク特徴で`ESCALATE`を強制する。特徴の例: 外部の規則への言及(URL、issue番号、ベンダー名)、ルールのリスク級、`Core`のパス | できる(特徴もRecordに入れる) | できる | 同上 | 一部ある(確信に関係なく、リスクで拾う) |
| D | Cに加えて、｢この判定には、示された範囲の外の情報が要る｣を別の質問でスコアにする | できる | できる | 同上 | Cより広い**[仮説]**。呼び出しは2倍 |

- 案Aを捨てる根拠: 1.4の5文献がしきい値をモデルの外に置く。言語化した確信度は正しさと整合が低い(survey)。AutoCommenterの最初のしきい値は大きく外れ、ログで直した。
- 案Bだけでは足りない根拠: ｢confident errors are not uncertain｣(1.3)。jev-lintが不得意とする｢特定のAPIの挙動の知識が要る欠陥｣は、スコアが中間に出るとは限らない。
- 案Cのリスク特徴は、`comment-sicko`の例外リストと同じものを見ている。｢外部の依存･プラットフォーム･ベンダー･プロトコルの規則を述べるコメント｣は、スコアにかかわらず`ESCALATE`にする。
- 既定の倒し方が`comment-sicko`と逆になる点に注意する。`comment-sicko`は｢迷ったら消す｣で、親が差分を見て戻す前提がある。ゲートであるcernoは、迷ったら`ESCALATE`にする(C-7)。

### 3.4. 状態の分離

`ESCALATE`と`INDETERMINATE`は、どちらも｢`KILL`でも`KEEP`でもない｣が、原因と扱いが違う。

| 状態 | 意味 | 生じる原因 | 再実行で変わるか | キャッシュ | 終了コードへの寄与 | SARIF 2.1.0 |
|---|---|---|---|---|---|---|
| `KILL` | 有効なVerdictがあり、ルールの主張が成り立つと確信 | スコア ≥ `kill_at` | 変わらない | する | `blocking`のルールなら1 | `result`。`kind`は既定の`fail`、`level`は`error`(blocking)か`warning`(advisory) |
| `KEEP` | 有効なVerdictがあり、問題なしと確信 | スコア < `keep_below` | 変わらない | する | なし | 出さない |
| `ESCALATE` | 有効なVerdictがあるが、確信が足りない。またはリスク特徴が強制した | 中間の帯、リスク特徴、System 2の失敗･予算切れ | 変わらない(解決が記録されるまで) | する | 既定ではなし | `result`。`kind: "review"`、`level: "none"` |
| `INDETERMINATE` | Verdictが無い。判定できなかった | プロバイダの障害、タイムアウト、レート制限、不正な応答、構文解析の失敗、予算切れ、オフラインでのキャッシュミス | 変わりうる | **しない** | ブロック対象が無ければ3 | `result`にしない。`invocations[].executionSuccessful: false`と、`toolExecutionNotifications`(`level: "error"`、`associatedRule`、`locations`) |
| 対象外 | どのルールも当てはまらない、除外された | 未対応の言語、除外のglob、生成物、プリフィルタで不一致 | 変わらない | 不要 | なし | 出さない。件数だけを報告する |
| 解決済み | 台帳に、この対象とこの観測への解決がある | System 2、人、導入時のベースライン | 変わらない | 台帳が正本 | 解決の中身に従う | 出さない(4節のD-27) |

状態の遷移:

```
対象 ─ プリフィルタ ─→ 対象外
                     └→ 選択 ─ 台帳を引く ─→ 解決済み(KILL / KEEP)
                                           └→ System 1 ─→ 失敗 ─→ INDETERMINATE(理由)
                                                        └→ スコア ─ Gate ─→ KILL / KEEP / ESCALATE
ESCALATE ─ System 2(任意、別のコマンド) ─→ 解決(KILL / KEEP)を台帳へ
                                         └→ 失敗･予算切れ･結論なし ─→ ESCALATEのまま
```

- System 2が失敗しても`INDETERMINATE`にしない。System 1のVerdictは有効で、判定は済んでいる。
- 予算の上限で打ち切った残りは`INDETERMINATE`(理由は予算切れ)。済んだ分はキャッシュに残るので、再実行は続きから進む。
- ｢0件の指摘｣と｢0件の対象｣を区別して報告する。jev-lintは`silentRules`と`idleLanguages`でこれを出している。

### 3.5. System 2の実行モデル

| 案 | 内容 | Coreの複雑さ | 権限の境界 | 費用の制御 | Record / Replayとの接続 | スキルとの疎結合 | Windows | 判断 |
|---|---|---|---|---|---|---|---|---|
| A | 内蔵のツールループ(cernoがファイル読み取りや検索のツールを持ち、LLMが繰り返し呼ぶ) | 大 | 判定対象のコードが、ツールを持つエージェントに指示を注入できる。読み取り専用とパスの制限が要る | ステップ、トークン、時間の上限が要る | 最終の解決だけを再生する。途中の軌跡は再現しない | 無関係 | 自前で実装するので問題なし | `[Post-MVP]`。headroomを測ってから |
| B | 外部のエージェントCLI(`claude -p`、`codex exec`)やスキルを、サブプロセスで起動する | 中 | ハーネスの権限設定に依存し、cernoから見えない | cernoから制御できない | 最終の解決だけ | 強く結合する(特定のハーネス、認証、モデルの表) | 起動とパスの問題が出る | `[Non-Goal]` |
| C | **出力と取り込みの規約。**cernoは`ESCALATE`を、質問･証拠の位置･スコア･帯を持つ機械可読の要求として出す。外のリゾルバ(スキルを使うエージェント、人)が解決を返し、cernoが台帳へ記録する | 小(型と台帳だけ) | cernoは何も実行しない | cernoの外 | 解決の記録がそのまま再生の単位 | 疎。スキルがcernoを呼ぶ | 問題なし | **`[MVP]`** |
| D | 内蔵の単発の深掘り。ツールなし。決定論で広げた文脈(囲む関数、関連テスト、シンボルの定義)と推論LLMで、1件につき1回呼ぶ | 中 | ツールが無いので、注入されても誤った判定までで止まる | 件数、トークン、時間の上限 | 1つの要求と応答なので、System 1と同じ形で記録できる | 無関係 | 問題なし | `[Post-MVP]`。Aより先に試す |

- 案Cは、System 2を｢実装｣ではなく｢契約｣として先に固める。案AとDは、後から案Cの台帳へ書くリゾルバの1つとして足せる。
- 暴走の防止は、案AとDを入れる段階で要る。上限は、1回の実行でエスカレーションする件数、1件あたりのステップとトークンと時間、実行全体の費用の4つ。Semgrepは差分スキャン1回10件までにしている(1.4)。
- System 2は同期の経路に入れない。Decisionモデルの呼び出しは1関数の差分で0.6秒、$0.00015の桁(1.3)。エージェントの調査は数十秒から数分で、費用は桁が2つ以上違う**[仮説]**。`pre-commit`は待てない。

### 3.6. 解決の台帳

`ESCALATE`の解決、誤った`KILL`の取り下げ、既存コードへ導入するときのベースラインは、どれも｢この対象とこの観測について、この判定を受け入れる｣という同じ記録で表せる。1つの概念にまとめる(C-11)。

| 案 | 置き場 | レビューできるか | CIと他のマシンで同じ判定になるか | `jigu`の指紋に入るか | 自己承認のリスク | 並列エージェントの競合 |
|---|---|---|---|---|---|---|
| 1 | リポジトリ内(例: `.cerno/resolutions.jsonl`) | できる(差分に出る) | なる | 入る | ある。`jigu`の`protected_acceptance_tests`に入れれば、変更に人の承認が要る | 追記の衝突が起きる。1解決1行と読み取り時の重複排除(`jigu finding`と同じ方式)、`merge=union`で緩和**[未検証]** |
| 2 | ワークツリーの外(マシンごと) | できない | ならない | 入らない(C-4に反する) | 見えない | 無い |
| 3 | 行内の抑制コメント | できる | なる | 入る | ある | 無い。ただしコメント領域では使えない(C-12) |

台帳のキーは、行番号に依存させない。jev-lintの継続性のキーは｢rule, path and exact subject text without line numbers｣(1.3)。同じキーを、SARIFの`partialFingerprints`にも使える。

### 3.7. 終了コード体系

| 案 | 内容 | `jigu`への対応づけ | 既存ツールとの整合 | 評価 |
|---|---|---|---|---|
| X | ESLint / Ruff型の0 / 1 / 2。未判定は2に入れる | 2を`envBlockedExitCodes`に入れると、設定エラーまで環境障害になる | 高い | 棄却(C-5) |
| Y | **0 / 1 / 2 / 3 / 4。**0〜3はjev-lintと同じ意味。4は内部エラー | 3だけを`envBlockedExitCodes`へ | jev-lintと同じ。0 / 1 / 2はESLintとRuffとも同じ | **採用**(4節のD-13) |
| Z | `sysexits`(64、70、75、78) | 75を対応づけられる | `sysexits`は非推奨。｢指摘あり｣に当たる値が無い | 棄却 |

案Yの定義:

| コード | 名前 | 条件 | 優先順位 |
|---|---|---|---|
| 0 | 完了 | 選んだ対象をすべて判定し、ブロック対象が無い。対象が0件のときも0 | – |
| 1 | 指摘あり | `blocking`のルールの`KILL`が1件以上。未判定が同時にあっても1 | 3より強い |
| 2 | 使い方･設定の誤り | 不正な引数、設定、ルール。未知のキー。較正とモデルの不一致 | 最も強い(何も実行しない) |
| 3 | 未完了 | ブロック対象は無いが、`INDETERMINATE`が1件以上 | – |
| 4 | 内部エラー | cernoの不具合、回復できないキャッシュの破損 | – |

1を3より優先する理由: 直せる指摘を先に見せる。直した後の再実行で、残った未判定が3として出る。jev-lintの3も｢ブロック対象の指摘が無いとき｣に限る。

### 3.8. 統合面ごとのFail-open / Fail-closed

時間予算は`verification-harness`のTier(1.2)に合わせた目安で、**[仮説]**。

| 統合面 | 入力の範囲 | 時間予算 | 1(指摘) | 2(設定) | 3(未完了) | 4(内部) | 根拠 |
|---|---|---|---|---|---|---|---|
| `pre-commit` | index(ステージされたblob)。作業ファイルではない | 数秒(Tier 0は10秒未満) | 止める | 止める | 警告して通す | 警告して通す | 迂回できるので強制の層ではない(C-16)。jev-lintのフックも3を通す。`jigu guard`も自身の障害は`--fail-open`。設定エラーを通すと、黙って無効になる |
| `commit-msg` | メッセージファイルとindex(領域5) | 数秒 | 止める | 止める | 警告して通す | 警告して通す | 同上 |
| `pre-push` | stdinで渡る範囲 | 数十秒 | 止める | 止める | 警告して通す | 警告して通す | `jigu`を使うリポジトリでは、`jigu guard`が`verified_tree`を照合するので、cernoのフックは要らない(J-18) |
| `jigu gate` | `{base_sha}`から作業ツリーまで | 10分未満(C-6) | `TEST_FAILED` | `TEST_FAILED` | `ENV_BLOCKED`(リトライを消費しない。5回続くと人へ) | `TEST_FAILED` | Fail-closed。ただし原因を分ける(J-3、J-5) |
| CI | PRのbaseからheadまで | ジョブの上限 | 失敗 | 失敗 | **失敗** | 失敗 | 最終の防衛線(`ship-task`: ｢最終防衛線はリモートCI必須チェックに置く｣)。未完了を緑にしない |
| エージェントのフック(`PostToolUse`) | 編集されたファイル | 1〜2秒 | 報告だけ | 報告だけ | 無視 | 無視 | ブロックできない(1.8)。終了コードの変換が要る(C-18) |

### 3.9. 設定の優先順位と、層ごとに置ける設定

`PROMPT.md`の順序(CLI > env > repo config > user config > defaults)は保つ。ただし、層ごとに置ける設定の種類を分ける(C-4、C-17)。

| 層 | 判定に効く設定(ルールの選択、しきい値、強制の水準、モデルの固定、除外) | 実行時の設定(キャッシュの場所、並列数、期限、色、ログ) | 秘密(APIキー) |
|---|---|---|---|
| CLI | 置ける。コマンド行に残り、`jigu`は`cmd`の変更を弱体化として検出する | 置ける | 置けない |
| 環境変数(`CERNO_*`) | **置けない** | 置ける | 置ける(唯一の経路) |
| リポジトリ設定 | 置ける(正本) | 置ける | 置けない |
| ユーザー設定 | **置けない** | 置ける | 置けない |
| 既定 | 組み込みのルールパック。既定で全部advisory | 置ける | – |

- 置けない層に書かれた設定は、黙って無視せず、終了コード2にする。`jigu`の設定も、未知のキーを2にしている(J-12)。
- リポジトリ設定は、作業ディレクトリからgitのトップレベルまで上へ探し、親のリポジトリへは出ない。
- 期限と予算は、判定を変えず、`INDETERMINATE`の件数だけを変える。実行時の設定に入れる。

---

## 4. `cerno`への適用判断

すべて**[設計判断]**(この調査からの推奨)。Phase 1の設計案は、根拠を示して覆してよい。

### 4.1. ドメインとコア抽象

| ID | 判断 | 時制 | 根拠 |
|---|---|---|---|
| D-1 | 最初に作る領域は1と2(コメント)。対象の種類は`comment`だけ、文脈の段階は`adjacent`(コメントと直後のコード)と`enclosing`(囲む関数)だけ。領域1の対象の選択は｢コメントが説明するコードが変わった｣を含める | `[MVP]` | 3.1、C-13 |
| D-2 | ルール(観測)とポリシー(判定)を、ファイルと型の両方で分ける。ルールはデータ、抽出器はコード。対象の種類と文脈の段階は閉じたenum | `[MVP]` | 3.2の案B、C-8 |
| D-3 | ルールの`id`は安定させ、再利用しない。改名は`deprecated_ids`に残す。`unslop`の｢削除した規則は欠番にする｣と同じ方針 | `[MVP]` | C-15、1.2 |
| D-4 | 観測の版は、内容のハッシュ(`rule_digest`)で自動に付ける。手で上げる版の番号は持たない。キャッシュのキーは(対象の内容、`rule_digest`、モデルID)で、しきい値を含めない | `[MVP]` | 3.2、C-3、C-8 |
| D-5 | `blocking`にできるのは、今の`rule_digest`と今のモデルIDに対する較正の記録があるルールだけ。記録が古いか無ければ、設定に`blocking`と書いてあっても`advisory`として扱い、報告に理由を出す。出荷時は全ルールが`advisory` | `[MVP]` | C-7、C-8 |
| D-6 | 設定されたモデルと、較正の記録のモデルが違えば、終了コード2 | `[MVP]` | C-8、1.3 |
| D-7 | 決定論だけで判定できる規則(語彙のslop、層の違反、アサーションなし)は、MVPでは作らない。決定論は、対象の選択と除外に限る。質問を持たないルールは、領域2の語彙の規則で必要になった時点で足す | `[Post-MVP]` | 3.1、`correct`と`no-prose`の原則(機械的に強制できるものはlintへ) |
| D-8 | 領域3〜5は、enumの値と抽出器の追加で入れる(`test`、`doc_block`、`commit`、文書を添える文脈)。領域3の検出力の証明(mutation)は、cernoで実行しない | `[Post-MVP]`、実行は`[Non-Goal]` | 3.1、C-2 |
| D-9 | 領域6は、決定論の候補のトリアージに限り、自動の`KEEP`を無効にする(`KILL`か`ESCALATE`だけ)。領域7は、依存の辺の決定論チェックまで。プログラム全体のテイント解析と、意味的なアーキテクチャの判定は作らない | `[Post-MVP]`、後半は`[Non-Goal]` | 3.1 |
| D-10 | 汎用のプラグインSDK、動的ロード、ルールの継承、条件式を持つDSL、利用者が定義する対象の種類は作らない | `[Non-Goal]` | 3.2、`PROMPT.md` 2.6 |

### 4.2. System 1 / System 2

| ID | 判断 | 時制 | 根拠 |
|---|---|---|---|
| D-11 | System 1はスコアだけを返す。3値は、Pure Gateが(スコア、`kill_at`、`keep_below`、決定論のリスク特徴)から導く。モデルのラベルと、言語化した確信度は判定に使わない | `[MVP]` | 3.3の案C |
| D-12 | リスク特徴はMVPでは1つだけ。コメントが外部の規則(URL、issueの参照、依存の名前)に言及していれば、スコアにかかわらず`ESCALATE`。特徴はRecordに入れ、Gateを純粋に保つ | `[MVP]` | 3.3、`comment-sicko`の`HOLD` |
| D-13 | 終了コードは3.7の案Y(0 / 1 / 2 / 3 / 4)。不変条件: 3と4は｢問題なし｣を意味しない。0は、選んだ対象をすべて判定したときだけ | `[MVP]` | 3.7、C-5 |
| D-14 | 判定済み(`KILL` / `KEEP` / `ESCALATE`)、未判定(`INDETERMINATE`と理由)、対象外を、別の型にする。集計、終了コード、出力で混ぜない。`INDETERMINATE`はキャッシュしない | `[MVP]` | 3.4、1.3、1.2(`review-loop`の規則) |
| D-15 | `ESCALATE`は、既定で終了コードに寄与しない。報告とJSONには必ず出す。`ESCALATE`でも止める厳格モードは後で足す | `[MVP]`、厳格モードは`[Post-MVP]` | C-7、3.8 |
| D-16 | System 2は`cerno check`の中で動かさない。MVPで作るのは、(1)状態の型と遷移(3.4)、(2)エスカレーション要求を含むJSON出力、(3)解決の台帳の読み取りと、解決を書くコマンド、の3つ | `[MVP]` | 3.5の案C、C-10、C-11 |
| D-17 | 解決の台帳は1つの概念で、System 2の結果、人による取り下げ、導入時のベースラインを兼ねる。レコードは、対象の指紋、`rule_digest`、判定、解決者の種類、理由を持つ。置き場はオーナーの決裁事項(下の4.4)。推奨は、リポジトリ内に置き、`jigu`の保護パターンに入れる | `[MVP]` | 3.6 |
| D-18 | System 2が失敗、予算切れ、結論なしのとき、判定は`ESCALATE`のまま。`KEEP`にも`INDETERMINATE`にもしない | `[MVP]`(型として) | 3.4 |
| D-19 | 内蔵の単発の深掘り(3.5の案D)は、エスカレーション帯で、System 2がSystem 1より正しいことを評価で示してから入れる。上限は、1回の実行の件数、1件のトークンと時間、全体の費用 | `[Post-MVP]` | C-9、3.5 |
| D-20 | 内蔵のツールループ(3.5の案A)は、D-19の結果で足りないと分かってから検討する。入れるなら、読み取り専用、リポジトリの中だけ、ステップの上限つき | `[Post-MVP]` | 3.5 |
| D-21 | cernoから、外部のエージェントCLIやスキルをサブプロセスで起動しない。`pstack`との連携は、薄いスキル(SKILL.md)がcernoを呼ぶ向きで作る。`cerno check`のJSONから`ESCALATE`の位置を`no-comments`のスコープへ渡し、結果を解決として書き戻す | 起動は`[Non-Goal]`、連携スキルは`[Post-MVP]` | C-10、1.2 |
| D-22 | 確信した誤りを測るための監査の抜き取り(`KEEP`と`KILL`から無作為に選び、System 2か人に見せる)は、評価ハーネスの機能として作る | `[Post-MVP]` | C-9 |

### 4.3. 外部契約とワークフロー統合

| ID | 判断 | 時制 | 根拠 |
|---|---|---|---|
| D-23 | stdoutは結果だけ、stderrはcernoが書いた定型の診断だけ。解析対象とプロバイダに由来する文字列をstderrに出さない。診断の文言が`jigu`の正規表現(J-6)に、終了コード1のとき一致しないことを、テストで固定する | `[MVP]` | C-1 |
| D-24 | `cerno check`は、ワークツリーに書かない。キャッシュとRecordの既定の置き場は、ワークツリーの外。レポートをファイルに書くのは、`--output`で明示されたパスだけ | `[MVP]` | C-2 |
| D-25 | `--offline`(キャッシュだけを使い、ミスは`INDETERMINATE`)を持つ。各PRのSoftware Testと、鍵の無いCIが、これで動く | `[MVP]` | `PROMPT.md` 4.3、1.3 |
| D-26 | 機械可読の出力は、1つのJSON文書。スキーマの識別子と版、`complete`(真偽)、`exit_code`、状態ごとの件数(対象外と0件の対象を含む)、指摘ごとのルール`id`、`rule_digest`、スコア、使ったしきい値、行番号に依存しない指紋を持つ。JSONLは、終端のレコードを必須にして後で足す(終端が無ければ未完了と読む) | JSONは`[MVP]`、JSONLは`[Post-MVP]` | J-13、1.3、3.4 |
| D-27 | SARIF 2.1.0を出す。対応は3.4の表。`ruleId`は安定した`id`。ルールには、GitHubが必須とする`shortDescription.text`、`fullDescription.text`、`help.text`を付け、`properties.precision`は較正から入れる。`partialFingerprints`は、cerno独自の版つきキー(例: `cernoSubject/v1`)に、(ルール`id`、パス、対象の本文)のハッシュを入れる。`primaryLocationLineHash`は`upload-sarif`に任せる。パスはリポジトリ相対で`/`区切り。ソースの引用は入れない。解決済みと`KEEP`は出さない | `[MVP]` | 1.5、C-13、C-15 |
| D-28 | 未完了の実行のSARIFは、`executionSuccessful: false`と、`level: "error"`の通知を持つ。CIは、cernoの終了コードにかかわらずSARIFを上げ、その後で終了コードで失敗させる | `[MVP]` | 1.5、3.8 |
| D-29 | 設定は3.9の表に従う。判定に効く設定はリポジトリ設定とCLIだけ。型で分ける(ポリシーの設定と、実行時の設定)。未知のキーと、置けない層の設定は、終了コード2 | `[MVP]` | C-4、J-12 |
| D-30 | APIキーは環境変数だけから読む | `[MVP]` | C-17 |
| D-31 | Gitフックは、MVPでは`pre-commit`用の2行のシム(`cerno check --staged`を呼ぶ)を文書で示すだけにする。フックは、3と4を警告して通し、1と2を止める。`core.hooksPath`を見るインストーラ、`commit-msg`、`pre-push`は後で足す | シムは`[MVP]`、ほかは`[Post-MVP]` | C-16、3.8 |
| D-32 | `jigu`のゲートとしての定義を文書に載せる。`"envBlockedExitCodes": [3]`を付け、ポリシーの設定と台帳を`protected_acceptance_tests`に入れる(例は下) | `[MVP]`(文書) | J-5、J-11、スパイクS7 |
| D-33 | cernoリポジトリ自身の`jigu`の設定は、Bootstrapではfmt、Clippy、テストのゲートだけにする。cernoを自分のゲートに入れるのは、コメント領域が安定してから。`~/.config/jigu/zones/maru32768__cerno.json`には、判定の型、Gate、Recordのスキーマ、終了コード、外部契約のパスを`core`として入れる | `[Bootstrap]`、自己適用は`[Post-MVP]` | J-17、J-19、`PROMPT.md` 2.6 |
| D-34 | cernoから`jigu`を呼ばない。ルールの`id`を`jigu finding add --class`に使う対応を文書に書き、裏を取った指摘だけを、エージェントが記録する | `[Non-Goal]`(自動の呼び出し)、文書は`[Post-MVP]` | C-19 |
| D-35 | エージェントハーネスのフック用のアダプタ(終了コードを変換し、`PostToolUse`では報告だけ)を足す | `[Post-MVP]` | C-18 |
| D-36 | コミット単位の指摘の出力(GitHubの注釈形式、`commit-msg`のstderr)を、領域5と一緒に足す | `[Post-MVP]` | C-14 |
| D-37 | `zones`のファイルを、cernoの実行時の入力にしない(リポジトリの外にあり、CIに無い)。除外は、リポジトリ設定に持つ | `[Non-Goal]` | J-17、C-4 |

`jigu`の各面とcernoの接点をまとめる。

| `jigu`の面 | cernoとの関係 | cerno側の要件 |
|---|---|---|
| `jigu gate` | cernoを1つのゲートとして実行する。終了コードとstderr末尾で結果を分類する | 終了コード(D-13)、stdoutとstderrの分離(D-23)、ワークツリーに書かない(D-24)、同じツリーで同じ判定(C-3)、10分未満(C-6) |
| `jigu check` | cernoを実行しない。記録済みの結果の指紋が、今のツリーと合うかだけを見る | 判定に効くものを、すべてツリーの中かコマンド行に置く(D-29)。ツリーの外の状態で判定が変わると、古い通過が新鮮なまま残る |
| `jigu finding` | cernoは呼ばない。エージェントが、裏を取った指摘を記録する | ルールの`id`を`--class`に使える形で出す(D-26、D-34) |
| `zones` | `jigu`の機能ではなく、エージェントが読む設定。cernoは実行時に読まない | cernoリポジトリ自身の`core`を定義する(D-33)。除外はリポジトリ設定に持つ(D-37) |
| `jigu guard pre-push` | デフォルトブランチへのpushとPRを、通過済みのツリーと照合する | `jigu`を使うリポジトリでは、cernoの`pre-push`フックは要らない(3.8) |

`jigu`のゲートの例(コマンド名とフラグ名は仮):

```json
{
  "default_gates": [
    {
      "name": "cerno",
      "cmd": ["cerno", "check", "--base", "{base_sha}", "--format", "json", "--output", "{artifacts_dir}/cerno.json"],
      "envBlockedExitCodes": [3]
    }
  ],
  "protected_acceptance_tests": ["cerno.toml", ".cerno/**"]
}
```

### 4.4. オーナーの決裁が要る論点

Coreに触れ、後から変えにくい。Phase 2で選択肢を並べて見立てを聞く候補。

1. **解決の台帳の置き場と、誰が解決を書けるか**(D-17)。リポジトリ内なら、CIと判定が揃い、レビューできるが、実装したエージェントが自分の指摘を受け入れられる。`jigu`の保護パターンに入れると、解決のたびに人の承認(終了コード4)が要る。挙動が分かれる例: エージェントが誤った`KILL`を見つけ、解決を書いて`jigu gate`を回す。保護していれば、そこで止まって人を待つ。保護していなければ、そのまま通る。
2. **`ESCALATE`をゲートで止めるか**(D-15)。止めなければ、未解決の`ESCALATE`が溜まる。止めれば、解決の仕組みが無い段階では行き止まりになる。
3. **`KILL` / `KEEP`という名前**。コメント領域の行動の語彙(消す / 残す)で、領域3〜7では行動を表さない(テストの不足に、消すものは無い)。名前を保つなら、`GLOSSARY.md`で｢ルールの主張が成り立つ / 成り立たない｣と定義し、修正の行動と切り離す。

---

## 5. 未検証事項

Phase 1の前に確かめる順に並べた。

### 設計の前提に効くもの

| ID | 未検証の点 | 確かめ方 | 影響 |
|---|---|---|---|
| U-1 | Decision APIが返す値の性質(較正済みの確率か、スコアと確信度か。同じ入力での再現性) | Research 01の結果と、最小のスパイク | D-11の帯の設計が成り立つ前提。jev-lintは、`score`(0〜3と確信度)と`noul`(確率だけ)の2種類を持つ |
| U-2 | スコアの実行間のゆらぎの大きさ | 同じ入力を、キャッシュなしでN回 | 帯の端の余白。C-3 |
| U-3 | エスカレーション帯で、System 2がSystem 1より正しいか(headroom)。難易度だけのベースラインとの差 | ラベルつきの小さな集合で、深掘りと比べる | D-19とD-20の採否 |
| U-4 | `comment-sicko`の判定と、cernoの`KILL` / `KEEP` / `ESCALATE`の一致度 | 同じ差分に両方をかける | D-21の連携が成り立つか。cernoを`no-comments`のプリフィルタにできるか |
| U-5 | Rustのpanicで、終了コード4を全プラットフォームで保証できるか(`panic = "abort"`のときのWindowsの値) | Research 04、スパイク | D-13 |

### 外部契約の細部

| ID | 未検証の点 | 確かめ方 | 影響 |
|---|---|---|---|
| U-6 | GitHub Code Scanningが、`kind: "review"`と`level: "none"`のresultをどう扱うか(表示する、捨てる、`warning`として扱う)。`suppressions`の扱い | テスト用のリポジトリへ、最小のSARIFを上げる | D-27。捨てられるなら、`ESCALATE`を`level: "note"`と`properties`で出す代替に切り替える |
| U-7 | `upload-sarif`が、独自キーだけの`partialFingerprints`を持つresultに`primaryLocationLineHash`を足すか | 同上。`github/codeql-action`の`src/fingerprints.ts`を読む | D-27。足さないなら、互換のハッシュを自前で計算する |
| U-8 | PRのチェックの失敗が、変更行の新規のアラートだけを見るか | 同上 | D-27、C-13 |
| U-9 | GitHub Docsの`locations`の上限の記述の食い違い(本文は10、上限の表は1,000で表示100) | 同上 | 小さい |
| U-10 | `git commit <paths>`と`git commit -a`で、`pre-commit`に渡る一時indexを、cernoが正しく読めるか(Windowsを含む)。githooksのページは`GIT_INDEX_FILE`に触れていない | スパイク | D-31。Research 02のdiffの読み方と関係する |
| U-11 | Windowsで`.git/hooks/pre-commit`を新しく作ったとき、グローバルの`chain-local`の`[ -x ]`が真になるか。GUIやIDEからのコミットで、`PATH`に`cerno`があるか(miseのshim) | スパイク | D-31 |
| U-12 | リポジトリ内の台帳を、並列のエージェントが追記したときのマージの競合(`merge=union`が効くか) | 2つのworktreeで追記してマージする | D-17 |
| U-13 | CodexとAntigravityのフックの終了コードの規約。`jigu-guard`は3つのハーネスに対応しているが、cerno用のアダプタは調べていない | 各ハーネスの文書、`C:\Users\maru3\dotfiles\home\.hooks-src\jigu-guard\main.go` | D-35 |
| U-14 | cerno用の1Passwordのvaultが無い(`~/.claude/rules/secrets.md`の表に無い)。OSSのリポジトリには`op-run`を書けないので、ゲートからAPIを呼ぶ段階では、リポジトリ外の`jigu`の設定が要る。その場合、リポジトリ内の`.jigu/gates.json`と併用できない(両方あれば、リポジトリ内が優先) | オーナーに確認 | D-32、D-33 |

### 出典の穴

| ID | 未検証の点 | 状況 |
|---|---|---|
| U-15 | Googleの10%の基準の原典(CACM 2018、ICSE 2015) | CACMとACM DLは403、PDFは本文を取り出せなかった。書籍版(Software Engineering at Google 20章)で確かめただけ |
| U-16 | ルーティングのsurveyのカスケードの節、｢Evaluating Escalation Signals｣のDiscussion本文 | 要約経由。｢five ways to fool yourself｣の5項目は、節の見出しからの推定 |
| U-17 | Stanfordのレビュー記事(`https://web.stanford.edu/~shuhuiq/blog/review-routing-cascades.html`) | 403で未読 |
| U-18 | jev-lintのJSONの`findings`がスコアを含むか、SARIFの`level`と`partialFingerprints`の対応 | 文書に記載なし。比較評価のアダプタに効く(Research 02) |
| U-19 | 設定ベースのフック(`hook.<name>.command`、`git hook run`)の仕様 | 要約経由で未確定。使わない |
| U-20 | Semgrepの｢95%超｣の測り方 | 指標のページを未取得 |
| U-21 | フォークからのPRで秘密が渡らないときのCIの扱い | オーナーの現状(個人のリポジトリ)では起きない。OSSとして公開する前に、D-25のオフライン実行で足りるかを決める |

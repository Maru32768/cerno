# Research 01: Decisionモデル･API･評価研究

- 調査日: 2026-12-12(Web上の事実はすべてこの日に取得)
- 範囲: Decisionモデル/APIの一次情報検証、確率較正と統計的評価、System 1→2 Record/Replayの選択バイアス
- 範囲外: `jev-lint`のコード構造(Research 02)、品質ドメインの整理(Research 03)、脅威モデルとFail-open/closed(Research 04)

## 読み方

各記述に次の区分を付ける。

| 区分 | 意味 |
|---|---|
| 事実 | 一次情報(公式ドキュメント、APIレスポンス、リポジトリ、論文)で確認した。出典IDを添える |
| 仮説 | 事実から筆者が導いた推論。実測で覆りうる |
| 設計判断 | `cerno`への推奨。4章で時制タグを付ける |
| 未検証 | 一次情報が見つからない、または食い違う。5章のスパイクに対応させる |

取得上の注意が3つある。

- 対象製品はいずれも2026年9〜11月の公開で、筆者の学習済み知識には無い。記述はすべて当日の取得結果による。
- ページ取得はサブエージェント経由で、長いページは後半が要約で返った。要約にしか無い数値には`(要約由来)`を付けた。設計の根拠にする前に原文で確かめること。
- 統計手法の文献(1.10)は既知の書誌情報で、今回は再取得していない。

---

## 1. 検証済み事実と出典

### 1.1. 実在性の結論

列挙された4製品はすべて実在し、公式ドキュメントを取得できた。未公開･改称･廃止のものは無い。

| 対象 | 実在 | 提供元 | 公開日 | 段階 | 出典 |
|---|---|---|---|---|---|
| Gemini Decision 1(Gemini Decisions API) | ○ | Google | 2026-11-11(二次情報) | 段階の表記なし。エンドポイントは`v1beta` | G1 G2 G9 |
| TypeSafe Jev | ○ | TypeSafe AI, Inc. | 2026-09-15 | ｢early access｣。現行は`jev-1.14.0`(2026-10-14) | T1 T4 |
| OpenRouter Decisions API | ○ | OpenRouter | 不明 | パスが`/api/alpha/` | O1 O2 |
| Cloudflare Clef / Clef-flash | ○ | Cloudflare | 2026-10-01 | Workers AIで提供。重みはApache-2.0 | CF1 CF4 |
| ローカルDecisionモデル | ○ | llama.cpp / Ollama | 2026-10-03以降 | `POST /v1/systemone`を実装 | L1 L5 |
| `mizchi/jev-lint` | ○ | mizchi | - | MIT、281コミット、スター144 | J1 |

**事実**: Decisionモデルは｢System Oneモデル｣とも呼ばれ、共有入力(state)と型付きの質問を受け取り、選択肢ごとの確率を返す。生成テキストも理由も返さない(O1｢do not emit conversational text, explanations, or free-form prose｣、T1、CF1)。

**事実**: APIの形は事実上そろっている。TypeSafeの`POST /v1/systemone`(`model` / `state` / `questions`)を、OpenRouter(`/api/v1/systemone`)、Cloudflare(｢Clef follows the System One API｣)、llama.cpp、Ollamaが踏襲している(O3 O4 CF1 L2 L5)。Geminiだけフィールド名が違うが、質問型は同じ`noul` / `choice` / `score`である(G2)。

**事実**: OpenRouterのモデル一覧APIを直接叩くと、出力モダリティ`decisions`のモデルが48件返った(エイリアス含む)。OpenAI、Microsoft、Perplexity、Liquid、Upstage、Baseten等が並び、無料モデルもある(O5、2026-12-12に`curl`で取得)。

### 1.2. Gemini Decision 1(Gemini Decisions API)

| 項目 | 内容 | 出典 |
|---|---|---|
| モデルID | `gemini-decision-1`(版はこれのみ) | G1 |
| エンドポイント | `POST https://generativelanguage.googleapis.com/v1beta/decisions` | G1 G2 |
| 認証 | ヘッダ`x-goog-api-key`。OAuthの記載なし | G2 |
| SDK | Python/JavaScriptは`client.decisions.create(...)`(SDK 3.2以降)。RESTでも同じ本文で呼べる | G2 |
| リクエスト | `model`、`input`(文字列かContent。text / image / audio / video / document)、`questions`(名前→質問のマップ) | G2 |
| 質問型 | `noul`(yes/no)、`choice`(2〜255択)、`score`(2〜255段階、2〜10を推奨) | G1 G2 |
| 質問の項目 | `instructions`(必須)。`noul`は任意の`criteria.true_description` / `false_description`。`choice`は選択肢ID→説明。`score`は低い順の配列 | G2 |
| 上限 | 1リクエスト1,000問、入力262,144トークン | G1 |
| レスポンス | `answers.<名前>`に`noul`(yesの確率)、`choice`+`probabilities`、`score`+`probabilities`+`legend`。全型に`confidence`。`usage`に入力トークン数 | G2 |
| 理由の出力 | なし | G2 |
| logprobs | なし | G2 |
| モデル版の返却 | なし(レスポンスに版を示す項目が無い) | G2 |
| temperature / seed | 記載なし | G2 |
| 料金 | 有料枠は入力$0.10/100万トークン(テキスト･画像･動画･音声･PDF共通)。出力は0トークン。無料枠は無料 | G1 |
| トークンの数え方 | 共有入力は質問数によらず1回だけ課金。各質問は自分の指示と基準の分だけ増える | G1 |
| Batch API | 非対応(｢Batch API isn't supported｣) | G1 G3 |
| コンテキストキャッシュ | 非対応 | G1 |
| その他の非対応 | Structured outputs、Function calling、Thinking、Flex/Priority inference、テキスト生成 | G1 |

**事実**: レート制限(G3。プロジェクト単位で、｢not guaranteed｣の注記あり):

| 枠 | RPM | TPM | RPD | 条件 |
|---|---|---|---|---|
| Free | 200 | 50,000 | 10,000 | 有効なプロジェクト |
| Tier 1 | 4,500 | 3,000,000 | 150,000 | 課金を設定し、Prepayなら$5以上を入金 |
| Tier 2 | 15,000 | 12,000,000 | 無制限 | Prepay累計$100 |
| Tier 3 | 90,000 | 60,000,000 | 無制限 | Prepay累計$1,000 |

**事実**: Tier 1には月$250の請求上限がある。加えて10分あたり$10の消費上限があり、適用されるかは課金履歴による(G3)。

**事実**: 確率についての公式の記述(G2):

- ｢returns calibrated outcome probabilities｣と書くが、較正の測定方法、データ、ECE等の数値は載っていない。
- ｢Yes/no probabilities always fall between 0.01 and 0.99｣。続けて｢a check above 0.99 never matches｣。
- ｢Choice questions always distribute probability across your options, even when none fits｣。棄権の選択肢は組み込まれておらず、｢other｣のような受け皿を自分で足すよう勧めている。
- `confidence`は最上位の結果の確率と同じ値(`noul`では`max(noul, 1 - noul)`)。
- ｢Every question runs against the shared input in one forward pass. Questions can't see each other｣。
- ｢Set thresholds using labeled examples from your own traffic｣。
- ｢Ask narrow, single-purpose questions. Combine the answers with ordinary `if` statements and weights in code｣。

**事実**: 入力が安全性フィルタにかかるとHTTP 400で`error`を返す。コードは`safety`、`prohibited_content`、`blocklist`、`image_safety`、`content_blocked`(G2、要約由来)。

**事実**: データの扱い(G1 G4、規約は2026-03-23発効):

- 無料枠: 入力と出力をGoogle製品の改善に使う。人間のレビュアーが読むことがある。機密情報を送らないよう明記。
- 有料枠: 製品改善には使わない。不正利用の検知のため｢a limited period of time｣ログを保持する。日数は書かれていない。ゼロデータ保持の選択肢は見つからない。

**未検証**: Vertex AI(現Gemini Enterprise Agent Platform)での提供は、公式ドキュメントに記載が無い。Google AI Developers Forumのスレッドは、現在の提供先はGemini Developer API(v1beta)だけだとする(G8、検索結果の要約のみで本文は未取得)。

**未検証**: 独立した第三者によるGemini Decision 1の精度･較正の評価は見つからなかった。コード入力での評価は公式にも第三者にも無い。

### 1.3. Gemini Ultra 5xのクレジット

**事実**: Google AI Ultra 5xには月$40のクレジットが付く(Proは$10、Ultra 20xは$100)。｢monthly promotional Google Cloud credits from the Google Developer Program｣であり、｢apply them to any paid Gemini API key｣とある(G5)。Google Oneの日本語ページの表も同じ額を示す(G7)。

| 論点 | 確認できたこと | 出典 |
|---|---|---|
| 使える経路 | ｢Gemini API requests made with a paid API key, both in AI Studio and in external applications｣ | G5 |
| 認証 | AI Studioで発行した有料のAPIキー。受け取り手順の最後でキーを選んで紐づける | G5 |
| 前提 | Cloud Billingアカウントの紐づけが要る。Prepayの新規設定は最低$5の入金が要り、残高が$0より多くないとクレジットが効かない | G5 G6 |
| 消費の順序 | 入金した残高より先にプロモーションクレジットから引く | G6 |
| 有効期限 | 各月の付与分は12か月 | G5 |
| 資格 | 個人の@gmail.comアカウントの主契約者のみ。ファミリーメンバーとWorkspaceは対象外。紐づけ先のCloud Billingアカウントは1つ | G5 |
| 枠の扱い | 課金を紐づけて$5を入金すると有料枠(Tier 1)になり、有料枠のデータ規約が適用される | G6 |
| 上限の制御 | AI StudioのSpendページでプロジェクトの月間上限を設定できる(Experimental)。Prepay残高が$0になると即停止 | G5 G6 |

**仮説**: Decisions APIはGemini Developer API(`generativelanguage.googleapis.com`、APIキー認証)の一部なので、上の｢有料APIキーでのGemini APIリクエスト｣に含まれ、クレジットで賄える。ただしDecision 1やSKUを名指しした記載は無い(対象外SKUの一覧も無い)。

**未検証**: Vertex AIへの適用。G5は｢other Google Cloud services｣でも使えると書くが、Vertex AIを名指ししていない。Decision 1がVertex AIに無い以上、`cerno`には影響しない。

**事実**: Google OneのAIクレジット(アプリ内で使うもの)は別物で、AI Studioでは使えない(G5)。

**仮説**: 月$40は入力4億トークンに相当する。`jev-lint`の自己検査は1,403対象で102万〜216万トークン(1対象あたり730〜1,540トークン)だった(J2 J6)。同じ密度なら月26万〜55万対象を判定でき、System 1の費用は制約にならない。制約になるのはSystem 2の費用とレート制限である。

### 1.4. TypeSafe Jev

| 項目 | 内容 | 出典 |
|---|---|---|
| エンドポイント | `POST https://api.typesafe.ai/v1/systemone`、`GET /v1/models` | T2 |
| 認証 | `Authorization: Bearer <API_KEY>` | T2 |
| モデルID | `jev-1.14.0`、`jev-1.13.0`。エイリアス`jev-latest`と`jev-preview`はどちらも`jev-1.14.0`を指す | T1 |
| エイリアス | ｢An alias moves when a new release ships, so its answers can change without any change to your code｣。しきい値を調整したなら版つきIDを送るよう勧める | T1 |
| 版の返却 | レスポンスの`model`が実際に答えたモデルを返す(｢May differ from the alias supplied｣) | T2 |
| 質問型 | `noul`、`choice`(1〜255択)、`score`(1〜10段階)、`box`(1.14以降、画像用) | T2 |
| 質問数 | 上限なし。全体のコンテキストで決まる | T1 |
| コンテキスト | 既定は1リクエスト64k、1質問(state+その質問)32kトークン。ヘッダ`TypeSafe-Danger-Zone-Long-Context: true`で262k。｢slower and may become less accurate｣ | T1 |
| レスポンス | `noul`は確率のみで`confidence`なし。`choice`と`score`は`probabilities`と`confidence` | T2 |
| `confidence`の定義 | 確率の集中度。choiceでは(p_max − 1/n) / (1 − 1/n)。｢different from the probability that the selected answer is correct｣ | T5 |
| 料金 | 入力$0.042/100万トークン。出力は無料 | T3 |
| レート制限 | 組織ごとにコンソールで表示。単位はトークン/秒とリクエスト/秒。数値は公開ドキュメントに無い | T9 |
| Batch API | なし | T1 |
| データ | 顧客の入出力で学習しない。保持は｢as long as reasonably necessary｣。ゼロデータ保持はCustomプランのみ。ホストは米国 | T1 T3 T8 |
| 重み | 非公開。セルフホスト不可 | T1 |
| レイテンシ(自称) | ｢70ms-500ms｣、｢Most calls complete in about 100 ms｣ | T4 |

**事実**: 較正についての公式の記述: ｢Calibrated: higher confidence means higher accuracy｣(T4)、｢Calibration is measured across groups of predictions; it does not guarantee that an individual answer is correct｣(T1)。信頼性曲線やECEの数値は載っていない。`noul`の出発点として0.7(yes)と0.3(no)を示し、｢test with your own data｣とする(T5)。

**事実**: 公式が認める弱点(T6):

- 選択肢の順序が答えに影響し、先頭の選択肢に寄る。
- 無関係な内容でstateが大きくなると精度が落ちる。
- 二重否定や多段の間接参照に弱い。数値の比較と計数は信頼できない。
- ｢State is data, and Jev does not treat it as hostile by default｣。敵対的な内容で答えが動く。
- コードについての記述は無い。

**事実**: 決定性は保証されていない。公式クックブックは境界上の40件を15回ずつ判定し、｢a post's least stable decision changes 4.0% of the time on average ... never more than 6.7%｣と報告する(T7、`jev-1.14.0`、2026-11-02)。

**未検証**: 新規登録の可否。ブログは｢bringing developers off the waitlist｣と書く(T4)。待機が必要かは実際に登録して確かめるしかない。

### 1.5. OpenRouter Decisions API

| 項目 | 内容 | 出典 |
|---|---|---|
| エンドポイント | `POST https://openrouter.ai/api/alpha/decisions`。同じ本文を`POST /api/v1/systemone`でも受ける | O1 O4 |
| 認証 | `Authorization: Bearer $OPENROUTER_API_KEY` | O4 |
| リクエスト | `model`、`state`、`questions`、任意で`assets`、`provider`(`order` / `only` / `ignore` / `allow_fallbacks`)、`session_id`、`trace`、`user` | O2 |
| レスポンス | `id`、`model`、`provider`、`answers`、`usage`(`input_tokens`、`cost`、`is_byok`等) | O2 |
| 回答型 | `noul`、`choice`、`score`、`box`に加えて`refusal`(スコアなし)。`probabilities`、`confidence`、`legend`は任意項目 | O2 O4 |
| 版の返却 | ｢`model` is the exact build that answered｣。例は`typesafe/jev-1.14-20261014` | O1 O4 |
| 版の固定 | `typesafe/jev-1.14`のように版つきIDを使う。`~typesafe/jev-latest`は最新を追う | O3 |
| データ | アカウント設定で学習するプロバイダへの経路を外せる。`provider.zdr: true`でゼロデータ保持の経路だけに絞れる | O6 |
| マークアップ | Gemini Decision 1は｢no markup on the provider's price｣ | O7 |

**事実**: 主なモデルの価格とコンテキスト(O5、入力100万トークンあたり):

| モデルID | 価格 | コンテキスト |
|---|---|---|
| `google/gemini-decision-1` | $0.10 | 262,144 |
| `typesafe/jev-1.14` / `jev-1.13` | $0.042 | 262,144 |
| `cloudflare/clef` | $0.24 | 65,537 |
| `cloudflare/clef-flash` | $0.038 | 24,576 |
| `liquid/d1.2` | $0.02 | 65,536 |
| `openai/gpt-6-luna-decisions` | $0.10 | 1,050,000 |
| `microsoft/microsoft-decision-1.1` | $0.042 | 32,768 |
| `perplexity/pplx-decider-v1.3:free` | 無料 | 262,144 |

**未検証**: Decisions API固有のレート制限、Batch対応、OpenRouter自身のログ保持方針は、取得したページに記載が無い。`usage.cost`の単位はO2が｢credits｣、O3とO4が｢USD｣で食い違う。

### 1.6. Cloudflare Clef

| 項目 | Clef | Clef-flash | 出典 |
|---|---|---|---|
| モデルID | `@cf/cloudflare/clef` | `@cf/cloudflare/clef-flash` | CF1 CF2 |
| 規模 | 27B(Qwen3.8-27Bから追加学習) | 9B(Qwen3.5-9Bから) | CF4 |
| 料金(入力100万トークン) | $0.24 | $0.038 | CF5 |
| コンテキスト | 65,536 | 24,576 | CF2 CF8 |
| レイテンシ中央値(自称) | 209.3ms | 38.8ms | CF4 |

両モデルに共通する点:

- **事実**: RESTは`POST https://api.cloudflare.com/client/v4/accounts/{ACCOUNT_ID}/ai/run/@cf/cloudflare/clef`、Bearer認証。本文は`model`、`state`、`questions`、任意の`images`(CF2)。
- **事実**: 質問は1リクエスト最大64問。型は`noul`、`choice`、`score`(CF2)。
- **事実**: ｢Long text `state` is truncated to fit the model's token limit｣(CF2)。切り詰めたことをレスポンスが知らせるかは書かれていない。一方OpenRouter経由では65,536トークン超で`413`を返すとある(O4)。
- **事実**: レスポンスは`model`、`answers`、`usage`。`noul`は確率のみ。`choice`と`score`は`probabilities`と、確率から導いた`confidence`(CF2)。
- **事実**: レート制限はSystem Oneモデルで毎分500リクエスト(CF6)。
- **事実**: ｢Zero data retention｣、学習に使わない(CF7)。無料枠は1日10,000 Neurons(CF5)。筆者の換算では、Clefで約46万トークン、Clef-flashで約290万トークンに相当する。
- **事実**: 重みはApache-2.0でHugging Faceに公開(CF4)。
- **事実**: 学習にBrier損失を使ったと書くが、ECE等の較正指標は公表していない(CF3)。モデルカードは｢Separate questions in one request should not be assumed to be statistically independent｣｢Do not multiply probabilities across questions without validation｣と注意する(CF4)。
- **事実**: 食い違い: Clef-flashのコンテキストを変更履歴は64Kと書くが、モデルページとOpenRouterは24,576とする。後者を採る。価格$0.09とする二次情報があったが、公式は$0.038である。

**未検証**: Workers AIのBatch APIがClefに対応するか(カタログの絞り込み結果を確認できなかった)。

### 1.7. ローカルのDecisionモデル

**事実**: llama.cppの`llama-server`は`POST /v1/systemone`を持つ。PR #29831｢model: add support for clef decision model (text-only)｣が2026-10-03にマージされた。その後、画像入力(#29969)、d1のパッキング(#32553、2026-11-18)、他社モデルの対応が続いている(L1 L2)。

**事実**: Ollamaはv0.35.0以降で`POST http://localhost:11434/v1/systemone`を提供する(Clefの画像判定はv0.35.1以降)。質問は1〜64問。`options`は無く、`keep_alive`だけ指定できる。｢Input is never truncated｣で、収まらなければエラーを返す。`confidence`は`1 - H(p) / ln(N)`で、｢Not calibrated correctness｣と明記する(L5)。

| モデル | 公式GGUF | サイズ(Q4_K_M) | ライセンス | 出典 |
|---|---|---|---|---|
| Clef-flash(9B) | `ggml-org/Clef-Flash-GGUF` | 6.73GB | Apache-2.0 | L3 |
| Liquid d1-3B | `LiquidAI/d1-3B-GGUF` | 1.67GB | `lfm1.0`(本文は未取得) | L4 |
| Intern-Decision(0.8B/2B/4B) | 見つからない | - | Apache-2.0(重みはQwenの条件も適用) | L7 |
| Clef(27B) | コミュニティ版のみ(約16.5GB) | - | Apache-2.0 | 検索結果 |

**事実**: Windowsは`winget install llama.cpp`の後、`llama serve -hf ggml-org/Clef-Flash-GGUF:Q4_K_M`で起動できると両モデルカードが書く(L3 L4)。

**事実**: レイテンシの公表値はd1-3Bのネイティブ実行(bf16)のみで、RTX 4090で1問8ms、3.4kトークンのstateで102ms、Apple M5 Proで30ms(L4)。GGUFでの数値は無い。

**事実**: Clefを公式の重みから動かす場合、`joint_schema_model.py`という独自コードが要り、ONNXは提供されていない。検証環境はH200の1枚で、VRAMの目安は書かれていない(CF4)。

**未検証**: 量子化が確率と較正に与える影響、ローカル実行の決定性、ホスト版Clef-flashとのスコアの一致度。Ollamaとllama.cppのlogprobs対応は今回の取得では確認できなかった。

### 1.8. 較正特性の独立評価

コード入力を扱った評価は1件も無い。Gemini Decision 1とClefを扱った評価も無い。以下はJev中心で、すべてプレプリントかリポジトリである。

| 出典 | 対象 | 主な結果 |
|---|---|---|
| B1 TypedBench(DFKI、Imperial、Mila等。2026-10-08) | Jev 1.13.0と公開モデル。各500件 | ｢No model is calibrated across questions, and the direction differs by model and questions｣。Jevは系統的に過小確信で、温度を再推定すると0.66(要約由来)。言い回しを変えると優先度判定の正解率が0.708〜0.946の幅で動く(要約由来)。6択で先頭を選ぶ率17.9%(要約由来)。リスク5%以下でのカバレッジは0.80(要約由来) |
| B2 JEVal(復旦大学等。自前モデルも提案) | 10,938件、10ビン | JevのECEは0.0532、正解率78.38%。生成LLMにJSONで確率を書かせるとECEは0.08〜0.17(要約由来)。｢Jev selects the most likely label but overstates its probability｣。入力が長いほど全モデルで精度が落ちる |
| B3 LLM-as-Jev(2026-10-01) | 凍結した汎用LLMのlogprobs読み出し | Qwen3.5-4Bで候補全体の対数確率を合算して正規化すると、JevBenchで81.4%、ECE 0.057(要約由来)。0.6BではECE 0.278(要約由来) |
| B4 DMB(ベンダー協賛なし) | Jev 1.13と生成LLM | ｢Jev's native confidence remains a provider-defined score, not a calibrated probability of correctness｣。同一順序の再実行でJevは基底項目の5%が変わった。検証データで誤り5%以下になるよう決めたしきい値が、テストではCLINC150で6.65%になった |
| B1(生成LLMとの比較) | Gemma 4 31B、Qwen3.5-9Bの先頭トークンlogprobs | 優先度判定の正解率は0.670と0.521で、Jevの0.874に届かない。Gemmaは強い過信(再推定した温度5.13)。いずれも要約由来 |
| L7 Intern-Decision README | 96件のパイロット | 温度スケーリング(T=1.99)でECEが0.213から0.089に下がった。Jevは0.130。対になった変種を含むので独立な96試行ではないと注意書きがある |

**事実**: 過小確信(B1)と過大確信(B2)の両方が同じモデルについて報告されている。課題が違えば較正の向きも変わる。

**事実**: エンコーダ型の小型モデルは、512〜1,024トークンを超える入力を黙って切り詰めたまま答えを返す(B1、要約由来)。

### 1.9. `jev-lint`の評価･較正の方法

コード領域での唯一の実測である。構造の分析はResearch 02に譲り、評価に関わる点だけを挙げる。

- **事実**: カットオフはルールごとに持ち、共有しない(J3)。値は0.54〜0.97に散らばる(J2の表)。
- **事実**: カットオフはラベル付きの答えを並べ、隣り合う値の最大の段差の中点に置く(`gaps`)。段差が狭ければ｢No cutoff helps｣として質問の書き直しを求める(J2)。F1最大化などの最適化目標は書かれていない。
- **事実**: headroomは｢the distance from the highest clean answer to the cutoff｣。自己検査(1,403対象、3回の平均)でルールごとに+0.06〜+0.67(J2)。合格とする数値基準は無い。
- **事実**: 分離したテスト集合は無い。Clefの比較文書は｢fitted and scored on these same fixtures. It is a diagnostic of threshold shifts, not held-out accuracy｣と自認する(J4)。リファレンスは｢No accuracy was ever measured on a large repository｣と書く(J3)。
- **事実**: フィクスチャ上の成績: 13ファイル276対象(欠陥47、正常229)で、適合率0.977、再現率0.915(tp/fp/fn = 43/1/4、J2)。全体では99ルールに欠陥707、正常1,135で、ルールあたりの欠陥は1〜37件(J3)。
- **事実**: 未知のコードでは｢The first unseen function produced a false positive at 0.69｣(カットオフ0.61、J2)。自己検査の所見11件のうち2件が誤りで、READMEは｢about one finding in five was wrong｣と書く(J1 J2)。検索で出た｢3件に1件｣という数字は確認できなかった。
- **事実**: 非決定性: 対象ごとの実行間の幅は中央値0.010、90パーセンタイル0.050、最大0.300(J2)。`--retry n`は平均で判定する(既定は1回)。評価は既定で3回(J3)。
- **事実**: 同居する対象の影響: 同じ対象が、欠陥8件と同居すると0.42、正常だけの39件と同居すると0.15になった(差0.27、カットオフ0.62)。1件の観察で、逆方向は未測定(J2)。ファイル単位とルール単位のまとめ方で、276件中4件(1.4%)の判定が食い違い、あるルールの最適カットオフは0.44と0.83に分かれた(J2)。
- **事実**: モデル間でカットオフは移らない。Jev用のカットオフのままでは、Clefは適合率94.89%･再現率94.43%、Clef-flashは85.56%･63.11%。同じフィクスチャで再調整するとF1は98.04%と86.24%(Jevは98.94%、J4)。
- **事実**: Record/Replay: `--record`で記録し、`replay`は｢re-scores a recorded run under new cutoffs with zero requests｣。カットオフの変更はキャッシュを無効にしない。質問文、マッチャ、まとめ方の変更は無効にする(J3)。
- **事実**: 既知の穴: ｢Jev cache keys do not include the endpoint or model, so use a separate path for each Jev backend/model combination｣(J3)。
- **事実**: 失敗の扱い: 失敗した要求や使えない答えは所見にせず、欠けた判定の数を報告する。終了コード3を分けている(J3)。
- **事実**: `SECURITY.md`は｢Repeated requests, confidence values, fitted cutoffs, and a second model judgment do not establish independence from the same malicious evidence｣と書く(J6)。
- **未検証**: Gemini Decision 1での測定は、取得した比較文書(J5)に無い。

**仮説**: 正常な対象の答えの中央値は0.09〜0.20で、所見の出現率は約0.8%(11/1,403)である。フラグの付かなかった対象の大半が本当に正常なら、スコアは｢違反である確率｣を1桁以上高く見積もっている。スコアを確率として読めないことの傍証になる。

### 1.10. 統計手法の出典

既知の書誌情報。今回は再取得していない。

| ID | 文献 | 使いどころ |
|---|---|---|
| R1 | Guo et al. 2017, On Calibration of Modern Neural Networks, arXiv:1706.04599 | 温度スケーリング、ECE |
| R2 | Platt 1999 / Zadrozny & Elkan 2002 (KDD) | Plattスケーリング、等調回帰 |
| R3 | Niculescu-Mizil & Caruana 2005 (ICML) | 少数データではPlatt、約1,000件以上で等調回帰が有利 |
| R4 | Kumar, Liang, Ma 2019, arXiv:1909.10155 / Nixon et al. 2019, arXiv:1904.01685 | ビン分けECEの偏りとビン数への依存 |
| R5 | Brier 1950 / Murphy 1973 | Brierスコアと信頼性･分解能･不確実性への分解 |
| R6 | Geifman & El-Yaniv 2017, arXiv:1705.08500 | 選択的分類、リスク-カバレッジ曲線 |
| R7 | Vovk et al. 2005 / Angelopoulos & Bates 2021, arXiv:2107.07511 | 分割共形予測、クラス条件つき(Mondrian) |
| R8 | Angelopoulos et al. 2021, arXiv:2110.01052 / 2022, arXiv:2208.02814 | Learn then Test、Conformal Risk Control |
| R9 | Brown, Cai, DasGupta 2001 (Statistical Science) / Clopper & Pearson 1934 | 二項比率の区間(Wilson、正確法) |
| R10 | McNemar 1947 / Dietterich 1998 | 対応のある分類器比較 |
| R11 | Miller 2024, Adding Error Bars to Evals, arXiv:2411.00640 | クラスタを考慮した標準誤差、対応のある差 |
| R12 | Horvitz & Thompson 1952 / Dudík et al. 2011, arXiv:1103.4601 | 逆確率重みづけ、二重頑健推定 |
| R13 | Begg & Greenes 1983 (Biometrics) | 検証バイアス |
| R14 | Manski 1990 | 欠測のもとでの部分識別(上下限) |
| R15 | Angelopoulos et al. 2023, Prediction-Powered Inference, arXiv:2301.09633 | 安い予測と少数の正解ラベルの併用 |

### 出典一覧

Google:

- G1 https://aistudio.google.com/docs/models/gemini-decision-1 (｢Latest update: November 2026｣)
- G2 https://aistudio.google.com/docs/decisions-api (末尾約9,000字は要約経由)
- G3 https://aistudio.google.com/docs/rate-limits
- G4 https://aistudio.google.com/docs/terms (Effective March 23, 2026)
- G5 https://aistudio.google.com/docs/google-ai-plans
- G6 https://aistudio.google.com/docs/billing
- G7 https://one.google.com/about/google-ai-plans/
- G8 https://discuss.ai.google.dev/t/is-gemini-decision-api-available-on-google-agent-platform/202755 (検索結果の要約のみ)
- G9 https://www.marktechpost.com/2026/11/11/google-gemini-decisions-api-gemini-decision-1/ (二次情報、公開日の根拠)
- `ai.google.dev/gemini-api/docs/*`は`aistudio.google.com/docs/*`へ301で転送される。
- https://aistudio.google.com/learn/use-google-ai-plan-credits-in-ai-studio は本文を取得できなかった。

TypeSafe:

- T1 https://docs.typesafe.ai/models
- T2 https://api.typesafe.ai/openapi.json
- T3 https://typesafe.ai/pricing
- T4 https://typesafe.ai/blog/introducing-system-one-models-and-jev (2026-09-15)
- T5 https://docs.typesafe.ai/confidence
- T6 https://docs.typesafe.ai/model-jaggedness.md
- T7 https://docs.typesafe.ai/cookbooks/consistency_choice_cookbook.md
- T8 https://typesafe.ai/legal/privacy-policy
- T9 https://docs.typesafe.ai/api/errors.md

OpenRouter:

- O1 https://openrouter.ai/docs/guides/features/decisions
- O2 https://openrouter.ai/docs/guides/features/decisions-schema
- O3 https://openrouter.ai/docs/guides/community/jev
- O4 https://raw.githubusercontent.com/OpenRouterTeam/skills/main/skills/openrouter-decisions/references/decisions-api.md
- O5 https://openrouter.ai/api/v1/models?output_modalities=decisions (`curl`で直接取得、48件)
- O6 https://openrouter.ai/docs/guides/privacy/logging
- O7 https://openrouter.ai/google/gemini-decision-1

Cloudflare:

- CF1 https://developers.cloudflare.com/changelog/post/2026-10-01-clef-workers-ai/
- CF2 https://developers.cloudflare.com/workers-ai/models/clef/ とhttps://developers.cloudflare.com/workers-ai/models/clef-flash/
- CF3 https://blog.cloudflare.com/clef-decision-models/
- CF4 https://huggingface.co/cloudflare/clef とhttps://huggingface.co/cloudflare/clef-flash
- CF5 https://developers.cloudflare.com/workers-ai/platform/pricing/ (更新2026-12-11)
- CF6 https://developers.cloudflare.com/workers-ai/platform/limits/ (更新2026-12-11)
- CF7 https://developers.cloudflare.com/workers-ai/platform/data-usage/
- CF8 https://developers.cloudflare.com/workers-ai/concepts/decision-models/

ローカル:

- L1 https://github.com/ggml-org/llama.cpp/pull/29831
- L2 https://raw.githubusercontent.com/ggml-org/llama.cpp/master/tools/server/README.md (中間部は要約経由)
- L3 https://huggingface.co/ggml-org/Clef-Flash-GGUF
- L4 https://huggingface.co/LiquidAI/d1-3B-GGUF とhttps://huggingface.co/LiquidAI/d1-3B
- L5 https://docs.ollama.com/capabilities/decision とhttps://docs.ollama.com/api/systemone.md
- L6 https://ollama.com/search?q=decision
- L7 https://github.com/internlm/Intern-Decision

独立評価:

- B1 https://arxiv.org/abs/2610.11392 (TypedBench)
- B2 https://arxiv.org/abs/2610.03935 (JEVal)
- B3 https://arxiv.org/abs/2610.02076 (LLM-as-Jev)
- B4 https://github.com/nibzard/decision-model-benchmark (DMB)

`jev-lint`(https://github.com/mizchi/jev-lint 、`main`ブランチ):

- J1 `README.md`、`LICENSE`
- J2 `docs/deepdive.md`
- J3 `docs/reference.md`
- J4 `docs/clef-evaluation.md`
- J5 `docs/model-comparison-2026-11.md`
- J6 `docs/writing-rules.md`、`docs/cost.md`、`SECURITY.md`

---

## 2. 設計上の制約

1章の事実から、`cerno`に固有の制約を導く。番号は4章と5章から参照する。

**K1. スコアは確率として扱えない。しきい値は較正条件ごとに持つ。**
ベンダーは｢calibrated｣と言うが数値を出していない(G2 T4 CF3)。独立評価では較正の向きが課題ごとに変わる(B1 B2)。コード領域では最適カットオフが0.54〜0.97に散らばり(J2)、モデルを替えると再現率が63%まで落ちる(J4)。したがってしきい値は(ルール、質問文の版、モデルのビルド、stateの組み立て方、まとめ方、実行回数の集約方法)の組に属する。以下これを｢較正キー｣と呼ぶ。較正キーが一致しない記録にしきい値を当ててはならない。`jev-lint`はモデルをキャッシュキーに入れておらず、利用者に別パスを使うよう求めている(J3)。`cerno`はこれを型で防ぐ必要がある。

**K2. ベンダーの`confidence`は判定に使えない。**
定義が4通りある。Geminiは最上位の確率(G2)、Jevは集中度(T5)、Ollamaはエントロピー由来(L5)、Cloudflareは｢確率から導出｣(CF2)。バックエンドをまたいで意味がそろうのは`noul`の値と`probabilities`だけである。

**K3. System 1は理由を返さない。`KILL`の説明責任はルール定義かSystem 2が負う。**
どのバックエンドも理由を出さない(O1 T1 CF1)。開発者は根拠の無い指摘を受け取ることになるので、自動の`KILL`は誤検出率をごく低く抑えたものに限る必要がある。これが適合率優先のしきい値設計を要求する。

**K4. 非決定性と硬いしきい値の組み合わせは、CIを不安定にする。**
同一要求でもJevの答えは動く(中央値0.010、p90で0.050、最大0.300。J2)。しきい値の近くにある対象は実行のたびに判定が変わりうる。キャッシュが無いCIではこれがflakyなゲートになる。キャッシュがあると、最初の1回の乱数が固定される。

**K5. Geminiでは`KILL`のしきい値を0.99より上に置けない。**
yes/noの確率は0.01〜0.99に切り詰められる(G2)。0.99に張り付いた対象は区別できず、1つの塊として扱うしかない。その塊の誤検出率が目標を超えるルールは、Geminiでは自動`KILL`にできない。

**K6. Geminiはモデルの版を返さない。無言の更新を検知できない。**
レスポンスに版が無く、版つきIDも1つしか無い(G1 G2)。TypeSafe、OpenRouter、Cloudflare、Ollamaは答えたモデルを返す(T2 O4 CF2 L5)。Geminiではしきい値が知らないうちに古くなる経路がある。

**K7. stateに何を同居させるかでスコアが動く。較正と本番で条件をそろえる。**
同じ対象が同居相手によって0.15〜0.42に動いた観察がある(J2)。ベンダーは質問どうしの独立を主張する(G2 T1)が、Cloudflareは独立を仮定するなと書く(CF4)。質問の同居とstateの中身のどちらが効くのかは未測定である(S3)。どちらにせよ、欠陥を詰め込んだ合成フィクスチャで決めたしきい値は、欠陥がまばらな実コードとは条件が違う。

**K8. 欠陥の出現率が低いので、適合率の主張には千件単位の正常例が要る。**
実コードでの所見の出現率は1%前後である(J2の自己検査で11/1,403)。出現率1%、検出率0.9のとき、適合率0.9を得るには誤検出率0.1%以下が要る(誤検出率1%なら適合率は0.48)。誤検出0件で誤検出率0.1%以下を95%信頼で言うには正常例2,995件が要る。`jev-lint`のコーパスの出現率は17%(47/276)で、同じ誤検出率1%でも適合率0.95に見える。フィクスチャ上の適合率は実コードの適合率を保証しない。

**K9. `jev-lint`の公表値は較正に使ったデータ上の成績で、超えるべき基準値にならない。**
分離したテスト集合が無い(J3 J4)。｢既存ツール超え｣を言うには、`cerno`側で用意した未使用のテスト集合の上で`jev-lint`を実行し直すしかない。

**K10. 既存フィクスチャの規模では有意差を出せない。**
欠陥47件では、再現率0.915の95%区間は[0.80, 0.97]である。`cerno`が47件すべてを当てても、対応のある検定で差は4件対0件、p=0.125にとどまる。

**K11. `ESCALATE`率が費用を決める。**
System 1は1対象あたり$0.0001前後(1,000〜1,500トークン×$0.10/100万)。System 2が1件$0.05なら、エスカレーション率1%でSystem 2の費用がSystem 1の約3倍になる。月$40のクレジットはSystem 1には余るので、予算管理の対象はSystem 2である。

**K12. 帯域を広げる方向のReplayは、記録だけでは答えが出ない。**
System 2の結果は、記録時の帯域に入った対象にしか無い。欠測はスコアの決定的な関数で、帯域の外では観測確率が0である。逆確率重みづけは使えない(3.5で詳述)。

**K13. 機密コードを無料枠に送れない。**
Geminiの無料枠は入出力を製品改善に使い、人が読みうる(G4)。無料枠のTPMは50,000で、実用にもならない(G3)。クレジットは有料キーでしか使えない(G5)ので、クレジットを使う構成は自動的に有料枠の規約になる。外部送信が一切無いのはローカルだけである。

**K14. 上限超過と拒否の挙動がバックエンドごとに違い、どれも`KEEP`と混同しやすい。**
Cloudflare直はstateを黙って切り詰める(CF2)。OpenRouter経由のClefは`413`(O4)。Ollamaは切り詰めずエラー(L5)。Geminiは安全性フィルタでHTTP 400(G2)。OpenRouterは`refusal`という回答型を返す(O2)。セキュリティ領域のフィクスチャ(攻撃コードを含むテスト等)はGeminiの安全性フィルタにかかる可能性がある。

**K15. 敵対的な入力は統計的保証の外にある。**
Jevは敵対的なstateで答えが動くと公式が認める(T6)。共形予測などの保証は較正データと本番データが交換可能であることを前提にするので、攻撃者が書いたコメントには及ばない。

---

## 3. 選択肢と比較表

### 3.1. System 1バックエンド

| 観点 | Gemini Decision 1(直) | TypeSafe Jev(直) | OpenRouter Decisions | Cloudflare Clef(直) | ローカル(llama.cpp / Ollama) |
|---|---|---|---|---|---|
| 入力単価(100万トークン) | $0.10 | $0.042 | 提供元と同額(Geminiは明記) | $0.24 / flashは$0.038 | 電気代のみ |
| クレジットの適用 | 月$40を使える(K13の条件つき、S2で確認) | 不可 | 不可(BYOKは未検証) | 無料枠が日10,000 Neurons | - |
| コンテキスト | 262,144 | 64k(既定) / 262k(精度低下) | モデルによる | 65,536 / 24,576 | Clef-flashは既定16,384 |
| 1リクエストの質問数 | 1,000 | 上限なし | 記載なし | 64 | 64(Ollama) |
| `noul`の値域 | 0.01〜0.99 | 0〜1 | モデルによる | 0〜1 | 0〜1 |
| 答えたモデルの返却 | なし | あり | あり(ビルド日付つき) | あり | あり |
| 版の固定 | 版が1つだけ | `jev-1.14.0` | `typesafe/jev-1.14` | モデルIDのみ | GGUFのハッシュで固定できる |
| レート制限 | Tier 1で4,500 RPM、300万TPM | 非公開(コンソール) | 記載なし | 500 RPM | 自機の性能 |
| Batch | 非対応 | なし | 記載なし | 未確認 | 不要 |
| データ | 有料枠は学習に不使用、保持日数は不明 | 学習に不使用、ZDRはCustomのみ、米国 | 経路で選べる(`provider.zdr`) | ZDR、学習に不使用 | 外部送信なし |
| コードでの実測 | なし | `jev-lint`(較正データ上) | - | `jev-lint`(Clefは再調整でJevに近い、flashは劣る) | なし |
| 独立した較正評価 | なし | あり(B1 B2 B4) | - | なし | Intern-Decisionのみ |
| 利用開始の障壁 | $5の入金 | early access(待機の可能性) | アカウント作成のみ | Cloudflareアカウント | GPUとモデル6.7GB |
| Windows | HTTPのみ | HTTPのみ | HTTPのみ | HTTPのみ | `winget install llama.cpp` |

**仮説**: 4つのホスト型はどれも料金･実在性･APIの形で失格にならない。差がつくのは、コードでの判定品質(未測定)、版の追跡可能性、データの扱いである。

代替手段(4製品が実在するので主候補ではない。基準線とSystem 2の候補として比べる):

| 手段 | 根拠 | 評価 |
|---|---|---|
| 汎用LLMの制約つき出力+先頭トークンのlogprobs | B1: 正解率0.52〜0.67でJevの0.87に届かず、強い過信 | System 1には不向き |
| 汎用LLMで候補全体の対数確率を合算 | B3: 4Bの凍結モデルで81.4%、ECE 0.057。ロジットへのアクセスが要るのでローカル限定 | ローカルでDecisionモデルが使えない場合の予備 |
| 生成LLMにJSONで確率を書かせる | B2: ECE 0.08〜0.17、1件7秒前後 | System 2の出力形式としてのみ |
| 小型エンコーダ分類器(ONNX) | B1: 512〜1,024トークンで黙って切り詰め、否定を無視しがち。学習データが要る | 現時点では対象外 |

### 3.2. 3値(`KILL` / `KEEP` / `ESCALATE`)をどこで決めるか

| 案 | 内容 | 利点 | 欠点 |
|---|---|---|---|
| A. モデルが3値を直接答える | `choice`で3択 | 実装が最も軽い | 選択肢の順序に寄る(T6 B1)。｢自分は不確かか｣という間接的な問いは弱点(T6)。しきい値がプロンプトに埋まり、Replayで動かせない |
| B. モデルは違反の確率を1つ返し、Gateが2つのしきい値で3値にする | `noul`1問 | しきい値の変更が記録の再計算だけで済む。全バックエンドで同じ形。統計的な保証を付けられる(3.3) | 文脈不足による｢確信した誤り｣を帯域で拾えない |
| C. Bに｢示されたコードだけで判断できるか｣の問いを足す | `noul`2問 | 文脈不足を別の軸で拾える。Geminiでは質問の追加費用が小さい(G1) | 効果は未測定。しきい値が3つになる |
| D. 4段階の`score`(`jev-lint`の既定) | `not-applicable` / `satisfied` / `arguable` / `violation` | ｢対象外｣と｢議論の余地あり｣を分布で得られる | 段階を1つの数に潰す方法が要る。順序尺度の仮定が怪しい |

責務の切り分け(案Bを前提):

| 責務 | モデル(記録される側) | Pure Gate |
|---|---|---|
| 出すもの | 生のスコア(`noul`の値、または選択肢ごとの確率) | 3値の判定、および未判定 |
| 入力 | state、質問 | 記録、ポリシー(しきい値の組と較正キー) |
| 再計算 | 課金が発生する | 記録だけで何度でも |
| 不確かさの扱い | 扱わない | 帯域、実行間の幅による不安定帯、較正キーの不一致の検出 |
| 失敗 | 状態つきで記録する(タイムアウト、拒否、安全性ブロック、切り詰めの疑い) | 有効なスコアが無ければ未判定。`KEEP`にしない |

### 3.3. しきい値の決め方

記号: 正常例の較正スコアをn_c件、欠陥例をn_d件とする。`KILL`はs > t_hi、`KEEP`はs < t_lo、その間が`ESCALATE`。

| 方法 | 手順 | 保証 | `cerno`での評価 |
|---|---|---|---|
| 最大段差の中点(`jev-lint`の`gaps`) | 並べて最大の段差の中点 | なし。標本内 | 診断としては有用。分布が重なると解が無い |
| 検証データで誤り率を最小化 | F値や費用を最適化 | なし。B4で目標5%がテストで6.65%になった実例 | 単独では採らない |
| クラス条件つき分割共形(Mondrian) | t_hi = 正常スコアの⌈(n_c+1)(1−α_c)⌉番目に小さい値。t_lo = 欠陥スコアの⌊(n_d+1)α_d⌋番目に小さい値 | 交換可能性のもとで、P(`KILL`\|正常) ≤ α_c、P(`KEEP`\|欠陥) ≤ α_d(較正標本の取り方について平均した保証) | 2しきい値のGateと数学的に同じ形になる。推奨 |
| Learn then Test / 正確法の上限 | 候補しきい値ごとにリスクのClopper-Pearson上限を計算し、上限がα以下の中で最も緩いものを選ぶ | 確率1−δでリスクがα以下 | 報告値に確率つきの保証が要るときに使う |
| 較正してから共通のしきい値 | Plattや等調回帰で確率に直し、全ルール共通の値で切る | 較正の質に依存 | ルールごとのデータが少なすぎる(3.4) |

**仮説**: `jev-lint`のheadroom(カットオフ − 正常の最大値)は、共形予測でα_c→0とした標本内の特殊形である。最大値は標本が増えるほど大きくなるので、対象数の違うルール(19件と801件)の間でheadroomは比べられない。分位点で定義し直せば比べられる。

達成できる保証の下限は標本数で決まる:

| 正常例の数n_c | 誤検出0件のときの誤検出率の95%上限 | 共形で指定できる最小のα_c |
|---|---|---|
| 229(`jev-lint`コーパス) | 1.30% | 0.43% |
| 1,000 | 0.30% | 0.10% |
| 3,000 | 0.10% | 0.033% |

欠陥側は、n_d=47なら最小のα_dは2.1%、n_d=100で1.0%である。

**仮説**: 2つのしきい値は性質が違う。正常例は実リポジトリから大量に安く集まるので、`KILL`側は強い保証を付けられる。欠陥例は希少で、フィクスチャや注入に頼るため交換可能性が怪しく、`KEEP`側の保証は弱い。再現率の不足はSystem 2と帯域で補う構図になる。

### 3.4. 較正手法

| 手法 | 必要なもの | 少数データでの挙動 | `cerno`での使いどころ |
|---|---|---|---|
| 温度スケーリング(R1) | ロジット。2値ならlogit(p)から復元できる | パラメータ1個で安定。ただしGeminiは0.01/0.99で飽和する | モデル間の尺度合わせの診断 |
| Plattスケーリング(R2) | スコアとラベル | パラメータ2個。クラスあたり数十件から使える(R3) | ルール群をまとめた較正(必要になった場合) |
| 等調回帰(R2) | スコアとラベル | 約1,000件未満では過適合(R3) | ルール単位では使えない |
| ECE(R1 R4) | ビン分け | 偏りがあり、ビン数に依存。B1は帰無ECEとの比で読む | 診断のみ。帰無分布との比で報告 |
| Brierスコア(R5) | 確率とラベル | 適正スコア。信頼性と分解能に分解できる | 主たる較正指標 |

**仮説**: 単調な再較正は順位を変えないので、ルールごとにしきい値を決める限り、達成できる適合率と再現率は変わらない。較正が要るのは、ルールをまたいで1つの尺度で比べるとき、複数の質問の確率を掛け合わせるとき(CF4は検証なしに掛けるなと書く)、利用者に確率を見せるときである。初期の`cerno`はどれも必須ではない。

### 3.5. Record/Replayの選択バイアスへの対処

問題の整理。対象iについて、System 1のスコアs_iは常に記録される。System 2の結果は、記録時のポリシーでs_iが帯域[t_lo⁰, t_hi⁰)に入ったときだけ存在する。

| Replayでの変更 | 記録だけで答えが出るか | 理由 |
|---|---|---|
| 帯域を狭める | 出る | 新しく`ESCALATE`になる対象は、すべて記録時にも`ESCALATE`だった |
| 帯域を広げる | 出ない | 新たに帯域に入る対象のSystem 2の結果が無い。観測確率が0なので重みづけで補正できない |
| 質問文やモデルを変える | 出ない | System 1のスコア自体が無い。新しい実行が要る |
| System 2の設定を変える | 出ない | System 2は外部ツールを使うので、記録は1回分の標本にすぎない |

欠測には3種類あり、混同しやすい。(a)エスカレートされなかった対象のSystem 2の結果。(b)人が付ける正解ラベル。(c)別の質問文･モデルでのSystem 1のスコア。

| 対処 | 内容 | 費用 | 得られるもの |
|---|---|---|---|
| 評価時は全件エスカレート | 評価データセットでは、スコアによらず全対象にSystem 2を実行して記録する | 評価件数×System 2の単価 | どのしきい値の組でも正確に再計算できる完全な表 |
| 傾向スコアつきの監査抽出 | 帯域の外の対象も確率π_i > 0でエスカレートし、π_iと理由を記録する。帯域の端の近くほど高く抽出する | 本番費用のε倍 | 逆確率重みづけ･二重頑健推定(R12)で、別ポリシーの指標を偏りなく推定できる。分散は1/πに比例 |
| 欠測を欠測として返す | Replayの結果に｢System 2の結果が無い｣という状態を持たせ、指標を上下限(R14)で報告する。足りない件数と費用の見積もりも出す | なし | 黙って外挿しない。上下限が狭ければ決められる |
| 回帰による補完 | スコアからSystem 2の結果を予測するモデルを当てはめて外挿する | なし | 帯域の外への外挿で、最も信頼できない部分を埋めることになる |
| ラベルの検証バイアス対策 | フラグの付かなかった対象も既知の確率で抜き取ってラベルを付ける。再現率は注入した欠陥でも測る | ラベル付けの工数 | 再現率の推定が成り立つ(R13) |

記録スキーマへの要件(`Core`に触れるので、最終形ではなく満たすべき条件として挙げる):

1. System 1のスコアは、`KEEP`になった対象も含めて全件を残す。帯域を広げたときに｢どの対象の結果が足りないか｣を特定するため。
2. 1回の実行を1レコードにし、実行番号を持つ。平均は導出値で、記録しない(K4)。
3. 較正キーの構成要素をすべて持つ。ルールと質問文のハッシュ、要求したモデルIDと返ってきたモデルID、stateのダイジェスト、同じ要求に同居した質問の集合、まとめ方、ローカルならGGUFのハッシュとランタイムのビルド(K1 K6 K7)。
4. 回答は型ごとの生の値をそのまま持つ。ベンダーの`confidence`は保存しても判定の入力にしない(K2)。
5. 状態を持つ。成功、拒否、安全性ブロック、HTTPエラー、タイムアウト、解析不能、コンテキスト超過、切り詰めの疑い(K14)。
6. System 2のレコードは、エスカレートした理由(帯域、監査抽出、評価時の全件、手動)、傾向スコア、記録時のポリシーIDを持つ(K12)。
7. System 2のレコードは、設定のダイジェスト、入力のダイジェスト、判定、根拠、費用を持つ。Replayは決してSystem 2を再実行しない。
8. 正解ラベルは実行記録と別のデータセットに置く。ラベルの出所、抜き取りの確率、分割、グループIDを持つ。
9. Gateの出力(3値)は導出値で、真実として保存しない。保存するならポリシーIDを付ける。

### 3.6. ｢既存ツール超え｣の検定と信頼区間

| 目的 | 手法 | `cerno`での注意 |
|---|---|---|
| 1つの比率の区間(再現率、誤検出率) | Wilson区間(R9)。0件のときは正確法の片側上限 | 正規近似は端で壊れるので使わない |
| 同じ対象での2ツールの比較 | McNemarの正確検定(R10)。不一致の対だけを使う | 対は独立が前提。同じファイルの対象は相関する |
| 差の区間 | 対応のあるクラスタ･ブートストラップ(R11)。リポジトリかファイル単位で再標本化 | 欠陥とその修正版の対は同じクラスタに入れる |
| しきい値に依らない比較 | AUROC、低誤検出率域の部分AUROC、リスク-カバレッジ曲線の下の面積(R6) | 運用点の比較とは別に報告する |
| 多数のルール･モデルの比較 | 主仮説を1つに絞る。残りは探索的とし、複数を主張するならHolm補正 | 事前に書いておく |

必要な標本数の目安(筆者の計算):

| 主張 | 必要数 |
|---|---|
| 再現率0.90を±4ポイントで推定 | 欠陥200件([0.851, 0.934]) |
| 再現率0.90を±6ポイントで推定 | 欠陥100件([0.826, 0.945]) |
| 誤検出率1%以下(誤検出0件で) | 正常299件 |
| 誤検出率0.1%以下(誤検出0件で) | 正常2,995件 |
| McNemarで有意(相手だけが正解の対が0件のとき) | 自分だけが正解の対が6件以上(p=0.031) |
| 検出力80%で差を検出(不一致の比が2:1) | 不一致の対69件。不一致率10%なら対象683件 |
| 同(不一致の比が3:1) | 不一致の対29件。不一致率10%なら対象290件 |

データ分割の規律:

- 3分割にする。`fit`(質問文の試行錯誤に使う。何度でも見る)、`calibration`(しきい値と分位点の決定に使う。較正キーごとに1回)、`test`(凍結。主張のときだけ開け、開けた回数を記録する)。`jev-lint`は質問文の調整としきい値の当てはめと採点を同じフィクスチャで行っている(J4)。
- 分割はグループ単位のハッシュで決める。リポジトリ、ファイル、欠陥とその修正版の対を同じ側に置く。
- 公開リポジトリのコードはモデルの学習データに含まれうる(B1が指摘)。`test`には非公開のコードか、モデル公開日より後のコミットを含める。
- 比較は2通り行う。`jev-lint`の出荷時カットオフのままと、`cerno`と同じ`calibration`で再調整したもの。前者だけでは藁人形になる。
- ツールごとにルールと対象の切り出し方が違うので、比較の単位は｢ラベル付きの欠陥箇所｣と｢正常な対象｣に置き、各ツールの所見を位置と種別で対応づける。
- モデルの効果とツール設計の効果を分けるため、`cerno`も`jev-lint`と同じモデル(`jev-1.14.0`)で1度は測る。
- 報告する指標: 検出率、誤検出率(クラス条件つきで、出現率に依らない)、適合率(出現率とコーパスを明記)、`ESCALATE`率、未判定率、1対象あたりの費用、レイテンシのp50とp95。敵対的入力の部分集合は別に報告する(K15)。

---

## 4. `cerno`への適用判断

### バックエンド

| ID | 判断 | タグ | 根拠 |
|---|---|---|---|
| D1 | 第一級バックエンドはGemini Decision 1。Gemini Developer APIの`POST /v1beta/decisions`を有料APIキーで呼ぶ。S1(コードでの品質)とS2(クレジットの実効)が通ることを条件にする | `[MVP]` | 1.2、1.3。費用は制約にならない。品質の証拠はまだ無い |
| D2 | 2つ目はSystem One形のアダプタ1つ。接続先URLを替えるだけでTypeSafe直、OpenRouter(`/api/v1/systemone`)、llama.cpp、Ollamaに届く。最初の相手は`jev-1.14.0`に固定する | `[MVP]` | 1.1。3.6の｢モデルの効果と設計の効果を分ける｣ために評価で必須 |
| D3 | 正規化した回答型は`noul`の値と`probabilities`だけを意味のある項目とする。`confidence`は判定に渡さない | `[MVP]` | K2 |
| D4 | エイリアス(`jev-latest`、`~typesafe/jev-latest`)を設定で受け付けない。版つきIDだけを許す | `[MVP]` | T1。K1 |
| D5 | Geminiでは版が返らないので、較正集合の再実行と記録の差分で変化を検知する。定期実行の仕組みは後回し | 差分の道具は`[MVP]`、定期実行は`[Post-MVP]` | K6。B1のカナリア方式 |
| D6 | ローカル(llama.cppの`/v1/systemone`とClef-flashかd1)は機密コード用の経路として用意する。D2のアダプタで接続はできるが、較正済みのポリシーを出荷して初めて｢対応｣と呼ぶ | `[Post-MVP]`(疎通の確認はS5) | K13。J4でClef-flashは再調整後も劣る |
| D7 | Cloudflare Workers AI直(`/ai/run/...`)の専用アダプタ | `[Post-MVP]` | OpenRouter経由で先に試せる。直は黙った切り詰めがある(K14) |
| D8 | Vertex AI経由のDecision 1、System 1でのBatch API、ONNXの組み込み分類器、汎用LLMのlogprobsをSystem 1に使う構成 | `[Non-Goal]` | 1.2(提供なし、非対応)。3.1の代替手段の評価 |
| D9 | 無料枠のキーと`:free`モデルで非公開コードを判定しない。ドキュメントに明記する。キーの種別をAPIから判別できるかはS2で確かめる | `[Bootstrap]`(文書)、判別は`[MVP]` | K13 |
| D10 | コンテキスト超過はクライアント側で見積もって送信前に止め、未判定にする。プロバイダの切り詰めやエラーに頼らない | `[MVP]` | K14 |

### モデルとGateの責務

| ID | 判断 | タグ | 根拠 |
|---|---|---|---|
| D11 | モデルには`noul`で｢この対象はこのルールに違反しているか｣だけを問う。3値はGateが2つのしきい値で決める(3.2の案B) | `[MVP]` | 3.2。G2も狭い質問をコードで組み合わせるよう勧める |
| D12 | ポリシー(しきい値の組)は較正キーに紐づける。記録の較正キーと一致しなければ未判定にする | `[MVP]` | K1 |
| D13 | しきい値はクラス条件つきの分位点(3.3のMondrian型)で決める。`KILL`側は実コードの正常例、`KEEP`側はラベル付きの欠陥例から求める。目標を満たす値が無いルールは｢このモデルでは自動化できない｣と報告する | `[MVP]` | 3.3。K5 K8 |
| D14 | 実行間の幅から不安定帯を求め、しきい値との距離がそれ未満の対象は`ESCALATE`にする。較正は本番と同じ実行回数･同じ集約で行う | `[MVP]` | K4。J3の｢wobble band｣ |
| D15 | stateは対象1つに絞り、適用するルールを質問として束ねる。複数の対象を1つのstateに同居させない | `[MVP]`(S3で確認) | K7。Geminiは共有入力を1回だけ課金する(G1) |
| D16 | headroomは分位点で定義し直す。`KILL`側の余裕 = t_hi − 正常の(1−α)分位点、分離ギャップ = 欠陥のα分位点 − 正常の(1−α)分位点。`jev-lint`互換の値(カットオフ − 正常の最大値)は比較用に併記する | `[MVP]` | 3.3 |
| D17 | ｢示されたコードだけで判断できるか｣の第2の質問(案C)と、4段階`score`(案D)は、同じ評価データで効果を測ってから決める。記録の形式は質問型に依らないようにしておく | 記録形式は`[MVP]`、採否は`[Post-MVP]` | 3.2 |
| D18 | 較正写像(Platt等)と、ルールをまたぐ共通しきい値 | `[Post-MVP]` | 3.4。ルールあたりのデータが足りない |
| D19 | 診断としてBrierスコア、信頼性曲線、帰無分布との比で読むECE、AUROC、リスク-カバレッジ曲線を出す。合否には使わない | `[MVP]` | 3.4 |

### 評価設計

| ID | 判断 | タグ | 根拠 |
|---|---|---|---|
| D20 | データセットを`fit` / `calibration` / `test`に分け、グループ単位のハッシュで割り当てる。`test`を開けた回数を記録する。ラベルは実行記録と別に置く | `[Bootstrap]` | 3.6 |
| D21 | 最小の評価ハーネスは、記録とラベルとポリシーから混同行列とWilson区間を出すだけのもの。APIを呼ばない | `[Bootstrap]` | 仮説1(Pure Gate) |
| D22 | 成功基準と解析方法を、`test`を開ける前にADRとして書く。主仮説は1つ: 誤検出率を同じ上限にそろえたときの検出率の差(対応のあるクラスタ･ブートストラップの95%区間が0を含まない)。McNemarの正確検定を併記する | `[MVP]`(ADRの枠は`[Bootstrap]`) | 3.6。K9 K10 |
| D23 | `jev-lint`を同じ`test`で実行する。出荷時のカットオフと、同じ`calibration`での再調整の両方 | `[MVP]` | K9 |
| D24 | 初期マイルストーン(コメント品質)の規模の目標: ルール群をまとめて欠陥200件以上、実コードの正常例1,000件以上(誤検出率の95%上限0.3%)。3,000件(同0.1%)は後 | 前者は`[MVP]`、後者は`[Post-MVP]` | 3.6の表 |
| D25 | 実コードでの適合率は、フラグの付いた対象を全件ラベル付けして測る。再現率は注入した欠陥と、フラグの付かなかった対象の抜き取りで測る | `[MVP]` | K8。R13 |
| D26 | 評価データセットでは全対象にSystem 2を実行して記録する(System 2ができた時点から) | `[MVP]` | K12。3.5 |
| D27 | 記録スキーマに、エスカレートの理由と傾向スコアの項目を最初から置く(初期値は｢帯域｣と1.0)。本番での監査抽出そのものは後 | 項目は`[Bootstrap]`、抽出は`[Post-MVP]` | 3.5。後から足すと過去の記録が使えなくなる |
| D28 | Replayは、System 2の結果が無い対象を｢結果なし｣として返し、指標を上下限で報告する。足りない件数と費用の見積もりを出す | `[MVP]` | K12。仮説3(未判定の分離) |
| D29 | 回帰によるSystem 2結果の補完 | `[Non-Goal]` | 3.5 |
| D30 | System 2を安いラベル付け役に使い、少数の人手ラベルと合わせる推定(R15) | `[Post-MVP]` | ラベル付けの工数が制約になった時点で検討 |
| D31 | Dogfoodingの結果は評価の証拠に数えない | `[Non-Goal]` | ブリーフの仮説5。J3の自己評価は｢a self-assessment, not a measurement against labels｣ |

### ブリーフの仮説への異論

- **設計判断**: ｢Gemini Decision 1を第一級｣は、費用の面では裏づけられた。品質の面では根拠が無い。コードでの実測があるのはJevとClefだけで、Geminiは0.01〜0.99の切り詰めと版の非返却という固有の弱点を持つ。S1の結果次第で、第一級をJev(直かOpenRouter経由)に替える余地を残すべきである。
- **設計判断**: ｢3値分類をモデルとGateのどちらの責務にするか｣は、Gateに置くべきである。モデルに3値を答えさせると、Record/Replayでしきい値を動かせなくなり、仮説1と両立しない。
- **設計判断**: ｢記録のリプレイだけでしきい値調整･モデル間比較ができる｣は、条件つきでしか成り立たない。帯域を狭める調整はできる。広げる調整、質問文の変更、モデル間比較は新しい実行が要る。Replayの結果型に｢記録が足りない｣を入れることが、この仮説を守る条件になる。

---

## 5. 未検証事項

Phase 1の前にNeonが最小スパイクで確かめる項目。優先度順。

### 最優先

**S1. Gemini Decision 1はコードの品質判定に使えるか。**
`jev-lint`のコメント系ルールのフィクスチャ(MIT)を`POST /v1beta/decisions`に`noul`で流す。同じ質問文で`jev-1.14.0`(TypeSafe直かOpenRouter)にも流す。各3回。見るもの:

- ルールごとのAUROCと、欠陥と正常の分離
- 0.01と0.99に張り付く対象の割合と、その塊の誤り率(K5)
- 同一要求の実行間の幅(K4)
- 日本からのレイテンシのp50とp95
- セキュリティ寄りのコードでHTTP 400の安全性ブロックが出るか(K14)

これがD1の成否を決める。費用は数十セントで済む。

**S2. クレジットは実際にDecision 1の利用を相殺するか。**
AI Studioでクレジットを受け取り、有料キーで数回呼び、Cloud Billingのレポートでプロモーションクレジットからの差し引きを確かめる。合わせて次を見る。

- プロジェクトがTier 1になっているか
- Spendページの月間上限が効くか
- APIのレスポンスやヘッダから無料枠か有料枠かを判別できるか(D9)

**S3. stateの同居と質問の同居はスコアを動かすか。**
同じ対象を、(a)単独のstate、(b)ファイル全体の中、(c)質問1問だけ、(d)質問50問と同居、の4条件で判定し、スコアの差を実行間の幅と比べる。GeminiとJevの両方で。D15(対象ごとのstate)と記録スキーマの較正キーの粒度がこれで決まる。

### 次点

**S4. モデルの版を追えるか。**
Geminiのレスポンスヘッダに版やビルドの手がかりがあるか。OpenRouter経由の`google/gemini-decision-1`は`model`にビルド日付を返すか。

**S5. Windowsでローカルが動くか。**
`winget install llama.cpp`の後、`llama serve -hf ggml-org/Clef-Flash-GGUF:Q4_K_M`を起動し、`/v1/systemone`を叩く。見るもの: 手元のGPUでのレイテンシ、同一要求の決定性、ホスト版Clef-flashとのスコアの差(量子化の影響)。`LiquidAI/d1-3B`のライセンス`lfm1.0`の本文(商用条件)も読む。

**S6. コンテキスト超過時の挙動。**
各バックエンドに上限を超えるstateを送り、エラーか黙った切り詰めかを確かめる。クライアント側のトークン見積もりと`usage`の入力トークン数のずれも測る(D10)。

**S7. TypeSafeに今すぐ登録できるか。**
待機の有無、コンソールのレート制限の実数。登録できなければOpenRouter経由をJevの経路とし、`usage.cost`の単位(creditsかUSDか)を実際のレスポンスで確かめる。

**S8. 基準線の再現と検出力の見積もり。**
`jev-lint replay docs/data/self-lint-2026-09-20.json`がAPIキーなしで表を再現するか(J6がそう書く)。得られた生のスコア分布から、`cerno`と`jev-lint`の不一致率を仮定し、D24の規模が足りるかを計算し直す。

### 低優先

- S9. Geminiの429の形式と`Retry-After`の有無。10分$10の消費上限に当たったときの応答。
- S10. `jev-lint`のフィクスチャがMITの対象に含まれるか(`LICENSE`はデータに触れていない。`licenses/`と`THIRD_PARTY_NOTICES.md`は未読)。Research 02と突き合わせる。
- S11. OpenRouterのBYOKでGoogleのキーを使うと、Decisions APIの課金がGoogle側(クレジット)に付くか。
- S12. Workers AIのBatch APIがClefに対応するか。
- S13. 要約由来の数値(B1 B2 B3の表、G2の末尾)を、設計の根拠にするものだけ原文で確かめる。
- S14. Vertex AIでのDecision 1の提供状況を、Google Cloudのリリースノートで確かめる(G8は二次情報)。

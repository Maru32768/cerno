# GLOSSARY.md

`cerno`ドメインの正本用語集。型名･JSONキー･ドキュメントは本書の正本語に揃える。

## 正本用語

| 用語 | 定義 |
|---|---|
| **Observation(観測)** | 課金･推論によってSystem 1モデルから得た生の応答(`Score` ppm等)。Gateの評価入力であり、判定そのものではない |
| **Judgment(品質判定)** | Pure Gateが出力する3値: `Flag`(ルール述語が成立) / `Pass`(不成立) / `Escalate`(確信不足またはリスク特徴による保護)。改善アクション(削除･修正等)とは分離される |
| **Severity(重大度)** | ルール違反の影響度。`Judgment`(確信度)とは直交し、System 2で判断不能(`Unresolved`)となった際の停止要否等を決める |
| **Cause(未判定原因)** | 品質判定に至らなかった原因の3分類: `Transient`(一時的な外部/環境障害) / `Unjudgeable`(同一入力で再現する判定不能: 秘密疑い･解析不能･安全フィルタ拒否等) / `Defect`(`cerno`自身のバグ･panic･不変条件破綻) |
| **GateBand** | モデルの`ScoreRange`(例: Gemini `0.01..=0.99`)とゆらぎ幅(`PpmDelta`)に対して起動時に到達可能性を検証済みのしきい値帯 |
| **ReviewPacket(盲検精査パケット)** | 白紙コンテキストの独立サブエージェント(System 2)へ渡す精査入力。初回判定のバイアスを防ぐため、System 1のスコア･判定･しきい値･実装者の推論や異議理由を構造上含まない |
| **ResolutionRecord(解決記録)** | 独立サブエージェントまたは人間が確定した解決(`Confirmed` / `Dismissed` / `Unresolved`)と根拠の記録。対象･関連文脈･ルールの前提digestが変わると自動的に無効化される |
| **Authority** | リポジトリ外のユーザー設定(またはCI信頼環境)が定義する送信許可･ローカル/外部信頼境界･予算上限。リポジトリ設定やCLI引数からは縮小(`narrowed_by`)しかできない |
| **EvalRecord(評価記録)** | `cerno-eval`が管理するオフラインReplay･較正専用の観測記録。日常のSystem 1実行から独立する |
| **CommentTally / CaseTally** | 全コメント列挙から除外･未紐づけ･選択を数える第1段会計と、選択×適用ルールから全終端状態を数える第2段会計 |

## `_Avoid_`語彙(使わない言葉)

| 避ける語 | 理由 | 代わりに使う語 |
|---|---|---|
| `Verdict` | モデルの生スコアとGate出力の双方を指して曖昧になるため | `Observation`(生値) / `Judgment`(Gate出力) |
| `KILL` / `KEEP` | コメント削除固有の動詞であり、他品質ドメインやMutation Testing(`Killed`=良)と意味が衝突するため | `Flag` / `Pass` / `Escalate`(改善案はドメイン側メタデータ) |
| `cerno-core` | crates.ioに第三者の同名同領域クレート(`cebor/cerno`)が存在するため | `cerno-kernel` |
| ランタイム`Cache` | MVPでは日常System 1の永続キャッシュを持たず、評価用Recordや解決記録と混同しやすいため | `EvalRecord`(評価用) / `ResolutionRecord`(解決記録) |

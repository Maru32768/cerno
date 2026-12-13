# エージェント連携･`jigu`ゲート･CI統合ガイド

`cerno`を日常のコーディングエージェント環境、決定論ゲート(`jigu`)、Gitフック、およびGitHub Code Scanning(SARIF 2.1.0)へ組み込むための運用手順をまとめる。

## 1. 白紙コンテキストSystem 2サブエージェント連携(O3)

`cerno check`自身はSystem 2(LLM推論ループ)を内蔵せず、不確実帯(`Escalate`)や代替精査が必要な`Unjudgeable`対象を構造的に盲検な`ReviewPacket` JSON配列として出力する。呼び出し側のコーディングエージェントは、以下の4段で独立レビューと解決記録の書き戻しを行う。

### 手順

1. **System 1検査と盲検パケット出力**(`cerno check`はワークツリーへ一切書かない):
   ```bash
   cerno check --base HEAD --format json \
     --output /tmp/cerno-report.json \
     --blind-packets /tmp/blind-packets.json
   ```
2. **白紙サブエージェントの起動**:
   - 実装担当の会話履歴、System 1スコア･判定(`Flag`/`Pass`/`Escalate`)、しきい値、実装者の異議理由は**一切渡さない**。
   - `/tmp/blind-packets.json`の該当パケットと対象リポジトリの読取権限だけを渡す。
3. **解決の記録(`cerno resolve`)**:
   - 白紙サブエージェントがコードの実挙動を根拠に結論を出したら、`.cerno/resolutions.jsonl`へ記録する。
   - `--reviewer`は`independent-agent`または`human`のみ受理し、`implementer`はCLI引数レベルおよびデシリアライズ層の両方で拒絶する(終了コード2)。
   ```bash
   cerno resolve \
     --from-packet /tmp/blind-packets.json \
     --packet-index 0 \
     --kind dismissed \
     --reviewer independent-agent \
     --rationale "retry_n loops up to max_attempts inclusive; comment matches code." \
     --evidence src/retry.rs:12
   ```
4. **再検査**:
   - 同じ`premise_digest`に対する解決が`.cerno/resolutions.jsonl`に記録されていれば、次回の`cerno check`は`Resolved(Dismissed|Confirmed|Unresolved)`として即座に確定する。
   - コメント･対象コード･周囲文脈･ルールのいずれかが1バイトでも変われば`premise_digest`が変化し、自動的に再検査へ戻る。

### 白紙サブエージェント用プロンプト雛形

```text
あなたは独立した白紙コンテキストのコードレビュー担当です。
以下のReviewPacket JSONに書かれた`rule_question`と`criteria`のみを基準に、リポジトリ内の対象ファイルと関連実装を直接読んで判定してください。

- 結論は`confirmed`(ルール違反あり)、`dismissed`(問題なし)、`unresolved`(外部仕様が不明で人間判断が必要)の3択とする。
- 根拠として確認したファイルパスと行番号を必ず挙げる。
- 結論が確定したら、以下のコマンドで解決を記録する:
  cerno resolve --from-packet <PACKET_PATH> --packet-index <INDEX> --kind <confirmed|dismissed|unresolved> --reviewer independent-agent --rationale "<根拠の要約>" --evidence <path:line>
```

## 2. `jigu`決定論ゲートとの統合

`cerno`は終了コード3を環境起因の一時障害(`Transient`: オフライン･レート制限･認証拒否･予算上限･期限超過)専用に予約し、stderrは`DiagCode`由来の定型文のみを出力する。そのため`jigu`の`"envBlockedExitCodes": [3]`と組み合わせることで、環境障害(`ENV_BLOCKED`)と指摘(`TEST_FAILED`)と内部欠陥(`Exit 4`)を誤分類なく分離できる。

### `.jigu/gates.json`設定例

```json
{
  "default_gates": [
    {
      "name": "cerno",
      "cmd": [
        "cerno",
        "check",
        "--base",
        "{base_sha}",
        "--format",
        "json",
        "--output",
        "{artifacts_dir}/cerno.json",
        "--blind-packets",
        "{artifacts_dir}/blind-packets.json"
      ],
      "envBlockedExitCodes": [3]
    }
  ],
  "protected_acceptance_tests": [
    "cerno.toml",
    ".cerno/**"
  ]
}
```

- `cerno.toml`と`.cerno/**`を`protected_acceptance_tests`に含めることで、ルール縮小設定や解決台帳の無断改変を`jigu`側で検知できる。
- ライブ実行時の送信権限は必ずリポジトリ外の`~/.config/cerno/authority.toml`に置き、APIキーは環境変数(`op-run`等)で注入する。

## 3. Git `pre-commit`フック用2行シム(D-31)

`--staged`はGit indexのblobのみを読み取り、未ステージのワークツリー編集を混ぜない。`pre-commit`では終了コード1(指摘)･2(設定不正)でコミットを止め、終了コード3(オフライン/一時障害)･4(内部障害)は警告して作業を塞がない運用を基本とする。

```sh
#!/usr/bin/env sh
cerno check --staged --format human
status=$?; if [ "$status" -eq 1 ] || [ "$status" -eq 2 ]; then exit "$status"; fi
```

## 4. GitHub ActionsとSARIF 2.1.0アップロード

`cerno check --format sarif`は、コメント自体が未変更で直下コードのみ変更された陳腐化ケース(L2)について、PR変更行を主位置(`locations[0]`)、コメント本体を関連位置(`relatedLocations[0]`)へ配置する。`Pass`および`Resolved(Dismissed)`は出力せず、`Escalate`はGitHub Code Scanningが確実に表示する`level: "note"`(既定`kind: "fail"`、`properties.cernoOutcome: "Escalate"`)で出力する。

```yaml
- name: Run cerno check (SARIF)
  id: cerno
  continue-on-error: true
  run: |
    cerno check --base "${{ github.event.pull_request.base.sha }}" \
      --format sarif \
      --output cerno.sarif

- name: Upload SARIF to GitHub Code Scanning
  if: always() && hashFiles('cerno.sarif') != ''
  uses: github/codeql-action/upload-sarif@v3
  with:
    sarif_file: cerno.sarif
    category: cerno

- name: Enforce cerno exit code
  if: steps.cerno.outcome != 'success'
  run: exit 1
```

## 5. オフライン評価ゲート(T2)と32件カナリア(`drift`)

- **T2網羅率100%ゲート**(APIキー不要･毎PR実行):
  ```bash
  mise run eval-anchoring
  mise run eval-t2
  ```
  組み込みルールの質問文や基準を変更すると`request_digest`が変化して網羅率が100%未満になり、再較正が必要であることを自動検出する。
- **32件カナリアドリフト検査**(Gemini等の版非返却モデルの静かな更新検知):
  ```bash
  # オフライン比較
  cargo run -p cerno-eval -- drift \
    --baseline eval/canary/v1/gemini-decision-1.baseline.records.jsonl \
    --candidate <candidate.records.jsonl> \
    --manifest eval/calibration/v1/calibration.json

  # 実APIカナリア実行(リポジトリ外authority.toml + 明示許可フラグ必須)
  op-run cerno -- cargo run -p cerno-eval -- drift \
    --baseline eval/canary/v1/gemini-decision-1.baseline.records.jsonl \
    --canary eval/canary/v1/canary.jsonl \
    --manifest eval/calibration/v1/calibration.json \
    --authority-config ~/.config/cerno/authority.toml \
    --provider gemini --model gemini-decision-1 \
    --allow-live-egress --paid-tier-confirmed
  ```

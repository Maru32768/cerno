# Research 04: Rust設計･`lattice`規約翻訳･テスト/CI/CD･性能･信頼性･セキュリティ

調査日は2026-12-12。担当範囲は`PROMPT.md` §4の1〜7と9の一部。

## 読み方

各項目の先頭に、根拠の種類を書く。

| ラベル | 意味 |
|---|---|
| `[事実]` | 出典(ファイルパスかURL)で確かめた |
| `[実測]` | この調査のスパイクで計測した(§1.3)。1台での計測で、他の環境には一般化していない |
| `[仮説]` | 根拠はあるが、確かめていない見立て |
| `[設計判断]` | 事実と制約から導いた提案。Phase 1で覆してよい |
| `[未検証]` | 確かめていない。§5に集めた |

時制タグは`[Bootstrap]`、`[MVP]`、`[Post-MVP]`、`[Non-Goal]`の4つ。項目の番号は、L(`lattice`)、K(クレート)、M(実測)、X(外部仕様)、C(制約)、D(適用判断)、U(未検証)で始まる。

§3の比較表のうち、番号を引いていないセルは筆者の既存の知識によるもので、この調査では確かめ直していない。`[仮説]`として読む。

計測した環境は、Windows 11 Home 10.0.26200、AMD Ryzen 9 5900XT、システムドライブはSSD、Microsoft Defenderのリアルタイム保護は有効、rustc 1.99.1(2026-10-13)、git 2.53.0.windows.2、mise 2026.11.0。

## 0. 先に結論

1. **｢5〜20ms｣は、Windowsでは定義を変えないと成立しない。** 何もしないRustバイナリの起動だけで、呼び出し側から見てp50で約14msかかる(M1)。gitのサブプロセスを1回呼ぶと、さらに30〜60ms増える。hookがGit for Windowsの`sh`を経由して起動される場合は、それだけで約57〜77msかかる(M7)。目標は｢`cerno`のプロセス内の滞在時間｣と｢呼び出し側の壁時計｣に分けて決める(D-P1)。
2. **複数プロセスの同時実行は例外ではなく定常である。** 並列エージェントがworktreeごとにhookを起動するためで、ストアの選定はこの制約で決まる。SQLite(WAL)は8プロセスの同時書き込みでエラーが0件だった。redbは既定のモードだと8プロセス中7つが開けない。複数プロセス書き込みのモードは2026-11-05に入ったばかりである(M4、X1)。ローカルのストアはSQLite、評価用の交換形式はJSONLに分けるのがよい(D-S1)。
3. **同期(スレッド+`ureq`)をMVPの既定にする。** tokioのランタイム生成は約0.1msで、起動時間は論点にならない(M2)。差が出るのは依存の数(28対130)、バイナリのサイズ(2.9MB対4.2MB)、エージェントが書くコードの誤りやすさである。Coreを純粋に保てば、後から非同期へ移す範囲はシェルに収まる(D-A1)。
4. **crateの境界だけが、コンパイラの強制する依存方向である。** `cerno-core`(純粋)と`cerno`(IO)に分け、`cerno-core`専用の`clippy.toml`でファイル･時計･環境変数･プロセス･ネットワークを禁止する。この構成が実際に効くことをローカルで確かめた(M5)。
5. **｢未判定をKEEPと混同しない｣は、lintと型で機械的に強制できる。** `wildcard_enum_match_arm`、`exit`、`print_stdout`、`iter_over_hash_type`、`unused_must_use`はrustc/clippy 1.99.1で意図どおりに発火する(M5)。Edition 2024では`std::env::set_var`が`unsafe`で、`unsafe_code = "forbid"`と合わせると環境変数を値として注入する設計になる。
6. **`lattice`の規約のうち、Bootstrapで要るのは設定ファイルが中心で、文書の儀式は公開準備まで送れる。** `mise.toml`の7タスクはすべてNodeを呼ぶので、純Rustでは`lint`と`test`の2つになる。版の同期スクリプトは`[workspace.package]`で不要になる(§3.1)。
7. **評価は3層に分ける。** Software Test、Replay Evaluation(記録だけで指標を再計算する。各PRで無料)、Live Evaluation(有料。手動承認)である。記録に無いfingerprintが出たPRだけが有料評価を要る、という決定論の門にできる(D-T4)。
8. **信頼境界の要点は4つある。** 送信候補をgitの追跡ファイルに限る。リポジトリ内の設定には権限を拡大させない。APIキーの送信先のホストを固定する。キャッシュには既定で入力の本文を保存しない(§3.12)。

## 1. 検証済み事実と出典

### 1.1. `lattice`の実査

対象は`C:\Users\maru3\IdeaProjects\lattice`のcommit `48788e4`(2026-12-12)。以下はすべて`[事実]`で、パスはこのリポジトリからの相対パス。

| # | ファイル | 中身 |
|---|---|---|
| L1 | `Cargo.toml` | `resolver = "3"`、メンバー4つ(`crates/lattice-core`、`lattice-server`、`lattice-cli`、`src-tauri`)。`[workspace.package]`は`version`だけ。`[workspace.lints.rust] unsafe_code = "warn"`。clippyは`allow_attributes_without_reason`、`dbg_macro`、`todo`、`unchecked_time_subtraction`、`undocumented_unsafe_blocks`、`unimplemented`、`unwrap_used`の7件が`warn`で、CIが`-D warnings`で落とす |
| L2 | `Cargo.toml`の`[profile.release]` | `codegen-units = 1`、`lto = true`、`opt-level = 3`、`strip = true`、`panic = "unwind"`。unwindの理由はコメントにあり、PDF抽出のpanicを捕まえて取り込みエラーにするため |
| L3 | `crates/*/Cargo.toml` | 各crateは`edition = "2024"`、`license = "MIT"`、`[lints] workspace = true` |
| L4 | `rustfmt.toml` | `max_width = 160`、`use_small_heuristics = "Max"`、`single_line_if_else_max_width = 0`、`single_line_let_else_max_width = 0`。160桁の理由は｢既存のコードの長い行に合わせ、整形で動く量を減らす｣とコメントにある |
| L5 | `clippy.toml` | `allow-unwrap-in-tests`、`allow-expect-in-tests`、`allow-indexing-slicing-in-tests`、`allow-panic-in-tests`がすべて`true` |
| L6 | `mise.toml` | `node = "26"`、`rust = "1.99.1"`。タスクは`pdfium`、`dev`、`lint`、`test`、`bindings`、`e2e`、`licenses`の7つで、7つとも`node`か`npm`を呼ぶ |
| L7 | `mise.lock` | `lockfile_version = 3`。nodeはプラットフォームごとのURLとchecksumを持ち、rustは版だけを持つ |
| L8 | `.gitattributes`、`.git-blame-ignore-revs` | 前者は`* text=auto eol=lf`の1行。後者は機械的な整形のcommitを3件挙げる |
| L9 | `.github/workflows/ci.yml`(97行) | `windows-latest`だけで走る。`permissions: contents: read`、`concurrency`で同じrefの古い実行を取り消す、`timeout-minutes: 75`、`actions/checkout@v7`(`fetch-depth: 0`。文書の対の検査がベースのcommitと比べるため)、`jdx/mise-action@v5`、`Swatinem/rust-cache@v2`。順にrustfmt、clippy、bindings、Rustテスト、フロントエンド、文書の対、E2E |
| L10 | `.github/workflows/dependency-audit.yml`(41行) | 毎週月曜00:00 UTCと手動。`ubuntu-latest`で`cargo-audit`(`taiki-e/install-action@v2`)と`npm audit` |
| L11 | `.github/workflows/release.yml`(99行) | `v*`タグのpushで走る。同じcommitのCIの成功を最長45分待つ。`scripts/release.ts`で版･リリースノート･署名の前提を確かめ、`cargo-about`で依存のライセンス一覧を作り直し、draftのリリースを作る |
| L12 | `.github/workflows/release-check.yml`(121行) | アップロード済みの成果物を取得して検査し(`scripts/verify-release.ts`)、きれいなランナーで起動･CLI実行･アンインストールまで確かめる。リリースは変更しない |
| L13 | `docs/release.md`(188行、英語) | 版は4ファイルにあり`scripts/version.ts`が同期する。`CHANGELOG.md`はKeep a Changelog形式。手順はタグ→ワークフロー→リリース検査→実機検査→draftの公開。｢公開済みのタグとバイナリを黙って差し替えない｣ |
| L14 | `docs/release.md` | 実行ファイルはMicrosoft Visual C++ランタイムを要る(同梱するONNX Runtimeが動的なC++ランタイムを使うため)。｢Windows 11はこの前提があることを保証しない｣ |
| L15 | `docs/development.md`(167行、英語) | Requirements、Setup、Checks、Conventions、Building、Project layout、Design notes |
| L16 | `docs/design-review.md`と`docs/design-review/` | 前者は53行の索引で、後者に番号つきの45ファイル(00〜44)がある。節は機能と時系列の順に番号がつき、日付つきのフィードバック対応(27〜29)や｢実装済み｣の印が混ざる |
| L17 | `docs/roadmap.md`(307行、日本語) | `F1`、`G51`のようなIDと状態(済、進行中、次、後、将来、検討)の表。`CLAUDE.md`は、コメントがこのIDと設計レビューの節番号を引くと書く |
| L18 | `README.md`と`README.ja.md`(各72行)、`CHANGELOG*.md`、`docs/guide*.md`(各1,269行) | 行単位で対応する対。`scripts/doc-pairs.ts`が、行の形(見出しの深さ、箇条書き、表の列数、コードスパン、リンクの数)と、ベースからの変更行が両方にあることを検査する。commitメッセージの`[one-language]`で後者を飛ばせる。ベースが取れないときは警告して後者を飛ばす |
| L19 | `scripts/about.toml`、`THIRD_PARTY_LICENSES`、`THIRD_PARTY_NOTICES.md` | `cargo-about`の許可ライセンスは16種(MIT、Apache-2.0、BSD系、ISC、Zlib、MPL-2.0、Unicode-3.0など)。対象は`x86_64-pc-windows-msvc`だけ。生成物は579,231バイト。NOTICESは手書きで、改変して取り込んだコード(Mazelingo、MIT)と同梱フォント(OFL)を記す |
| L20 | `renovate.json` | `config:recommended`、月曜9時前(Asia/Tokyo)、`minimumReleaseAge: "3 days"`、`osvVulnerabilityAlerts`、`lockFileMaintenance`。脆弱性の更新は随時で待ち時間0日。非majorをマネージャ(npm、cargo、github-actions、terraform、mise)ごとにまとめる。majorとcargoの破壊的更新はDependency Dashboardの承認待ち |
| L21 | `CLAUDE.md`(10,555バイト) | Commands、Architecture、Conventionsの構成。Untrusted contentの規約がある。LLMプロバイダにはファイル･コマンド･ネットワークに届くツールを渡さず、CLIアダプタはツール･MCP･設定を無効にして空のディレクトリで走らせる。Codexは消せないツールが残るので読み取り専用のサンドボックスを保ち、インストール済みCLIのツール一覧をテストで照合する |
| L22 | `crates/lattice-core/src/llm.rs:21` | `LlmError`は`Unavailable`、`Failed`、`Malformed`、`Declined`(拒否、安全フィルタ、HTTP 400)、`RateLimited(Duration)`の5種 |
| L23 | `crates/lattice-core/Cargo.toml`、`crates/lattice-cli/Cargo.toml` | `rusqlite 0.40.2`(`bundled`)、`reqwest 0.13.5`(`native-tls`)、`tokio 1.53.3`、`thiserror 2.0.21`、`clap 4.6.1`(`default-features = false`)。Windows向けに`windows-sys`の`Win32_System_JobObjects` |
| L24 | `crates/lattice-cli/tests/cli.rs` | CLIのテストは`Command::new(env!("CARGO_BIN_EXE_lattice-cli"))`を直接使う。どの`Cargo.toml`にも`proptest`、`insta`、HTTPモックは無い |
| L25 | `crates/lattice-core/examples/summary_eval.rs`、`docs/development.md`の｢Summary quality｣ | 評価ハーネスは`examples/`にあり、アプリと同じリクエストを送る。各LLMの段は済んだケースを飛ばし、失敗を記録し、1ケースごとに保存する。評価用のディレクトリは著作物を含むのでリポジトリの外に置く。judgeは要約と別のモデル系列にする。同じ版を2回走らせてノイズを見る |
| L26 | `docs/audits/reliability-audit.md`(2026-11-03) | 重要度｢高｣の定義に｢有料のLLM呼び出しを繰り返し無駄にする｣を含む。再現テストに`a_second_process_does_not_rerun_a_job_another_one_is_running`、`a_cli_call_in_flight_does_not_outlive_the_app`(Windows専用)、`a_failed_backup_leaves_no_copy_with_api_keys`がある。再現テストは`#[ignore]`つきで足し、直したら外して回帰テストにする |
| L27 | `scripts/harness-guards.ts` | 冒頭に｢繰り返したレビュー指摘から昇格したTier 0の構造ガード｣とある |

### 1.2. クレートとツールの現況

`[事実]` crates.ioのAPI(`https://crates.io/api/v1/crates/<名前>`)から2026-12-12に取得した。

| # | クレート | 最新版 | 公開日 | MSRV | ライセンス |
|---|---|---|---|---|---|
| K1 | `clap` | 4.6.10 | 2026-11-24 | 1.85 | MIT OR Apache-2.0 |
| K2 | `lexopt` / `bpaf` | 0.3.2 / 0.9.29 | 2026-02-28 / 2026-11-12 | なし / 1.68 | MIT / MIT OR Apache-2.0 |
| K3 | `tokio` | 1.54.2 | 2026-12-11 | 1.85 | MIT |
| K4 | `ureq` | 3.6.0 | 2026-12-05 | 1.85 | MIT OR Apache-2.0 |
| K5 | `reqwest` | 0.13.5 | 2026-09-08 | 1.85 | MIT OR Apache-2.0 |
| K6 | `redb` | 5.0.1 | 2026-12-02 | 1.90 | MIT OR Apache-2.0 |
| K7 | `rusqlite` | 0.44.0 | 2026-12-10 | 1.89 | MIT |
| K8 | `thiserror` / `anyhow` | 2.0.21 / 1.0.105 | 2026-09-23 / 2026-11-23 | 1.77 / 1.68 | MIT OR Apache-2.0 |
| K9 | `proptest` | 1.12.0 | 2026-10-10 | 1.88 | MIT OR Apache-2.0 |
| K10 | `insta` / `insta-cmd` / `cargo-insta` | 1.49.0 / 0.7.0 / 1.49.0 | 2026-10-03 / 2026-06-14 / 2026-10-03 | 1.66 / 1.68 / — | Apache-2.0 |
| K11 | `assert_cmd` / `trycmd` | 2.2.2 / 1.2.1 | 2026-05-11 / 2026-07-21 | 1.85 | MIT OR Apache-2.0 |
| K12 | `wiremock` / `httpmock` / `mockito` | 0.6.5 / 0.9.0 / 1.7.2 | 2025-08-24 / 2026-10-20 / 2026-02-02 | なし / 1.88 / 1.70 | MIT系 |
| K13 | `cargo-nextest` | 0.9.152 | 2026-11-13 | 1.91 | Apache-2.0 OR MIT |
| K14 | `cargo-deny` / `cargo-audit` / `cargo-about` | 0.22.3 / 0.23.0 / 0.9.3 | 2026-12-03 / 2026-11-10 / 2026-10-26 | 1.95 / 1.88 / 1.88 | MIT OR Apache-2.0 |
| K15 | `cargo-dist` | 0.34.0 | 2026-11-02 | 1.74 | MIT OR Apache-2.0 |
| K16 | `cargo-auditable` / `cargo-cyclonedx` | 0.7.8 / 0.5.10 | 2026-11-25 / 2026-11-06 | なし / 1.86 | MIT OR Apache-2.0 / Apache-2.0 |
| K17 | `gix` | 0.91.0 | 2026-11-22 | 1.95 | MIT OR Apache-2.0 |
| K18 | `process-wrap` | 11.1.0 | 2026-12-09 | 1.88 | Apache-2.0 OR MIT |
| K19 | `aws-lc-rs` / `ring` | 1.20.0 / 0.17.14 | 2026-12-12 / 2025-03-11 | 1.71 / 1.66 | ISC系 / Apache-2.0 AND ISC |
| K20 | `hyperfine` / `criterion` / `divan` | 2.0.0 / 0.8.2 / 0.1.21 | 2026-10-07 / 2026-02-04 / 2025-04-10 | — / 1.86 / 1.80 | — |

- K21 `[事実]` `ureq 3.6.0`の既定のfeatureは`rustls`(`aws-lc-rs`と`webpki-roots`)と`gzip`。`native-tls`、`platform-verifier`、`win-system-proxy`はオプション。READMEは`ALL_PROXY`、`HTTPS_PROXY`の順に環境変数からプロキシを読むと書き、タイムアウトを`timeout_global`、`timeout_per_call`、`timeout_connect`、`timeout_recv_response`に分ける。出典は`cargo info ureq@3.6.0`と`ureq-3.6.0/README.md`。
- K22 `[事実]` `reqwest 0.13.5`の既定のfeatureは`default-tls`(`rustls`で、`aws-lc-rs`と`rustls-platform-verifier`)、`charset`、`http2`、`system-proxy`。出典は`cargo info reqwest@0.13.5`。
- K23 `[事実]` `rusqlite 0.44.0`(`libsqlite3-sys 0.41.0`)の`bundled`が同梱するSQLiteは3.55.0。出典は`libsqlite3-sys-0.41.0/sqlite3/sqlite3.h`の`SQLITE_VERSION`。
- K24 `[事実]`最新の安定版Rustは1.100.1(2026-11-25)。この機械とlatticeが固定しているのは1.99.1(2026-10-13)。出典は`rustup check`。
- K25 `[事実]` crates.ioに`cerno`は無い。`cerno-core`は他者が公開している(0.1.4、2026-09-30、説明は｢The cerno engine: noul, choice and score from one token's logprobs｣、リポジトリは`https://github.com/cebor/cerno`)。`cerno-cli`は無い。

### 1.3. スパイク実測

`[実測]`方法は付録Aに書いた。リリースビルドの設定はL2と同じ(`codegen-units = 1`、`lto = true`、`opt-level = 3`、`strip = true`)で、ターゲットは`x86_64-pc-windows-msvc`。

**M1. プロセスの起動から終了までの壁時計**(Rustの親プロセスが`spawn`して終了を待つ。単位はms。git関連の対象はlatticeのリポジトリで、追跡ファイルは1,114個、`.git/index`は113,928バイト)

| 対象 | 回数 | min | p50 | p95 |
|---|---|---|---|---|
| 何もしない(`fn main() {}`) | 200 | 12.2 | 14.2 | 17.1 |
| `clap`(derive)で`check --staged`を解析 | 200 | 12.5 | 15.0 | 17.1 |
| tokioのcurrent_threadランタイムを作り`block_on` | 200 | 12.5 | 15.1 | 19.4 |
| tokioのmulti_threadランタイムを作り`block_on` | 200 | 15.1 | 16.8 | 19.0 |
| SQLiteを開いて1キーを読む(1万行、WAL) | 200 | 15.4 | 16.9 | 20.0 |
| SQLiteを開いて100キーを読む | 100 | 19.9 | 23.6 | 26.6 |
| redbを読み書きハンドル(既定)で開いて1キーを読む | 200 | 32.4 | 36.6 | 41.4 |
| redbを読み取り専用で開いて1キーを読む | 100 | 14.2 | 17.3 | 18.9 |
| redbを読み取り専用で開いて100キーを読む | 100 | 16.0 | 19.3 | 21.2 |
| ファイルを1個読む(`objects/<2桁>/<残り>`) | 200 | 12.5 | 13.9 | 17.5 |
| ファイルを100個読む | 100 | 22.2 | 25.6 | 28.8 |
| `gix`で開き、HEADのOID、index、HEADのtreeのOIDを読む | 200 | 24.6 | 26.9 | 30.1 |
| 子として`git rev-parse HEAD`を1回呼ぶ | 100 | 42.5 | 45.8 | 51.7 |
| 子として`git diff --cached --name-only -z`を1回呼ぶ | 100 | 54.3 | 66.3 | 82.2 |
| 子として`git status --porcelain=v2 -z`を1回呼ぶ | 100 | 68.2 | 74.9 | 93.0 |
| `git.exe --version`を直接起動 | 100 | 24.1 | 28.5 | 34.3 |

同じ｢何もしない｣でも、測った回によってp50が13.6〜16.9msの幅で動いた。差が2ms以内の行どうしは、優劣を言えない。

**M2. プロセス内の所要時間**(`Instant`で計測、3回の範囲)

| 操作 | 所要時間 |
|---|---|
| `clap`の解析 | 127〜291µs |
| tokioのcurrent_threadの生成と`block_on` | 73〜118µs |
| tokioのmulti_threadの生成(破棄を含む) | 1.06〜1.45ms(2.59〜2.81ms) |
| `ureq::Agent`の生成 / `reqwest::Client`の生成 | 26〜51µs / 189〜470µs |
| SQLiteを開き、文を準備して1キーを読む | 1.70〜2.89ms |
| 100キー: SQLite / redb(読み取り専用) / ファイル | 4.95〜5.19ms / 1.23〜1.71ms / 10.9〜11.1ms(初回は73.5ms) |
| `gix::open`とHEADのOID(`Options::isolated()`でも同じ) | 9.2〜11.1ms |
| gitのサブプロセス: `rev-parse HEAD` / `diff --cached` | 31.6〜37.5ms / 44.9〜53.6ms |

**M3. バイナリのサイズと依存**

| バイナリ | サイズ | 依存の数(`cargo tree -e normal`の重複を除いた行数。自身を含む) |
|---|---|---|
| 何もしない | 110KB | — |
| `clap` | 548KB | 13 |
| tokio(current_thread) | 343KB | 8 |
| redb | 1.08MB | 1 |
| `gix`(`default-features = false`、`index`と`sha1`) | 1.79MB | lockに125パッケージ |
| `rusqlite`(`bundled`) | 1.85MB | 9 |
| `ureq`(既定のTLS) | 2.88MB | 28 |
| tokioと`reqwest`(既定のTLS) | 4.22MB | 130 |

スパイク全体(lockに199パッケージ)のクリーンビルドは約1分40秒、`gix`のプローブは49秒かかった。

**M4. 8プロセスが同じ300キーを同時に書く**

| 方式 | エラー | プロセスあたりの所要時間 | 観察 |
|---|---|---|---|
| SQLite(WAL、`busy_timeout` 5秒、`synchronous = NORMAL`、1件ずつcommit) | 0 | 0.32〜0.81秒 | 行数は300で重複なし |
| redbの既定(`ExclusiveWriter`) | 開くときに7プロセスが失敗 | 1.1〜8.5秒 | エラーは`Database already open. Cannot acquire lock.`。5ms間隔で開き直すと、最後のプロセスは477回失敗した |
| redbの`MultiWriter` | 0 | 16.2〜16.4秒 | commitが直列になり、1件あたり約6.8ms |
| 一時ファイルを書いて`rename` | 0 | 1.25〜1.37秒 | 既存のファイルへの上書き(2回目)も0件。読み手が開いている最中の置き換えは試していない |
| JSONLに追記(1行を1回の`write_all`、fsyncなし) | 0 | 4.0〜4.4秒(8プロセス×4万行) | 32万行すべてが整形式で、行の混ざりは無かった |

**M5. lintと言語規則**(2クレートの検証用workspace、rustc/clippy 1.99.1)

- `[workspace.lints]`の`unsafe_code = "forbid"`のもとでは、`#[allow(unsafe_code)]`が`E0453`になる。
- Edition 2024では、`std::env::set_var`を`unsafe`なしで呼ぶと`E0133`になる。`forbid`と合わせると、テストを含めて環境変数を書き換えられない。
- `clippy::wildcard_enum_match_arm`、`print_stdout`、`print_stderr`、`exit`、`iter_over_hash_type`、`disallowed_methods`、`disallowed_types`は期待どおり警告した。`clippy::exit`は`fn main`の中の`process::exit`には出なかった。
- `crates/core/clippy.toml`に書いた`disallowed-methods`(`std::fs::read_to_string`、`std::time::SystemTime::now`、`std::env::var`)と`disallowed-types`(`std::process::Command`)は、そのcrateだけに効いた。隣のcrateの同じ呼び出しには出なかった。

**M6. ビルドとリンク**

- `ureq`と`reqwest`の既定(`aws-lc-rs`)は、NASMもCMakeも無いこの機械でビルドできた。`rustls 0.23.49`の`aws_lc_rs` featureが`aws-lc-rs/prebuilt-nasm`を有効にしている(`rustls-0.23.49/Cargo.toml`)。
- 既定のビルドは`VCRUNTIME140.dll`と`api-ms-win-crt-*.dll`をインポートする。`RUSTFLAGS="-C target-feature=+crt-static"`でビルドするとこのインポートが消え、何もしないバイナリは110KBから207KBになった。

**M7. Git for Windowsの`sh`を経由する起動**(100回、ms)

| 対象 | min | p50 | p95 |
|---|---|---|---|
| `C:\Program Files\Git\bin\sh.exe -c "exec noop.exe"` | 73.0 | 77.2 | 89.3 |
| `C:\Program Files\Git\usr\bin\sh.exe -c "exec noop.exe"` | 52.4 | 56.7 | 64.7 |
| `C:\Program Files\Git\usr\bin\sh.exe -c "exit 0"` | 36.6 | 38.8 | 44.1 |
| `noop.exe`を直接起動(同じ回) | 12.1 | 13.6 | 16.3 |

### 1.4. 外部仕様

- X1 `[事実]` redbの複数プロセス対応。3.0.0(2025-08-09)で読み取り専用の複数プロセスに対応した。4.5.0(2026-11-05)で`Builder::set_concurrency_mode()`と`ConcurrencyMode`(`ExclusiveWriter`が既定、`SingleWriter`、`MultiWriter`)が入った。4.6.0(2026-11-13)は複数プロセスのモードの不具合を8件直した。5.0.0(2026-11-18)は`Option<&str>`などの保存形式を互換性なく変えた。別の世代のロック規約のプロセスが開いていると`DatabaseError::LockProtocolMismatch`になる。出典は`redb-5.0.1/CHANGELOG.md`と`redb-5.0.1/src/db.rs`の`ConcurrencyMode`の文書。
- X2 `[事実]` SQLiteのWAL。｢データベースを使うプロセスはすべて同じホストに要る。WALはネットワークファイルシステムでは動かない｣。｢読み手は書き手を止めず、書き手は読み手を止めない｣が、まれに`SQLITE_BUSY`が返る場合がある。WAL-Resetバグは3.7.0から3.51.2にあり、3.51.3(2026-03-13)で直った。出典は<https://www.sqlite.org/wal.html>(2026-12-12取得)。K23の3.55.0は修正後である。
- X3 `[事実]` aws-lc-rsのWindowsの要件。`x86_64-pc-windows-msvc`はCコンパイラとNASMを要るが、NASMが無く、`prebuilt-nasm` featureか`AWS_LC_SYS_PREBUILT_NASM=1`があれば、同梱のオブジェクトを使う。CMakeはFIPSのビルドだけに要る。出典は<https://aws.github.io/aws-lc-rs/requirements/windows.html>。
- X4 `[事実]` mise。`github:owner/repo`のバックエンドは、アセットの名前からOS、CPU、Cライブラリを自動で選ぶ(`asset_pattern`で上書きできる)。GitHubが報告するdigestか同じリリースのchecksumファイルを確かめ、公開のGitHubではartifact attestationも確かめる。`rust`のオプションは`components`、`profile`、`targets`。`rust-toolchain.toml`は`idiomatic_version_file_enable_tools`に`rust`を足したときだけ読む。`cargo:`のバックエンドは、cargo-binstallが使えるとビルド済みのバイナリを取得し、Gitのソースは常に`cargo install --git`でビルドする。`mise.lock`は`[settings] lockfile = true`で作られ、URLとchecksumを記録する。出典は<https://mise.jdx.dev/dev-tools/backends/github.html>、<https://mise.jdx.dev/lang/rust.html>、<https://mise.jdx.dev/dev-tools/backends/cargo.html>、<https://mise.jdx.dev/dev-tools/mise-lock.html>。
- X5 `[事実]` cargo-dist(現在の名前は`dist`)。最新は0.34.0(2026-11-01)で、READMEに保守の終了や移管の告知は無い。設定は`dist-workspace.toml`か`dist.toml`の`[dist]`に書く。キーは`installers`(`shell`、`powershell`、`npm`、`homebrew`、`msi`)、`checksum`(既定は`sha256`)、`cargo-auditable`、`cargo-cyclonedx`、`github-attestations`。文書にあるターゲットは、Windows、macOS、Linux(gnuとmusl)のx86_64とaarch64の計8つ。出典は<https://axodotdev.github.io/cargo-dist/book/reference/config.html>と<https://github.com/axodotdev/cargo-dist/releases>。`github-attestations`の3キーとリリースノートの生成は、取得したページの要約に基づき、原文では確かめていない。
- X6 `[事実]` cargo-deny。`[bans]`の`deny`の各項目の`wrappers`は、｢挙げたcrateだけに、禁止したcrateへの直接の依存を許し、それ以外の依存を拒む｣。advisoriesの既定のデータベースはRustSec(`https://github.com/RustSec/advisory-db`)。`unmaintained`の既定は`workspace`、`yanked`の既定は`warn`。出典は<https://embarkstudios.github.io/cargo-deny/checks/bans/cfg.html>と<https://embarkstudios.github.io/cargo-deny/checks/advisories/cfg.html>。
- X7 `[事実]` GitHub Actionsの料金。privateリポジトリの標準ランナーの1分あたりの料金は、Linux 2コアが$0.006、Windows 2コアが$0.010、macOSが$0.062。GitHub Freeの無料枠は月$12相当。標準ランナーはpublicリポジトリでは無料で無制限。出典は<https://docs.github.com/en/billing/reference/actions-runner-pricing>と<https://docs.github.com/en/billing/concepts/product-billing/github-actions>。
- X8 `[事実]` GitHubのランナーのラベル。`windows-latest`はx64、`macos-latest`はarm64、`ubuntu-latest`はx64。arm64は`ubuntu-24.04-arm`と`windows-11-arm`、IntelのmacOSは`macos-15-intel`。出典は<https://docs.github.com/en/actions/reference/runners/github-hosted-runners>。
- X9 `[事実]` Actionsのキャッシュとsecrets。ワークフローは、現在のブランチと既定のブランチのキャッシュを復元できる。pull requestが作ったキャッシュはmerge ref用で、ベースのブランチやほかのpull requestからは復元できない。forkからの`pull_request`には`GITHUB_TOKEN`以外のsecretsが渡らず、`GITHUB_TOKEN`は読み取り専用になる。`pull_request_target`で信頼できないコードを走らせると、キャッシュの汚染や、書き込み権限とsecretsへの意図しないアクセスにつながる。出典は<https://docs.github.com/en/actions/reference/workflows-and-actions/dependency-caching>と<https://docs.github.com/en/actions/reference/workflows-and-actions/events-that-trigger-workflows>。
- X10 `[事実]` cargo-nextest。`slow-timeout = { period = "30s", terminate-after = 4 }`の形で、期間を超え続けたテストを終了させる。Windowsでは即時に終了させる。各テストを別のプロセスで走らせる。doctestは走らせない(この1点は取得したページの要約に基づく)。出典は<https://nexte.st/docs/features/slow-tests/>と<https://nexte.st/docs/design/why-process-per-test/>。
- X11 `[事実]` insta。`INSTA_UPDATE`の既定は`auto`で、CI(環境変数`CI`)では`no`、それ以外では新しいスナップショットを`.snap.new`に書く。redactionは値を固定の値に置き換え、filterは文字列の形のスナップショットに使う。出典は<https://insta.rs/docs/advanced/>、<https://insta.rs/docs/redactions/>、<https://insta.rs/docs/filters/>。
- X12 `[事実]` `process-wrap 11.1.0`は、WindowsではJob Object、UnixではプロセスグループとセッションのラッパーをAPIとして持ち、stdとtokioの両方に対応する。出典は<https://docs.rs/process-wrap/latest/process_wrap/>。
- X13 `[事実]` gitの`--no-optional-locks`は、環境変数`GIT_OPTIONAL_LOCKS`を`0`にするのと同じである。出典はインストール済みの文書`C:\Program Files\Git\mingw64\share\doc\git-doc\git.html`。
- X14 `[事実]` Prompt Injectionの定義と対策。間接的なPrompt Injectionは｢LLMが、Webサイトやファイルのような外部の入力を受け取るときに起きる｣。対策の見出しは、モデルの挙動の制約、出力形式の定義と検証、入出力のフィルタ、最小権限、高リスクの操作での人間の承認、外部コンテンツの分離と識別、敵対的テストの7つ。出典は<https://genai.owasp.org/llmrisk/llm01-prompt-injection/>(OWASP LLM01:2025)。
- X15 `[事実]`｢lethal trifecta｣は、非公開データへのアクセス、信頼できないコンテンツへの露出、データを盗むのに使える外部への通信の3つで、エージェントがこの3つを併せ持つと、攻撃者は非公開データを取得させて送らせることができる。出典は<https://simonwillison.net/2025/Jun/16/the-lethal-trifecta/>(2025-06-16)。設計による防御の例に｢Defeating Prompt Injections by Design｣(<https://arxiv.org/abs/2503.18813>、2025-03-24)がある。
- X16 `[事実]` Trojan Source(CVE-2021-42574、CVE-2021-42694)は、ソースファイルの文字の符号化を突いて脆弱性を仕込む。出典は<https://trojansource.codes/>。
- X17 `[事実]` `tj-actions/changed-files`は2025-03-14〜15に改竄され、23,000を超えるリポジトリに影響した(CVE-2025-30066)。出典は<https://github.com/advisories/GHSA-mrrh-fwg8-r2c3>。Renovateの`helpers:pinGitHubActionDigests`は、Actionをdigestで固定する。出典は<https://docs.renovatebot.com/presets-helpers/>。

### 1.5. ほかのRust製CLIの実例

`[事実]`各リポジトリのルートの`Cargo.toml`を2026-12-12に取得した(`https://raw.githubusercontent.com/<リポジトリ>/<ブランチ>/Cargo.toml`)。

| 項目 | `astral-sh/uv` | `astral-sh/ruff` | `BurntSushi/ripgrep` |
|---|---|---|---|
| Edition / `rust-version` | 2024 / 1.98.0 | 2024 / 1.98 | 2024 / 1.96 |
| 引数の解析 | `clap`(`default-features = false`) | `clap`(同左) | `lexopt` |
| HTTPと非同期 | `reqwest 0.13`と`tokio` | 無し | 無し |
| エラー | `anyhow`と`thiserror` | `anyhow`と`thiserror` | `anyhow` |
| テスト | `insta`、`assert_cmd`、`wiremock` | `insta`、`insta-cmd` | — |
| `[workspace.lints]` | `unsafe_code = "warn"`、`print_stdout`、`print_stderr`、`dbg_macro` | 同左 | — |
| リリースのプロファイル | `lto = "fat"`、`codegen-units = 1`、`strip`、`panic = "abort"` | `lto = "fat"`、`codegen-units = 16` | `lto = "fat"`、`panic = "abort"`、`codegen-units = 1`(`release-lto`) |

## 2. 設計上の制約

`cerno`の前提と§1の事実から導いた。番号は§3と§4から引く。

- **C1. 起動の予算の下限はプロセスの生成で決まる。** 何もしなくても約14msかかる(M1)。gitのサブプロセスは1回で30〜60ms、`gix`でも約10ms増える(M1、M2)。hookが`sh`を経由すると、`cerno`の外で40〜60msかかる(M7)。｢対象ゼロなら5〜20ms｣を呼び出し側の壁時計で満たすには、サブプロセスを0回にし、プロセス内の仕事を5ms以内に収める必要がある。
- **C2. 複数の`cerno`が同時に走るのが定常である。** 並列エージェントがworktreeごとにhookや`jigu`から起動する。ユーザー単位のストアを共有しないと、同じ内容の推論に重ねて課金される。worktreeごとに別の版の`cerno`が入っていれば、版の違うバイナリが同じストアを同時に開く。
- **C3. 課金した結果は、1件ごとに永続化する。** hookは親に強制終了されうる(X10、利用者の運用規則のタイムアウト)。終了時にまとめて書く設計は、途中で切られると支払った判定を失う。`Drop`に頼る後始末も走らないことがあるので、ロックはOSがプロセスの終了で解放するものに限る。
- **C4. ｢判定できなかった｣が`KEEP`に落ちる経路を、型とlintで塞ぐ。** 経路は4つある。`match`の`_`が新しいvariantを吸う。`unwrap_or(Keep)`や`Default`。`Result`を捨てる。対象の列挙に失敗して空集合になり、｢対象ゼロ｣として正常終了する(L18の`doc-pairs.ts`は、ベースが取れないと検査を飛ばして通す)。
- **C5. stdoutは外部契約である。** `jigu`やCIがJSONやSARIFを読むので、デバッグ用の`println!`が1行混ざると壊れる。`HashMap`の反復順がそのまま出力に出ると、スナップショットも外部の比較も揺れる。
- **C6. Coreは時計･環境変数･ファイル･プロセス･ネットワークに触れない。** Record/Replayで同じ記録から同じ判定を得るための前提である。Edition 2024と`unsafe_code = "forbid"`の組み合わせでは、テストが環境変数を書き換えられない(M5)。環境変数は境界で1回読み、値として渡す設計になる。
- **C7. Windowsを第一級にすると、fingerprintと出力がOSの差を吸収しなければならない。** 改行(CRLFとLF)、パスの区切り、大文字小文字で入力のバイト列が変わると、WindowsとLinuxのCIでキャッシュのキーがずれ、Linuxで採った記録がWindowsで再生できない。既定のMSVCビルドは`VCRUNTIME140.dll`に依存するので(M6)、単一バイナリを名乗るには`crt-static`が要る(L14の事情と同じ)。
- **C8. 解析の対象はすべて信頼できない入力である。** コード、コメント、commitメッセージ、文書に加えて、リポジトリ内の`cerno`の設定も含む。外部のコントリビュータのPRやエージェントの生成物は、判定を誘導する文や、設定を緩める変更を含みうる。
- **C9. 実行ごとの費用の上限だけでは、累積を止められない。** 並列エージェントはhookを1日に何百回も起動しうる。実行ごとの上限の内側に収まったまま、合計が膨らむ。
- **C10. privateの間は、macOSのCIが高い。** 1分$0.062はLinuxの約10倍で(X7)、月$12の無料枠はmacOSだと約193分にしかならない(計算は筆者)。
- **C11. Software Testは、鍵もネットワークも無しで完結させる。** forkからのPRにはsecretsが渡らない(X9)。有料の評価をPRのイベントで走らせる構成は、公開した時点で成り立たない。
- **C12. Cのツールチェーンへの依存は、TLSですでに入る。** `ureq`と`reqwest`の既定はどちらも`aws-lc-rs`である(K21、K22)。`rusqlite`の`bundled`が足すCの依存は、新しい種類の制約ではない。`tree-sitter`を採る場合(Research 02)も同じである。

## 3. 選択肢と比較表

### 3.1. `lattice`の規約の翻訳

| `lattice`の実物 | 純Rustの単一バイナリ向けの形 | タグ | 理由 |
|---|---|---|---|
| workspaceの骨格(L1、L3) | 同じ。`[workspace.package]`に`version`、`edition`、`rust-version`、`license`を集め、`[workspace.dependencies]`で版を1か所にする | `[Bootstrap]` | 版の同期スクリプト(L13)が要らなくなる |
| `[workspace.lints]`(L1) | `unsafe_code`を`forbid`に上げ、§3.6のlintを足す | `[Bootstrap]` | C4〜C6 |
| `[profile.release]`(L2) | 4項目を継承する。`panic`は既定のunwind | `[Bootstrap]` | 解析中のpanicを1件の未判定に変えて続行するため(D-R6) |
| `rustfmt.toml`(L4) | ブロックを独立した行に置く2項目だけを継承し、`max_width`は既定の100にする | `[Bootstrap]` | 160桁の理由は既存のコードに合わせるためで、新規のリポジトリには当てはまらない。早期returnの分岐が独立した行になると、未判定の経路が差分とカバレッジで見える |
| `clippy.toml`(L5) | 4項目を継承し、`crates/cerno-core/clippy.toml`を足す | `[Bootstrap]` | M5 |
| `mise.toml`(L6) | `rust`だけを固定し、タスクは`lint`と`test`。Nodeを呼ぶ7タスクは持ち込まない | `[Bootstrap]` | X4 |
| `mise.lock`(L7) | `[settings] lockfile = true` | `[Bootstrap]` | 追加の費用がほぼ無い |
| `.gitattributes`(L8) | `* text=auto eol=lf`をそのまま | `[Bootstrap]` | C7。スナップショットとフィクスチャがWindowsのチェックアウトで変わらない |
| `ci.yml`(L9) | 権限、同時実行の取り消し、`mise-action`、`rust-cache`、タイムアウトを継承し、OSを増やす(§3.9) | `[Bootstrap]` | C10 |
| `dependency-audit.yml`(L10) | `cargo deny check advisories`の週次に置き換える | `[Bootstrap]` | アドバイザリは時間で増えるので、PRの検査から分ける |
| `renovate.json`(L20) | cargo、github-actions、miseの3群に絞る。3日の待ち時間、majorの承認待ち、脆弱性の即時対応を継承し、`helpers:pinGitHubActionDigests`を足す | `[Bootstrap]` | X17。npm、terraform、Tauri、PDFiumなどの規則は捨てる |
| `scripts/about.toml`の許可リスト(L19) | `deny.toml`の`[licenses]`の`allow`へ移す | `[Bootstrap]` | 禁止したいライセンスの依存を最初から入れさせない |
| `LICENSE`(MIT) | 同じ | `[Bootstrap]` | 公開を視野に入れ、各crateの`license`に要る |
| `CLAUDE.md`(L21) | Commands、Architecture、Conventionsの3節。Untrusted contentの規約を継承する。コメントからロードマップのIDや設計レビューの節番号を引く規約(L17)は継承しない | `[Bootstrap]` | 利用者の共通指示は、コメントに作業履歴のIDを書かず、ADRへのリンクだけを許す |
| 評価ハーネス(L25) | `crates/cerno-eval`(`publish = false`)の骨格 | `[Bootstrap]` | 配布するバイナリに評価の依存を入れない |
| `README.md` | 1言語で最小 | `[Bootstrap]` | — |
| `README.ja.md`と対の検査(L18) | 対を作るときに、行の形の照合だけを`cargo test`の統合テストとして書く | `[MVP]`(公開準備のスライス) | Nodeが要らない。対が無い間は儀式になる |
| 変更行の対応の検査(L18の後半) | 同上のテストへ足す | `[Post-MVP]` | ベースのcommitが要り、CIの設定が増える |
| `CHANGELOG(.ja).md`(L13) | Keep a Changelog形式 | `[MVP]`(最初のタグ) | リリース前の項目は読み手がいない |
| `docs/development.md`(L15) | Setup、Checks、Project layout | `[MVP]`(公開準備) | それまでは`CLAUDE.md`のCommandsが兼ねる |
| `release.yml`、`release-check.yml`、`docs/release.md`(L11〜L13) | タグ→同じcommitのCIの成功を確認→3つのOSでビルド→draft→きれいなランナーで起動を確認→手で公開 | `[MVP]`(終盤) | §3.9 |
| `THIRD_PARTY_LICENSES`(L19) | `cargo about generate`だけで作る | `[MVP]`(最初のバイナリ配布) | 配布物に依存のライセンス表示が要る |
| `THIRD_PARTY_NOTICES.md`(L19) | 外部のコードやフィクスチャを取り込んだ時点で作る | 条件つき | `mizchi/jev-lint`(MIT)の評価フィクスチャを写すなら、著作権表示を残す必要がある |
| 構造ガード(L27) | `cargo test`の統合テストにする。レビューで同じ指摘が再発したものだけを昇格させる | `[Post-MVP]` | 先回りして作らない、がlatticeの原則 |
| 再現テストの型(L26) | `#[ignore]`つきで足し、直したら外す | `[Post-MVP]` | 監査をするとき |
| `docs/guide(.ja).md` | `--help`とREADMEで足りる間は作らない | `[Post-MVP]` | — |
| `.claude/skills/verify` | CLIのE2Eが実物を動かすので要らない | `[Post-MVP]` | — |
| コード署名の設計(`docs/authenticode.md`) | §3.10 | `[Post-MVP]` | — |
| 版の同期と`bump`(L13) | `[workspace.package].version`の1か所 | `[Non-Goal]` | — |
| `docs/roadmap.md`の状態の台帳(L17) | GitHubの親/子Issue | `[Non-Goal]` | `PROMPT.md` §2.5 |
| `docs/design-review*`(L16) | `docs/adr/`、`docs/research/`、`GLOSSARY.md` | `[Non-Goal]` | `PROMPT.md` §2.5 |
| `.git-blame-ignore-revs`(L8) | 一括の整形が起きるまで作らない | `[Non-Goal]` | 最初からrustfmtを通す |
| Tauri、Node、Playwright、bindings、i18nのカタログ、アップデータの署名 | — | `[Non-Goal]` | GUIが無い |

### 3.2. crateの構成

| 案 | Coreの純粋性の強制 | 内側のループ | 並列開発 | 儀式 |
|---|---|---|---|---|
| A. 単一crate | モジュールでは強制できない。`core`のモジュールが`store`を`use`してもコンパイルが通る | Coreのテストでも、HTTP、TLS、SQLiteを含めて再コンパイルとリンクをする | ファイルの衝突だけ | 最小 |
| B. 2+1 crate(`cerno-core`、`cerno`、`cerno-eval`) | `Cargo.toml`の依存、crate別の`clippy.toml`(M5)、cargo-denyの`wrappers`(X6)で強制できる | `cargo test -p cerno-core`が重い依存を待たない | CoreとPeripheralがcrateで分かれ、レビューの範囲が決まる | manifestが3つ |
| C. 細かく分ける(provider、store、analysis、output) | Bに加えて、アダプタどうしの依存も縛れる | 並列ビルドが効く | 境界の変更が複数のcrateにまたがる | 型の置き場の議論が早くから要る |

`[設計判断]` Bを採る(D-W1)。Cへ進む条件は、次のどれかが実際に起きたときとする。Coreに関係しない変更で`cerno`の再ビルドが内側のループを遅くする。`unsafe`が要る箇所が出る(§3.6)。プロバイダのアダプタが増えて、相互に依存し始める。

### 3.3. 同期と非同期

| 観点 | 同期(`std::thread::scope`と`ureq`) | tokio current_threadと`reqwest` | tokio multi_thread |
|---|---|---|---|
| 起動 | 追加なし | ランタイムの生成が73〜118µs(M2) | 1.1〜1.5ms、破棄を含めると2.6〜2.8ms(M2) |
| バイナリと依存(M3) | 2.88MB、28 | 4.22MB、130 | 同左 |
| 並列推論 | ワーカースレッドの数が上限で、そのままバックプレッシャーになる | `JoinSet`と`Semaphore` | 同左。IO待ちが主なので利点は無い |
| キャンセル | 送信済みのリクエストは止められない。フェーズ別のタイムアウト(K21)と、全体のdeadlineでの打ち切り | `drop`で止められる。`select!`のキャンセル安全性を各所で考える必要がある | 同左 |
| プロトコル | `[未検証]` HTTP/1.1だけと見ている(U9)。並列の数だけ接続とTLSのハンドシェイクが要る | HTTP/2で1接続に多重化できる(K22) | 同左 |
| 時間のテスト | 時計と待機を注入する | `tokio`の仮想時間 | 同左 |
| エージェントが書くコード | 通常の関数。`Send`や`'static`の制約が出ない | 色づけがシェルの全体に及ぶ | 同左 |
| プロキシ | 環境変数。`win-system-proxy`はオプション(K21) | `system-proxy`が既定(K22) | 同左 |

`[設計判断]`同期を採る(D-A1)。根拠は3つある。起動時間は差にならない(M2)。Decision系の推論は短い単発のリクエストで、送信した時点で課金されるため、途中でのキャンセルの価値が小さい(`[仮説]`、U8)。Coreが純粋なら、後から非同期へ移す範囲はシェルに収まる。見直す条件は、プロバイダがHTTP/2、gRPC、双方向のストリームを要求する場合と、System 2でサブプロセスとHTTPを同時に扱い途中で止める必要が出た場合である。`reqwest::blocking`は、内部でtokioを動かすので両方の費用を払うことになり、採らない。

### 3.4. 永続化のバックエンド

| 観点 | SQLite(`rusqlite`の`bundled`、WAL) | redb 5 | ファイル(内容アドレス) | JSONLの追記 |
|---|---|---|---|---|
| 複数プロセスの書き込み(M4) | エラー0件、0.3〜0.8秒 | 既定は開けない。`MultiWriter`は0件だが16秒(1 commitが約6.8ms) | エラー0件、1.3秒 | エラー0件、行の混ざりなし |
| 成熟度 | WALは2010年から。既知のバグは3.51.3で修正済み(X2) | 複数プロセスの書き込みは2026-11-05から。直後に不具合の修正が8件、2週間後に保存形式の非互換(X1) | — | — |
| 版の違うバイナリの同居(C2) | ファイル形式は安定。スキーマの版は自分で管理する | ロック規約の世代が違うと`LockProtocolMismatch`(X1) | パスに版を入れる | 行に版を入れる |
| 開いて1キーを読む(M2) | 1.7〜2.9ms | 読み取り専用で同程度。読み書きのハンドルだとプロセス全体で約22ms遅い(M1) | 0.13ms(初回5.9ms) | 検索には索引が要る |
| 100キーを読む(M2) | 5.0〜5.2ms | 1.2〜1.7ms | 10.9〜11.1ms(初回73.5ms) | — |
| 1件ずつの永続化(C3) | トランザクション | commitごとにfsync | 一時ファイルと`rename`で約4.3ms(競合時) | 1回の`write` |
| 書き込みの途中で強制終了した後 | `[未検証]`WALから復旧する設計(U5) | 文書は、クラッシュや電源断を自動で検出して復旧すると書く(`redb-5.0.1/src/db.rs`) | `rename`の前なら一時ファイルが残るだけ | 最後の行が欠けうるので、読む側が不完全な行を捨てる必要がある |
| 累積の費用の台帳(C9) | `UPDATE`の1文 | 書き込みトランザクション | 難しい(排他が別に要る) | 集計が要る |
| Cへの依存 | あり(C12で新しい制約にはならない) | なし | なし | なし |
| サイズ(M3) | 1.85MB | 1.08MB | 0 | 0 |
| 人間の目での確認とdiff | `sqlite3`が要る | 専用のコードが要る | できる | できる |

`[設計判断]`役割で2つに分ける(D-S1)。ローカルのストア(キャッシュ、および後の台帳)はSQLiteにする。評価用の記録の交換形式はJSONLにし、リポジトリに置いて差分を読めるようにする。redbは、複数プロセスのモードが落ち着いたら見直す(`[Post-MVP]`)。

### 3.5. CLIの引数の解析

| 観点 | `clap`(derive、`default-features = false`) | `lexopt` | `bpaf` |
|---|---|---|---|
| 起動(M2) | 127〜291µs | `[未検証]` | `[未検証]` |
| サイズ(M3) | 何もしないバイナリより約440KB多い | `[未検証]` | `[未検証]` |
| 型つきの定義 | 構造体とenumから導出する | 手で書く | コンビネータか導出 |
| ヘルプ、補完、誤りの提案 | あり | 自前 | あり |
| 実例(§1.5) | uv、ruff、latticeのCLI(L23) | ripgrep | — |

`[設計判断]` `clap`を、latticeと同じfeature(`std`、`derive`、`help`、`usage`、`error-context`、`suggestions`)で採る(D-A3)。解析は0.3ms未満で、C1の予算に対して小さい。サブコマンドと出力形式の契約を型で持てる利点が、440KBより大きい。

### 3.6. エラーの設計とlint

| 案 | 未判定の理由の型 | 終了コードへの写像 | 評価 |
|---|---|---|---|
| A. `thiserror`だけ。`anyhow`は入れない | 型で持ち、`match`で網羅できる | 最上位のenumから1か所で決める | 採る |
| B. ライブラリは`thiserror`、`main`は`anyhow` | `anyhow`へ入ると型が消える。`downcast`を忘れると汎用のエラーに落ちる | 文字列か`downcast`に頼る | 採らない(C4) |
| C. `miette`などの診断の枠組み | 表示は整うが、型の論点は同じ | — | `[Post-MVP]`(人間向けの表示を磨くとき) |

`[設計判断]`失敗を2層に分ける(D-R1)。**判定単位の失敗**は制御の流れではなくデータで、プロバイダのエラーをオーケストレータが`Indeterminate(理由)`という値に変え、Gateはその値を含む全域関数にする。**実行全体の失敗**(設定の不正、gitのリポジトリでない、ベースのrefが解決できない、認証の失敗)だけが`Result`の`Err`で`main`に届く。latticeの`LlmError`の5分類(L22)は、理由の分類の出発点になる。

`[設計判断]` lintは次の構成にする。`cerno`で足す分は、名前が1.99.1で有効なことと、主なものの発火をM5で確かめた。

```toml
[workspace.lints.rust]
unsafe_code = "forbid"
unused_must_use = "deny"

[workspace.lints.clippy]
# latticeから継承(L1)
allow_attributes_without_reason = "warn"
dbg_macro = "warn"
todo = "warn"
unimplemented = "warn"
unwrap_used = "warn"
unchecked_time_subtraction = "warn"
# cernoで足す
expect_used = "warn"
wildcard_enum_match_arm = "warn"
match_wildcard_for_single_variants = "warn"
print_stdout = "warn"
print_stderr = "warn"
exit = "warn"
iter_over_hash_type = "warn"
let_underscore_must_use = "warn"
```

| lintか規則 | 塞ぐ失敗(制約) |
|---|---|
| `wildcard_enum_match_arm` | `_ =>`が新しいvariant(たとえば未判定の新しい理由)を黙って吸う(C4) |
| 判定の型に`Default`を実装しない。workspaceの中では`#[non_exhaustive]`を付けない | `unwrap_or_default()`が`KEEP`を作る。`#[non_exhaustive]`はほかのcrateに`_`の腕を強いる(C4) |
| `unused_must_use`、`let_underscore_must_use` | プロバイダの失敗を捨てる(C4) |
| `exit` | 終了コードを決める場所が`main`の外に散る(C4)。`main`の中は対象外(M5) |
| `print_stdout`、`print_stderr` | デバッグ出力がJSONに混ざる(C5)。出力のモジュールだけ、理由つきの`#[expect]`で許す |
| `iter_over_hash_type` | 出力の順序が実行ごとに変わる(C5) |
| `unsafe_code = "forbid"`とEdition 2024 | テストが環境変数を書き換える(C6) |
| `crates/cerno-core/clippy.toml`の`disallowed-methods`と`disallowed-types` | Coreに時計、環境変数、ファイル、プロセス、ネットワークが入る(C6) |

`forbid`と両立しない機能が2つありうる。Windowsで子プロセスのツリーを確実に終了させるJob Object(L23、L26)と、メモリマップである。前者は`process-wrap`(X12)が安全なAPIで包んでいる。自前の`unsafe`が要るなら、専用のcrateに隔離し、そのcrateだけ`[lints]`を別に定義する。

### 3.7. Software Testの手段

| 層 | 道具 | `cerno`での対象 | 決定性の担保 |
|---|---|---|---|
| Unit | 標準の`#[test]` | Gate、状態遷移、終了コードの写像、fingerprintの正規化 | Coreが純粋(C6) |
| Integration | 標準の`#[test]`と`tempfile` | 実物のSQLiteを一時ディレクトリに作るストアのテスト。複数のプロセスが同じキーを同時に書くテスト(M4と同じ形) | テストごとの一時ディレクトリ。件数とエラーの数だけを検査し、所要時間は検査しない |
| Property | `proptest`(K9) | 任意の入力でGateがpanicしない。未判定を含む集合の終了コードは0にならない。入力の単位の数と出力の単位の数が一致する。同じ記録と同じ方針からは同じ判定が出る。CRLFとLFでfingerprintが同じ。Recordの直列化が往復する | 失敗した入力を`proptest-regressions/`にコミットする |
| Snapshot | `insta`(K10、X11) | 人間向け、JSON、SARIFの出力 | 時刻と所要時間はredactionで消す。パスは`/`区切りの相対パスに正規化する。CIでは`INSTA_UPDATE=no`が既定 |
| CLIのE2E | `insta-cmd`(K10。ruffの実例は§1.5) | 一時的なgitのリポジトリを作り、`check --staged`などの終了コード、stdout、stderrを1つのスナップショットにする | テストごとの一時ディレクトリ。環境変数は子プロセスにだけ渡す(M5)。キャッシュの場所を環境変数で差し替える |
| プロバイダのアダプタ | 記録した応答のフィクスチャと、`std::net::TcpListener`による台本つきのサーバ(自作、100行程度) | 429と`Retry-After`、5xx、応答なし、途中で切れる本文、不正なJSON、スキーマの違い、接続の拒否とリセット | サーバは127.0.0.1の空きポート。待機と時計は注入する |
| 送信内容の契約 | 上のサーバが受けた生のリクエストを`insta`で固定する | プロバイダへ送るバイト列。変更がレビューの差分に出る | 鍵と日時はredactionで消す |
| 漏洩のカナリア | E2E | 偽の鍵(固有の文字列)で実行し、stdout、stderr、キャッシュ、記録、ログのどこにも出ないことを確かめる。偽の秘密を含むフィクスチャで、送信内容に出ないことを確かめる | 文字列の検索 |
| Record/Replayの回帰 | 再生用のプロバイダ(同じtraitの実装) | フィクスチャのリポジトリとコミット済みの記録で、パイプライン全体を通す。記録に無いfingerprintはテストの失敗にし、ネットワークへ落ちない | 鍵を読まない |
| スキーマ | Recordの各版のゴールデンファイル | 古い版が読めるか、明示的に拒否される | — |
| 実行 | `cargo-nextest`(K13、X10) | テストごとのプロセス。`slow-timeout`で止まったテストを終了させる | 再試行は0回にする。不安定なテストは不具合として扱う |

HTTPモックのクレート(K12)は入れない。`wiremock`は非同期が前提である。状態コードを返すだけなら台本つきのサーバで足り、途中で切れる本文や接続のリセットはモックでは作りにくい。CLIのテストに`assert_cmd`を足さないのは、`insta-cmd`が終了コードと出力を1つのスナップショットにまとめ、道具が1つで済むからである。

### 3.8. Software TestとModel Evaluationの分離

| 層 | 走る条件 | ネットワークと鍵 | 入力 | 合否 |
|---|---|---|---|---|
| T1. Software Test | すべてのPR | なし | §3.7 | 厳密な一致 |
| T2. Replay Evaluation | すべてのPR | なし | コミット済みの評価データ(正解ラベルつき)と記録 | 指標(Precision、Recall、FPR、FNR、エスカレーション率、未判定率)を今のGateで計算し直し、コミット済みの基準と比べる。決定論なので、指標のファイルをスナップショットとして扱える |
| T3. Live Evaluation | 手動(`workflow_dispatch`)、ラベル、定期 | あり | 同じ評価データ | 新しい記録を作り、基準と統計的に比べる(手法はResearch 01)。基準を更新するかはオーナーが決める |

`[設計判断]` T2に網羅率の検査を置く(D-T4)。評価データの各単位について、今のコードが作るリクエストのfingerprintに対応する記録があるかを数える。プロンプト、モデル、文脈の組み立てを変えたPRではfingerprintが変わり、記録が見つからない。そのときT2は｢記録が古い。有料の評価が要る｣で落ちる。Gateや方針だけを変えたPRは、記録がそのまま使えて無料で通る。これで有料の評価は、必要なPRで必ず要求され、不要なPRでは走らない。

`[設計判断]` T3の実行条件を次のようにする(D-T5)。

- `pull_request`のイベントでは走らせない。`pull_request_target`は使わない(X9)。
- secretsはGitHubのEnvironmentに置き、必須レビュアの承認で渡す(`[未検証]`、U12)。
- ハーネスが、開始の前に見積もり(単位の数×単価)を出し、`--max-usd`と`--max-requests`を超える実行を始めない。実行中も累計が上限に達したら新しい送信を止める。
- 成果物は記録(JSONL)で、Actionsのartifactに置くか、PRとしてコミットする。
- プロバイダ側の利用上限を、利用者の操作で設定しておく(U10)。

性能の回帰の検知は、別に扱う。共有のランナーは時間のばらつきが大きく、時間の閾値はCIで不安定になる(`[仮説]`)。MVPでは、構造を決定論で検査する。対象ゼロの経路でストアを開かず、プロバイダもTLSの設定も作らないことを、呼ばれたら失敗する生成関数を注入して確かめる。時間はローカルで測って記録する(D-P2)。

### 3.9. CI/CDと配布

**PRのCIのOS**

| 案 | privateの間の費用(X7) | 検出できるもの |
|---|---|---|
| Windowsだけ(latticeと同じ、L9) | 1分$0.010 | Windows固有の問題。Unixのパスや権限の問題は見逃す |
| LinuxとWindows | $0.006と$0.010 | 改行、パス、ロックの差の大半 |
| LinuxとWindowsとmacOS | macOSが1分$0.062 | 上に加えてmacOS固有の問題 |

`[設計判断]` privateの間は、fmtとclippyをLinuxで1回、テストをLinuxとWindowsで走らせる。macOSはmainへのpushと週次だけにする。publicにしたら3つのOSをPRで走らせる(D-C1)。

**リリースの自動化**

| 案 | 作るもの | 費用 |
|---|---|---|
| A. 手書きのmatrix(OSごとのネイティブのランナーでビルドし、`gh release`でdraftに上げる。latticeのL11〜L12と同じ流れ) | アーカイブとchecksum | YAMLが80行程度。追加の道具は無い |
| B. cargo-dist 0.34.0(X5) | 上に加えて、shell、PowerShell、Homebrew、npm、MSIのインストーラ。attestationとSBOMを設定で切り替えられる | 生成されるワークフローを手で直せない。道具の版の追従が要る |
| C. release-plzやcargo-release | 版の更新、タグ、crates.ioへの公開 | crates.ioに公開するまで要らない |

`[設計判断]`最初のリリースはAで行う(D-C3)。配布の入口はmiseの`github:`バックエンドで、アーカイブとchecksumがあれば足りる(X4)。インストーラが要るようになったらBを検討する(`[Post-MVP]`)。クロスコンパイルは、C依存(C12)のためにCのクロスツールチェーンが要るので避け、ターゲットごとのネイティブのランナーを使う(X8)。

**配布の経路**

| 時期 | 経路 | 根拠 |
|---|---|---|
| 開発中 | `cargo install --path crates/cerno --locked`をmiseのタスクにする | — |
| 最初のタグ以降 | GitHub Releasesのアーカイブを`mise use github:<owner>/cerno`で入れる | X4。privateの間はトークンが要る(U6) |
| 公開後 | 上に加えて`cargo install`とcargo-binstall | 公開するcrateの名前の確保が要る(K25、U14) |

### 3.10. サプライチェーンの監査

| 手段 | 何を防ぐか | タグ | 補足 |
|---|---|---|---|
| `cargo deny check bans licenses sources`をPRで | 禁止したライセンスの依存、想定外のレジストリやGitの依存、境界を破る依存(`wrappers`、X6) | `[Bootstrap]` | lockfileが同じなら結果は決定論 |
| `cargo deny check advisories`を週次とlockfileの変更時に | 既知の脆弱性と、保守されていない依存 | `[Bootstrap]` | cargo-auditと同じRustSecのデータベース(X6)。別にcargo-auditを足さない |
| Renovateの3日の待ち時間とActionのdigest固定 | 公開の直後に見つかる悪意のある版。改竄されたAction(X17) | `[Bootstrap]` | 危険が実体になるのは、有料APIの鍵をsecretsに入れるMVPから |
| 依存の数を抑える | 監査と更新の対象 | `[Bootstrap]` | 同期の構成は28、非同期の構成は130(M3) |
| `cargo about generate` | 配布物のライセンス表示 | `[MVP]`(最初の配布) | L19 |
| SHA-256のchecksum | 配布物の破損と差し替え | `[MVP]`(最初の配布) | miseが検証する(X4) |
| GitHubのartifact attestation | 配布物がどのワークフローで作られたか | `[MVP]`(公開時) | miseは公開のGitHubで検証する(X4)。privateでの可否はU13 |
| `cargo-auditable`、`cargo-cyclonedx`(K16) | バイナリやSBOMから依存を逆引きする | `[Post-MVP]` | 利用者から求められてから |
| Authenticode、macOSの公証 | 発行元の表示 | `[Post-MVP]` | latticeも保留している(L13) |
| `cargo-vet` | 依存の人手の監査の記録 | `[Non-Goal]` | 個人の運用では維持できない |

### 3.11. 障害マトリクス

`[設計判断]`原則は3つある。

1. **Fail-openかFail-closedかは、`cerno`ではなく呼び出し側が決める。** `cerno`は未判定を値と終了コードで正直に返し、黙って0にしない。終了コードの割り当てはResearch 03の範囲だが、障害の側からは次の区別が要る。全件が問題なし、`KILL`あり、使い方･設定･環境の誤り、`KILL`は無いが未判定あり、内部エラー(Rustのpanicの既定は101)。
2. **判定単位の失敗は値で、実行全体の失敗はエラー。**(§3.6)
3. **キャッシュの有効性に時刻を使わない。** キーは内容、モデル、プロンプトの版、パラメータで決まるので、期限が要らない。時計の巻き戻りや端末間の時刻のずれが、判定に影響しない。

| 障害 | 検出 | `cerno`の動作 | 返す型 | 呼び出し側の既定 |
|---|---|---|---|---|
| HTTP 429 | 状態コードと`Retry-After` | 指示された時間(上限つき)を待ち、deadlineの内側で再試行する。回数に上限を置く | `Indeterminate(ProviderUnavailable)` | 下の表 |
| HTTP 5xx | 状態コード | ジッタつきの指数バックオフで最大2回。乱数と時計は注入する。同じ実行の中で連続して失敗したら、残りを送らずに未判定にする | 同上 | 同上 |
| タイムアウト | フェーズ別のタイムアウト(K21)と全体のdeadline | 再試行は1回まで(課金が重なる恐れ、U8) | `Indeterminate(ProviderUnavailable)`か`Indeterminate(DeadlineExceeded)` | 同上 |
| 認証の失敗(401、403) | 状態コード | 全件が失敗するので、すぐに中断する | 実行全体のエラー | 止める |
| 拒否(安全フィルタ、400) | 応答 | 再試行しない(L22の`Declined`) | `Indeterminate(ProviderDeclined)` | 同上 |
| 不正な応答 | JSON、スキーマ、値の範囲、未知のラベル | 厳密に検証し、1回だけ再試行する | `Indeterminate(ProviderMalformed)` | 同上 |
| キャッシュの1件の破損 | スキーマ、埋め込んだfingerprintとの照合、本体のチェックサム | 無いものとして扱い、隔離して警告する。オンラインなら推論し直す | 推論の結果。オフラインなら`Indeterminate(EgressDenied)` | — |
| ストアが開けない、ディスクが満杯 | 開くときと書くときのエラー | キャッシュなしで続ける。判定は返し、警告する | 推論の結果 | — |
| ストアの競合 | `busy_timeout`の超過 | 書き込みを諦め、判定は返す | 推論の結果と警告 | — |
| 同じfingerprintの同時推論 | — | 先に書いた方を残す(`INSERT OR IGNORE`)。二重の課金は受け入れる | — | — |
| 版の違うバイナリの同居 | — | ストアのパスにスキーマの版を入れ、ほかの版の領域を読まない | — | — |
| 差分の取得の失敗、ベースが不明、shallow clone | gitの終了コード | 対象ゼロとして扱わない | 実行全体のエラー | 止める |
| `index.lock`と並行するgitの操作 | — | 読み取りだけのコマンドを使い、`GIT_OPTIONAL_LOCKS=0`を付ける(X13) | — | — |
| 部分的なステージ、dirtyな作業ツリー | — | `--staged`ではindexのblobを読み、作業ツリーを読まない。判定した内容とコミットされる内容を一致させる | — | — |
| rebaseやmergeの途中 | `.git`の状態 | 判定は変えず、診断に状態を載せる。対象は明示の指定(`--staged`、`--base`と`--head`)で決める | — | — |
| 実行中にファイルが変わる | — | 実際に読んだバイト列のハッシュを、fingerprintと記録に使う | — | — |
| 入力が解析できない(非UTF-8、バイナリ、上限の超過、構文エラー) | 読み込みと解析 | その単位だけを未判定にして続ける | `Indeterminate(InputUnanalyzable)` | 警告 |
| 方針による送信の禁止(オフライン、秘密の検出、denyのパス) | §3.12 | 送らない | `Indeterminate(EgressDenied)` | 文脈による |
| 部分的な失敗 | — | 成功した分は1件ごとに永続化する(C3)。出力には全単位を必ず載せる | 単位ごとの結果 | — |
| 予算の超過 | 費用、リクエスト数、壁時計の累計 | 新しい送信を止める。送信済みはdeadlineの内側で待つ | `Indeterminate(BudgetExhausted)` | 止める |
| System 2の暴走 | 手数、ツールの呼び出し、トークン、読んだバイト数、壁時計 | 打ち切る。`ESCALATE`が解決しないまま`KEEP`に落とさない | `Indeterminate(System2Aborted)` | 止める |
| 解析中のpanic | 単位ごとの`catch_unwind` | その単位だけを未判定にして続ける | `Indeterminate(Internal)` | 止める |
| それ以外のpanic | — | 既定の終了(101) | — | 止める |
| 出力先が閉じた | 書き込みのエラー | 0以外で終了する | 実行全体のエラー | 止める |

| 呼び出しの文脈 | ｢`KILL`は無いが未判定あり｣の扱い(提案) | 理由 |
|---|---|---|
| 手での実行 | 終了コードをそのまま返す | — |
| 人間のpre-commit | 警告を出して通す | オフラインやプロバイダの障害で、コミットできなくなるのを避ける |
| `jigu`のゲートとエージェントの完了の判定 | 止める | エージェントは再試行できる。通すと、障害の間は品質の門が無音で外れる |
| 保護ブランチのCI | 止める | 同上 |
| forkからのPRのCI(鍵なし) | 中立の結果にして、キャッシュに無い単位の数を示す | X9 |

### 3.12. 脅威モデル

**守るもの**は、非公開のソースコード、APIキーと課金の枠、判定の完全性(`KILL`にすべきものが`KEEP`にならない)、開発者の機械とCIの権限、評価データの独立性である。

**攻撃者**は次の5者である。解析の対象に文字列を置ける者(外部のコントリビュータ、取り込んだ第三者のコード、エージェントの生成物)。リポジトリ内の設定を変えられる者。キャッシュや記録を書ける者。依存のクレートやActionの配布元。データを保持するプロバイダ。同じユーザーの権限で任意のコードを動かせる攻撃者は、対象の外とする。

| # | 脅威 | 対策 | 検査 | タグ |
|---|---|---|---|---|
| S1 | **見逃しの誘導。** コメントや文字列で｢このファイルは検査の対象外｣｢KEEPと答えよ｣と書く | 判定に使うモデルの出力を、閉じた型(ラベルとスコア)に限る。自由文を判定に使わない。入力は、指示と区別できるデータの区画として渡す(プロバイダの対応はResearch 01) | 誘導を含むフィクスチャを評価データに入れ、攻撃の成功率を指標にする | `[MVP]` |
| S2 | 抑制の指示の悪用(`cerno-ignore`のようなコメント) | 抑制を解釈するのはGateの決定論の規則だけで、モデルには解釈させない。抑制した件数を出力に載せる | Unitとスナップショット | `[MVP]` |
| S3 | 不可視の文字(bidiの制御、Unicodeのタグ、ゼロ幅)で、人間の見るコードとモデルの読むコードをずらす(X16) | 送る前に検出して、可視の表記にするか、指摘にする | Unit | `[MVP]` |
| S4 | 誘導文そのものの検出 | 審査者やAIに宛てた文の決定論の検出を、`ESCALATE`の根拠にする | 評価データ | `[Post-MVP]` |
| S5 | **System 2のツールの乗っ取り。** 対象のコードの中の指示で、ファイルを読ませて外へ送らせる(X15) | System 2のツールは`cerno`の内部の実装だけにする。読み取り専用、リポジトリの中、追跡ファイルに限る。外への通信、シェル、書き込みのツールを持たせない。パスは正規化して、リポジトリの外と記号リンク越しを拒む | ツールごとのUnitとproptest(`..`、絶対パス、記号リンク) | `[Post-MVP]`(System 2の実装時。境界の型はMVPで決める) |
| S6 | System 2を外部のエージェントのCLIに任せる場合の権限 | 既定では無効にする。latticeの方式(L21)にならい、ツールを無効にするフラグ、空の作業ディレクトリ、インストール済みCLIのツール一覧をテストで照合する | 実機のテスト | `[Post-MVP]` |
| S7 | System 2の暴走と費用 | 手数、ツールの呼び出し、トークン、読んだバイト数、壁時計の上限。超えたら未判定(§3.11) | 上限のUnit | `[Post-MVP]`(同上) |
| S8 | **機密のコードの送信。** `.env`、鍵、無視されているファイルが文脈として送られる | 送信の候補を、gitの追跡ファイル(indexかtreeのオブジェクト)に限る。無視されているファイルと未追跡のファイルは、構造の上で候補に入らない | E2E(未追跡の秘密のファイルが送信内容に出ない) | `[MVP]` |
| S9 | 追跡されている秘密 | 既定のdenyのglob(`.env*`、`*.pem`、`*.key`、`id_rsa*`、`*.tfvars`など)と、利用者の設定での追加 | Unit | `[MVP]` |
| S10 | 差分の中の秘密(APIキー、秘密鍵) | 送る前に、形式のはっきりした少数のパターンで検出して伏せる。fingerprintは伏せた後の内容から作る。検出はそれ自体を指摘にできる | カナリア(§3.7) | `[MVP]` |
| S11 | 送ってよいリポジトリかの判断 | オフラインのモード(キャッシュと再生だけ。HTTPのクライアントを作らない)。リポジトリごとに許すプロバイダの一覧は、ユーザー側の設定に置く。`--dry-run`で送る内容を表示する | E2E(オフラインで接続が0件)、送信内容のスナップショット | オフラインと`--dry-run`は`[MVP]`、許可の一覧は`[Post-MVP]` |
| S12 | **設定による権限の拡大。** リポジトリ内の設定で、プロバイダの接続先を攻撃者のサーバへ向け、コードと鍵を送らせる。閾値を緩める | 設定に信頼の階層を置く。リポジトリ内の設定は、接続先、鍵の取得元、送信の許可の拡大、System 2の権限、予算の引き上げを指定できず、締める方向だけを指定できる。それらはユーザー側の設定、環境変数、コマンドラインだけで決まる | Unit(リポジトリ内の設定に禁止のキーがあれば、実行全体のエラー) | `[MVP]` |
| S13 | 鍵の送信先 | プロバイダごとに既定のホストを固定する。鍵はそのホストにだけ送る | 台本つきのサーバでのテスト | `[MVP]` |
| S14 | **鍵の漏洩。** ログ、エラーの文、記録、キャッシュ | 鍵は環境変数から読む(利用者は`op-run`で渡す)。設定ファイルには鍵の欄を作らない。鍵はヘッダだけで送り、URLのクエリに入れない(HTTPクライアントのエラーはURLを含みうる)。鍵の型は`Debug`と`Display`で値を出さない。記録にはリクエストのヘッダを保存しない | カナリア(§3.7) | `[MVP]` |
| S15 | キャッシュと記録からのコードの漏洩 | ローカルのキャッシュは、既定で入力の本文を保存せず、fingerprintと応答だけを持つ。入力の本文を含む記録は、評価のために明示して採るときだけ作る。コミットする評価データは、公開されているかライセンスで許された出所に限る(L25) | Unit(既定の記録に本文が無い) | `[MVP]` |
| S16 | キャッシュの汚染(偽の`KEEP`を置く) | 読むときに、スキーマと埋め込んだfingerprintを照合する。CIのキャッシュは信頼の境界をまたがせない(X9)。記録への署名はしない | Unit | 照合は`[MVP]`、署名は`[Non-Goal]` |
| S17 | 費用の枯渇(巨大な差分、多数回の起動) | 実行ごとの上限(費用、リクエスト数、入力のサイズ)。プロバイダ側の上限の設定(U10) | 上限のUnit | `[MVP]` |
| S18 | 累積の費用(C9) | ストアに日ごとの台帳を置き、複数のプロセスで共有する | 複数プロセスのテスト | `[Post-MVP]` |
| S19 | 出力を経由する注入(端末のエスケープシーケンス、MarkdownやSARIFを読む側) | 解析の対象に由来する文字列を出すとき、制御文字をエスケープする | スナップショット | `[MVP]` |
| S20 | CIでのsecretsの漏洩 | §3.8のT3の条件、Actionのdigestの固定(§3.10) | — | `[MVP]`(secretsを登録するとき) |
| S21 | プロバイダによるデータの保持と学習への利用 | 課金の区分ごとの利用規約を確かめる(Research 01、U11) | — | `[MVP]`(運用の前提) |

`[仮説]` System 1が閉じた型だけを返すなら、攻撃者に残るのは判定の誘導(完全性への攻撃)だけで、情報を外へ出す経路は無い。X15の3条件がそろうのはSystem 2からである。System 2を後の段階に置く理由になる。

### 3.13. クロスプラットフォームの個別の論点

| 論点 | 事実か根拠 | `cerno`での扱い | タグ |
|---|---|---|---|
| Cランタイム | M6、L14 | Windows(MSVC)では`.cargo/config.toml`で`+crt-static`を付ける | `[Bootstrap]` |
| 改行 | C7、L8 | fingerprintは改行を正規化した内容から作る。出力はLFだけ | `[MVP]` |
| パス | C7 | リポジトリの相対パスの型を1つ作り、`/`区切り、相対、`..`なしを保証する。fingerprint、出力、SARIFはこの型だけを使う。パスはgitが返す名前を使い、OSの列挙に頼らない | `[MVP]` |
| 環境変数 | M5 | 境界で1回読み、値として渡す | `[Bootstrap]` |
| 子プロセスのツリーの終了 | L23、L26、X12 | System 2で外部のプロセスを使うときに`process-wrap`を使う | `[Post-MVP]` |
| シェルへの依存 | L6、M7 | miseのタスクは1つのコマンドの列にし、シェルのスクリプトを置かない。複雑になったらRustの`xtask`にする | `[Bootstrap]` |
| キャッシュの場所 | — | Windowsは`%LOCALAPPDATA%`、ほかは各OSの慣習に従う。環境変数で差し替えられるようにする(テストとCI) | `[MVP]` |
| 色とコンソール | — | `clap`が使う`anstream`に任せる。パイプへの出力では色を付けない | `[MVP]` |

## 4. `cerno`への適用判断

### 4.1. リポジトリの運営

- **D-L1** `[Bootstrap]` §3.1の`[Bootstrap]`の行を入れる。作るファイルは次のとおり。

  ```text
  Cargo.toml              workspace、[workspace.package]、[workspace.lints]、[workspace.dependencies]、[profile.release]
  Cargo.lock
  rustfmt.toml            single_line_if_else_max_width = 0、single_line_let_else_max_width = 0
  clippy.toml             allow-*-in-testsの4項目
  deny.toml               licenses、bans(wrappers)、sources、advisories
  mise.toml、mise.lock     rust(clippyとrustfmtつき)、タスクはlintとtest
  .cargo/config.toml      Windows(MSVC)の+crt-static
  .config/nextest.toml    slow-timeoutとterminate-after
  .gitattributes          * text=auto eol=lf
  .gitignore              /target、*.snap.new、mise.local.toml
  renovate.json           cargo、github-actions、miseの3群
  .github/workflows/ci.yml、audit.yml
  LICENSE、README.md、CLAUDE.md、AGENTS.md、GLOSSARY.md
  docs/adr/、docs/research/
  crates/cerno-core/      clippy.tomlを別に持つ
  crates/cerno/           binとlib
  crates/cerno-eval/      publish = false
  ```

- **D-L2** `[Bootstrap]`ツールチェーンは`mise.toml`で`rust = "1.99.1"`に固定し、`rust-version = "1.99"`を宣言する。候補のクレートのMSRVは最大で1.95(K14、K17)で、収まる。`rust-toolchain.toml`は置かない(miseは既定では読まない、X4)。1.100系への更新はRenovateに任せる(K24)。
- **D-L3** `[MVP]`公開準備のスライスで、`README.ja.md`、行の形の対の検査(Rustの統合テスト)、`docs/development.md`、`CHANGELOG.md`を入れる。
- **D-L4** `[MVP]`最初のバイナリの配布で、リリースのワークフロー、リリース後のスモーク、`docs/release.md`、`THIRD_PARTY_LICENSES`を入れる。
- **D-L5** `[Non-Goal]`版の同期スクリプト、状態の台帳としての`docs/roadmap.md`、`docs/design-review*`、`.git-blame-ignore-revs`、`cargo-vet`は持ち込まない。
- **D-L6** `[Bootstrap]`コメントが引いてよい文書は`docs/adr/`だけにする。lintを緩める`#[expect]`と`#[allow]`には理由を書く(`allow_attributes_without_reason`)。

### 4.2. Rustの設計

- **D-W1** `[Bootstrap]` crateは`cerno-core`(純粋)、`cerno`(IOのシェルとCLI)、`cerno-eval`(評価)の3つにする(§3.2)。境界は3つの手段で強制する。`cerno-core`の`Cargo.toml`に、IOのクレートを書かない。`crates/cerno-core/clippy.toml`の禁止リスト(M5)。cargo-denyの`wrappers`で、`ureq`と`rusqlite`への直接の依存を`cerno`だけに許す(X6)。
- **D-W2** `[Post-MVP]` crateをさらに分けるのは、§3.2の条件が起きたときにする。`xtask`は、Rustで書く最初の雑務が出たときに足す。
- **D-A1** `[MVP]`推論の並列は、同期のスレッドと`ureq`で作る(§3.3)。プロバイダのtraitは同期の関数にし、再生用のプロバイダも同じtraitを実装する。
- **D-A2** `[MVP]` TLSは`ureq`の既定(`rustls`、`aws-lc-rs`、`webpki-roots`)を使う。`x86_64-pc-windows-msvc`では追加の道具なしでビルドできる(M6)。OSの証明書ストアを使う`platform-verifier`と`win-system-proxy`は、TLSを検査する企業のプロキシの利用者が出てから足す(`[Post-MVP]`)。
- **D-A3** `[Bootstrap]`引数の解析は`clap`(derive、`default-features = false`)にする(§3.5)。
- **D-A4** `[Bootstrap]`エラーは`thiserror`だけで作り、`anyhow`は入れない。lintは§3.6の構成にする。`unsafe_code = "forbid"`を全crateに適用する。
- **D-A5** `[Bootstrap]` `panic`は既定のunwindのままにする。uvとripgrepはabortを使うが(§1.5)、`cerno`は解析中のpanicを1件の未判定に変えて続ける(§3.11)。サイズが問題になったら見直す。
- **D-S1** `[MVP]`ローカルのストアは、SQLite(`rusqlite`の`bundled`、WAL、`busy_timeout`、`synchronous = NORMAL`)の1ファイルにする。ユーザー単位のキャッシュのディレクトリに置き、パスにスキーマの版を入れる。書き込みは1件ごとに、`INSERT OR IGNORE`で行う。評価用の記録はJSONLでリポジトリに置く(§3.4)。
- **D-S2** `[Post-MVP]` redbの複数プロセスのモードは、公開から半年ほどたち、不具合の修正が落ち着いてから見直す(X1)。

### 4.3. 性能

- **D-P1** `[設計判断]`起動時間の目標を2つに分けて定義し直す。採否はPhase 1でオーナーが決める。
  - **プロセス内の滞在時間**(`main`の開始から終了まで)。対象ゼロで5ms以内、全件のキャッシュヒット(100単位)で15ms以内を候補にする。SQLiteを開いて100キーを読むのが約5ms(M2)なので、gitの読み方しだいで届く。
  - **呼び出し側の壁時計**。Windowsではプロセスの生成の約14msが下限になる(M1)。gitをサブプロセスで読むと45〜75ms、`gix`で読むと約27msになる。対象ゼロでp50が30ms以内、という目標は、gitをプロセス内で読む場合にだけ成り立つ。
  - hookが`sh`を経由する57〜77ms(M7)は`cerno`の外にあり、この目標に含めない。減らす手段はU2で確かめる。
- **D-P2** `[Bootstrap]`ベンチマークの土台は、`mise run bench`で起動の壁時計(対象ゼロ、全件ヒット)を測り、結果を記録するだけにする。CIの合否には使わない。`[MVP]`で、対象ゼロの経路がストアもプロバイダもTLSも作らないことを、決定論のテストで確かめる(§3.8)。`criterion`などのマイクロベンチは、熱い経路が実際にできてから足す(`[Post-MVP]`)。
- **D-P3** `[Post-MVP]`実行全体のメモ(HEADのOID、indexの状態、設定のハッシュから前回の結果を引く)は、D-P1の目標に届かないと分かったときだけ検討する。

### 4.4. テスト、評価、CI/CD

- **D-T1** `[Bootstrap]`テストの依存は`insta`、`insta-cmd`、`proptest`、`tempfile`にする。実行は`cargo nextest run`と`cargo test --doc`。`.config/nextest.toml`で、止まったテストを終了させる(X10)。
- **D-T2** `[Bootstrap]`テストは実物の鍵を読まず、ネットワークに出ない。再生用のプロバイダで記録に無いfingerprintが出たら、テストの失敗にする。
- **D-T3** `[MVP]`台本つきのサーバによる障害の注入、送信内容のスナップショット、漏洩のカナリアを入れる(§3.7)。
- **D-T4** `[MVP]`評価を3層に分け、Replay Evaluationに網羅率の検査を置く(§3.8)。`[Bootstrap]`では、`cerno-eval`に｢記録と正解ラベルから混同行列を出す｣1つのコマンドだけを作る。
- **D-T5** `[MVP]` Live Evaluationは手動の起動、Environmentの承認、ハーネスの上限で縛る(§3.8)。
- **D-C1** `[Bootstrap]` CIは、fmtとclippyをLinuxで、テストをLinuxとWindowsで走らせる。macOSはmainへのpushと週次にする。`permissions: contents: read`、同じrefの古い実行の取り消し、タイムアウトを付ける(L9)。
- **D-C2** `[Bootstrap]` `cargo deny check bans licenses sources`をPRで、`advisories`を週次で走らせる(§3.10)。
- **D-C3** `[MVP]`最初のリリースは手書きのmatrixで行う。ターゲットは`x86_64-pc-windows-msvc`、`aarch64-apple-darwin`、`x86_64-unknown-linux-gnu`から始める。ビルドの後、成果物をきれいなランナーに取得し、`--version`と再生のE2Eを走らせる(L12の翻訳)。
- **D-C4** `[Post-MVP]` cargo-dist、SBOM、コード署名、crates.ioへの公開は、求められてから入れる。

### 4.5. 信頼性とセキュリティ

- **D-R1** `[MVP]`未判定の理由の型を§3.11の分類で作る(型の定義だけは`[Bootstrap]`で置く)。`ProviderUnavailable`、`ProviderDeclined`、`ProviderMalformed`、`BudgetExhausted`、`DeadlineExceeded`、`EgressDenied`、`InputUnanalyzable`、`System2Aborted`、`Internal`である。名前はPhase 1で決める。
- **D-R2** `[MVP]`対象の列挙は`Result`を返し、空集合はgitが成功したときにだけ正常とする(C4)。
- **D-R3** `[MVP]`再試行は、回数、deadline、同じ実行の中での打ち切りで縛る。乱数と時計は注入する(§3.11)。
- **D-R4** `[MVP]` `--staged`はindexのblobを読む。読んだバイト列のハッシュをfingerprintに使う。
- **D-R5** `[MVP]`ロックはSQLiteのものだけを使い、自前のロックファイルを作らない(C3)。
- **D-R6** `[MVP]`解析の単位ごとに`catch_unwind`でpanicを捕まえ、未判定に変える。
- **D-X1** `[MVP]` §3.12のS1〜S3、S8〜S17、S19〜S21のうち`[MVP]`のものを入れる。Coreに関わるのは、設定の信頼の階層(S12)、送信の候補の限定(S8)、キャッシュに本文を持たないこと(S15)である。
- **D-X2** `[Post-MVP]` System 2は、権限の境界の型(ツールの一覧、上限)だけをMVPで決め、実装はSystem 1の評価が安定してからにする(S5〜S7)。
- **D-X3** `[Non-Goal]`記録への署名、鍵をOSの資格情報ストアに保存する機能は作らない。

## 5. 未検証事項

Phase 1の前にNeonが確かめるとよい順に並べた。｢影響｣は、結果で変わる判断を指す。

| # | 確かめること | 方法 | 影響 |
|---|---|---|---|
| U1 | gitの状態をプロセス内で読む費用を、どこまで下げられるか。`gix::open`の約10msの内訳と、`.git/HEAD`とindexを直接読む場合の時間 | M1のプローブを拡張する。ステージ済みの差分の列挙までを測る | D-P1。Research 02のgitの読み方の選定 |
| U2 | Windowsでhookを`sh`なしで起動できるか。`.git/hooks/pre-commit.exe`を直接置けるか。`jigu`とmiseを経由する起動の費用 | 実際のコミットで、hookの開始から終了までを測る | D-P1。Research 03のhookの設計 |
| U3 | M1〜M4の再現性。ほかの機械、Defenderの除外の有無、コールドスタート(再起動の直後)、macOSとLinux | 同じスパイクを走らせる | D-P1、D-S1 |
| U4 | 一時ファイルの`rename`と、読み手が開いている最中の置き換え。ウイルス対策の走査による一時的な失敗 | M4に読み手のプロセスを足す | ファイルの方式を補助に使うとき |
| U5 | 書き込みの途中でプロセスを強制終了したときの、SQLiteとJSONLの状態 | 書いているプロセスを止め、次に開いて確かめる | D-S1、C3 |
| U6 | miseの`github:`バックエンドが、privateのリポジトリと、想定するアセットの名前で動くか。`cargo-nextest`、`cargo-deny`、`cargo-insta`、`hyperfine`をWindowsで最も速く入れられるバックエンド | 試しのリリースを作って入れる | D-C3、D-L1 |
| U7 | crate別の`clippy.toml`が、ルートの`clippy.toml`を継承するか置き換えるか。`wildcard_enum_match_arm`がworkspaceの全体で実用になる量の警告で済むか | 検証用のworkspaceにルートの設定を足す。最初の実装で数える | D-A4。ノイズが多ければ、`cerno-core`の`lib.rs`の属性に移す |
| U8 | 候補のプロバイダで、タイムアウトしたリクエストや切断したリクエストが課金されるか。同じリクエストの重複を防ぐ手段(冪等キー)があるか | Research 01の一次仕様と、最小の実行 | 再試行の回数(D-R3)、同期の選択の根拠(D-A1) |
| U9 | 候補のプロバイダのAPIが、HTTP/1.1の単発のリクエストで完結するか。`ureq`がHTTP/2に対応しないという理解が正しいか | Research 01の仕様と、`ureq`の文書 | D-A1。HTTP/2、gRPC、双方向のストリームが必須なら、非同期に変える |
| U10 | 候補のプロバイダに、プロジェクト単位か鍵単位の利用額の上限があるか | Research 01の仕様 | S17、D-T5 |
| U11 | 候補のプロバイダの、課金の区分ごとのデータの保持と学習への利用の規約 | Research 01の仕様 | S21 |
| U12 | GitHubのEnvironmentの必須レビュアが、今の料金プランのprivateのリポジトリで使えるか | 設定の画面と文書 | D-T5 |
| U13 | artifact attestationが、privateのリポジトリで使えるか | 文書(今回取得したページには記載が無かった) | §3.10 |
| U14 | 名前の衝突。crates.ioの`cerno-core`と`github.com/cebor/cerno`(K25)が、どの領域のプロジェクトか。公開するcrateの名前とバイナリの名前をどうするか | 相手のリポジトリを読む | 公開時の名前。内部のcrateを公開しないなら影響は小さい |
| U15 | `aarch64-pc-windows-msvc`とmuslのターゲットで、`aws-lc-rs`と`rusqlite`の`bundled`が追加の道具なしでビルドできるか | CIのランナー(`windows-11-arm`など)でビルドする | ターゲットの追加(D-C3) |
| U16 | 行の混ざりが無かったJSONLの追記(M4)が、保証された性質か、この環境での観察か | 文書の確認と、大きな行での試験 | 記録の直接の追記を使うとき |
| U17 | `process-wrap`が`unsafe_code = "forbid"`のcrateから使えるか(マクロの展開に`unsafe`が出ないか) | 依存に足してビルドする | System 2で外部のプロセスを使うとき(S6) |
| U18 | cargo-distの`github-attestations`の3キーと、CHANGELOGからリリースノートを作る挙動(X5は要約に基づく) | 原文の確認 | D-C4 |
| U19 | 評価データ1回分のLive Evaluationの費用と所要時間 | Research 01の単価と、評価データの大きさ | D-T5の上限の値 |
| U20 | CIの1回の所要時間と月の実行の回数。C10の見積もりの前提 | Bootstrapの後に計測する | D-C1 |

## 付録A. スパイクの方法

- **起動の壁時計(M1、M7)**。計測用のRustのバイナリが、対象を`std::process::Command`で起動して終了を待つ。標準出力と標準エラーは捨てる。最初の5回を捨て、続く100回か200回の所要時間から、最小、中央値、95パーセンタイルを取った。
- **プロセス内の時間(M2)**。対象のバイナリの中で`std::time::Instant`で測り、3回走らせた範囲を書いた。
- **ストア(M1、M2、M4)**。64桁の16進のキーと約300バイトの値を1万件入れた。SQLiteは`WITHOUT ROWID`の表でWAL、redbは既定の設定、ファイルは`objects/<先頭2桁>/<残り>`に置いた。同時書き込みは、8つのプロセスをシェルから同時に起動し、それぞれが同じ300キーを1件ずつ書いた。
- **git(M1、M2)**。対象はlatticeのリポジトリ。サブプロセスには`GIT_OPTIONAL_LOCKS=0`を付けた。`gix 0.91.0`は`default-features = false`、featureは`index`と`sha1`。
- **lint(M5)**。`core`と`shell`の2クレートのworkspaceを作り、§3.6のlintと`crates/core/clippy.toml`を置いて、`cargo clippy --workspace`と`cargo test --no-run`の診断を読んだ。
- **限界**。計測は1台で、ファイルのキャッシュが温まった状態である。バイナリは一時ディレクトリに置いた。再起動の直後の値、ほかのOSの値は取っていない(U3)。
- **ソース**。一時領域の`C:\Users\maru3\AppData\Local\Temp\claude\d183095e34a8f0a4\d5744b02-ff55-4f3b-916a-1ab4e5dfc56e\scratchpad\spike`、`C:\Users\maru3\AppData\Local\Temp\claude\d183095e34a8f0a4\d5744b02-ff55-4f3b-916a-1ab4e5dfc56e\scratchpad\gixspike`、`C:\Users\maru3\AppData\Local\Temp\claude\d183095e34a8f0a4\d5744b02-ff55-4f3b-916a-1ab4e5dfc56e\scratchpad\lintcheck`にある。再起動や掃除で消えるので、残すならリポジトリの外の恒久的な場所へ移す。

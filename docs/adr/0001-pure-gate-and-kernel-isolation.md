# ADR-0001: Pure Gate、4クレートDAG、`cerno-kernel`の`no_std`隔離

- ステータス: 承認済み(2026-12-13)
- 範囲: `[Bootstrap]` / `[MVP]`

## コンテキスト

`cerno`は個人オーナー+複数AIエージェントによる並列開発を前提とする。既存実装(`mizchi/jev-lint`)では、観測(推論)と判定(しきい値)の結合や、IO層と純粋ロジックの混在、浮動小数点スコアの丸め差、`crates.io`の`cerno-core`名前衝突(第三者`cebor/cerno`)が設計リスクとして判明した。

## 決定

1. **4クレート単方向DAG**を採用する: `cerno-eval ──▶ cerno ──▶ cerno-extract ──▶ cerno-kernel`。
   - 内部純粋クレート名は`cerno-core`を避けて`cerno-kernel`とする。
   - 抽出層(`cerno-extract`)を純関数`&[u8] -> Subject`として分離し、言語別実装とゴールデンテストを独立させる。
2. **`cerno-kernel`は`#![cfg_attr(not(test), no_std)]` + `alloc`**とし、CIで`cargo build -p cerno-kernel --target x86_64-unknown-none`を実行して推移的依存を含むIO混入をコンパイラ水準で阻止する。
3. **スコアは整数ppm(`Score(u32)`, `0..=1_000_000`)**とし、JSONの生の十進表記(`RawValue`)から偶数丸めで構築する。`f64`の`NaN`やプラットフォーム丸め差を排除し、`Ord`/`Eq`/`Hash`を全順序とする。
4. **しきい値帯は`GateBand::new`で起動時に1回検証**する。モデルの値域`ScoreRange`(例: Gemini `10_000..=990_000`、SystemOne `0..=1_000_000`)とゆらぎ幅`PpmDelta`から実効境界を計算し、到達不能な上側境界は`AutomationCapped`へ正規化する。`evaluate_gate`は加減算を持たない純粋･全域･単調関数とする。
5. **2段会計(`CommentTally` & `CaseTally`)**で列挙した全対象を閉じ、不整合は`Defect`として検出する。

## 帰結

- Coreの純粋性と網羅性(`wildcard_enum_match_arm`、`Default`禁止)がコンパイラとCIで機械強制される。
- `cerno-kernel`のテストはCコンパイラやネットワークを待たず数秒で完結する。
- `cerno-kernel`に追加する依存は`no_std`+`alloc`対応に限定される。

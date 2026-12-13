# リリース手順(`docs/release.md`)

`cerno`の3 OSビルド･Windows CRT非依存検証･GitHub Release公開･クリーンランナースモークの手順をまとめる。

## 1. 対象ターゲットとアセット命名

`mise use github:Maru32768/cerno`がOS･アーキテクチャから自動選択できる標準命名を使う。

| ターゲット | ランナー | アーカイブ名 | 特徴 |
|---|---|---|---|
| `x86_64-unknown-linux-gnu` | `ubuntu-latest` | `cerno-v<ver>-x86_64-unknown-linux-gnu.tar.gz` | `lto = "fat"`、`strip = true` |
| `aarch64-apple-darwin` | `macos-latest` | `cerno-v<ver>-aarch64-apple-darwin.tar.gz` | Apple Siliconネイティブ |
| `x86_64-pc-windows-msvc` | `windows-latest` | `cerno-v<ver>-x86_64-pc-windows-msvc.zip` | `.cargo/config.toml`の`+crt-static`有効 |

加えて全アーカイブのSHA-256を収めた`SHA256SUMS.txt`を添付する。

## 2. Windows CRT非依存チェック

`.github/workflows/release.yml`のWindowsジョブは、リリースビルド直後に`dumpbin /dependents target/x86_64-pc-windows-msvc/release/cerno.exe`を実行し、`VCRUNTIME140`または`api-ms-win-crt-`が1件でも含まれていればビルドを失敗させる。

ローカルで同じ検査を行う例(Visual Studio Build Tools導入済みWindows):

```powershell
cargo build --release -p cerno
dumpbin /dependents target\release\cerno.exe
```

## 3. リリース手順

1. `Cargo.toml`の`[workspace.package].version`と`CHANGELOG.md`を更新して`master`へコミットする。
2. `jigu gate`および`mise run eval-anchoring`･`mise run eval-t2`の通過を確認して`origin/master`へpushする。
3. 注釈付きタグを作成してpushする:
   ```bash
   git tag -a v0.1.0 -m "Release v0.1.0"
   git push origin v0.1.0
   ```
4. `.github/workflows/release.yml`が3 OSビルド→`dumpbin`検証→GitHub Release公開→3 OSクリーンランナーでの`mise use -g github:Maru32768/cerno@v0.1.0`スモーク(`cerno --version`･`cerno info --json`･オフライン`cerno check --staged`)まで自動で実行する。
5. 全ジョブ緑を確認して完了する。

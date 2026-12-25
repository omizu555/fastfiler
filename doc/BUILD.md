# FastFiler ビルド & 開発 & リリースガイド

最終更新: 2026-12-25

iced 0.14 を使った Rust だけの構成。依存は crates.io のものだけで、Node や WebView2 は要らない。

---

## 1. 必要環境

| 項目 | バージョン | 備考 |
|---|---|---|
| OS | Windows 10 / 11 (x64) | iced は他 OS も対応するが、シェル統合 (fastfiler-win/domain) は Windows 専用 |
| Rust | **1.95.0** | `rust-toolchain.toml` の指定を rustup が自動で取得する |
| MSVC Build Tools | Visual Studio 2022 Build Tools | "C++ build tools" + Windows 10/11 SDK |

補足:
- `.cargo/config.toml` で `check-revoke = false` を設定済み
  (証明書失効サーバへ到達できないネットワークでの取得失敗
  `CRYPT_E_NO_REVOCATION_CHECK` 回避。不要な環境では削除可)。
- ネットワークが要るのは、依存を取得する初回のビルドだけ。

---

## 2. クイックビルド

### 開発ビルド

```powershell
cargo run -p fastfiler-iced
```

初回はフルビルドで数分。以降のインクリメンタルは数秒。

### リリースビルド

```powershell
cargo build -p fastfiler-iced --release
.\target\release\fastfiler.exe
```

LTO と `codegen-units=1` のため、開発ビルドより時間がかかる。できるのは約 9.6MB の単体で動く exe (0.2.9 の時点)。

依存やビルドキャッシュが原因の問題を疑うときは、`cargo clean --profile dev` してからやり直す。
`target\release` の exe を起動して使っているときは、ただの `cargo clean` は使わない (使用中の exe を消せずに止まる)。

---

## 3. ワークスペース構成

```
crates/fastfiler-domain   OS/ファイル操作ライブラリ (GUI 非依存)
crates/fastfiler-core     状態遷移 (フレームワーク非依存・単体テスト対象)
crates/fastfiler-win      Win32 相互運用 (OLE D&D / フォント列挙 / 多重起動 / ほかのアプリでも効くキー)
crates/fastfiler-iced     GUI バイナリ (これをビルドする。bin 名 fastfiler)
```

- iced は 0.14.0 に固定 (`=0.14.0`)。更新するときは [ADR 0013](./ADR.md) の検証項目を確かめる。
- アーキテクチャの詳細は [`ARCHITECTURE.md`](./ARCHITECTURE.md)。

---

## 4. 開発メモ

- デバッグ起動でコンソールにパニックが出る (`RUST_BACKTRACE=1` 推奨)。
- ユーザーデータは `%APPDATA%\FastFiler\` 配下:
  - `session.json` — セッション (タブ / 分割 / 列幅 / ロック / ウィンドウ位置)
  - `settings.json` — 設定 (テーマ / スタイル / フォント / レンダラ / タブ列数 / 保存した検索 など)
  - `hotkeys.json` — ホットキーの割り当て
  - `themes/` / `commands/` / `templates/` — 利用者が置くテーマ、コマンド、雛形
  - `ole_diag.log` — ドラッグ&ドロップの診断ログ (1MB を超えると作り直す)
  - 旧版 (`gpui_` / `iced_` 接頭辞) のファイルは、初回起動時に読んで引き継ぐ (元のファイルは変えない)
  - 既定値に戻す方法は [USAGE §6](./USAGE.md) (`.bak` や旧版のファイルが残っていると、そこから戻る)
- 速さとメモリの測り方、開閉でメモリが戻ることの確かめ方は [ARCHITECTURE §7](./ARCHITECTURE.md)。
- iced の API は docs.rs/iced と、公式リポジトリの examples で調べる。

---

## 5. リリース手順 (ZIP 配布)

| 項目 | 値 |
|---|---|
| バージョン | タグとリリースの名前 (`X.Y.Z`) |
| プラットフォーム | Windows 10 / 11 (x64) のみ |
| 配布形式 | 単一実行ファイル `fastfiler.exe` (ZIP) |
| ランタイム依存 | なし (WebView2 不要) |

### リリース前チェックリスト

コード品質:

- [ ] `cargo fmt --all -- --check` (差分なし)
- [ ] `cargo clippy --workspace --all-targets -- -D warnings`
- [ ] `cargo test`
- [ ] `cargo test -p fastfiler-iced --test real_window -- --ignored --test-threads=1`
      (本物の窓が 1 分ほど出たり消えたりする)

動作確認 (手動):

- [ ] 起動 → 前回セッション (タブ / 分割 / ウィンドウ位置) が復元される
- [ ] フォルダ展開速度 (`C:\Windows\System32` を開いて即時表示)
- [ ] タブとペインの開閉を繰り返しても、メモリが元に戻る (`FASTFILER_STRESS=50`)
- [ ] D&D (ペイン間 / エクスプローラ相互 / 右ボタンドラッグのメニュー)
- [ ] コピー / 切り取り / 貼り付け (エクスプローラ相互) + 進捗表示
- [ ] リネーム / 新規フォルダ / 新規ファイル (日本語 IME 入力)
- [ ] ごみ箱削除 (複数選択) と Ctrl+Z での取り消し
- [ ] ワークスペースツリー (展開 / フォーカスペインに開く / 幅変更)
- [ ] 右クリックメニュー (行 / 背景 / Shift+右クリックのシェルメニュー)
- [ ] 検索 (Ctrl+F) と検索の窓 (Ctrl+Alt+F を、ほかのアプリの使用中に)
- [ ] 設定画面 (テーマとスタイルはすぐに、フォントは再起動後に変わる)

### ビルドと梱包

配布するのは `fastfiler.exe` だけを入れた `fastfiler.zip`。普通にビルドすると、依存クレートの場所
(`C:\Users\<ユーザー名>\.cargo\...`) が実行ファイルに入るので、置き換えてからビルドする。

```powershell
$u = $env:USERPROFILE
# 後に書いたものが優先されるので、広い範囲を先に置く
$env:CARGO_ENCODED_RUSTFLAGS = @(
    "--remap-path-prefix=$u=~"
    "--remap-path-prefix=$u\.cargo=cargo"
    "--remap-path-prefix=$u\.rustup=rustup"
    "--remap-path-prefix=$PWD=src"
) -join [char]0x1f
cargo build --locked -p fastfiler-iced --release
$env:CARGO_ENCODED_RUSTFLAGS = $null

# 何も出なければよい
Select-String -Path target\release\fastfiler.exe -Pattern $env:USERNAME -SimpleMatch -List
Compress-Archive -Path target\release\fastfiler.exe -DestinationPath fastfiler.zip
```

### タグとリリース

タグは版の番号だけ (`0.2.9`)。`Cargo.toml` の `version` は変えていない。

```powershell
git push origin main
gh release create X.Y.Z fastfiler.zip --target main --title X.Y.Z --notes-file notes.md
```

### 既知の制限 (リリースノートに記載)

[doc の README](./README.md) の「まだ無いもの」を転記する。

# FastFiler

縦タブ + 任意分割ペイン を備えた **Windows 向け高速ファイラ**。
GUI は **iced** (0.14) ベース。Windows エクスプローラの遅さに耐えられず AI に作ってもらいました。

> - 旧 Tauri 2 + Solid.js 実装は 2026-05 のリファクタで削除。
>   最終地点はタグ `archive/tauri`。
> - 旧 floem 実装はタブ/ペイン開閉でメモリが増殖する構造問題があり、
>   2026-06 に GPUI へ全面移植 ([ADR 0012](./doc/adr/0012-migrate-floem-to-gpui.md))。
> - GPUI 実装は vendor 依存・ライセンス・テスト不能の負債があり、
>   2026-07 に iced へ全面移植 ([ADR 0013](./doc/adr/0013-migrate-gpui-to-iced.md))。
>   GPUI 版は削除済み (最終地点はタグ `archive/gpui-final`、移行作業ブランチは
>   `archive/iced-rewrite`。例: `git switch -c gpui archive/gpui-final` で復元)。

## 中核アイデンティティ

FastFiler が何を目指し、何を**捨てている**かは [`CONTEXT.md`](./CONTEXT.md) に
まとめてあります。要点だけ:

1. **縦タブ + 任意分割ペイン** (最重要 — 大量フォルダの同時操作)
2. **速度** (System32 のような数万件フォルダでも瞬時。10 万行 60fps の仮想リスト)
3. **Windows との深い統合** (シェル / OLE D&D / 既定ハンドラ)
4. **拡張性** (ユーザーコマンド + ホットキー + テーマの 3 軸に限定)

写真整理用ファイラやプラグイン基盤ではありません。
何を持たないかの根拠は [`doc/adr/`](./doc/adr/) を参照してください。

## ドキュメント

| ドキュメント | 内容 |
|---|---|
| [CONTEXT.md](./CONTEXT.md) | 中核アイデンティティと用語の定義 |
| [doc/README.md](./doc/README.md) | **doc フォルダの案内** + 実装状況サマリ (まずここ) |
| [doc/USAGE.md](./doc/USAGE.md) | 使い方ガイド (操作リファレンス) |
| [doc/THEMES.md](./doc/THEMES.md) | テーマのカスタマイズ (JSON / 全色キーの説明) |
| [doc/COMMANDS.md](./doc/COMMANDS.md) | ユーザーコマンド (commands.json の書き方) |
| [doc/HOTKEYS.md](./doc/HOTKEYS.md) | ホットキーのカスタマイズ (全アクションの説明) |
| [doc/ARCHITECTURE.md](./doc/ARCHITECTURE.md) | クレート構成 / 状態モデル / 拡張ポイント |
| [doc/BUILD.md](./doc/BUILD.md) | ビルド & 開発 & リリース手順 |
| [doc/IDEAS.md](./doc/IDEAS.md) | 機能アイデアの採否台帳 |
| [doc/adr/](./doc/adr/) | アーキテクチャ意思決定記録 (ADR) — 何を捨てたか・なぜか |
| [doc/plan/](./doc/plan/) | 実装計画 (日付付き、作業ログ含む) |

## ディレクトリ構成

```
fastfiler/
├ Cargo.toml             # workspace
├ CONTEXT.md             # 中核アイデンティティ + 用語
├ crates/
│  ├ fastfiler-domain/   # OS/ファイル操作ライブラリ (GUI 非依存)
│  ├ fastfiler-core/     # フレームワーク非依存の状態遷移 (Elm 型 update、単体テスト対象)
│  ├ fastfiler-win/      # Win32 相互運用の薄い皮 (OLE D&D / フォント / 多重起動)
│  └ fastfiler-iced/     # iced GUI バイナリ (bin 名 fastfiler)
└ doc/                   # ドキュメント (案内は doc/README.md)
   ├ adr/                # ADR (意思決定記録)
   └ plan/               # 実装計画 (日付付き md)
```

## ビルドと起動

```powershell
cargo build -p fastfiler-iced --release
.\target\release\fastfiler.exe
```

開発時は `cargo run -p fastfiler-iced`。
テストは `cargo test`。窓の位置の復元や検索の窓は、本物の窓を出して確かめる (使用中の
FastFiler や設定には触れない。1 分ほど窓が出たり消えたりする):

```powershell
cargo test -p fastfiler-iced --test real_window -- --ignored --test-threads=1
```

## 主な操作

| 操作 | キー / マウス |
|---|---|
| タブ追加 / 切替 / 閉じる | ＋ボタン / クリック・Ctrl(+Shift)+Tab / × |
| ペイン分割 / 閉じる | ペイン右上 ↔ ↕ × |
| ペイン境界 / ツリー幅 | ドラッグでリサイズ |
| フォーカスペイン巡回 | F6 (青枠が宛先) |
| 選択 | クリック / Ctrl+クリック / Shift+クリック / Shift+矢印 / Ctrl+A / 文字キー (先頭一致で移動) |
| 開く / 親へ / 更新 | Enter・ダブルクリック / Backspace / F5 |
| リネーム / 新フォルダ / 新ファイル | F2 / F7 / F8 (IME 対応入力) |
| コピー / 切り取り / 貼り付け | Ctrl+C / X / V (エクスプローラ相互運用) |
| 削除 (ごみ箱) | Delete |
| 右クリック | コンテキストメニュー (行 / 背景 / フッタ。Shift+右 = シェルメニュー) |
| D&D | ペイン間 / エクスプローラと相互 (右ボタンドラッグのメニュー対応) |
| 検索 | Ctrl+F (表示中のフォルダの下) / Ctrl+Alt+F (PC 全体。ほかのアプリの使用中も可) |
| 元に戻す | Ctrl+Z (リネーム・移動・ごみ箱送り) |
| ワークスペースツリー | 「ツリー」ボタンで表示切替、クリックでフォーカスペインに開く |
| 設定 | 「設定」ボタン (テーマ / スタイル / フォント / レンダラ / ホットキー) |

タブ / 分割構成 / ウィンドウ位置はセッション保存され、次回起動時に復元されます
(`%APPDATA%\FastFiler\session.json`。旧 gpui_/iced_ 接頭辞のファイルからは自動移行)。

## バージョン

- **iced 版 (現行)**: GPUI 版の全機能パリティ + 単体テスト 82 本 +
  メモリ健全性の実測保証 (タブ/ペイン 50 開閉でスレッド・ハンドルが完全復帰) +
  省メモリレンダラ既定 (WorkingSet ~28MB)。
- 旧 GPUI 版 / floem 版: 削除済み (git 履歴参照)。

## ライセンス

FastFiler は **MIT OR Apache-2.0** のデュアルライセンスで配布されます
([`LICENSE-MIT`](./LICENSE-MIT) / [`LICENSE-APACHE`](./LICENSE-APACHE))。

> 旧 GPUI 版は vendor に GPL クレート (zlog/ztracing) を含むため GPL-3.0 でした。
> iced 移行 (ADR 0013) で GPL 依存が無くなり、デュアルライセンスへ変更しています。

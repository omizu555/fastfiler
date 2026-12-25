---
name: iced-rewrite
description: FastFiler (iced 版) の作業規約。fastfiler-core/fastfiler-iced/fastfiler-win クレート・仮想リスト・OLE D&D・IME などに触れる作業に着手するとき、または「iced」に関する作業を頼まれたときに必ず最初に読む。
---

# iced-rewrite 作業スキル

FastFiler の作業の入口 (GPUI から iced への移行は 2026-07-04 に完了)。
**どのセッションも、作業前にこの順で読むこと**:

1. `doc/ARCHITECTURE.md` — 設計 (クレート構成 / 状態と更新 / Win32 / 検索 / 性能の基準)
2. [LESSONS.md](./LESSONS.md) — 過去セッションの学び (ハマりどころ・速い書き方)
3. 必要に応じて: `doc/USAGE.md` (挙動の一次情報) / `doc/ADR.md` (決定と理由) /
   `CONTEXT.md` (用語と価値の優先軸) / 担当の GitHub Issue

## 鉄則

- **迷ったら core へ** (純状態・純ロジック → `fastfiler-core`、HWND 必須 → `fastfiler-win`、
  描画と入力変換 → `fastfiler-iced`)。core に置いたものには単体テストを書く。
- **update は I/O 禁止**。副作用は `Effect` を返して iced 層で実行 (ARCHITECTURE §2)。
- ADR の不採用機能 (プラグイン/ターミナル/プレビュー/ペイン連動) を復活させない。
  凍結機能 (`doc/IDEAS.md` の凍結メモ) を実装しない。
- 機能挙動に触れたら `doc/USAGE.md` を更新。重い決定は `doc/ADR.md` に次の番号で足す。
- 設計を変えたら `doc/ARCHITECTURE.md` を更新。作業の経緯はコミットメッセージに書く。

## 複数セッション並行の規約

1. 着手前に GitHub Issue に**自分をアサイン + 着手コメント** (`gh issue edit N --add-assignee @me`)。
   既にアサインがある Issue には触らない。
2. 並行時は `git worktree add -b <topic> ../fastfiler-<topic> main` で分離し、
   トピックブランチ → `main` へマージ (iced-rewrite ブランチは合流済みで削除。
   旧ブランチの最終地点はタグ `archive/*` に保存 — README「旧実装」参照)。
3. LESSONS.md と Issue コメントが共有記憶。セッション終了時に必ず書き残す。

## ビルド / 検証

```powershell
cargo build -p fastfiler-iced            # 開発ビルド
cargo run -p fastfiler-iced              # 起動
cargo test -p fastfiler-core -p fastfiler-domain   # 単体 + 統合テスト
# 本物の窓を出すテスト (窓の開閉・復元・フォーカスに触れたとき)
cargo test -p fastfiler-iced --test real_window -- --ignored --test-threads=1
```

- メモリ検証: タブ/ペインを 50 回開閉し、`PANES_ALIVE` 相当の計装で
  ベースライン復帰を確認 (ARCHITECTURE §7 B-3)。スレッド/ハンドル数は タスクマネージャ or
  `Get-Process fastfiler | Select-Object Threads,HandleCount`。
- 性能検証: ARCHITECTURE §7 の表 (B-1〜B-5) と、同じ条件で比べる。

## 作業後セルフレビュー (必須 — 自己成長ループ)

Rust コードを変更した作業を終えるときは、停止する前に以下を実施する。
未実施のまま停止しようとすると **Stop フック** (`.claude/hooks/selfreview-check.sh`) が
1 回ブロックして差し戻す。

1. **機械チェック**: `cargo fmt --all -- --check` / `cargo clippy --workspace --all-targets -- -D warnings` /
   `cargo test -p fastfiler-core -p fastfiler-domain`
2. **品質レビュー**: 差分が大きい・リスクが高い変更は `/code-review` (バグ検出) や
   `/simplify` (簡素化) を実行する
3. **性能チェック**: ホットパス (一覧描画 / listing / アイコン / ソート / 起動) に触れたら
   該当ベンチ (ARCHITECTURE §7 の B-1〜B-5) を再計測し、前回値と比較する
4. **改善提案の報告 (必須)**: 最終報告に「改善提案」節を設け、次の 4 観点で具体的に
   (file:line 付き)。**提案止まりにする** (勝手にスコープを広げて実装しない):
   - 高速化 — 「〜すればもう少し高速化できます」
   - 簡潔化 — 「〜でコードがきれいになります」
   - 設計 — ARCHITECTURE の原則 (§1〜§3) からの逸脱と直し方
   - テスト — 不足しているテストケース
5. **学びの還元 (自己成長)**: 一般化できる知見 (ハマりどころ・iced の癖・速い書き方) は
   [LESSONS.md](./LESSONS.md) へ追記する。SKILL.md 本体の規約を変えるべきと気づいたら、
   変更案を報告した上で SKILL.md を更新する (このスキル自体が成長対象)
6. **スタンプ**: `date > .claude/.selfreview-stamp` (bash で実行。フックの解除)

作業が途中で停止する場合: 現状を一言報告し、スタンプだけ実行して停止してよい
(セルフレビューは作業完了時にまとめて実施)。

## コミット規約

現行踏襲 (日本語、conventional 風):
`feat(iced): …` / `feat(core): …` / `refactor(core): …` / `fix(win): …` / `docs: …`

## 技術メモ (ハマりどころの先例)

- **iced は 0.14.0 固定** (IME 初対応・マルチウィンドウ修正はこの版から。0.13 は不可)。
- **HWND 取得**: iced 0.14 は `window::run` タスク (PR #2718) で native handle に
  クロージャアクセスする方式 (ハンドルは非 Clone・短命)。**HWND を isize で取り出して
  保持**し domain へ渡す (GPUI 版 pane.rs:3791 `hwnd_of` と同じ流儀)。
  `iced::window::raw_window_handle` が re-export されている。
- **IME**: over-the-spot 方式 (`InputMethod::Enabled { cursor, preedit, .. }`)。
  Windows の言語切替後に候補ウィンドウ位置が壊れる open バグ iced#3189 に注意
  (S-1 スパイクの必須確認シナリオ)。
- **OLE 送信**: iced 版は UI スレッドで `ole_dnd::start_drag` を同期に呼ぶ (`app/ole.rs`)。
- **OLE 受信**: winit 既定のドロップ登録を無効化 (`with_drag_and_drop(false)` 相当。
  iced の `window::Settings` から指定できるか要確認、不可なら `RevokeDragDrop` → 再登録を
  検証) してから `domain::ole_dnd::register_drop_target(hwnd, ..)`。右ボタンは
  `grfKeyState` の MK_RBUTTON で判別。
- **UI スレッド再入禁止**: ShellExecuteW / プロセス起動 / モーダル系 Win32 呼び出しは
  必ず別スレッド (domain shell.rs が STA ワーカーを持っている。無改造で使う)。
- **domain イベント**: `ChannelSink` (async-channel) → `iced::Subscription` 1 本に集約し、
  イベントへ PaneId を載せて update で振り分ける。ペイン close 時はリソース表から
  watcher を `unwatch` (リーク検証は B-3)。
- **デバウンス既定値**: watcher 再読込 150ms / セッション保存 800ms / ジョブ進捗 80ms
  (現行値を変えない)。

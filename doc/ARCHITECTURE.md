# FastFiler アーキテクチャ (iced 版)

最終更新: 2026-12-25 (GPUI 版の説明が残っていた部分を今のコードに合わせ、移行計画書と検索の設計書の要点をここへ移した)

なぜこの形にしたかは [ADR.md](./ADR.md) (GUI は 0013、検索は 0014)。

---

## 1. クレート構成

```
crates/
├── fastfiler-domain/   OS とファイル操作 (GUI 非依存)
│                       fs / file_ops / file_jobs / copy_tree / trash / watcher / undo /
│                       shell / win_clipboard / virtual_files / ole_dnd / icons /
│                       search / query (検索の言葉) / ledger (FileDaicho の台帳) ほか
├── fastfiler-core/     状態と更新 (I/O なし、OS と GUI の型を使わない、単体テストの対象)
│                       app_model / model (ペイン) / bsp (分割) / tree / search_window /
│                       saved_searches (検索の ★)
│                       update_app → update (更新) / effect (副作用の指示) / selection /
│                       transfer (衝突の解決) / menu / session / persist / scrollbar
├── fastfiler-win/      窓 (HWND) が要る Win32 の配線
│                       drop_target / single_instance / window_interop / global_hotkey / fonts
└── fastfiler-iced/     iced の GUI (bin 名 fastfiler)
    ├── main.rs         起動だけ (レンダラの選択、多重起動、OLE の初期化)
    ├── app.rs          App、Msg、update、subscription
    ├── app/            view / input (キー) / run (Effect の実行) / ole (外部 D&D) /
    │                   placement (窓の位置) / settings / search_window
    ├── effects.rs      Effect → Task と domain の呼び出し。domain からのイベントの受け口
    ├── widgets/        直描きの部品 (file_list / tree_list / tab_bar / context_menu / scrollbar)
    └── settings.rs / settings_view.rs / hotkeys.rs / theme.rs
```

**置き場所の決め方**: 状態と判断は core、窓が要るものは win、描画と入力の変換は iced。
迷ったら core に置く。テストが書け、次に GUI を替えるときも残る。

---

## 2. 状態と更新の流れ

```
入力 ─ Msg → core の update_app → Vec<Effect> → iced の run_effects → domain / OS
                    ↑                                                    │
                    └── AppMsg ← DomainEvent ← domain_channel ← EventSink ┘
```

- **update は I/O をしない。** 副作用は `Effect` で返し、iced 側が実行する。
  ロック中のタブ、衝突の一括解決といった規則を、窓なしで単体テストできる。
- 状態は `AppModel` が 1 か所で持つ。ペインは `SlotMap<PaneId, PaneState>` に入り、
  タブは分割の木 (`PaneNode`) から `PaneId` で指す。
- ペインに重ねて出すもの (パス入力、モーダル、メニュー、衝突の確認) は `Overlay` 1 つにまとめ、
  同時に 1 つしか出さない。後から届いた確認は `waiting_dialogs` に並べる。
- フォルダの読み込みは世代番号 (`load_gen`) で見分け、古い結果は捨てる。
- 待ち時間: 監視からの読み直し 150ms / セッションの保存 800ms / ジョブの進捗 80ms。

**ペインを閉じたときの解放**: `panes` から除くと `Effect::PaneClosed` が出て、iced 側が監視と検索を止める。
持ち主が 1 か所なので、閉じ忘れが起きにくい。生存数は `PANES_ALIVE` で数えている (§7 の B-3)。

---

## 3. domain との境界

接続点は 2 つだけ。

1. 関数の呼び出し (`fs::list_dir` / `file_ops` / `shell` など)。`effects.rs` と `app/run.rs` から呼ぶ。
2. 別スレッドからの知らせ (`EventSink`)。監視、ジョブ、検索が JSON で送り、アプリに 1 本の
   `domain_channel` を通って、core の `DomainEvent` で型付きになる。

`Effect` を出す前提の登録 (ジョブの持ち主など) は、スレッドを起こす**前**に済ませる。
速いジョブの完了に追い越されるため。

---

## 4. 描画

- 一覧とツリーは、見えている行だけを自前で描く。行を子 widget にすると、数万行で木の組み立てが
  追いつかない (iced 0.14 に仮想リストは無い)。
- 並べ替えのキーと表示用の文字列は、読み込んだときに作っておく (`Entry`)。
- 既定のレンダラは省メモリの tiny-skia。クリップと差分描画に癖があり、はみ出しは文字の切り詰め
  (`ellipsize`)、残像は背景色をわずかに揺らして (`Shake`) 避けている。
  詳しくは [LESSONS.md](../.claude/skills/iced-rewrite/LESSONS.md) の「tiny-skia」。

---

## 5. Win32 との連携

- HWND は `window::run` で取り出し、`isize` で持つ。iced 側に `windows` クレートの型を出さない。
- **外部からのドロップ**: iced の受け取りを切り (`drag_and_drop=false`)、自前の `IDropTarget` を登録する。
  落とした瞬間はボタンの情報が消えているので、右ボタンかどうかは `DragEnter` / `DragOver` で覚える。
- **外部へのドラッグ**: 窓の外へ出たら、UI スレッドで `DoDragDrop` を回す。
  相手が「移動した」と明示したときだけ、元をごみ箱へ送る。
- `ShellExecuteW` やプロパティ画面など、閉じるまで戻らない呼び出しは別スレッドで行う。
- **ごみ箱**: 固定ドライブの項目だけを送り、入らないものは確認してから完全に消す (`trash::split_by_trash`)。
  サーバーに置かれた既知フォルダ (フォルダーリダイレクト) は実際にはごみ箱を使えるが、
  見分けを誤ると確認なしの完全削除になるので、あえて確認する側に入れている。

---

## 6. 検索

言葉の書き方と画面の動きは [USAGE.md](./USAGE.md)。台帳の形は FileDaicho の `doc/SCHEMA.md` が正。

台帳をどこまで信用するか (`ledger.rs` の `Trust`):

| 台帳の状態 | ペインの検索 | 検索の窓 |
|---|---|---|
| 無い、版が違う、読めない | その場で探す | 探せない理由を出す |
| 探すフォルダが載っていない | その場で探す | 探せない理由を出す (フォルダを書いたときだけ起きる) |
| まだ読み終えていない / 確認できない | その場で探す | 使い、状態を出す |
| ドライブの確認が 10 分より前 (FileDaicho が止まっている) | その場で探す | 使い、いつの内容かを出す |
| 作り直し中 / 変更の反映中 / 最新 | 使う | 使う |

- 言葉の中のフォルダのパスは `query.rs` が見分ける (`Query::folder`)。`E:\…` と `\\…` はファイル名に
  使えないので、名前の言葉とは紛れない。信用の判断は、ペインと窓の違いを `ledger::Scope` で渡す。
- 共有フォルダは確認の時刻が進まない。どれかのドライブが 10 分以内なら追えているとみなし、
  共有フォルダだけの台帳なら、1 日以内に読んだものを使って時刻を伝える。
- 除外したフォルダは台帳に無い。探した範囲にあれば、そのことを必ず伝える。
- 接続は検索のたびに開いて閉じる。開いたままだと、台帳の更新の控え (WAL) が大きくなり続ける。
- 範囲を絞るときは `JOIN` ではなく `parent IN (…)` を使う (`JOIN` は一覧の全体を書き写して遅い)。
  フォルダが 30 万を超える範囲では、全部読んで手元で絞るほうが速い (`MANY_FOLDERS`)。
- 目安 (679 万件、最適化ビルド): 全体 0.45〜0.89 秒 / `C:\` の下 0.72 秒 / 中止は 1 ミリ秒ほど。

---

## 7. 性能とメモリの基準

一覧の描画、読み込み、並べ替え、起動に触れたら測り直して比べる。最適化ビルドで、条件をそろえて 2 回以上。

| 番号 | 測るもの | 基準 | 測り方 |
|---|---|---|---|
| B-1 | `C:\Windows\System32` を開いて描くまで | 609〜671ms (起動込み、GPU) | `FASTFILER_OPEN` + `FASTFILER_BENCH=1` |
| B-2 | 10 万件の一覧 | 592〜639ms (起動込み、GPU)。スクロールは 60fps | `FASTFILER_SYNTH=100000` + `FASTFILER_BENCH=1` |
| B-3 | タブと分割を 50 回開閉 | ペイン、監視、スレッド (58→58)、ハンドル (690→690) が元に戻る | `FASTFILER_STRESS=50`。スレッドとハンドルは `Get-Process` |
| B-4 | 起動から描画まで | B-1 と同じ出力で見る | `FASTFILER_BENCH=1` |
| B-5 | コピー (1GB × 1 件 / 4KB × 3000 件) | 300〜410ms / 420〜460ms (同じ NVMe の中) | 手で測る |

- B-1〜B-3 は 2026-07-04、B-5 は 2026-12-13 の値。いまの既定 (省メモリ) は GPU より起動が速い。
- メモリ (Private、2026-12-20): 本体だけ 13MB / 検索の窓を開いて 17MB / 結果 2,000 件で 19〜20MB。
- 検証用の環境変数の一覧は `main.rs` の先頭。`FASTFILER_OPEN` を付けると、作業状態を読みも書きもしない。

---

## 8. 拡張ポイント

| やりたいこと | 触る場所 |
|---|---|
| 新しいファイル操作 | domain に関数 → core の `Effect` と `update.rs` → iced の `effects.rs` |
| メニュー項目 | core の `menu.rs` (`MenuAction` と `build_menu`) + `update.rs` の実行 |
| ホットキー | iced の `hotkeys.rs` (`HotAction`) + `app/input.rs` + [HOTKEYS.md](./HOTKEYS.md) |
| 一覧の列 | core の `Column` と `entry_cmp` + iced の `widgets/file_list.rs` |
| 設定項目 | iced の `settings.rs` (`AppSettings`) + `settings_view.rs` + `app/settings.rs` |
| 作業状態に残す項目 | core の `session.rs` (`SessionData`、`serde(default)` で前のファイルも読める) |
| テーマの色 | iced の `theme.rs` の `theme_colors!` と各プリセット + 色を使う側 (`to_iced()` か各 widget) + [THEMES.md](./THEMES.md) |
| iced の更新 | `=0.14.0` を進め、ADR 0013 の検証項目 (IME / 仮想リスト / OLE) を確かめ直す |

---

## 9. コードのコメントにある番号

消した文書の番号が、コメントに残っている。

- **計画書 §…**: iced への移行計画書。いまの設計は、この文書の §1〜§5 にある。
- **F-…**: 移行時の機能一覧。1xx タブ / 2xx 分割 / 3xx 移動と履歴 / 4xx 一覧と選択 / 5xx ファイル操作 /
  6xx D&D / 7xx 検索 / 8xx ツリー / 9xx テーマ、コマンド、メニュー / 10xx 作業状態 / 11xx 設定画面と多重起動。
- **N-02** はメモリが元に戻ること、**N-05** は前の版の設定ファイルを読めること。
- **S-1〜S-3** は移行前の試作 (IME / 仮想リスト / OLE、`examples/spike_*.rs`)。

元の文書は git の履歴にある。

```
git show 8c61054:doc/plan/2026-07-02-iced-rewrite.md          計画書と、2026-12 までの作業記録
git show 8c61054:doc/plan/2026-07-02-feature-inventory.md     機能一覧
git show 8c61054:doc/plan/2026-12-20-ledger-search.md         検索の設計書
```

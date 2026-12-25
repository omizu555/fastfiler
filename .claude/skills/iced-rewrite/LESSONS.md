# LESSONS — セッション間で受け継ぐ学び

書き方: 日付見出しの下に「1 行の教訓 + (必要なら) 根拠・該当箇所」。新しい日付を上に。
**一般化できる知見だけ**を書く (単発の作業メモはフェーズ Issue のコメントへ)。
SKILL.md の規約へ昇格させたら、その行末に「→ SKILL 反映済み」を付ける。

観点の例: iced/winit の癖、Win32 連携のハマりどころ、ビルド/テストの時短、
性能改善の効き目 (数値付き)、やって失敗したアプローチ。

---

## 2026-12-13 コピー処理と並び順を OS に合わせる

- **自分が書くファイルを自分で監視していないか確かめる** — 設定の保存先を開いたタブが
  あると「保存 → 監視 → 読み直し → 保存」が止まらなかった。きっかけは Effect の種類
  (`LoadDir`) ではなく、保存する値が変わったかで決める。周期が待ち時間の合計
  (150 + 800ms) と一致したら、この輪を疑う。保存側でも同じ内容は書かない。
- **「余計な処理」を減らす前に、それに頼って動いている機能が無いか確かめる** — ツリーの
  追従は無関係な読み直しのついでに動いていただけで、読み直し時の追従を外すだけだと
  タブ切替で追従しなくなるところだった。旧版 (タグ `archive/gpui-final`) の条件と比べる。
- **ファイルのコピーを read/write で自作しない** — 日時・属性・代替ストリームが黙って
  落ちる。`CopyFileExW` なら全部付いてきて、進捗とキャンセルもコールバックで取れる
  (大きいファイルは倍近く速い)。ただし 1 件ごとの固定費が大きく、小さいファイルは
  1 件ずつだと自作より遅い → 溜めて 4 並列にすると自作より速くなる。
- **並列コピーは「溜めて `thread::scope` で書き切る」が簡単で安全** — 常駐スレッドや
  チャネルが要らず、エラーも戻り値で返る。順番が意味を持つ所 (元を消す前、同じ宛先への
  2 件目、先に選んだファイルを含むフォルダの移動、**エラーで抜ける前**) では必ず先に
  書き切る。安全装置は 1 つずつ外してテストが落ちるのを確かめる。
- **「コピーしてから呼び出し側が元を消す」処理は、コピーではなく移動として検査する** —
  外部からの移動がコピージョブを使っていたため、移動専用のリンク検査を素通りしていた。
- **リンクを作り直してよいかは文字列の形で決めず、宛先から辿って実体を比べる** — 相対
  リンクは、写す場所によって切れることも切れないこともある。
- **「ごみ箱へ送る」は、確認なしの指定だと黙って完全削除になる** — `SHFileOperationW` は
  ネットワーク上の項目を警告なしで消し、**1 件でも混ざるとローカルの項目まで**消す
  (`split_by_trash` で分けてから渡す)。`FOF_WANTNUKEWARNING` が効くのは「大きすぎる」
  場合だけで、ネットワークには効かない。成功しても「ごみ箱に入った」とは限らない —
  `SHQueryRecycleBinW` の前後の件数で分かる (1 ドライブ約 30ms)。
- **待ち合わせの後は、もう一度キャンセルを確認する** — 中止で待ちが解けることがあり、
  そのまま進むと「中止したのに元を消す」になる。
- **ネットワーク上の動作は `\\localhost\C$\…` で試せる** — ローカルでは通る
  `fs::remove_dir_all` が、共有越しだと読み取り専用の項目で失敗すると分かった。
- **数えている最中のフォルダは、名前の変更も削除も失敗し得る** (開いているため) — 別
  スレッドで数えるときは、rename で済む項目を対象から外し、元を消す前に待つ。
- **試験用の巨大ファイルを Python の `truncate` で作らない** — Windows では実際にゼロを
  書き続ける (430GB 書いた)。`fsutil sparse setflag` の後に .NET の `SetLength`。
- **「エクスプローラ準拠」は思い込みで書かず測る** — `Shell.Application` の CopyHere /
  MoveHere と `StrCmpLogicalW` を PowerShell から呼べば数分で分かる。今回は
  `file1 (2).txt` が `file1.txt` より先、フォルダ内 junction は空フォルダになる、の
  2 つが予想と違った。
- **自分の中へのコピーは再帰で落ちる** — UI 側の検査 (core) と実行側の検査 (domain、
  実体パスで比較) の両方に置く。junction 経由の遠回りは文字列比較では見つからない。
- **フォルダへの書き込みは「宛先側のリンク」も疑う** — 統合先に元からある junction が
  コピー元の中を指していると、元へ書き込んでから元を消すことになる。宛先がリンクなら
  実体パスで比べ直す。
- **同期だった処理を非同期にしたら、待つ間に起きることを全部挙げる** — ほかの
  ダイアログが開く / ペインやタブが閉じる / 2 件目が届く。結果を黙って捨てず、
  待ち行列 (`waiting_dialogs`) と引き継ぎ先 (今のペイン) を決めておく。
- **同名判定は `NameSet` を使う** — `BTreeSet<String>` や `==` だと `report.txt` と
  `Report.txt` を別物とみなし、確認なしの上書きになる。
- **OS 依存の並び順は「順位 (u32)」に落として core へ渡す** — core は OS を呼ばずに済み、
  UI スレッドの並べ替えも文字列比較より速い。`LCMapStringEx` の SORTKEY は長さが
  **バイト数**なので、u16 バッファの要素数と取り違えない。
- `container(..).clip(true)` + `Wrapping::None` は tiny-skia でも効く (実機で確認。
  自前描画の clip 引数とは別の経路)。
- **ユーザーの FastFiler が起動中でも実機確認できる** — `APPDATA` を一時フォルダに向け、
  `FASTFILER_OPEN` + `FASTFILER_AUTOCLOSE_MS` を付けて起動し、`PrintWindow` で撮る。
  キーは自分のウィンドウへ `PostMessage` で送れば前面化も要らない (修飾キーは不可)。
  (0.2.7 以前の exe は検証用でも HWND の共有メモリを上書きし、使用中の FastFiler の
  「二重起動で前面化」を壊すので、並行起動しない。)
- **マウスのクリックは `PostMessage` では試せない** (2026-12-13) — 実カーソルが窓の外に
  あるため無視される。キー (F5 / F6 など) で同じ経路を通すか、core のテストで確かめる。
- `mklink /J` に `/` 区切りのパスを渡すと失敗する — 成否を assert しないと
  「junction のテスト」が junction 無しで通る。

## 2026-09-27 ui_smoke の env 共有は「テスト全体を Mutex で直列化」

- (同日追記) **根本対処は env をやめて引数で渡す** — `app::boot_with(BootOptions)`
  で起動先・検証モードを直接指定すれば並列に戻せる (11s → 5.7s)。残る
  グローバル (APPDATA / hotkeys) だけ RwLock の write、他は read で共存させる。
- Simulator は view を作り直すと widget 状態 (tree state) を持ち越せない —
  「操作の途中でデータが変わる」系は、状態機械 (ScrollbarState 等) を
  `Shell::new(&mut vec)` で直接叩く単体テストにする。

- **cargo test はテストを並列スレッドで走らせるが env はプロセス共有** —
  FASTFILER_OPEN / APPDATA を set_var するテスト同士が上書きし合い、稀に
  「別フォルダで起動 → コピー先が違う」形で落ちる。boot 以外 (セッション保存) でも
  env を読むので、`env_lock()` をテスト先頭で取り**最後まで保持**する。
  poison は `unwrap_or_else(|e| e.into_inner())` で無視して後続を走らせる。
- **グローバル設定 (hotkeys::reload 等) を変えるテストは Drop ガードで戻す** —
  panic 時も戻る。ガードは env_lock の後に宣言する (drop は逆順 = ロック保持中に復元)。

## 2026-09-27 直描きウィジェットのホバー表現は「状態フラグ + 変化時 request_redraw」

- **iced 0.14 はカーソル移動だけでは自前ウィジェットを再描画しない** — draw で
  cursor を見てホバー色を変えても反映が遅れる/残る。State にホバーフラグを持ち、
  CursorMoved / CursorLeft で値が変わったときだけ `shell.request_redraw()` する。
- **描画とヒットテストは同じ幾何構造体から出す** (widgets/scrollbar.rs の
  VScrollbar)。別々に計算すると「見えている位置と掴める位置がずれる」。
  純計算部分は core へ (ScrollGeom)、x ヒットテスト・入力状態・描画は iced 側で
  共通化し、ウィジェットは update 冒頭で委譲 → 消費なら return の 1 行にする。
- **押し続けリピート (ページ送り等) は `shell.request_redraw_at(t)` +
  `window::Event::RedrawRequested(now)` で駆動できる** — タイマーも
  Subscription も不要。Simulator でも RedrawRequested を流せば検証できるが、
  **イベントの時刻は流す直前に生成する** (Simulator 生成がフォント読込で
  数秒かかり、事前生成した Instant が押下時刻より前になる — 単独では通り
  全体実行でだけ落ちる)。
- **自前ウィジェットは Simulator に単体で載せられる**
  (`Simulator::with_size(Settings::default(), size, FileList::new(..., |e| e))`)。
  アプリ全体を boot するより速く、座標も決め打ちできる。

## 2026-09-02 iced text_input の修飾キーは「生成後に受けた ModifiersChanged」が全て

- **修飾キーを押したままショートカットで text_input を生成すると、直後の
  Ctrl+V/C/X/A を取りこぼす** — text_input は state.keyboard_modifiers を
  ModifiersChanged イベントで自前追跡しており (KeyPressed に乗っている
  modifiers は見ない)、生成前に押された修飾キーを知らない。修飾キーを
  離すと直る (=「ワンテンポ置くと動く」実機報告の正体)。
- 救済は **keyboard::listen が「widget が capture しなかったイベントのみ」を
  届ける性質**を使う: 取りこぼされたときだけアプリ層に Ctrl+V が届くので、
  そこでモデル駆動の貼り付け (controlled input の値を書き換え + focus +
  move_cursor_to_end) に変換すれば widget 正常時と二重にならない。
  text_editor (F7) にも同種の危険があるが未対応 (要望があれば同じ手)。
- **AppMsg::Tab は常に ScheduleSessionSave が付く** — 「no-op なら Effect 空」の
  テストは fx.is_empty() でなく LoadDir 等の有無で判定する。

## 2026-08-22 RDP クリップボード (仮想ファイル) 対応の知見

- **RDP / Outlook のファイルコピーは CF_HDROP を載せない** — 実パスが越境
  できないため FileGroupDescriptorW (記述子) + FileContents (内容) の仮想形式
  で来る (MS-RDPECLIP)。CF_HDROP だけ見ていると「ファイルなし」に見える。
  記述子は素のクリップボード API で読める (軽量・can_paste 判定に好適) が、
  **内容は lindex 指定の IDataObject::GetData が必須** → OleGetClipboard 一択。
  遅延レンダリングで実転送がそこで走るため UI スレッド禁止 (ジョブスレッドで
  OleInitialize)。tymed は IStream / HGLOBAL の両対応にする (rdpclip は IStream)。
- **windows-rs の packed(1) 構造体 (FILEGROUPDESCRIPTORW 等) はフィールド参照が
  E0793 (UB)** — read_unaligned で構造体を取り出した後も、配列フィールドの
  iter() や添字代入は参照を作るので不可。**フィールドをローカルへ丸ごと複写**
  してから使う (書き込みも `fd.cFileName = buf;` の全体代入にする)。
- **クリップボード形式の e2e は送信側を自前 IDataObject で偽装できる** —
  rdpclip と同じ形式を OleSetClipboard すれば RDP なしで受信経路を通しで
  検証できる (tests/virtual_paste.rs が先例)。システムのクリップボードを
  書き換えるので #[ignore] + 手動実行にする。他プロセスとの OpenClipboard
  競合で稀にフレークする (リトライせず再実行で判断)。

## 2026-07-17 reload の二重走行と部分失敗の設計

- **「自分の操作 → 明示 reload」と watcher デバウンスは同じフォルダで二重に
  走る** — reload 実行時に reload_seq を進めれば、係留中の tick が stale 化して
  1 回に畳める (これから取る一覧が最新なので安全。reload 後の変化は新 seq で
  再デバウンス)。デバウンスの seq 比較方式はこういう「割り込み無効化」が
  1 行で書けるのが利点。
- **一括操作の結果は 成功 / 部分失敗 / 全滅 の 3 値** — Done (undo 記録) /
  PartialFailure (通知 + reload) / Failed (通知のみ、何も変わっていない前提)。
  bool や Option<String> に潰すと「部分失敗なのに reload されない」型の
  取りこぼしが起きる。集計は blocking closure に埋めず関数に切り出すと
  tempdir で単体テストできる。
- **名前検証は入力ダイアログ全種で共通の 1 関数にする** — F7 だけ厳しくすると
  「a:b」の抜け道が残る。実測: CreateFile 系 (新規ファイル) は「x:y」で
  file x + 代替ストリーム y を**静かに作る**。fs::rename は構文エラーで失敗
  (ADS にはならないが通知はランタイムの OS エラー文言)。どちらも事前拒否 +
  理由通知が正解。Empty / Invalid / Ok の 3 値で返すと「空は無通知・不正は
  理由通知」の出し分けが呼び出し側で揃う。

## 2026-07-17 一括操作の Effect 設計

- **N 件の独立ファイル操作は 1 Effect (Vec) にまとめる** — 1 件 1 Effect だと
  OpDone → 明示 reload が N 回走る (N 行の一括フォルダ作成で顕在化)。
  1 blocking op に畳めば通知も reload も 1 回で、部分失敗は「失敗した名前を
  列挙して 1 通」にできる (操作元 UI が既に閉じている場合、個別通知は
  上書き合戦になり最後の 1 件しか見えない)。
- **DragMsg::External のテストはドロップ元を表示中フォルダの外にする** —
  「自分のフォルダへのドロップは無視」ガード (update_app) があり、temp を
  開いたペインへ temp 直下のパスを落とすと何も起きずテストが空振りする。

## 2026-07-16 text_editor (複数行入力) の組み込みパターン

- **text_editor::Content はステートフル型で core に置けない** — GUI 層 (App) に
  `Option<(PaneId, Content)>` を持つ。編集中の正は Content、確定時の検証は
  core の value という分担なら Elm 構造を壊さない。**同期は毎キーではなく
  「確定時 (全文同期 → Commit の 2 段メッセージ) + 破棄前フラッシュ」**にする —
  毎キー content.text() は貼り付け後の全文 O(n) コピーになる。フラッシュを
  忘れると「タブ切替で入力消失」になる (モーダルを破棄せずフォーカスだけ
  動かす経路がある限り必要)。Content の生成/破棄は apply 直後に overlay 状態へ
  追従させる (sync_modal_editor)。「どのモーダルが複数行か」は core の述語
  (ModalKind::is_multiline) に集約し、GUI はそこから導出する。
- **text_editor の既定 key_binding は Esc を `Unfocus` で capture する** —
  keyboard::listen は Status::Ignored のイベントしか受け取らないため、
  アプリ側の Esc フォールバックには届かない (text_input は Esc を capture しない
  ので気づきにくい非対称)。Esc/Ctrl+Enter などは `.key_binding()` の
  `Binding::Custom(msg)` で明示する。closure はフォーカス外でも呼ばれるので
  `kp.status` の Focused 判定を入れ、既定は `Binding::from_key_press(kp)` へ委譲。
- **「オーバーレイが開いたらフォーカス」を overlay の有無で判定すると、
  メニュー → モーダルの遷移 (右クリック → 新しいフォルダ) を取りこぼす** —
  入力系オーバーレイの「種類 (mem::discriminant) + フォーカスペイン」の遷移で
  判定する (同一ペイン同種のままなら再フォーカスしない。rename の select_range
  が編集中に再発火するのも防げる)。
- **GUI 層に「単一スロット」のウィジェット状態を作るなら、core 側の
  「入力オーバーレイはフォーカス離脱で破棄」不変条件と対で守る** —
  Modal は PathEdit と違い破棄されておらず、2 ペインで同時に開けたため
  単一 Content の使い回しで「表示と確定値が別ペイン」の desync になった
  (レビューで検出)。破棄の拡張 + Content に持ち主 PaneId を付けて二重に防御。
  タブ切替や OLE ドロップは「フォーカスだけ動かす」ので破棄フックを通らない
  点に注意。
- **core の行分割はエディタの改行認識と揃える** — cosmic-text は孤立 \r も
  改行として表示するが str::lines は割らない。「画面では 2 行・作成は 1 個」の
  不一致になるので split(['\n','\r']) を使う。名前検証は Windows 不正文字
  (\ / : * ? " < > | + 制御文字) を弾く — 特に「D:notes」のようなドライブ相対名は
  PathBuf::join が cur_path を丸ごと差し替えて**別ドライブに作られる**。
- **実機 e2e は PowerShell SendKeys で成立する** (AppActivate(PID) → SendKeys →
  結果のファイルシステム検証)。ただし**ユーザーの hotkeys.json が既定キーを
  再割当していることがある** (この環境は new-folder=ctrl+shift+n。F7 は無反応) —
  e2e の前に %APPDATA%\FastFiler\hotkeys.json を確認する。デスクトップには
  ユーザー自身の常用インスタンスが居ることがある — Stop-Process は自分が
  起動した PID に限定する。

- update_overlay の `_ => Some(vec![])` (既定スワロー) は、キー横取り防止の
  つもりがマウスクリックまで無反応にする (パスバー編集中に一覧が丸ごと死んだ)。
  **入力 UI 系オーバーレイ (PathEdit) は、マウス由来メッセージを
  「破棄 + None フォールスルー」にして 1 クリック目からその操作を効かせる**
  (エクスプローラのアドレスバー準拠。閉じるだけでもう 1 クリック要求しない)。
- この区別が安全に書ける根拠: オーバーレイ表示中のキーは GUI 層 (KeyPressed
  ハンドラ) で止まっているので、GoParent 等が reducer に届くのはボタン/マウス
  経由のときだけ — 「層をまたぐ不変条件」はコメントで残すこと。
- フォーカス移動でペインを離れるときは移動元の入力オーバーレイを破棄する。
  残すと不可視のまま持ち越され、戻ったとき古い編集状態が復活する。

## 2026-07-10 全コードレビュー実施の学び

- **feature の偶然の合流に依存しない**: fastfiler-win 単体の cargo check は
  ずっと壊れていた (CreateMutexW 等の Win32_Security を、依存グラフ内の
  gpu-allocator が偶然有効化していた)。クレートが直接使う windows feature は
  自分の Cargo.toml に立てる。単体 check を CI 相当のチェックに含めると検出できる。
- **iced の "image" feature は AV1 エンコーダ (rav1e) 込みの全コーデックを引く**。
  自前 PNG しか使わないなら "image-without-codecs" (依存 55 個減・Cargo.lock 553→498)。
- **Entry のような 10 万行級の行構造体は Box<str> が効く** (String 24B → 16B。
  フィールド 6 本で ~5MB/10 万行)。導出可能な値 (icon_key) はフィールドに持たず
  アクセサにする。前計算方針とは両立する。
- **「名前で復元」系は HashMap を 1 回作る** — position() の線形走査は選択数×行数で
  爆発する (全選択 10 万行の reload で数十秒級だった)。
- **大規模一括変更でも 1 パッケージごとに fmt/clippy/テストを回す** — Box<str> 化の
  ような型変更はコンパイラ誘導で機械的に追従できるが、まとめてやると事故る。
- **update_pane から返る Vec<Effect> の後処理 (展開) は 1 箇所に統合しておく** —
  DropTransfer と OpenTabFor で 2 本に分かれていた。

## 2026-07-08 ShellExecuteW の verb は .lnk のリンク解決を素通りして伝播する

- .lnk に明示 verb ("open") を渡すと、リンク解決後の**ターゲットにも同じ verb が
  適用される** — Office テンプレートのショートカットが「テンプレートから新規
  (既定 verb "new")」でなく編集モードで開く原因になった。ショートカットは
  IShellLinkW で自前解決してターゲットの拡張子で verb を選び直す
  (shell.rs resolve_shortcut / shell_verb_for)。引数・作業フォルダも
  リンクから引き継ぐ (エクスプローラの流儀)。
- 「拡張子 → verb」の判断は既に 2 系統あった (テンプレート=None / iso=mount)。
  この種の分岐は関数 (shell_verb_for) に集約しておくと .lnk のような
  「間接参照の再判定」で再利用できる。

## 2026-07-08 「起動時に cmd っぽい窓が見える」の切り分けと修正

- **Windows の一瞬の窓の正体調査は EnumWindows の 10ms ポーリングが決定打**:
  クラス名 + PID + 矩形が取れるので「コンソールか / 自分の窓か / どの位置か」を
  機械的に区別できる (スクリーンショット連写は 4K で 1 枚 ~150ms かかり取り逃す)。
- **Win11 のコンソールは conhost ではなく Windows Terminal がホスト**
  (CASCADIA_HOSTING_WINDOW_CLASS)。conhost.exe だけ監視しても検出できない。
- **iced/winit は既定でウィンドウを「可視」で生成する** → 初回描画前の黒い
  クライアント領域が既定サイズ・画面中央に一瞬見え、その後セッション位置へ
  ジャンプする (ダークテーマだと cmd 窓に見える)。対策: `visible: false` で生成し、
  WindowOpened で move_to/resize/maximize を適用した最後に
  `window::set_mode(id, Mode::Windowed)` で表示する (0.14 に set_visible は無い —
  set_mode が可視切替を兼ねる)。
- **`cargo build … | tail` はリンク失敗を隠す** — パイプの exit code は tail のもの。
  実行中 exe (自分の検証インスタンス含む) が release リンクと衝突すると
  os error 5 で失敗するが、握り潰されて成功に見えた。ビルド検証は
  `PIPESTATUS[0]` か生 exit code で確認し、**検証起動とビルドを同時にしない**。

## 2026-07-07 UI テストの座標決定

- **2D 総当たりの座標プローブは使わない**: view 構築 × 数百回で 69s かかった上に、
  ステップ幅が対象 (高さ 24px のツリー行 0) を跨いで外した。座標が 1 軸だけ不明なら
  細かいステップの 1 軸プローブ (file_list の先例、~20 回) で良いが、2 軸不明なら
  **レイアウト式をテスト用フック (app.rs の *_for_test) に写して決め打ち**する
  (tree_row0_center_for_test が先例。0.35s で安定)。フックはレイアウト式と
  対で保守する旨をコメントに残す。

## 2026-07-06 パスの二重区切り (D:\\AI) の潜伏バグ

- **Path の Eq/Ord/Hash は components ベースで「連続区切り・末尾区切り」を吸収するが、
  to_string_lossy の文字列比較と画面表示は吸収しない**。この非対称のせいで
  二重区切りは「動くのに表示が変」という形で潜伏する (Windows API も `\\` を許容)。
  正典パス (cur_path 等) はチョークポイント (コンストラクタ + ナビゲーション) で
  `path.components().collect::<PathBuf>()` の正規化を通す — スラッシュ入力・
  末尾区切りも同時に直り、UNC / verbatim prefix は不変。
- **domain の DriveInfo.letter は "C:\" 形式 (末尾 \ 付き)**。"C:" 前提で
  `format!("{letter}\\")` すると "C:\\" になる (今回の発生源。tree.rs の
  ドキュメントコメントは "C:" 例で、seam の前提ズレだった)。

## 2026-07-05 実機フィードバック 3 件 (複数選択ドラッグ / 偽パス / フッター)

- **押下 (Pressed) で選択を確定すると複数選択の左ドラッグが成立しない**:
  エクスプローラ系 UI の作法は「選択済み行の修飾なし押下は選択を維持し、
  ドラッグに至らなければ Release で単一選択へ確定」。widget は生イベント
  (Pressed / Released / DragStarted) を流すだけにし、確定タイミングの判断は
  core の pending 状態 (pending_click) に置くと単体テストできる
  (右ボタンの RightPressed が既に同じ発想だった — 左にも展開)。
- **楽観ナビゲーション (cur_path を先に書き換えて読む方式) には「表示中一覧の
  実パス (loaded_path)」を対で持たせる**: 読み込み失敗時にそこへ復帰しないと
  「一覧は旧フォルダ・パスだけ偽」の合成状態になり、行の join 解決が
  偽パスを増殖させる (実機報告: パス入力ミス後のダブルクリックでパスが伸びる)。
  失敗復帰では直前のナビゲーションが積んだ履歴 (back/fwd の top) の掃除も対にする。
- UI 操作の再現テストは ui_smoke.rs の「座標プローブ → simulate → メッセージを
  update へ適用」パターンが速い。プローブは view の複製に対して行えば状態を汚さない。

## 2026-07-03

- **iced/winit 入力の癖** (Phase 1 レビューで確定):
  - `keyboard::listen()` は**フォーカス喪失中の ModifiersChanged を届けない** →
    追跡している修飾キーは `window::Event::Focused/Unfocused` でリセットする
    (Alt+Tab 復帰後の stale Ctrl+クリック事故)。
  - logical key は CapsLock/Shift の影響を受ける ("a" が "A" で届く) →
    ショートカット比較は `eq_ignore_ascii_case`。
  - マウスイベントに modifiers は乗らない → App が ModifiersChanged を追跡して焼き込む。
  - 自前ダブルクリック判定は「同一行 + 500ms」だけでは不十分 — **一覧の世代 (load_gen)
    も同一性に含める** (フォルダ移動直後の同座標クリック誤爆)。
- **iced のメッセージ到着順は Task と Subscription の間で保証されない** (Phase 2 レビュー):
  スレッドを起動してから `Task::done` で後追い通知すると、速いジョブの完了イベント
  (Subscription 経由) に追い越される。**副作用の前提となる状態登録は、スレッド/Task の
  起動前に同期的に済ませる** (app.rs run_effects の SpawnJob 横取りが先例)。
- **watcher 頼みの画面反映は不十分**: ネットワークドライブでは watcher が効かない。
  自分が起こした操作 (作成/リネーム/削除/ジョブ完了) は**明示 reload** を発行する
  (watcher と二重になっても世代キャンセルで無害)。
- **パリティは正典 (doc/spec + GPUI ソース) と機械的に突き合わせる**: Phase 1 の
  レビューで選択モデルの齟齬 4 件 (PageUp/Dn=固定±10 / 未設定カーソル=-1 扱い /
  Esc はカーソルも解除 / Ctrl+A は anchor=0) を検出。実装前に GPUI の該当メソッドを
  読むほうが安い。
- **iced 0.14 API の実地知見** (Phase 0 スパイクで確認):
  - エントリは `iced::application(boot, update, view)` — boot は `Fn() -> (State, Task<Msg>)`。
    builder に `.subscription(fn)` / `.window(Settings)` / `.window_size()` / `.title()`。
  - **`update()` は UI スレッド (winit イベントループ) で走る** → COM/OLE の登録は
    update 内で安全。`!Send` な登録ハンドルは thread_local に保持 (fastfiler-win/drop_target.rs)。
  - HWND は `window::open_events()` → `window::run(id, |w| w.window_handle()...)` +
    `fastfiler_win::window_interop::hwnd_from_raw` が**正規経路** (`window_handle()` は
    Window の supertrait メソッドなので import 不要)。
    ⚠ `window::raw_id` の u64 も現行 winit では HWND 値だが、それは**非公開の内部表現
    依存** (WindowId カウンタ化の提案あり) — 恒久コードで使わない (レビュー指摘)。
  - `window::frames()` 購読は Frame メッセージ → update → 再描画の**自走ループ**になる
    (計測・アニメに好適。放置すると常時再描画なので本番では条件付きにする)。
  - カスタム Widget: 0.13 の `on_event` は 0.14 で **`update()`** に改名。`layout(&mut self, ..)`。
    描画は `iced::advanced::Renderer::fill_quad` + `text::Renderer::fill_text`
    (`Text { content: String, align_x: text::Alignment, align_y: alignment::Vertical, .. }`)。
    Quad は `snap: bool` フィールドあり。
  - 日本語は `advanced-shaping` feature を有効化 (既定の basic shaping にしない)。
- **API 調査はレジストリのソース直読が最速確実**:
  `~/.cargo/registry/src/index.crates.io-*/iced-0.14.0/` を grep (docs.rs より速く、
  cargo fetch 後は必ず手元にある)。
- **clippy は `--no-deps` 必須**: `-p` 指定でも path 依存 (凍結中の domain) まで lint されて
  -D warnings が落ちる。→ SKILL 反映済み
- **仮想リストの直描き設計は実証済み**: 10 万行 worst case で 60fps 完全張り付き
  (p95 18.15ms)。行 widget を作らない方針 (計画書 §6) のまま Phase 1 へ。
- domain の `register_drop_target` は**最初から winit 対策済み** (Revoke→Register、
  ole_dnd.rs:832)。`drag_and_drop=false` と併用で二重の保険。
- **OLE Drop 時に MK_RBUTTON は取れない** (実機確認 2026-07-03): ボタンはドロップ前に
  離されるため `Drop()` の grfKeyState は 0x00。右ボタン D&D 判別は
  **DragEnter/DragOver の keys をラッチ**して Drop で参照する (Phase 5 の DragState 要件)。
- **OLE D&D の作法** (レビューで確定、fastfiler-win/drop_target.rs に実装済み):
  register 前に `is_ole_available()` を検査 (MTA 衝突で init_ole が失敗し得る) /
  ウィンドウ close 時に `revoke(hwnd)` (HWND 再利用の巻き添え解除防止) /
  希望 DROPEFFECT は **allowed マスク内から選ぶ** (マスク外は NONE に丸められ拒否) /
  終了時は revoke_all → shutdown_ole → exit。
- **windows crate が 3 バージョン並存**: domain+win 0.58 / gpui 0.61 / winit(iced) 経由
  0.62。§10-5 の統一時は 0.62 が winit 支配下で動かせない点を考慮。
- リリースビルドは workspace profile (lto=true, codegen-units=1) のため数分かかる。
  イテレーションは debug、計測だけ release。
- セルフレビュー機構を導入。実施後の `date > .claude/.selfreview-stamp` を忘れると
  Stop フックにブロックされる (仕様。無限ループはしない)。
- この環境に `jq` は無い。JSON の検証は PowerShell の `ConvertFrom-Json` を使う。
  curl は `--ssl-no-revoke` が必要 (社内網の失効チェック問題。cargo は設定済み)。

## 2026-07-04 メモリ調査 (Issue #9)
- **iced 0.14 既定の wgpu は `Backends::all()`** — DX12+Vulkan+GL を全初期化し、素の
  ウィンドウ 1 枚で Private ~190MB。`WGPU_BACKEND=dx12` (main 冒頭 set_var) で −64MB、
  `ICED_BACKEND=tiny-skia` で 7MB。WS はメモリ圧で OS が自動トリム (iced#3161) —
  比較は Private で行うこと。
- tiny-skia は 10 万行 vlist で p95 9.6ms・起動 12 倍速 (中型ウィンドウでは wgpu より速い)。
  コストはピクセル数比例 → 大画面のみ注意。
- 検証フラグ (FASTFILER_OPEN) が実セッションを上書きする事故 — 「読み込みをスキップ
  する開発フラグは書き込みも対で抑止する」。
- 置換パッチ (python replace) は不適用でも無音 — 適用後に **grep で存在確認**を必ず行う
  (設定ボタン欠落の原因)。

## 2026-07-04 tiny-skia (省メモリ) の描画品質対策まとめ
- **clip 引数は信用しない**: tiny-skia は fill_text/draw_image の clip を
  カリング程度にしか使わない。直描きテキストは ellipsize (文字列切り詰め) +
  Text::bounds の実幅制限 + 部分行スキップで「はみ出しをレイアウト段階で断つ」。
  幅制限だけだと折り返しが発生する。
- **差分描画の残像対策は「背景色を揺らして全画面パスへ落とす」**: 揺らぎは
  素数周期 (バッファ age 2/3/4 と一致させない)。theme() は Msg 処理後にしか
  再評価されないため、Msg を発行しない内部スクロール/ホバーは
  listen_with (Wheel/CursorMoved) の Msg 化で駆動する。
- **window::frames() を購読すると Msg→再描画→frames の自走ループ**になり
  アイドルで 1 コア消費する。イベント駆動にすること (実測で確認済み)。
- **pick_list のドロップダウンは tiny-skia でクリップが効かない** (iced 0.14.0)。
  スクロールが必要な選択 UI は自前 (仮想リスト) か、絞り込み方式でスクロール
  自体を無くす。

## 2026-12-20 窓を 2 つ扱う (検索の窓)
- **`operation::focus` は全部の窓に作用し、ほかの入力欄のフォーカスを外す**。当て直すだけでも
  選択を消す (カーソルを末尾へ動かす)。窓が複数なら、自分の欄だけに、外れているときだけ当てる
  `Operation` を書く (`app/search_window.rs` の `FocusInput`)。
- **窓の位置と大きさの保存・復元に iced の値を使わない**。`Moved` は拡大率で割った値だが、
  `move_to` と作成時の `position` には別の拡大率が掛かり、`move_to` の直後の `resize` は前の画面の
  拡大率を使う。150% の画面では、開くたびにずれて縮む。画面のピクセルのまま `GetWindowRect` と
  `SetWindowPos` でやり取りする (`window_interop::place_window`)。
- 最小化の -32000 は拡大率 150% では -21333 になるので、数値でなく
  `GetWindowPlacement` で見分ける (`window_interop::window_state`)。`Moved` は動かさないと届かない。最初の位置は `Opened` にある。
- **`text_input` は Esc を受けると自分でフォーカスを外す**。Esc でメニューだけを閉じる画面では、
  閉じたあとに当て直す。
- **view の形が変わると、入力欄の状態は作り直される**。重ねるもの (メニュー) が無いときも
  `stack![本体, Option]` のまま返す (`None` は場所を取らない)。
- 窓が複数あると、どれかの窓のメッセージで**全部の窓**が描き直される。省メモリ描画の背景の
  揺らしは窓ごとに持ち (`Shake`)、ほかの窓でマウスが動いただけなら変えない。
- `keyboard::listen()` は窓の id が無い。窓が複数なら `event::listen_with` で id を受け取り、
  裏の窓のファイル操作に届かないようにする。
- 一覧の高さは移動の後からも変わる (パス欄の折り返し)。「見せる」計算は高さが変わったときにも要る。
- **SQLite は `JOIN` で絞ると一覧の全体を書き写すことがある**。`parent IN (再帰で集めた id)` なら
  索引が効く。範囲が広いときは、全部読んで手元で絞るほうが速い (境目は実測で決める)。
- 実物の操作の自動確認は `tests/real_window.rs` に足す。終了時の保存のように、複数のメッセージに
  またがる不具合は、単体テストでは見つからない (最大化の復元が壊れていたのを、これで見つけた)。
- キーは `PostMessage` で送れる。送ったキーの文字は列の最後に付くので、押すと離すの間も、次の
  キーまでの間も空けないと**文字が抜ける** (開発ビルドで 200ms、最適化ビルドで 30ms)。マウスは
  本物のカーソルが窓の上に無いと `CursorLeft` で無効になるので、**カーソルではなく窓を動かして**
  下に置く。`WM_HOTKEY` は、そのプロセスのスレッドへ `PostThreadMessage` で送れる。本物のキーを
  送るのは、手前の窓が自分の起動したものだと確かめたときだけにする。
- 窓の画面外の部分は塗られない。`PrintWindow` の画像が崩れて見えたら、まず窓の位置を疑う。
- 起動しただけの窓は手前に出ないことがある (Windows の制限)。ショートカットを受けたプロセスは出せる。
- 設定画面の見た目は、窓を出さずに `Simulator::snapshot` で画像にできる。利用者が PC を使っている
  ときは、窓を動かすクリックの検証をしない (利用者のクリックが検証用の窓に当たる)。
- 設定項目を足したら、**前からある設定ファイルにも載るか**を見る。既定値で動いていても、ファイルに
  無い項目は、変えられることに気づけない。
- 計測は条件をそろえて 2 回以上。カーソルが窓の外だと、マウス移動の負荷が 2 倍ほどに出る。

### 2026-12-25 文書と不要物の整理

- **`pub` な関数は、使われなくなっても clippy が知らせない** (ほかのクレートから呼ばれうるため)。
  domain に 4 関数と 1 モジュールが残っていた。機能を外したら、名前で検索して呼び出し元の有無を見る。
- **文書の表やサンプルは、コードと機械で突き合わせられる**。`COMMANDS.md` の JSON は読めるか、
  `HOTKEYS.md` の表は `ACTIONS` と同じか、`THEMES.md` の色キーは `theme_colors!` と同じか。
  人の目では、効かない色キー 31 個と、動かないパイプの説明を半年見落としていた。
- **`C:` だけのパスは、ドライブの一番上ではなく、そのドライブで今いるフォルダ**を指す。
  利用者が書いたパスは、末尾の `\` を取ったあとに `C:` だけになっていないかを見る。
- 使用中の exe があって `target/release` を作り直せないときは、`--target-dir target/try` で
  最適化ビルドを別に作れば、動いているものを止めずに試せる版を渡せる。
- **`APPDATA` を一時フォルダに替えても、設定は替わらないことがある**。`settings` はプロセスで 1 回だけ
  読むので、先に動いたテストが読んだ本物の中身が残る。手元の設定が空の間は通り、利用者が
  使い始めた日に落ちた。替えるときは読み込み済みの中身も既定に戻す (`ui_smoke.rs` の `OwnSettings`)。

//! iced アプリの組み立て (Phase 3: 縦タブ + BSP 分割ペイン)。
//!
//! この層の仕事は「入力 → core の Msg 変換」「Effect の実行」「view の組み立て」だけ
//! (計画書 §5.1 の薄い皮)。状態遷移のロジックは fastfiler-core に置く。

mod search_window;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Instant;

use crate::settings_view::{self, SettingsMsg};
use fastfiler_core::app_model::{panes_alive, AppModel};
use fastfiler_core::bsp::{PaneNode, SplitDir, PANE_MIN_PX};
use fastfiler_core::model::ModalKind;
use fastfiler_core::transfer::ConflictChoice;
use fastfiler_core::tree::TreeMsg;
use fastfiler_core::update::navigate;
use fastfiler_core::update_app::{update_app, AppMsg, DragMsg, TabMsg};
use fastfiler_core::{domain_event, Entry, NavKey, Overlay, PaneId, PaneMsg};
use fastfiler_domain::undo::UndoManager;
use iced::keyboard::{self, key::Named, Key};
use iced::widget::{button, column, container, image, row, stack, text, text_editor, text_input};
use iced::{mouse, window, Element, Event, Length, Size, Subscription, Task};

use crate::effects::{self, domain_channel, IconBytes, Jobs, OpOutcome, PaneWatcher};
use crate::widgets::context_menu::{ContextMenu, MenuEvent};
use crate::widgets::drag_handle::DragHandle;
use crate::widgets::file_list::{FileList, ListEvent, HEADER_H};
use crate::widgets::tab_bar::{TabBar, TabBarEvent, TabItem, CELL_H};
use crate::widgets::tree_list::{TreeEvent, TreeList};

/// 複数行モーダル (F7) のヒント文言。ui_smoke がテキスト検索で
/// 「モーダルが開いているか」の判定に使うため公開 const で共有する。
pub const MULTILINE_HINT: &str =
    "1 行につき 1 フォルダを作成します (aaa\\iii\\uuu で階層作成 / 空行は無視 / Ctrl+Enter で作成)";

/// モーダル入力欄のウィジェット Id (開いたときのフォーカス/選択操作の宛先)。
fn modal_input_id() -> iced::advanced::widget::Id {
    iced::advanced::widget::Id::new("modal-input")
}
fn path_input_id() -> iced::advanced::widget::Id {
    iced::advanced::widget::Id::new("path-input")
}
/// 検索バーと検索の窓の入力欄に薄く出す書き方の例。
pub const SEARCH_HINT: &str = "名前の一部、*.txt など…";

fn search_input_id() -> iced::advanced::widget::Id {
    iced::advanced::widget::Id::new("search-input")
}

/// ジョブが成功したら行うこと。
#[derive(Debug)]
enum AfterJob {
    /// 移動を Ctrl+Z で戻せるように記録する (ADR 0008)。
    RecordUndo(Vec<fastfiler_domain::undo::MoveItem>),
    /// 外部からの移動の仕上げに、写し終えた元を消す。
    DeleteSources(Vec<PathBuf>),
}

impl AfterJob {
    fn of(op: fastfiler_core::transfer::TransferOp, items: &[(PathBuf, PathBuf)]) -> Option<Self> {
        use fastfiler_core::transfer::TransferOp;
        match op {
            TransferOp::Copy => None,
            TransferOp::Move => Some(AfterJob::RecordUndo(
                items
                    .iter()
                    .map(|(from, to)| fastfiler_domain::undo::MoveItem {
                        from: from.clone(),
                        to: to.clone(),
                    })
                    .collect(),
            )),
            TransferOp::ExternalMove => Some(AfterJob::DeleteSources(
                items.iter().map(|(from, _)| from.clone()).collect(),
            )),
        }
    }
}

pub struct App {
    model: AppModel,
    /// 現在のテーマ (37 色キー — iced palette へは to_iced() で射影)。
    pub(crate) theme: crate::theme::Theme,
    /// 設定のキャッシュ (画面表示と反映用。変更時に settings::update と同期)。
    pub(crate) settings: crate::settings::AppSettings,
    /// 設定画面の表示中フラグ (独立 view — GPUI 版 render_settings の反省で分離)。
    pub(crate) show_settings: bool,
    /// インストール済みフォント一覧 (設定画面を開いたとき一度だけ列挙)。
    pub(crate) font_list: Vec<String>,
    /// フォント候補の絞り込み文字列 (設定画面)。
    pub(crate) font_filter: String,
    icons: HashMap<String, image::Handle>,
    /// キーボード修飾キーの現在値 (マウスイベントに modifiers が乗らないため追跡)。
    modifiers: keyboard::Modifiers,
    /// 複数行モーダル (ModalKind::is_multiline / 現状 F7) のエディタ状態。
    /// text_editor::Content はステートフル型で core に置けないため、ここに保持。
    /// 編集中の全文は Content だけが持ち、core の Overlay::Modal.value へは
    /// 確定時 (ModalEditorCommit) と破棄前フラッシュでのみ同期する
    /// (毎キーの全文コピーを避ける)。PaneId は Content の持ち主 —
    /// フォーカスペインが変わったら書き戻してから作り直す (タブ切替や OLE
    /// ドロップはモーダルを破棄せずフォーカスだけ動かすため、使い回すと
    /// 別ペインの内容を表示して確定値と食い違う)。開閉追従は sync_modal_editor。
    modal_editor: Option<(PaneId, text_editor::Content)>,
    /// ペイン毎の watcher 資源 (PaneClosed で解放 — N-02 の検証対象)。
    watchers: HashMap<PaneId, PaneWatcher>,
    /// ファイルジョブのレジストリ (キャンセル) + 通し番号。
    jobs: Jobs,
    /// ジョブの所属ペイン (進捗/完了イベントのルーティング先)。
    job_owner: HashMap<u64, PaneId>,
    /// 検索 (domain。アプリ全体で高々 1 検索 — 前回は自動キャンセル)。
    search: std::sync::Arc<fastfiler_domain::search::SearchState>,
    /// 検索の所属ペイン (job_id → pane)。
    search_owner: HashMap<u64, PaneId>,
    /// 最新の検索 job id (CancelSearch のガード — 古い ID で新検索を殺さない)。
    current_search_id: Option<u64>,
    /// 実行中ジョブが成功したら行うこと (job_id → 内容)。
    after_job: HashMap<u64, AfterJob>,
    /// Undo 履歴 (全ペイン共通・直近 20 件 — domain の実装を再利用。ADR 0006/0008)。
    undo: UndoManager,
    /// ウィンドウの論理サイズ (分割リサイズの px→比率換算とセッション保存用)。
    window_size: Size,
    /// ウィンドウ位置 (セッション保存用)。
    window_pos: Option<iced::Point>,
    /// 非最大化時の最後の位置サイズ (最大化中の保存はこれを使う)。
    saved_bounds: Option<[f32; 4]>,
    restore_maximized: bool,
    /// セッションを保存するか (BootOptions::persist_session)。
    persist_session: bool,
    /// 本体のウィンドウ Id。
    window_id: Option<window::Id>,
    /// 検索の窓 (開いているときだけ)。
    search_window: Option<search_window::Open>,
    /// 検索の窓の位置・大きさ・列幅 (閉じても覚えておく)。
    search_layout: fastfiler_core::search_window::Layout,
    /// 検索の窓を出すキー。ほかのアプリの使用中も効く。
    search_hotkey: Option<fastfiler_win::global_hotkey::GlobalHotkey>,
    /// Win32 HWND (シェルメニュー / OLE 用。WindowOpened 後に確定)。
    hwnd: Option<isize>,
    /// DPI スケール (OLE ドロップの物理→論理座標変換用)。
    scale_factor: f32,
    /// OLE コールバック (UI スレッドの DoDragDrop モーダルループ内) と共有する
    /// ヒットテスト表: (PaneId, ペイン矩形 [物理px], cur_path)。
    /// enter/over の effect 決定と drop のペイン解決の両方がこの単一の表を引く
    /// (二重実装の座標不一致で「effect は返るのに転送されない」事故を防ぐ)。
    ole_snapshot: OleSnapshot,
    /// 外部ドラッグの右ボタンラッチ (drop 時は grfKeyState からボタンが消える
    /// ため、enter/over で観測した MK_RBUTTON を保持する — S-3 スパイクの知見)。
    ole_right_latch: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// セッション保存のデバウンス世代 (800ms)。
    save_seq: u64,
    /// 本体の窓の描き直し (検索の窓は `Open` が持つ)。
    shake: Shake,
    /// B-2 用: 合成一覧の件数 (FASTFILER_SYNTH=n)。
    synth: Option<usize>,
    bench: Option<Bench>,
}

/// B-1/B-4 計測 (FASTFILER_BENCH=1): 起動 → Loaded → 直後の描画フレームを stdout へ。
struct Bench {
    t0: Instant,
    loaded_at: Option<Instant>,
    reported: bool,
}

#[derive(Debug, Clone)]
pub enum Msg {
    /// FileList のイベント (どのペインからかを添えて)。
    List(PaneId, ListEvent),
    /// core メッセージの直接投入。
    Core(AppMsg),
    /// 複数行モーダル (text_editor) の編集アクション。
    ModalEditor(text_editor::Action),
    /// 複数行モーダルの確定 — Content の全文を core へ同期してから ModalCommit
    /// (編集中は同期しないため、確定はこの 2 段メッセージを使う)。
    ModalEditorCommit,
    /// 本体の窓のキー (入力欄などが使わなかったもの)。
    Key(keyboard::Event),
    /// どれかの窓のキー。`captured` は入力欄が使ったもの。
    WindowKey {
        window: window::Id,
        event: keyboard::Event,
        captured: bool,
    },
    Window(window::Id, window::Event),
    /// マウスの戻る / 進むボタン。
    MouseNav {
        window: window::Id,
        back: bool,
    },
    OpenSearchWindow,
    SearchWindow(window::Id, search_window::Event),
    /// domain イベント (watcher / ジョブ)。
    Domain(String, serde_json::Value),
    DirLoaded {
        pane: PaneId,
        generation: u64,
        result: Result<Vec<Entry>, String>,
        icons: IconBytes,
    },
    /// ブロッキング操作の完了 (Undo 記録 + ステータス表示)。
    OpDone(OpOutcome),
    /// Ctrl+Z (UndoManager から pop して逆操作を実行)。
    PerformUndo,
    /// セッション保存デバウンス満了 (seq 一致時のみ保存)。
    SessionSaveTick(u64),
    /// is_maximized の結果を添えて保存を実行。
    DoSessionSave(bool),
    /// メインウィンドウが開いた (Id 記録 + 位置復元)。
    WindowOpened(window::Id),
    GotHwnd(Option<(isize, f32)>),
    Settings(SettingsMsg),
    /// フッタ (項目数表示) の右クリック = 背景メニュー (一覧に空白が無いペイン対策)。
    FooterRightClicked(PaneId),
    GotScale(f32),
    /// マウスボタン解放のグローバル監視 (FileList 外リリースでの drag 残置防止)。
    GlobalMouseUp(window::Id),
    /// 検索欄への貼り付け (クリップボード読取の返し — KeyPressed の
    /// Ctrl+V 取りこぼし救済経路。詳細は KeyPressed ハンドラのコメント)。
    SearchPaste(Option<String>),
    Frame(Instant),
    /// 省メモリの残像対策: マウスが動いた窓を描き直すだけ (`Shake` を参照)。
    RedrawPing(window::Id),
    AutoClose,
}

/// 起動条件。本番は環境変数から組み立て (`boot`)、テストは直接渡す (`boot_with`) —
/// テストが env (プロセス共有) を書き換えずに済み、並列実行できる。
#[derive(Debug, Clone)]
pub struct BootOptions {
    /// 最初に開くフォルダ (セッション復元しない場合 / 復元失敗時の起点)。
    pub start: PathBuf,
    /// セッションを復元・保存するか。false = 検証モード (単発の検証実行が
    /// ユーザーの実セッションを 1 ペインに上書きしないよう、保存も抑止する)。
    pub persist_session: bool,
}

impl BootOptions {
    /// `FASTFILER_OPEN=<path>` 指定時は そのフォルダ + 検証モード。
    pub fn from_env() -> Self {
        match std::env::var_os("FASTFILER_OPEN") {
            Some(p) => Self {
                start: PathBuf::from(p),
                persist_session: false,
            },
            None => Self {
                start: dirs_home(),
                persist_session: true,
            },
        }
    }
}

pub fn boot() -> (App, Task<Msg>) {
    let (mut app, load) = boot_with(BootOptions::from_env());
    let (id, open) = window::open(main_window_settings());
    app.window_id = Some(id);
    let hotkey = app.register_search_hotkey();
    (
        app,
        Task::batch([open.map(Msg::WindowOpened), load, hotkey]),
    )
}

/// winit 既定のファイルドロップの受け取りを切る (本体は自前の OLE 登録を使う)。
fn no_file_drop() -> window::settings::PlatformSpecific {
    window::settings::PlatformSpecific {
        drag_and_drop: false,
        ..Default::default()
    }
}

/// 本体の窓の作り方。
fn main_window_settings() -> window::Settings {
    window::Settings {
        size: Size::new(960.0, 640.0),
        platform_specific: no_file_drop(),
        // 非表示で生成し、セッションの位置・サイズを適用してから表示する
        // (WindowOpened 側の set_mode(Windowed) と対)。可視で生成すると
        // 未描画の黒いウィンドウが既定サイズ・画面中央に一瞬見えてから
        // 保存位置へジャンプする (実機報告「起動時に cmd っぽい窓が見える」)
        visible: false,
        // 終了時セッション保存のため CloseRequested を受ける
        exit_on_close_request: false,
        ..Default::default()
    }
}

pub fn title(app: &App, window: window::Id) -> String {
    match &app.search_window {
        Some(open) if open.id == window => "FastFiler 検索".into(),
        _ => "FastFiler (iced)".into(),
    }
}

/// 窓のテーマ (main.rs の .theme() から、メッセージを処理するたびに呼ばれる)。
pub fn window_theme(app: &App, window: window::Id) -> iced::Theme {
    if app.settings.renderer.as_deref() == Some("gpu") {
        return app.theme.to_iced();
    }
    match &app.search_window {
        Some(open) if open.id == window => open.shake.apply(&app.theme),
        _ => app.shake.apply(&app.theme),
    }
}

pub fn view_window(app: &App, window: window::Id) -> Element<'_, Msg> {
    match &app.search_window {
        Some(open) if open.id == window => app.view_search_window(open),
        _ if app.window_id == Some(window) => view(app),
        _ => column![].into(), // 閉じる途中の窓
    }
}

pub fn boot_with(opts: BootOptions) -> (App, Task<Msg>) {
    let BootOptions {
        start,
        persist_session,
    } = opts;
    let synth = std::env::var("FASTFILER_SYNTH")
        .ok()
        .and_then(|v| v.parse().ok());
    let bench = std::env::var("FASTFILER_BENCH")
        .is_ok_and(|v| v == "1")
        .then(|| Bench {
            t0: Instant::now(),
            loaded_at: None,
            reported: false,
        });

    // セッション復元 (F-1001)。検証モードでは復元をスキップ
    let session = if persist_session {
        fastfiler_core::session::load()
    } else {
        None
    };
    let (mut model, restored_panes, saved_bounds, restore_maximized) = match &session {
        Some(data) => {
            let (m, panes) = fastfiler_core::session::restore(data, start.clone());
            (m, panes, data.window, data.maximized)
        }
        None => {
            let m = AppModel::new(start.clone());
            (m, vec![], None, false)
        }
    };
    {
        let row_h = crate::settings::get().row_h();
        for p in model.panes.values_mut() {
            p.row_h = row_h;
        }
    }
    let cfg = crate::settings::get();
    crate::theme::set_style_by_name(cfg.style.as_deref());
    let mut app = App {
        theme: crate::theme::by_name(cfg.theme.as_deref()),
        font_list: Vec::new(),
        font_filter: String::new(),
        settings: cfg.clone(),
        show_settings: false,
        model,
        icons: HashMap::new(),
        modifiers: keyboard::Modifiers::default(),
        modal_editor: None,
        watchers: HashMap::new(),
        jobs: Jobs::new(),
        job_owner: HashMap::new(),
        search: std::sync::Arc::new(fastfiler_domain::search::SearchState::default()),
        search_owner: HashMap::new(),
        current_search_id: None,
        after_job: HashMap::new(),
        undo: UndoManager::new(),
        window_size: Size::new(960.0, 640.0),
        window_pos: None,
        saved_bounds,
        restore_maximized,
        persist_session,
        window_id: None,
        search_window: None,
        search_layout: session.map(|s| s.search_window).unwrap_or_default(),
        search_hotkey: None,
        hwnd: None,
        scale_factor: 1.0,
        ole_snapshot: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
        ole_right_latch: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
        save_seq: 0,
        shake: Shake::default(),
        synth,
        bench,
    };
    // 復元された全ペイン (または初期ペイン) の読み込みを開始
    let load = if restored_panes.is_empty() {
        let id = app.model.focused_pane();
        let effects = navigate(&mut app.model.panes[id], id, start);
        app.run_effects(effects)
    } else {
        let tasks: Vec<Task<Msg>> = restored_panes
            .into_iter()
            .map(|id| {
                let effects = fastfiler_core::update::reload(&mut app.model.panes[id], id);
                app.run_effects(effects)
            })
            .collect();
        Task::batch(tasks)
    };

    // B-3: タブ/ペイン開閉ストレス (FASTFILER_STRESS=n)。
    // 実 watcher 込みで n 回開閉し、PANES_ALIVE と watcher 数がベースラインへ
    // 戻ることを stdout に出す (スレッド/ハンドル数は外部の Get-Process で計測)。
    if let Ok(n) = std::env::var("FASTFILER_STRESS") {
        if let Ok(n) = n.parse::<u32>() {
            let before = (panes_alive(), app.watchers.len());
            for _ in 0..n {
                let _ = app.apply(AppMsg::Tab(TabMsg::Add));
                let _ = app.apply(AppMsg::Tab(TabMsg::SplitFocused(SplitDir::Row)));
                let _ = app.apply(AppMsg::Tab(TabMsg::SplitFocused(SplitDir::Column)));
                let active = app.model.active;
                let _ = app.apply(AppMsg::Tab(TabMsg::Close(active)));
            }
            println!(
                "STRESS_RESULT cycles={n} panes_before={} panes_after={} watchers_before={} watchers_after={}",
                before.0,
                panes_alive(),
                before.1,
                app.watchers.len()
            );
        }
    }

    let drives = effects::run(fastfiler_core::Effect::LoadDrives, &app.jobs);
    let auto = crate::dev::autoclose_task(Msg::AutoClose);
    (app, Task::batch([load, drives, auto]))
}

fn dirs_home() -> PathBuf {
    std::env::var("USERPROFILE")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("C:\\"))
}

/// フォーカス対象の入力オーバーレイの種別 (apply の「新たに開いたか」判定用)。
/// メニューや衝突ダイアログはフォーカス操作の対象外なので None。
fn overlay_input_kind(
    p: &fastfiler_core::model::PaneState,
) -> Option<std::mem::Discriminant<Overlay>> {
    p.overlay
        .as_ref()
        .filter(|o| matches!(o, Overlay::PathEdit { .. } | Overlay::Modal { .. }))
        .map(std::mem::discriminant)
}

pub fn update(app: &mut App, msg: Msg) -> Task<Msg> {
    let moved_in = match &msg {
        Msg::RedrawPing(window) => Some(*window),
        _ => None,
    };
    app.shake
        .note(moved_in.is_some_and(|w| app.window_id != Some(w)));
    if let Some(open) = &app.search_window {
        open.shake.note(moved_in.is_some_and(|w| open.id != w));
    }
    match msg {
        Msg::List(pane, ev) => {
            let pane_msg = match ev {
                ListEvent::RowPressed { ix, .. } => PaneMsg::RowPressed {
                    ix,
                    // 修飾キーは App が追跡している現在値を焼き込む
                    ctrl: app.modifiers.control(),
                    shift: app.modifiers.shift(),
                },
                ListEvent::RowReleased { ix } => PaneMsg::RowReleased { ix },
                ListEvent::RowDoubleClicked { ix } => PaneMsg::RowDoubleClicked { ix },
                ListEvent::BlankPressed => PaneMsg::BlankPressed,
                ListEvent::HeaderClicked(col) => PaneMsg::HeaderClicked(col),
                ListEvent::ColResized { col, width } => PaneMsg::ColResized { col, width },
                ListEvent::Scrolled(o) => PaneMsg::Scrolled(o),
                ListEvent::ViewportChanged { height } => PaneMsg::ViewportChanged { height },
                ListEvent::RowRightPressed { ix } => PaneMsg::RightPressed { ix },
                ListEvent::BandSelect { a, b } => PaneMsg::BandSelect { a, b },
                ListEvent::RowRightClicked { ix, x, y } => {
                    if app.modifiers.shift() {
                        // Shift+右クリック = Windows シェルメニュー (F-905)
                        return app.apply(AppMsg::Pane(
                            pane,
                            PaneMsg::ShellMenuRequest { row: Some(ix) },
                        ));
                    }
                    return app.open_context_menu(pane, (x, y), Some(ix));
                }
                ListEvent::DragExitedWindow => {
                    // 外部への OLE 送信 (F-603)。DoDragDrop は UI スレッドで
                    // モーダルループを回す (エクスプローラ等がドロップ先)
                    return app.start_external_drag();
                }
                ListEvent::DragStarted { ix, right_button } => {
                    return app.apply(AppMsg::Drag(DragMsg::Started {
                        pane,
                        row: ix,
                        right_button,
                    }));
                }
                ListEvent::DragHover { row } => {
                    return app.apply(AppMsg::Drag(DragMsg::Hover { pane, row }));
                }
                ListEvent::DragDropped { row, x, y } => {
                    // 右ボタンドロップならメニュー用コマンドを採取 (when: "drop")
                    let commands = if app.model.drag.as_ref().is_some_and(|d| d.right_button) {
                        effects::collect_menu_context().1
                    } else {
                        vec![]
                    };
                    return app.apply(AppMsg::Drag(DragMsg::Dropped {
                        pane,
                        row,
                        ctrl: app.modifiers.control(),
                        shift: app.modifiers.shift(),
                        at: (x, y),
                        commands,
                    }));
                }
                ListEvent::BlankRightClicked { x, y } => {
                    return app.open_context_menu(pane, (x, y), None);
                }
            };
            app.apply(AppMsg::Pane(pane, pane_msg))
        }
        Msg::Core(m) => app.apply(m),
        Msg::ModalEditor(action) => {
            // 編集は Content に閉じる (core への全文同期は確定/破棄時のみ —
            // 大量貼り付け後の毎キー O(全文) コピーを避ける)
            if let Some((_, content)) = app.modal_editor.as_mut() {
                content.perform(action);
            }
            Task::none()
        }
        Msg::ModalEditorCommit => {
            let Some((_, content)) = app.modal_editor.as_ref() else {
                return Task::none();
            };
            // 全文を core へ同期してから確定 (行分割・検証は core 側)
            let value = content.text();
            let sync = app.apply(AppMsg::Focused(PaneMsg::ModalInput(value)));
            let commit = app.apply(AppMsg::Focused(PaneMsg::ModalCommit));
            Task::batch([sync, commit])
        }
        Msg::Domain(event, payload) => {
            match event.as_str() {
                "fs-change" => {
                    DIAG_FSCHANGE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                }
                "fs:job:done" => {
                    DIAG_JOBDONE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                }
                _ => {}
            }
            // OLE 受信イベントは GUI 専用 (core の DomainEvent には流さない)
            if event == "ole:drop" {
                return app.handle_ole_drop(&payload);
            }
            if event == search_window::HOTKEY_EVENT {
                return app.open_search_window();
            }
            let ev = domain_event::parse(&event, &payload);
            match &ev {
                domain_event::DomainEvent::FsChange { .. } => {
                    // 全ペインへブロードキャスト (各ペインが cur_path で選別する)
                    let ids: Vec<PaneId> = app.model.panes.keys().collect();
                    let tasks: Vec<Task<Msg>> = ids
                        .into_iter()
                        .map(|id| app.apply(AppMsg::Pane(id, PaneMsg::Domain(ev.clone()))))
                        .collect();
                    Task::batch(tasks)
                }
                domain_event::DomainEvent::JobProgress { job_id, .. } => {
                    match app.job_owner.get(job_id).copied() {
                        Some(id) => app.apply(AppMsg::Pane(id, PaneMsg::Domain(ev))),
                        None => Task::none(),
                    }
                }
                domain_event::DomainEvent::JobDone {
                    job_id,
                    ok,
                    canceled,
                    error,
                    done_files,
                    total_files,
                    ..
                } => {
                    ole_diag(&format!(
                        "job done id={job_id} ok={ok} canceled={canceled} err={error:?} {done_files}/{total_files}"
                    ));
                    let fx = app.finish_job(*job_id, *ok && !*canceled);
                    let follow_up = app.run_effects(fx);
                    let route = match app.job_owner.remove(job_id) {
                        Some(id) => app.apply(AppMsg::Pane(id, PaneMsg::Domain(ev))),
                        None => Task::none(),
                    };
                    Task::batch([follow_up, route])
                }
                domain_event::DomainEvent::SearchHits { job_id, .. } => {
                    match app.search_owner.get(job_id).copied() {
                        Some(id) => app.apply(AppMsg::Pane(id, PaneMsg::Domain(ev))),
                        None => Task::none(),
                    }
                }
                domain_event::DomainEvent::SearchDone { job_id, .. } => {
                    match app.search_owner.remove(job_id) {
                        Some(id) => app.apply(AppMsg::Pane(id, PaneMsg::Domain(ev))),
                        None => Task::none(),
                    }
                }
                domain_event::DomainEvent::Unknown { .. } => Task::none(),
            }
        }
        Msg::Key(keyboard::Event::ModifiersChanged(m)) => {
            app.modifiers = m;
            Task::none()
        }
        Msg::Key(keyboard::Event::KeyPressed {
            key,
            modifiers,
            text,
            ..
        }) => {
            app.modifiers = modifiers;
            // テキスト編集 UI (設定画面 / オーバーレイ) がアクティブな間は
            // グローバルホットキーを止める。iced の text_input は F キーや
            // Ctrl+Z を capture しないため、ここで止めないと「リネーム編集中の
            // Ctrl+Z が実ファイル操作を Undo する」事故になる。Esc だけ通す
            if app.show_settings {
                if matches!(key.as_ref(), Key::Named(Named::Escape)) {
                    app.show_settings = false;
                }
                return Task::none();
            }
            let overlay_active = app
                .model
                .panes
                .get(app.model.focused_pane())
                .is_some_and(|p| p.overlay.is_some());
            if overlay_active {
                // Enter は各 text_input の on_submit、ボタンはクリックが処理する
                if matches!(key.as_ref(), Key::Named(Named::Escape)) {
                    return app.apply(AppMsg::Focused(PaneMsg::ClearSelection));
                }
                return Task::none();
            }
            // 検索バー (入力フェーズ) 表示中の Ctrl+V は検索欄へのテキスト
            // 貼り付けにする。Ctrl を押したまま Ctrl+F → Ctrl+V と続けると、
            // 開いた直後の text_input は ModifiersChanged を受けておらず内部の
            // 修飾キー状態が空のため 'v' を貼り付けと認識できない (iced 0.14
            // text_input は自前追跡の modifiers で判定する — 実機報告)。
            // keyboard::listen は widget が capture しなかったイベントしか
            // 届けないので、widget が正常に貼り付けたときと二重にはならない
            let search_typing = app
                .model
                .panes
                .get(app.model.focused_pane())
                .and_then(|p| p.search.as_ref())
                .is_some_and(|s| !s.showing);
            if search_typing
                && modifiers.command()
                && matches!(key.as_ref(), Key::Character(v) if v.eq_ignore_ascii_case("v"))
            {
                return iced::clipboard::read().map(Msg::SearchPaste);
            }
            match key_to_msg(&key, modifiers).or_else(|| type_ahead_msg(text.as_deref(), modifiers))
            {
                Some(m) => update(app, m),
                None => Task::none(),
            }
        }
        Msg::Key(_) => Task::none(),
        Msg::SearchPaste(text) => {
            // text_input の貼り付けと同じ整形 (制御文字を除く)
            let text: String = text
                .unwrap_or_default()
                .chars()
                .filter(|c| !c.is_control())
                .collect();
            let id = app.model.focused_pane();
            let query = match app.model.panes.get(id).and_then(|p| p.search.as_ref()) {
                Some(sui) if !text.is_empty() => format!("{}{}", sui.query, text),
                _ => return Task::none(), // 検索バーが閉じた後の遅延到着は無視
            };
            let t = app.apply(AppMsg::Pane(id, PaneMsg::SearchInput(query)));
            // 続けて打てるようフォーカスとカーソル位置 (末尾) を揃える
            use iced::widget::operation;
            Task::batch([
                t,
                operation::focus(search_input_id()),
                operation::move_cursor_to_end(search_input_id()),
            ])
        }
        Msg::WindowKey {
            window,
            event,
            captured,
        } => {
            if app.window_id == Some(window) {
                if captured {
                    Task::none()
                } else {
                    update(app, Msg::Key(event))
                }
            } else {
                app.on_search_key(event, captured)
            }
        }
        Msg::MouseNav { window, back } => {
            if app.window_id != Some(window) {
                return Task::none();
            }
            app.apply(AppMsg::Focused(if back {
                PaneMsg::GoBack
            } else {
                PaneMsg::GoForward
            }))
        }
        Msg::OpenSearchWindow => app.open_search_window(),
        Msg::SearchWindow(id, event) => app.on_search_event(id, event),
        Msg::Window(id, ev) if app.search_window.as_ref().is_some_and(|w| w.id == id) => {
            app.on_search_os_event(ev)
        }
        Msg::Window(id, _) if app.window_id != Some(id) => Task::none(),
        Msg::Window(_, ev) => {
            match ev {
                // フォーカス喪失中に修飾キーを離すと ModifiersChanged が届かず
                // stale になる (Alt+Tab 復帰後の誤 Ctrl+クリック) ため、境界でリセット
                window::Event::Unfocused | window::Event::Focused => {
                    app.modifiers = keyboard::Modifiers::default();
                    if app.model.drag.is_some() {
                        let fx = update_app(&mut app.model, AppMsg::Drag(DragMsg::Cancel));
                        debug_assert!(fx.is_empty(), "DragMsg::Cancel は Effect を返さない前提");
                    }
                }
                window::Event::Resized(size) => {
                    app.window_size = size;
                    // モニタ移動 (per-monitor DPI) で scale が変わり得るため再取得
                    let scale = app
                        .window_id
                        .map(|id| window::scale_factor(id).map(Msg::GotScale))
                        .unwrap_or_else(Task::none);
                    return Task::batch([app.schedule_save(), scale]);
                }
                window::Event::Moved(pos) => {
                    app.window_pos = Some(pos);
                    return app.schedule_save();
                }
                window::Event::CloseRequested => {
                    // 終了時保存 (F-1001): 最大化状態を確認してから保存 → exit
                    return app.query_and_save(true);
                }
                _ => {}
            }
            Task::none()
        }
        Msg::WindowOpened(id) => {
            app.window_id = Some(id);
            // HWND を正規経路で取得 (シェルメニュー / Phase 5c の OLE 用)
            let hwnd_task = window::run(id, |w| {
                w.window_handle()
                    .ok()
                    .and_then(|h| fastfiler_win::window_interop::hwnd_from_raw(h.as_raw()))
            })
            .then(move |hwnd| {
                window::scale_factor(id).map(move |s| Msg::GotHwnd(hwnd.map(|h| (h, s))))
            });
            // ウィンドウ位置・サイズ・最大化の復元
            let mut tasks = Vec::new();
            if let Some([x, y, w, h]) = app.saved_bounds {
                tasks.push(window::move_to::<Msg>(id, iced::Point::new(x, y)));
                tasks.push(window::resize::<Msg>(id, Size::new(w, h)));
            }
            if app.restore_maximized {
                tasks.push(window::maximize::<Msg>(id, true));
            }
            // 非表示で生成したウィンドウを、位置・サイズ適用後に表示する
            // (main.rs の visible: false と対。未描画の黒窓と位置ジャンプを見せない)
            tasks.push(window::set_mode::<Msg>(id, window::Mode::Windowed));
            tasks.push(hwnd_task);
            Task::batch(tasks)
        }
        Msg::Settings(m) => handle_settings(app, m),
        Msg::FooterRightClicked(pane) => {
            // メニュー位置: 負の sentinel を渡すと ContextMenu が実カーソル位置で
            // 開く (widget は draw/update でカーソルを直接観測できる)
            app.open_context_menu(pane, (-1.0, -1.0), None)
        }
        Msg::GotScale(s) => {
            app.scale_factor = s;
            app.refresh_ole_snapshot();
            Task::none()
        }
        Msg::GlobalMouseUp(window) => {
            // FileList の bounds 外 (ヘッダ/フッタ/タブバー等) でのリリース:
            // どのペインも DragDropped を出さないため、ここで確実に破棄する。
            // 正当なドロップは widget が先に処理済み (drag は既に None) なので無害
            if app.model.drag.is_some() {
                let fx = update_app(&mut app.model, AppMsg::Drag(DragMsg::Cancel));
                debug_assert!(fx.is_empty(), "DragMsg::Cancel は Effect を返さない前提");
            }
            app.after_search_click(window)
        }
        Msg::GotHwnd(h) => {
            if let Some((hwnd, scale)) = h {
                app.hwnd = Some(hwnd);
                app.scale_factor = scale;
                app.register_ole_drop_target(hwnd);
                // 後発プロセスの前面化用に HWND を公開 (F-1106)
                fastfiler_win::single_instance::publish_main_hwnd(hwnd);
            }
            Task::none()
        }
        Msg::SessionSaveTick(seq) => {
            if seq == app.save_seq {
                app.query_and_save(false)
            } else {
                Task::none()
            }
        }
        Msg::DoSessionSave(maximized) => {
            app.save_session(maximized);
            Task::none()
        }
        Msg::DirLoaded {
            pane,
            generation,
            result,
            icons,
        } => {
            app.add_icons(icons);
            if let Some(b) = &mut app.bench {
                if b.loaded_at.is_none() {
                    b.loaded_at = Some(Instant::now());
                }
            }
            let m = match result {
                Ok(entries) => PaneMsg::Loaded {
                    generation,
                    entries,
                },
                Err(error) => PaneMsg::LoadFailed { generation, error },
            };
            app.apply(AppMsg::Pane(pane, m))
        }
        Msg::OpDone(mut outcome) => {
            // 通知文言と reload 要否は OpOutcome 側が知っている (整形の一元化) —
            // ここは undo 記録 + 表示 + reload の配線だけ
            if let OpOutcome::Done { record, .. } = &mut outcome {
                if let Some(op) = record.take() {
                    app.undo.push(op);
                }
            }
            let status = match outcome.status_message() {
                Some(m) => app.apply(AppMsg::Focused(PaneMsg::StatusMsg(m))),
                None => Task::none(),
            };
            // watcher が効かないフォルダでも結果を反映 (明示 reload — GPUI パリティ)
            let reload = if outcome.reloads() {
                app.apply(AppMsg::Focused(PaneMsg::Reload))
            } else {
                Task::none()
            };
            Task::batch([status, reload])
        }
        Msg::PerformUndo => match app.undo.pop() {
            Some(op) => effects::perform_undo(op),
            None => app.apply(AppMsg::Focused(PaneMsg::StatusMsg(
                "元に戻す操作はありません".into(),
            ))),
        },
        Msg::RedrawPing(_) => Task::none(),
        Msg::Frame(now) => {
            // ベンチ: Loaded 後の最初の描画フレームで計測を打ち切る
            if let Some(b) = &mut app.bench {
                if let (Some(loaded), false) = (b.loaded_at, b.reported) {
                    if now >= loaded {
                        b.reported = true;
                        let id = app.model.focused_pane();
                        println!(
                            "BENCH_OPEN_MS {:.1}\nBENCH_PAINT_MS {:.1}\nBENCH_ROWS {}",
                            (loaded - b.t0).as_secs_f64() * 1000.0,
                            (now - b.t0).as_secs_f64() * 1000.0,
                            app.model.panes[id].entries.len()
                        );
                        return iced::exit();
                    }
                }
            }
            Task::none()
        }
        Msg::AutoClose => {
            app.save_session(false);
            let id = app.model.focused_pane();
            println!(
                "WINDOW_OK rows={} panes_alive={} watchers={}",
                app.model.panes[id].entries.len(),
                panes_alive(),
                app.watchers.len()
            );
            iced::exit()
        }
    }
}

impl App {
    fn add_icons(&mut self, icons: IconBytes) {
        for (key, bytes) in icons {
            self.icons.insert(key, image::Handle::from_bytes(bytes));
        }
    }

    /// core の update を呼び、返った Effect を Task に変換する。
    /// 右クリックメニューを開く定型 (文脈採取 + OpenMenu 発行)。
    /// at が負の sentinel のときは ContextMenu が実カーソル位置で開く。
    fn open_context_menu(&mut self, pane: PaneId, at: (f32, f32), row: Option<usize>) -> Task<Msg> {
        let (templates, commands, templates_dir, can_paste) = effects::collect_menu_context();
        self.apply(AppMsg::Pane(
            pane,
            PaneMsg::OpenMenu {
                at,
                row,
                templates,
                commands,
                templates_dir,
                can_paste,
            },
        ))
    }

    fn apply(&mut self, msg: AppMsg) -> Task<Msg> {
        let focused_before = self.model.focused_pane();
        let input_before = self
            .model
            .panes
            .get(focused_before)
            .and_then(overlay_input_kind);
        let search_before = self
            .model
            .panes
            .get(focused_before)
            .is_some_and(|p| p.search.is_some());
        let effects = update_app(&mut self.model, msg);
        self.sync_modal_editor();
        let mut task = self.run_effects(effects);
        // 入力オーバーレイ (パスバー編集/モーダル) が「新たに」開いたらフォーカスを
        // 移す。overlay の有無比較ではメニュー → モーダルの遷移 (右クリック →
        // 新しいフォルダ等) を取りこぼす。同種でもペインが変われば移す
        // (ペイン A のパスバー編集中に B のパスバーをクリック)。同一ペイン同種は
        // 再フォーカスしない (編集中の ModalInput ごとに rename の select_range が
        // 走ると選択が壊れる)
        let focused_now = self.model.focused_pane();
        let input_now = self
            .model
            .panes
            .get(focused_now)
            .and_then(overlay_input_kind);
        if input_now.is_some() && (input_now != input_before || focused_now != focused_before) {
            task = Task::batch([task, self.overlay_focus_task()]);
        }
        self.refresh_ole_snapshot();
        let search_now = self
            .model
            .panes
            .get(self.model.focused_pane())
            .is_some_and(|p| p.search.is_some());
        if !search_before && search_now {
            task = Task::batch([task, iced::widget::operation::focus(search_input_id())]);
        }
        task
    }

    /// OLE ヒットテスト表を最新化する (ペイン矩形 [物理px] + 表示フォルダ)。
    fn refresh_ole_snapshot(&self) {
        // ペイン矩形を view と同じレイアウト式から直接計算する。
        // widget からの通知 (BoundsChanged) に依存すると「起動直後・タブ切替直後に
        // マウスを動かすまで表が空 = 全ドロップ拒否」になる (OLE ドラッグ中は
        // 通常のマウスイベントが届かず、表が埋まる機会がない — 実機で確認)。
        let scale = self.scale_factor;
        let mut rows: Vec<(PaneId, iced::Rectangle, PathBuf)> = Vec::new();
        let tree_w = if self.model.tree.visible {
            self.model.tree.width + 6.0
        } else {
            0.0
        };
        let x0 = self.model.tab_width + 6.0 + tree_w;
        let area = iced::Rectangle {
            x: x0,
            y: 0.0,
            width: (self.window_size.width - x0).max(0.0),
            height: self.window_size.height,
        };
        if let Some(tab) = self.model.tabs.get(self.model.active) {
            collect_pane_rects(&tab.root, area, &mut rows, &self.model);
        }
        for (_, rect, _) in &mut rows {
            *rect = iced::Rectangle::new(
                (rect.x * scale, rect.y * scale).into(),
                Size::new(rect.width * scale, rect.height * scale),
            );
        }
        if let Ok(mut snap) = self.ole_snapshot.lock() {
            *snap = rows;
        }
    }

    /// 自前 IDropTarget を登録する (S-3 実証の本配線 — F-602)。
    /// enter/over はスナップショットから effect を即答し、drop はチャネルで
    /// update() へ運ぶ (コールバックは DoDragDrop のモーダルループ内で走る)。
    fn register_ole_drop_target(&self, hwnd: isize) {
        use fastfiler_win::drop_target::{
            self, DropCallbacks, DROPEFFECT_COPY, DROPEFFECT_MOVE, DROPEFFECT_NONE,
        };
        let snap = std::sync::Arc::clone(&self.ole_snapshot);
        let latch = std::sync::Arc::clone(&self.ole_right_latch);
        let effect_at = move |paths: &[PathBuf], pos: (i32, i32), keys: u32, allowed: u32| {
            let Some((cx, cy)) =
                fastfiler_win::window_interop::screen_to_client(hwnd, pos.0, pos.1)
            else {
                return DROPEFFECT_NONE;
            };
            let point = iced::Point::new(cx as f32, cy as f32);
            let Ok(rows) = snap.lock() else {
                return DROPEFFECT_NONE;
            };
            match rows.iter().find(|(_, rect, _)| rect.contains(point)) {
                Some((_, _, dest)) => fastfiler_core::transfer::decide_drop_effect(
                    keys,
                    allowed,
                    paths.first().map(|p| p.as_path()),
                    dest,
                ),
                None => DROPEFFECT_NONE,
            }
        };
        // 右ボタンは drop 時に grfKeyState から消えるため enter/over でラッチする
        let latch_enter = std::sync::Arc::clone(&latch);
        let eff = effect_at.clone();
        let on_enter = move |paths: &[PathBuf], pos: (i32, i32), keys: u32, allowed: u32| {
            latch_enter.store(
                keys & fastfiler_win::drop_target::MK_RBUTTON != 0,
                std::sync::atomic::Ordering::Relaxed,
            );
            eff(paths, pos, keys, allowed)
        };
        let latch_over = std::sync::Arc::clone(&latch);
        let eff = effect_at.clone();
        let on_over = move |paths: &[PathBuf], pos: (i32, i32), keys: u32, allowed: u32| {
            if keys & fastfiler_win::drop_target::MK_RBUTTON != 0 {
                latch_over.store(true, std::sync::atomic::Ordering::Relaxed);
            }
            eff(paths, pos, keys, allowed)
        };
        let latch_drop = std::sync::Arc::clone(&latch);
        let on_drop = move |paths: &[PathBuf], pos: (i32, i32), keys: u32, allowed: u32| {
            let effect = effect_at(paths, pos, keys, allowed);
            // OLE への戻り値は MOVE でも COPY に丸める: MOVE を返すとソース
            // (エクスプローラ) が元の削除を試み、こちらのコピーとレースする。
            // 移動の実務 (コピー + ソース削除) はアプリ側で完結させる
            let ole_return = if effect == DROPEFFECT_MOVE {
                DROPEFFECT_COPY
            } else {
                effect
            };
            let right = latch_drop.swap(false, std::sync::atomic::Ordering::Relaxed);
            let keys = if right {
                keys | fastfiler_win::drop_target::MK_RBUTTON
            } else {
                keys
            };
            ole_diag(&format!(
                "drop paths={} pos={pos:?} keys={keys:#x} right={right} -> effect={effect}",
                paths.len()
            ));
            if effect != DROPEFFECT_NONE {
                // update() へ運ぶ (既存 domain チャネル — Subscription が拾う)
                use fastfiler_domain::events::EventSink as _;
                let sink = effects::ChannelSink::new();
                sink.emit_json(
                    "ole:drop",
                    serde_json::json!({
                        "paths": paths
                            .iter()
                            .map(|p| p.to_string_lossy().to_string())
                            .collect::<Vec<_>>(),
                        "x": pos.0,
                        "y": pos.1,
                        "keys": keys,
                        "effect": effect,
                    }),
                );
            }
            ole_return
        };
        let on_enter_logged = move |paths: &[PathBuf], pos: (i32, i32), keys: u32, allowed: u32| {
            let effect = on_enter(paths, pos, keys, allowed);
            ole_diag(&format!(
                "enter paths={} pos={pos:?} keys={keys:#x} allowed={allowed:#x} -> effect={effect}",
                paths.len()
            ));
            effect
        };
        let r = drop_target::register(
            hwnd,
            DropCallbacks {
                on_enter: Box::new(on_enter_logged),
                on_over: Box::new(on_over),
                on_leave: Box::new(|| {}),
                on_drop: Box::new(on_drop),
            },
        );
        match r {
            Ok(()) => ole_diag(&format!(
                "register ok hwnd={hwnd:#x} pid={}",
                std::process::id()
            )),
            Err(e) => {
                ole_diag(&format!("register FAILED: {e}"));
                eprintln!("OLE 受信登録に失敗: {e}");
            }
        }
    }

    /// 外部からのドロップ確定 (ole:drop チャネルイベント)。
    fn handle_ole_drop(&mut self, payload: &serde_json::Value) -> Task<Msg> {
        let paths: Vec<PathBuf> = payload["paths"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str())
                    .map(PathBuf::from)
                    .collect()
            })
            .unwrap_or_default();
        if paths.is_empty() {
            return Task::none();
        }
        let keys = payload["keys"].as_u64().unwrap_or(0) as u32;
        let effect = payload["effect"].as_u64().unwrap_or(1) as u32;
        let (sx, sy) = (
            payload["x"].as_i64().unwrap_or(0) as i32,
            payload["y"].as_i64().unwrap_or(0) as i32,
        );
        // ペイン解決: effect 判定と同一のヒットテスト表 (物理 px) を引く
        let Some(hwnd) = self.hwnd else {
            return Task::none();
        };
        let Some((cx, cy)) = fastfiler_win::window_interop::screen_to_client(hwnd, sx, sy) else {
            return Task::none();
        };
        let phys = iced::Point::new(cx as f32, cy as f32);
        let resolved = self.ole_snapshot.lock().ok().and_then(|rows| {
            rows.iter()
                .find(|(_, rect, _)| rect.contains(phys))
                .map(|(id, _, _)| *id)
        });
        let Some(pane) = resolved.filter(|id| self.model.panes.contains_key(*id)) else {
            ole_diag(&format!(
                "handle: NO PANE at client=({cx},{cy}) scale={}",
                self.scale_factor
            ));
            return Task::none();
        };
        let snap_summary: Vec<String> = self
            .ole_snapshot
            .lock()
            .map(|rows| {
                rows.iter()
                    .map(|(_, r, p)| {
                        format!(
                            "[{:.0},{:.0} {:.0}x{:.0} {:?}]",
                            r.x,
                            r.y,
                            r.width,
                            r.height,
                            p.file_name().unwrap_or_default()
                        )
                    })
                    .collect()
            })
            .unwrap_or_default();
        ole_diag(&format!(
            "handle: client=({cx},{cy}) scale={} panes={} dest={:?} effect={effect} right={} rx_fs={} rx_done={}",
            self.scale_factor,
            snap_summary.join(" "),
            self.model.panes.get(pane).map(|p| p.cur_path.clone()),
            keys & fastfiler_win::drop_target::MK_RBUTTON != 0,
            DIAG_FSCHANGE.load(std::sync::atomic::Ordering::Relaxed),
            DIAG_JOBDONE.load(std::sync::atomic::Ordering::Relaxed),
        ));
        let point = iced::Point::new(cx as f32 / self.scale_factor, cy as f32 / self.scale_factor);
        let right_button = keys & fastfiler_win::drop_target::MK_RBUTTON != 0;
        let commands = if right_button {
            effects::collect_menu_context().1
        } else {
            vec![]
        };
        self.apply(AppMsg::Drag(DragMsg::External {
            pane,
            paths,
            effect,
            right_button,
            at: (point.x, point.y),
            commands,
        }))
    }

    /// 外部への OLE ドラッグ開始 (F-603/F-606)。UI スレッドで同期 (モーダルループ)。
    fn start_external_drag(&mut self) -> Task<Msg> {
        use fastfiler_domain::ole_dnd::{
            self, DragButton, DragOutcome, DragRequest, PreferredEffect,
        };
        let Some(drag) = self.model.drag.clone() else {
            return Task::none();
        };
        let fx = update_app(&mut self.model, AppMsg::Drag(DragMsg::Cancel));
        debug_assert!(fx.is_empty(), "DragMsg::Cancel は Effect を返さない前提");
        let req = DragRequest {
            paths: drag.paths.clone(),
            preferred: PreferredEffect::Copy,
            button: if drag.right_button {
                DragButton::Right
            } else {
                DragButton::Left
            },
        };
        match ole_dnd::start_drag(req) {
            Ok(DragOutcome::Move {
                delete_source: true,
            }) => {
                // PerformedDropEffect==MOVE のときだけ元を削除 (安全側 — F-606)
                self.apply(AppMsg::Drag(DragMsg::ExternalMoveDone {
                    paths: drag.paths,
                }))
            }
            Ok(_) => Task::none(),
            Err(e) => {
                let id = self.model.focused_pane();
                self.apply(AppMsg::Pane(
                    id,
                    PaneMsg::StatusMsg(format!("ドラッグできません: {e}")),
                ))
            }
        }
    }

    /// セッション保存を 800ms デバウンスで予約する。
    fn schedule_save(&mut self) -> Task<Msg> {
        self.bump_save_seq()
    }

    fn bump_save_seq(&mut self) -> Task<Msg> {
        self.save_seq += 1;
        let seq = self.save_seq;
        Task::future(async move {
            tokio::time::sleep(std::time::Duration::from_millis(800)).await;
            Msg::SessionSaveTick(seq)
        })
    }

    /// is_maximized を確認してから保存する (exit_after = 終了時保存 → その後閉じる)。
    fn query_and_save(&mut self, exit_after: bool) -> Task<Msg> {
        match self.window_id {
            Some(id) => {
                let q = window::is_maximized(id).map(Msg::DoSessionSave);
                if exit_after {
                    q.chain(Task::future(async { Msg::AutoClose }))
                } else {
                    q
                }
            }
            None => {
                self.save_session(false);
                if exit_after {
                    Task::future(async { Msg::AutoClose })
                } else {
                    Task::none()
                }
            }
        }
    }

    fn save_session(&mut self, maximized: bool) {
        // 検証モードは保存も抑止する (BootOptions::persist_session)
        if !self.persist_session {
            return;
        }
        crate::settings::flush();
        // 最大化中は直前の通常時 bounds を保持 (GPUI 版と同じ)
        let bounds = if maximized {
            self.saved_bounds
        } else {
            let p = self.window_pos.unwrap_or(iced::Point::new(100.0, 100.0));
            Some([p.x, p.y, self.window_size.width, self.window_size.height])
        };
        if !maximized {
            self.saved_bounds = bounds;
        }
        let mut data = fastfiler_core::session::snapshot(&self.model, bounds, maximized);
        data.search_window = self.search_layout.clone();
        fastfiler_core::session::save(&data);
    }

    /// ペインの複数行モーダル (ModalKind::is_multiline) の value への参照。
    fn multiline_modal_value(&self, pane: PaneId) -> Option<&str> {
        self.model.panes.get(pane).and_then(|p| match &p.overlay {
            Some(Overlay::Modal { kind, value }) if kind.is_multiline() => Some(value.as_str()),
            _ => None,
        })
    }

    /// 複数行モーダルの text_editor::Content を overlay 状態へ追従させる
    /// (開いたら core の value から生成、閉じた/持ち主が変わったら破棄)。
    /// 編集中の全文は Content だけが持つため、破棄・付け替えの前に持ち主
    /// ペインの value へ書き戻す — タブ切替や OLE ドロップのように
    /// 「モーダルを破棄せずフォーカスだけ動かす」経路で Content が落ちても、
    /// 戻ってきたときに入力を復元できる。持ち主が変わったら必ず作り直す
    /// (使い回すと別ペインの内容を表示して確定値と食い違う)。
    fn sync_modal_editor(&mut self) {
        let focused = self.model.focused_pane();
        let open = self.multiline_modal_value(focused).is_some();
        // 現スロットがフォーカスペインの開いているモーダルのものならそのまま
        // (編集中の再生成はカーソル/IME 状態を壊す)
        if open && matches!(&self.modal_editor, Some((owner, _)) if *owner == focused) {
            return;
        }
        // 破棄/付け替えの前に、持ち主のモーダルがまだ生きていれば全文を書き戻す
        if let Some((owner, content)) = self.modal_editor.take() {
            if self.multiline_modal_value(owner).is_some() {
                let value = content.text();
                let fx = update_app(
                    &mut self.model,
                    AppMsg::Pane(owner, PaneMsg::ModalInput(value)),
                );
                // apply を経由しない直接 update_app は「ModalInput は Effect を
                // 返さない」前提に依存する — 変わったらここを apply 経由へ
                debug_assert!(fx.is_empty(), "ModalInput が Effect を返すようになった");
            }
        }
        if open {
            if let Some(v) = self.multiline_modal_value(focused) {
                self.modal_editor = Some((focused, text_editor::Content::with_text(v)));
            }
        }
    }

    fn overlay_focus_task(&self) -> Task<Msg> {
        use iced::widget::operation;
        let id = self.model.focused_pane();
        let Some(p) = self.model.panes.get(id) else {
            return Task::none();
        };
        match &p.overlay {
            Some(Overlay::PathEdit { .. }) => operation::focus(path_input_id()),
            Some(Overlay::Modal { kind, value }) => {
                let focus = operation::focus(modal_input_id());
                let select: Task<Msg> = match kind {
                    ModalKind::Rename { .. } => {
                        // F2 は拡張子手前まで選択された状態で開く (USAGE.md §2)
                        let stem_chars = fastfiler_core::transfer::split_name(value)
                            .0
                            .chars()
                            .count();
                        operation::select_range(modal_input_id(), 0, stem_chars)
                    }
                    _ => Task::none(),
                };
                Task::batch([focus, select])
            }
            _ => Task::none(),
        }
    }

    /// ジョブが終わった。成功していれば後始末をする (失敗や中止なら、写せていない
    /// ものがあるかもしれないので、元には触らない)。
    fn finish_job(&mut self, job_id: u64, succeeded: bool) -> Vec<fastfiler_core::Effect> {
        match self.after_job.remove(&job_id) {
            Some(AfterJob::RecordUndo(items)) if succeeded => {
                self.undo
                    .push(fastfiler_domain::undo::UndoOp::Move { items });
                vec![]
            }
            Some(AfterJob::DeleteSources(paths)) if succeeded => {
                let pane = self.job_owner.get(&job_id).copied();
                vec![fastfiler_core::Effect::DeleteToTrash {
                    pane: pane.unwrap_or_else(|| self.model.focused_pane()),
                    paths,
                    moved: true,
                }]
            }
            _ => vec![],
        }
    }

    fn run_effects(&mut self, effects: Vec<fastfiler_core::Effect>) -> Task<Msg> {
        use fastfiler_core::Effect;
        if effects.is_empty() {
            return Task::none();
        }
        let known: HashSet<String> = self.icons.keys().cloned().collect();
        let mut tasks = Vec::new();
        for e in effects {
            match e {
                Effect::LoadDir {
                    pane,
                    generation,
                    path,
                } => {
                    // watcher の監視先をこのペインの新フォルダへ追従
                    self.watchers
                        .entry(pane)
                        .or_default()
                        .watch(std::path::Path::new(&path));
                    tasks.push(effects::disk_free_task(pane, path.clone()));
                    tasks.push(effects::load_dir_task(
                        pane,
                        generation,
                        path,
                        known.clone(),
                        self.synth,
                    ));
                }
                Effect::PaneClosed(id) => {
                    // watcher 等の付随リソースを解放 (N-02)
                    self.watchers.remove(&id);
                    // このペインが現行の検索を走らせていたら止める
                    if let Some(cur) = self.current_search_id {
                        if self.search_owner.get(&cur) == Some(&id) {
                            self.search.cancel();
                            self.current_search_id = None;
                        }
                    }
                }
                Effect::CancelSearch { job_id } => {
                    // 最新の検索と一致するときだけ止める (古い ID で新検索を殺さない)
                    if self.current_search_id == Some(job_id) {
                        self.search.cancel();
                        self.current_search_id = None;
                    }
                }
                // ジョブ起動: id 採番 → Undo 候補 + 所属ペイン登録 → スレッド起動の順
                // (起動後の登録だと速いジョブの JobDone に追い越されるレース)
                Effect::SpawnJob { pane, op, items } => {
                    let job_id = self.jobs.next_id();
                    ole_diag(&format!(
                        "spawn job={job_id} op={op:?} items={} first={:?}",
                        items.len(),
                        items.first()
                    ));
                    self.job_owner.insert(job_id, pane);
                    if let Some(after) = AfterJob::of(op, &items) {
                        self.after_job.insert(job_id, after);
                    }
                    effects::spawn_job(&self.jobs, job_id, op, items);
                }
                Effect::DeleteToTrash { pane, paths, moved } => {
                    tasks.push(effects::delete_task(pane, paths, moved, self.hwnd));
                }
                Effect::DeleteForever { pane, paths } => {
                    let job_id = self.jobs.next_id();
                    self.job_owner.insert(job_id, pane);
                    effects::spawn_delete(&self.jobs, job_id, paths);
                }
                Effect::PasteVirtual {
                    pane,
                    dest,
                    entries,
                } => {
                    // 仮想ファイル貼り付け (RDP/Outlook)。常にコピー動作なので
                    // Undo 候補の登録はない (ソースは相手側マシンに残る)
                    let job_id = self.jobs.next_id();
                    ole_diag(&format!(
                        "spawn virtual-paste job={job_id} items={} dest={dest:?}",
                        entries.len()
                    ));
                    self.job_owner.insert(job_id, pane);
                    effects::spawn_virtual_paste(&self.jobs, job_id, dest, entries);
                }
                Effect::StartSearch { pane, root, query } => {
                    let job_id = effects::start_search(&self.search, root, &query);
                    self.search_owner.insert(job_id, pane);
                    self.current_search_id = Some(job_id);
                    // job_id を core に確定させる (旧検索の遅延イベント混入ガード)。
                    // 同期に反映したいので update_app を直接回す (Effect は出ない)
                    let _ = update_app(
                        &mut self.model,
                        AppMsg::Pane(pane, PaneMsg::SearchStarted(job_id)),
                    );
                }
                Effect::ShowShellMenu { paths } => {
                    if let Some(hwnd) = self.hwnd {
                        let paths: Vec<String> = paths
                            .iter()
                            .map(|p| p.to_string_lossy().to_string())
                            .collect();
                        // TrackPopupMenu はウィンドウ所有スレッド (=UI) で回す必要がある。
                        // メニュー表示中は自前のメッセージループが回る (GPUI 版と同じ)
                        let _ = fastfiler_domain::shell::show_shell_context_menu(hwnd, paths);
                    }
                }
                Effect::ScheduleSessionSave => {
                    tasks.push(self.bump_save_seq());
                }
                other => tasks.push(effects::run(other, &self.jobs)),
            }
        }
        Task::batch(tasks)
    }
}

/// キー入力 → core メッセージ (固定キー。ホットキー設定は Phase 6)。
/// 設定画面の操作 (即保存 + 即時反映できるものは反映 — F-1101〜F-1105)。
fn handle_settings(app: &mut App, msg: SettingsMsg) -> Task<Msg> {
    use crate::{settings, theme};
    match msg {
        SettingsMsg::Open => {
            app.show_settings = true;
            if app.font_list.is_empty() {
                app.font_list = fastfiler_win::fonts::installed_font_families();
            }
        }
        SettingsMsg::Close => {
            app.show_settings = false;
        }
        SettingsMsg::SetStyle(name) => {
            app.settings = settings::update(|s| s.style = Some(name.clone()));
            theme::set_style_by_name(Some(&name));
        }
        SettingsMsg::SetTheme(name) => {
            app.settings = settings::update(|s| s.theme = Some(name.clone()));
            app.theme = theme::by_name(Some(&name));
        }
        SettingsMsg::ReloadThemes => {
            let n = theme::reload_user_themes();
            app.theme = theme::by_name(app.settings.theme.as_deref());
            let id = app.model.focused_pane();
            return app.apply(AppMsg::Pane(
                id,
                PaneMsg::StatusMsg(format!("ユーザーテーマを {n} 件読み込みました")),
            ));
        }
        SettingsMsg::SetFontSize(px) => {
            // スライダドラッグの各ステップで書き込まない (メモリ更新 +
            // 800ms デバウンス保存に相乗り — SessionSaveTick で flush)
            app.settings = settings::update_in_memory(|s| s.font_size = px);
            // 行高は即時反映 (フォント描画サイズは再起動後)
            let row_h = app.settings.row_h();
            for p in app.model.panes.values_mut() {
                p.row_h = row_h;
            }
            if let Some(open) = &mut app.search_window {
                open.state.row_h = row_h;
            }
            return app.bump_save_seq();
        }
        SettingsMsg::SetFontFamily(name) => {
            app.settings = settings::update(|s| s.font_family = Some(name));
        }
        SettingsMsg::SetFontFilter(v) => {
            app.font_filter = v;
        }
        SettingsMsg::SetRenderer(label) => {
            // 既定 = 省メモリ (None)。GPU は明示選択
            let value = if label.contains("GPU") {
                Some("gpu".to_string())
            } else {
                None
            };
            app.settings = settings::update(|s| s.renderer = value);
        }
        SettingsMsg::SetTabColumns(n) => {
            app.settings = settings::update(|s| s.tab_columns = n.clamp(1, 4));
        }
        SettingsMsg::SetShowTreeButton(v) => {
            app.settings = settings::update(|s| s.show_tree_button = v);
        }
        SettingsMsg::ReloadHotkeys => {
            crate::hotkeys::reload();
            let done = PaneMsg::StatusMsg("ホットキーを再読み込みしました".into());
            let done = app.apply(AppMsg::Focused(done));
            // キーを登録できなければ、その知らせが上書きする
            return Task::batch([done, app.register_search_hotkey()]);
        }
        SettingsMsg::OpenHotkeysFile => {
            if let Some(p) = crate::hotkeys::config_path() {
                // UI スレッドから同期 ShellExecuteW は再入 panic の芽 (shell.rs の
                // ドキュメント参照) — 他の open 経路と同じ async 版を使う
                let _ =
                    fastfiler_domain::shell::open_with_shell_async(p.to_string_lossy().to_string());
            }
        }
        SettingsMsg::OpenTemplatesDir => {
            app.show_settings = false;
            if let Ok(dir) = fastfiler_domain::templates::templates_dir() {
                return app.apply(AppMsg::Focused(PaneMsg::NavigateTo(dir.into())));
            }
        }
        SettingsMsg::OpenCommandsDir => {
            app.show_settings = false;
            if let Ok(dir) = fastfiler_domain::user_commands::user_commands_dir() {
                return app.apply(AppMsg::Focused(PaneMsg::NavigateTo(dir.into())));
            }
        }
    }
    Task::none()
}

fn key_to_msg(key: &Key, m: keyboard::Modifiers) -> Option<Msg> {
    use crate::hotkeys::{self, HotAction};
    let shift = m.shift();
    let pane = |p: PaneMsg| Some(Msg::Core(AppMsg::Focused(p)));
    let tab = |t: TabMsg| Some(Msg::Core(AppMsg::Tab(t)));
    // コマンド系はカスタマイズ可能 (iced_hotkeys.json — F-1104)
    if let Some(action) = hotkeys::action_for(&key.as_ref(), m) {
        return match action {
            HotAction::Open => pane(PaneMsg::ActivateCursor),
            HotAction::Parent => pane(PaneMsg::GoParent),
            HotAction::Delete => pane(PaneMsg::RequestDelete),
            HotAction::Rename => pane(PaneMsg::OpenRename),
            HotAction::NewFolder => pane(PaneMsg::OpenNewFolder),
            HotAction::NewFile => pane(PaneMsg::OpenNewFile),
            HotAction::Refresh => pane(PaneMsg::Reload),
            HotAction::Search => pane(PaneMsg::OpenSearch),
            HotAction::Undo => Some(Msg::PerformUndo),
            HotAction::Copy => pane(PaneMsg::RequestCopy),
            HotAction::Cut => pane(PaneMsg::RequestCut),
            HotAction::Paste => pane(PaneMsg::RequestPaste),
            HotAction::SelectAll => pane(PaneMsg::SelectAll),
            HotAction::Back => pane(PaneMsg::GoBack),
            HotAction::Forward => pane(PaneMsg::GoForward),
            HotAction::NextPane => tab(TabMsg::CycleFocus),
            HotAction::NextTab => tab(TabMsg::Next),
            HotAction::PrevTab => tab(TabMsg::Prev),
            HotAction::SearchWindow => Some(Msg::OpenSearchWindow),
        };
    }
    // 移動系と Esc は固定 (GPUI 版と同じ — Shift は範囲選択拡張)
    match key.as_ref() {
        Key::Named(Named::ArrowUp) => pane(PaneMsg::Nav(NavKey::Up, shift)),
        Key::Named(Named::ArrowDown) => pane(PaneMsg::Nav(NavKey::Down, shift)),
        Key::Named(Named::PageUp) => pane(PaneMsg::Nav(NavKey::PageUp, shift)),
        Key::Named(Named::PageDown) => pane(PaneMsg::Nav(NavKey::PageDown, shift)),
        Key::Named(Named::Home) => pane(PaneMsg::Nav(NavKey::Home, shift)),
        Key::Named(Named::End) => pane(PaneMsg::Nav(NavKey::End, shift)),
        Key::Named(Named::Escape) => pane(PaneMsg::ClearSelection),
        _ => None,
    }
}

/// 割り当ての無い文字キー → 一覧の文字キージャンプ。
fn type_ahead_msg(text: Option<&str>, m: keyboard::Modifiers) -> Option<Msg> {
    static START: std::sync::LazyLock<Instant> = std::sync::LazyLock::new(Instant::now);
    let text = text.filter(|t| !t.is_empty() && !t.contains(char::is_control))?;
    if m.control() || m.alt() || m.logo() {
        return None;
    }
    Some(Msg::Core(AppMsg::Focused(PaneMsg::TypeAhead {
        text: text.to_owned(),
        at_ms: START.elapsed().as_millis() as u64,
    })))
}

/// Domain イベント受信カウンタ (診断: チャネル/Subscription の生死判定)。
static DIAG_FSCHANGE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static DIAG_JOBDONE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

type OleSnapshot = std::sync::Arc<std::sync::Mutex<Vec<(PaneId, iced::Rectangle, PathBuf)>>>;

/// OLE 受信の診断ログ (%APPDATA%\FastFiler\ole_diag.log へ追記)。
/// 外部 D&D はヘッドレステスト不可のため、実機からの報告用に常時軽量記録する
/// (enter/drop/登録時のみ — over では書かない)。
/// main.rs からも書けるログ入口。
pub fn ole_diag_pub(msg: &str) {
    ole_diag(msg);
}

fn ole_diag(msg: &str) {
    use std::io::Write as _;
    let Some(dir) = fastfiler_core::persist::config_dir() else {
        return;
    };
    let path = dir.join("ole_diag.log");
    // 育ちすぎ防止: 1MB を超えていたら仕切り直す (診断ログに履歴価値はない)
    if std::fs::metadata(&path).is_ok_and(|m| m.len() > 1_000_000) {
        let _ = std::fs::remove_file(&path);
    }
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = writeln!(f, "{msg}");
    }
}

/// 統合テスト用: フォーカスペインの Id (実 UI には出さない)。
pub fn focused_pane_for_test(app: &App) -> PaneId {
    app.model.focused_pane()
}

/// 統合テスト用: フォーカスペインにドロップメニューが開いているか。
pub fn drop_menu_open_for_test(app: &App) -> bool {
    app.model
        .panes
        .get(app.model.focused_pane())
        .is_some_and(|p| matches!(p.overlay, Some(fastfiler_core::Overlay::DropMenu { .. })))
}

/// 統合テスト用: フォーカスペインでパスバー編集が開いているか。
pub fn path_edit_open_for_test(app: &App) -> bool {
    app.model
        .panes
        .get(app.model.focused_pane())
        .is_some_and(|p| matches!(p.overlay, Some(fastfiler_core::Overlay::PathEdit { .. })))
}

/// 統合テスト用: フォーカスペインの選択行 (昇順)。
pub fn selection_for_test(app: &App) -> Vec<usize> {
    app.model
        .panes
        .get(app.model.focused_pane())
        .map(|p| p.selected.iter().copied().collect())
        .unwrap_or_default()
}

/// 統合テスト用: ツリー先頭行の中心座標 (論理px)。view のレイアウト式
/// (タブ列幅 + ハンドル 6px + ツリー列、コンテナ padding 2) と対で保守する。
pub fn tree_row0_center_for_test(app: &App) -> (f32, f32) {
    let x = app.model.tab_width + 6.0 + app.model.tree.width / 2.0;
    let y = 2.0 + fastfiler_core::tree::TREE_ROW_H / 2.0;
    (x, y)
}

/// 統合テスト用: フォーカスペインの load_gen (reload が実際に走ったかの観測)。
pub fn load_gen_for_test(app: &App) -> u64 {
    app.model
        .panes
        .get(app.model.focused_pane())
        .map(|p| p.load_gen)
        .unwrap_or_default()
}

/// 統合テスト用: フォーカスペインの cur_path (文字列 — 区切り正規化の検証用)。
pub fn cur_path_for_test(app: &App) -> String {
    app.model
        .panes
        .get(app.model.focused_pane())
        .map(|p| p.cur_path.to_string_lossy().to_string())
        .unwrap_or_default()
}

/// 統合テスト用: 進行中ドラッグが運んでいるパス数 (None = ドラッグ無し)。
pub fn drag_paths_for_test(app: &App) -> Option<usize> {
    app.model.drag.as_ref().map(|d| d.paths.len())
}

/// 統合テスト用: フォーカスペインの検索クエリ (None = 検索バーなし)。
pub fn search_query_for_test(app: &App) -> Option<String> {
    app.model
        .panes
        .get(app.model.focused_pane())
        .and_then(|p| p.search.as_ref())
        .map(|s| s.query.clone())
}

/// 統合テスト用: OLE ヒットテスト表 (物理px) を物理座標で引いた解決ペイン。
pub fn ole_hit_for_test(app: &App, x: f32, y: f32) -> Option<PaneId> {
    app.refresh_ole_snapshot();
    let p = iced::Point::new(x, y);
    app.ole_snapshot
        .lock()
        .ok()?
        .iter()
        .find(|(_, rect, _)| rect.contains(p))
        .map(|(id, _, _)| *id)
}

/// 省メモリ描画 (tiny-skia) で、窓の全体を描き直させるための背景の揺らし (窓ごと)。
///
/// 背景色を人間には識別不能な量 (1〜2×1e-5) だけ変える。compositor は「背景色が
/// 前フレームと同一のときだけ差分描画」するため、これで全画面パスに落ちる —
/// 差分描画の damage 取りこぼし (タブ切替/階層移動後の文字化け、フッタや
/// コンボボックスの残像) を根絶する。描画はイベント時にしか走らないので、
/// アイドル時のコストは増えない。
#[derive(Default)]
struct Shake {
    tick: std::cell::Cell<u32>,
    /// 前に描いてから届いたものが、ほかの窓でのマウスの動きだけか (何も届いていなければ None)。
    only_elsewhere: std::cell::Cell<Option<bool>>,
}

impl Shake {
    fn note(&self, elsewhere: bool) {
        let so_far = self.only_elsewhere.get().unwrap_or(true);
        self.only_elsewhere.set(Some(so_far && elsewhere));
    }

    /// 今回の背景。ほかの窓でマウスが動いただけなら、前回と同じ (= 描き直さない)。
    fn apply(&self, theme: &crate::theme::Theme) -> iced::Theme {
        if self.only_elsewhere.take() != Some(true) {
            self.tick.set(self.tick.get().wrapping_add(1));
        }
        let mut t = theme.clone();
        // 17 周期 (素数) × 2e-6 ≈ 最大 3.4e-5 — 8bit 色の 1/115 で視覚上は不変。
        // どのバッファ枚数 (2/3/4) とも周期が一致しないため常に「前回と違う背景」になる。
        // 純白テーマ (r=1.0) では加算が clamp で消えて揺らぎが死ぬため、
        // 明るい側は減算方向に揺らす (r=0.0 の黒側は従来どおり加算)
        let d = (self.tick.get() % 17 + 1) as f32 * 2e-6;
        t.pane_bg.r += if t.pane_bg.r > 0.5 { -d } else { d };
        t.to_iced()
    }
}

pub fn subscription(app: &App) -> Subscription<Msg> {
    let mut subs = vec![
        iced::event::listen_with(|ev, status, window| {
            let Event::Keyboard(event) = ev else {
                return None;
            };
            let captured = status == iced::event::Status::Captured;
            // 入力欄は Esc を使う (フォーカスを外す) が、検索の窓は閉じたい
            let esc = matches!(
                &event,
                keyboard::Event::KeyPressed {
                    key: Key::Named(Named::Escape),
                    ..
                }
            );
            (!captured || esc).then_some(Msg::WindowKey {
                window,
                event,
                captured,
            })
        }),
        window::events().map(|(id, ev)| Msg::Window(id, ev)),
        iced::event::listen_with(|ev, _status, window| match ev {
            Event::Mouse(mouse::Event::ButtonReleased(
                mouse::Button::Left | mouse::Button::Right,
            )) => Some(Msg::GlobalMouseUp(window)),
            _ => None,
        }),
        // domain (watcher / ジョブ) イベント: アプリ単一チャネルの受信端
        Subscription::run(domain_events).map(|(e, p)| Msg::Domain(e, p)),
        // マウス第 4/5 ボタン = 戻る/進む (F-303。ウィンドウ全域で有効)
        iced::event::listen_with(|event, _status, window| {
            let Event::Mouse(mouse::Event::ButtonPressed(button)) = event else {
                return None;
            };
            let back = button == mouse::Button::Back;
            (back || button == mouse::Button::Forward).then_some(Msg::MouseNav { window, back })
        }),
    ];
    if app.bench.is_some() {
        subs.push(window::frames().map(Msg::Frame));
    }
    // 省メモリ (tiny-skia): スクロール/マウス移動など「Msg を発行しない内部の
    // 視覚変化」(コンボボックスのドロップダウン、ホバー等) では theme() —
    // 背景揺らし = 全画面描画の引き金 — が再評価されず、そのフレームだけ
    // 差分描画に落ちて残像が出る。入力イベントを Msg 化して theme 再評価を
    // 駆動する (イベント駆動 — アイドル時のコストはゼロ。
    // ※ window::frames() 方式は Msg→再描画→frames の自走ループで
    //   アイドルでも 1 コア食い続けるため使わない — 実測済み)
    if app.settings.renderer.as_deref() != Some("gpu") {
        subs.push(iced::event::listen_with(|ev, _status, window| match ev {
            Event::Mouse(mouse::Event::WheelScrolled { .. })
            | Event::Mouse(mouse::Event::CursorMoved { .. }) => Some(Msg::RedrawPing(window)),
            _ => None,
        }));
    }
    Subscription::batch(subs)
}

/// domain チャネルの受信ストリーム (プロセスで 1 回だけ subscribe される)。
fn domain_events() -> impl iced::futures::Stream<Item = (String, serde_json::Value)> {
    domain_channel::take_receiver()
}

pub fn view(app: &App) -> Element<'_, Msg> {
    // 設定画面 (独立 view — F-1101)
    if app.show_settings {
        return settings_view::view(&app.settings, &app.font_list, &app.font_filter)
            .map(Msg::Settings);
    }
    // ---- 縦タブバー (左) ----
    let tabs: Vec<TabItem> = (0..app.model.tabs.len())
        .map(|ix| TabItem {
            title: app.model.tab_title(ix),
            locked: app.model.tabs[ix].locked,
        })
        .collect();
    let tab_bar = TabBar::new(
        tabs,
        app.model.active,
        app.settings.tab_columns as usize,
        |ev| {
            Msg::Core(AppMsg::Tab(match ev {
                TabBarEvent::Select(ix) => TabMsg::Select(ix),
                TabBarEvent::Close(ix) => TabMsg::Close(ix),
                TabBarEvent::ToggleLock(ix) => TabMsg::ToggleLock(ix),
                TabBarEvent::Reorder { from, to } => TabMsg::Reorder { from, to },
            }))
        },
    );
    let add_btn = button(text("＋").size(14))
        .style(button::text)
        .padding([2, 10])
        .on_press(Msg::Core(AppMsg::Tab(TabMsg::Add)));
    // タブバー上部: ＋ / (ツリー) / 設定 (F-1101)
    let mut top_bar = row![add_btn].spacing(4);
    if app.settings.show_tree_button {
        top_bar = top_bar.push(
            button(text("ツリー").size(12))
                .style(button::text)
                .padding([2, 8])
                .on_press(Msg::Core(AppMsg::Tree(TreeMsg::ToggleVisible))),
        );
    }
    top_bar = top_bar.push(
        button(text("設定").size(12))
            .style(button::text)
            .padding([2, 8])
            .on_press(Msg::Settings(SettingsMsg::Open)),
    );
    let tab_col = container(column![top_bar, Element::new(tab_bar)].spacing(2))
        .width(Length::Fixed(app.model.tab_width))
        .height(Length::Fill)
        .padding(2);
    // タブバー幅リサイズ (100〜600px)
    let cur_w = app.model.tab_width;
    let tab_w_handle = DragHandle::new(true, 1.0, move |d| {
        Msg::Core(AppMsg::Tab(TabMsg::SetTabWidth(cur_w + d)))
    });

    // ---- ペイン領域 (BSP 再帰) ----
    let tab = app.model.active_tab();
    let tree_w = if app.model.tree.visible {
        app.model.tree.width + 6.0
    } else {
        0.0
    };
    let pane_area_w = (app.window_size.width - app.model.tab_width - 6.0 - tree_w).max(100.0);
    let pane_area_h = app.window_size.height.max(100.0);
    let pane_area = render_node(
        app,
        &tab.root,
        Size::new(pane_area_w, pane_area_h),
        tab.root.leaves().len() > 1,
    );

    // ---- ワークスペースツリー (表示中のみ) ----
    let main: Element<'_, Msg> = if app.model.tree.visible {
        let tree_list = TreeList::new(&app.model.tree, |ev| match ev {
            TreeEvent::Open(p) => Msg::Core(AppMsg::Focused(PaneMsg::NavigateTo(p))),
            TreeEvent::Toggle(p) => Msg::Core(AppMsg::Tree(TreeMsg::Toggle(p))),
            TreeEvent::RemoveServer(sv) => Msg::Core(AppMsg::Tree(TreeMsg::RemoveServer(sv))),
            TreeEvent::Scrolled(o) => Msg::Core(AppMsg::Tree(TreeMsg::Scrolled(o))),
            TreeEvent::ViewportChanged { height } => {
                Msg::Core(AppMsg::Tree(TreeMsg::ViewportChanged { height }))
            }
        });
        let tree_col = container(Element::new(tree_list))
            .width(Length::Fixed(app.model.tree.width))
            .height(Length::Fill)
            .padding(2);
        let cur_tw = app.model.tree.width;
        let tree_handle = DragHandle::new(true, 1.0, move |d| {
            Msg::Core(AppMsg::Tree(TreeMsg::SetWidth(cur_tw + d)))
        });
        row![tab_col, tab_w_handle, tree_col, tree_handle, pane_area].into()
    } else {
        row![tab_col, tab_w_handle, pane_area].into()
    };
    let root = main;

    // ---- モーダル / 衝突ダイアログ (フォーカスペインの overlay を stack で合成) ----
    // 参照 match で読む — clone すると Conflict の転送計画 (ドロップ全件) や
    // メニューツリーを view 再構築 (表示中はマウス移動毎) のたびに複製してしまう
    let focused = app.model.focused_pane();
    match app
        .model
        .panes
        .get(focused)
        .and_then(|p| p.overlay.as_ref())
    {
        Some(Overlay::DropMenu { items, at, .. }) => {
            let pane = focused;
            let menu = ContextMenu::new(items, *at, &[], &app.theme, move |ev| match ev {
                MenuEvent::Clicked(path) => {
                    Msg::Core(AppMsg::Pane(pane, PaneMsg::MenuClicked(path)))
                }
                MenuEvent::Close => Msg::Core(AppMsg::Pane(pane, PaneMsg::MenuClose)),
            });
            stack![root, Element::new(menu)].into()
        }
        Some(Overlay::ContextMenu {
            items,
            at,
            open_path,
            ..
        }) => {
            let pane = focused;
            let menu = ContextMenu::new(items, *at, open_path, &app.theme, move |ev| match ev {
                MenuEvent::Clicked(path) => {
                    Msg::Core(AppMsg::Pane(pane, PaneMsg::MenuClicked(path)))
                }
                MenuEvent::Close => Msg::Core(AppMsg::Pane(pane, PaneMsg::MenuClose)),
            });
            stack![root, Element::new(menu)].into()
        }
        Some(Overlay::Modal { kind, value }) => {
            let (title, placeholder) = match kind {
                ModalKind::Rename { .. } => ("名前の変更", "新しい名前"),
                ModalKind::NewFolder => ("新しいフォルダ", "フォルダ名 (改行で複数)"),
                ModalKind::NewFile => ("新しいファイル", "ファイル名"),
            };
            // OK の宛先だけ異なる (複数行は Content の全文同期を挟む 2 段確定)
            let buttons = |commit: Msg| {
                row![
                    button(text("OK").size(13))
                        .padding([3, 14])
                        .on_press(commit),
                    button(text("キャンセル").size(13))
                        .padding([3, 14])
                        .on_press(Msg::Core(AppMsg::Focused(PaneMsg::ModalCancel))),
                ]
                .spacing(8)
            };
            let card = match app.modal_editor.as_ref() {
                // 複数行モーダル (is_multiline / 現状 F7) はメモ帳のノリのエディタ —
                // 1 行 1 フォルダの一括作成。Enter は改行 (確定は OK / Ctrl+Enter)。
                // sync_modal_editor が表示中の Content を保証する (フォールバック不到達)
                Some((_, content)) if kind.is_multiline() => dialog_card(
                    title.to_string(),
                    column![
                        text_editor(content)
                            .id(modal_input_id())
                            .placeholder(placeholder)
                            .on_action(Msg::ModalEditor)
                            .key_binding(modal_editor_key_binding)
                            .size(14)
                            .padding(6)
                            .height(Length::Fixed(160.0)),
                        text(MULTILINE_HINT).size(12),
                        buttons(Msg::ModalEditorCommit),
                    ]
                    .spacing(10)
                    .into(),
                    560.0,
                ),
                _ => dialog_card(
                    title.to_string(),
                    column![
                        text_input(placeholder, value)
                            .id(modal_input_id())
                            .on_input(|v| Msg::Core(AppMsg::Focused(PaneMsg::ModalInput(v))))
                            .on_submit(Msg::Core(AppMsg::Focused(PaneMsg::ModalCommit)))
                            .size(14)
                            .padding(6),
                        buttons(Msg::Core(AppMsg::Focused(PaneMsg::ModalCommit))),
                    ]
                    .spacing(10)
                    .into(),
                    420.0,
                ),
            };
            stack![root, card].into()
        }
        Some(Overlay::Conflict { plan }) => {
            let first = plan
                .conflicts
                .first()
                .and_then(|&i| plan.items.get(i))
                .map(|it| it.to_name.clone())
                .unwrap_or_default();
            stack![root, conflict_card(plan.conflicts.len(), first)].into()
        }
        Some(Overlay::VirtualConflict { plan }) => {
            let first = plan.conflicts.first().cloned().unwrap_or_default();
            stack![root, conflict_card(plan.conflicts.len(), first)].into()
        }
        Some(Overlay::DeleteForever { paths }) => stack![root, delete_forever_card(paths)].into(),
        _ => root,
    }
}

/// 同名衝突ダイアログ (実パス貼り付け Conflict と仮想貼り付け VirtualConflict で
/// 共用 — どちらも PaneMsg::Conflict(choice) で確定する)。
fn conflict_card<'a>(n: usize, first: String) -> Element<'a, Msg> {
    let detail = if n == 1 {
        format!("「{first}」は既に存在します。")
    } else {
        format!("「{first}」ほか {n} 件が既に存在します。")
    };
    let choice = |c: ConflictChoice| Msg::Core(AppMsg::Focused(PaneMsg::Conflict(c)));
    dialog_card(
        "同名のファイルがあります".to_string(),
        column![
            text(detail).size(13),
            text("(複数件には一括で適用されます)").size(12),
            row![
                button(text("上書き").size(13))
                    .padding([3, 12])
                    .on_press(choice(ConflictChoice::Overwrite)),
                button(text("別名で保存").size(13))
                    .padding([3, 12])
                    .on_press(choice(ConflictChoice::RenameBoth)),
                button(text("キャンセル").size(13))
                    .padding([3, 12])
                    .on_press(choice(ConflictChoice::Cancel)),
            ]
            .spacing(8),
        ]
        .spacing(10)
        .into(),
        420.0,
    )
}

/// ごみ箱に入らない項目を削除する前の確認。ボタンを押したときだけ消す
/// (`Delete` に続けてうっかり `Enter` を押しても消えない)。
fn delete_forever_card(paths: &[PathBuf]) -> Element<'_, Msg> {
    let first = paths.first().map(PathBuf::as_path).unwrap_or(Path::new(""));
    let name = first.file_name().unwrap_or(first.as_os_str());
    let name = name.to_string_lossy();
    let what = match paths.len() {
        1 => format!("「{name}」"),
        n => format!("「{name}」など {n} 項目"),
    };
    let folder = first.parent().unwrap_or(first).display();
    let choice = |label, m: PaneMsg| {
        button(text(label).size(13))
            .padding([3, 12])
            .on_press(Msg::Core(AppMsg::Focused(m)))
    };
    dialog_card(
        "完全に削除しますか?".to_string(),
        column![
            // 空白の無い長い名前や場所が、枠からはみ出さないようにする
            text(what).size(13).wrapping(text::Wrapping::WordOrGlyph),
            text(format!("場所: {folder}"))
                .size(12)
                .wrapping(text::Wrapping::WordOrGlyph),
            text("ごみ箱が使えない場所 (ネットワークや USB メモリなど) にあるため、削除すると元に戻せません。")
                .size(13),
            row![
                choice("完全に削除", PaneMsg::ConfirmDeleteForever),
                choice("やめる", PaneMsg::ClearSelection),
            ]
            .spacing(8),
        ]
        .spacing(10)
        .into(),
        460.0,
    )
}

/// 複数行モーダルエディタ (is_multiline) のキー割当: Esc=キャンセル /
/// Ctrl+Enter=確定 (全文同期を挟む ModalEditorCommit)。
/// text_editor の既定は Esc を Unfocus で capture するため、そのままでは
/// keyboard::listen のフォールバック (Esc=ClearSelection) に届かない。
/// Enter は既定のまま改行 (1 行 1 項目の列挙用)。
fn modal_editor_key_binding(kp: text_editor::KeyPress) -> Option<text_editor::Binding<Msg>> {
    use text_editor::{Binding, Status};
    if matches!(kp.status, Status::Focused { .. }) {
        if matches!(kp.key.as_ref(), Key::Named(Named::Escape)) {
            return Some(Binding::Custom(Msg::Core(AppMsg::Focused(
                PaneMsg::ModalCancel,
            ))));
        }
        if matches!(kp.key.as_ref(), Key::Named(Named::Enter)) && kp.modifiers.command() {
            return Some(Binding::Custom(Msg::ModalEditorCommit));
        }
    }
    Binding::from_key_press(kp)
}

/// BSP からペイン矩形を計算する (render_node の分配式のレイアウト版 —
/// 外部 D&D のヒットテスト用。ヘッダ/フッタ込みのペイン全域 = ADR 0009)。
fn collect_pane_rects(
    node: &PaneNode,
    rect: iced::Rectangle,
    out: &mut Vec<(PaneId, iced::Rectangle, PathBuf)>,
    model: &AppModel,
) {
    match node {
        PaneNode::Leaf(id) => {
            if let Some(p) = model.panes.get(*id) {
                out.push((*id, rect, p.cur_path.clone()));
            }
        }
        PaneNode::Split {
            dir,
            ratios,
            children,
            ..
        } => {
            let vertical = *dir == SplitDir::Row; // Row = 左右に並ぶ
            let n = children.len().max(1);
            let handles = 6.0 * (n as f32 - 1.0);
            let total: f32 = ratios.iter().sum::<f32>().max(f32::EPSILON);
            let avail = if vertical {
                rect.width - handles
            } else {
                rect.height - handles
            }
            .max(0.0);
            let mut pos = if vertical { rect.x } else { rect.y };
            for (i, child) in children.iter().enumerate() {
                let r = ratios.get(i).copied().unwrap_or(1.0 / n as f32) / total;
                let sz = avail * r;
                let child_rect = if vertical {
                    iced::Rectangle {
                        x: pos,
                        y: rect.y,
                        width: sz,
                        height: rect.height,
                    }
                } else {
                    iced::Rectangle {
                        x: rect.x,
                        y: pos,
                        width: rect.width,
                        height: sz,
                    }
                };
                collect_pane_rects(child, child_rect, out, model);
                pos += sz + 6.0;
            }
        }
    }
}

/// BSP を再帰描画する。`size` は px→比率換算のための概算サイズ。
fn render_node<'a>(app: &'a App, node: &'a PaneNode, size: Size, multi: bool) -> Element<'a, Msg> {
    match node {
        PaneNode::Leaf(id) => pane_view(app, *id, multi),
        PaneNode::Split {
            id,
            dir,
            ratios,
            children,
        } => {
            let split_id = *id;
            let vertical = *dir == SplitDir::Row; // Row = 左右に並ぶ = 縦の仕切り
            let total_px = if vertical { size.width } else { size.height };
            let min_ratio = (PANE_MIN_PX / total_px.max(1.0)).min(0.45);
            let mut items: Vec<Element<'a, Msg>> = Vec::new();
            for (i, child) in children.iter().enumerate() {
                let r = ratios
                    .get(i)
                    .copied()
                    .unwrap_or(1.0 / children.len() as f32);
                let child_size = if vertical {
                    Size::new(size.width * r, size.height)
                } else {
                    Size::new(size.width, size.height * r)
                };
                if i > 0 {
                    let handle_ix = i - 1;
                    let per_px = 1.0 / total_px.max(1.0);
                    items.push(
                        DragHandle::new(vertical, per_px, move |d| {
                            Msg::Core(AppMsg::Tab(TabMsg::Resize {
                                split_id,
                                handle_ix,
                                delta_ratio: d,
                                min_ratio,
                            }))
                        })
                        .into(),
                    );
                }
                let child_el = render_node(app, child, child_size, multi);
                let portion = (r * 1000.0) as u16;
                items.push(
                    container(child_el)
                        .width(if vertical {
                            Length::FillPortion(portion.max(1))
                        } else {
                            Length::Fill
                        })
                        .height(if vertical {
                            Length::Fill
                        } else {
                            Length::FillPortion(portion.max(1))
                        })
                        .into(),
                );
            }
            if vertical {
                iced::widget::Row::with_children(items)
                    .width(Length::Fill)
                    .height(Length::Fill)
                    .into()
            } else {
                iced::widget::Column::with_children(items)
                    .width(Length::Fill)
                    .height(Length::Fill)
                    .into()
            }
        }
    }
}

/// 1 ペインの描画: ヘッダ (パスバー + ↔ ↕ ×) + 一覧 + フッタ。
/// フォーカスペインには青枠 (F-204)。
fn pane_view(app: &App, id: PaneId, multi: bool) -> Element<'_, Msg> {
    let Some(p) = app.model.panes.get(id) else {
        return text("").into();
    };
    let focused = app.model.focused_pane() == id;

    // パスバー (フォーカスペインのみ PathEdit を input にする)
    let path_bar: Element<'_, Msg> = match &p.overlay {
        Some(Overlay::PathEdit { value }) if focused => text_input("パスを入力…", value)
            .id(path_input_id())
            .on_input(|v| Msg::Core(AppMsg::Focused(PaneMsg::PathEditInput(v))))
            .on_submit(Msg::Core(AppMsg::Focused(PaneMsg::PathEditCommit)))
            .size(13)
            .padding([1, 6])
            .into(),
        _ => button(text(p.cur_path.to_string_lossy().to_string()).size(13))
            .style(button::text)
            .padding([1, 6])
            .width(Length::Fill)
            .on_press(Msg::Core(AppMsg::Pane(id, PaneMsg::OpenPathEdit)))
            .into(),
    };
    let hbtn = |label: &'static str, msg: Msg| {
        button(text(label).size(12))
            .style(button::text)
            .padding([1, 6])
            .on_press(msg)
    };
    let header = row![
        hbtn("↑", Msg::Core(AppMsg::Pane(id, PaneMsg::GoParent))),
        path_bar,
        // 押されたボタンのペインを分割する (フォーカス側ではない — 実機要望)
        hbtn(
            "↔",
            Msg::Core(AppMsg::Tab(TabMsg::SplitPane(id, SplitDir::Row)))
        ),
        hbtn(
            "↕",
            Msg::Core(AppMsg::Tab(TabMsg::SplitPane(id, SplitDir::Column)))
        ),
        hbtn("×", Msg::Core(AppMsg::Tab(TabMsg::ClosePane(id)))),
    ]
    .spacing(2)
    .align_y(iced::Alignment::Center);

    // 検索バー (Ctrl+F — 一覧は表示されたまま、Enter で結果リストに切替)
    let search_bar: Option<Element<'_, Msg>> = p.search.as_ref().map(|sui| {
        let summary: Element<'_, Msg> = if sui.running {
            text("検索中…").size(12).into()
        } else if let Some(s) = &sui.summary {
            text(s.clone()).size(12).into()
        } else {
            text("").size(12).into()
        };
        row![
            text_input(SEARCH_HINT, &sui.query)
                .id(search_input_id())
                .on_input(move |v| Msg::Core(AppMsg::Pane(id, PaneMsg::SearchInput(v))))
                .on_submit(Msg::Core(AppMsg::Pane(id, PaneMsg::SearchCommit)))
                .size(13)
                .padding([2, 6]),
            summary,
            button(text("×").size(13))
                .style(button::text)
                .padding([1, 6])
                .on_press(Msg::Core(AppMsg::Pane(id, PaneMsg::SearchClose))),
        ]
        .spacing(6)
        .align_y(iced::Alignment::Center)
        .into()
    });

    // 検索の結果リスト表示中は entries を hits に差し替え (F-701)
    let drag_active = app.model.drag.is_some();
    let drop_highlight = app
        .model
        .drag
        .as_ref()
        .and_then(|d| d.over)
        .filter(|(pane, _)| *pane == id)
        .and_then(|(_, row)| row);
    let showing_results = p.search.as_ref().is_some_and(|s| s.showing);
    let list: Element<'_, Msg> = if showing_results {
        let sui = p.search.as_ref().unwrap();
        FileList::new(p, &app.icons, move |ev| Msg::List(id, ev))
            .entries_override(&sui.hits, p.load_gen.wrapping_add(1_000_000))
            .into()
    } else {
        FileList::new(p, &app.icons, move |ev| Msg::List(id, ev))
            .drag_context(drag_active, drop_highlight)
            .into()
    };

    // フッタ: ジョブ進捗 > 一時メッセージ > 件数/選択数
    let footer: Element<'_, Msg> = if let Some(job) = &p.job {
        row![
            text(job.summary()).size(12).width(Length::Fill),
            button(text("キャンセル").size(11))
                .padding([1, 8])
                .on_press(Msg::Core(AppMsg::Pane(id, PaneMsg::CancelJobRequest))),
        ]
        .spacing(8)
        .into()
    } else {
        let mut one_line = false;
        let status = if p.loading {
            "読み込み中…".to_string()
        } else if let Some(e) = &p.load_error {
            format!("エラー: {e}")
        } else if let Some(m) = p.footer_note() {
            m.to_string()
        } else {
            one_line = true;
            p.footer_summary()
        };
        // 件数表示は折り返さず切り詰める (狭いペインで選択のたびに一覧の高さが
        // 変わるのを防ぐ)。エラー等のメッセージは全文読めるよう従来どおり折り返す
        let wrapping = if one_line {
            text::Wrapping::None
        } else {
            text::Wrapping::default()
        };
        let free = p.disk_free().map(|bytes| {
            text(format!(
                "空き {}",
                fastfiler_core::format::human_size(bytes)
            ))
            .size(12)
            .wrapping(text::Wrapping::None)
        });
        row![container(text(status).size(12).wrapping(wrapping))
            .width(Length::Fill)
            .clip(true)]
        .push(free)
        .spacing(8)
        .into()
    };

    let mut body = column![container(header).padding([2, 4])];
    if let Some(bar) = search_bar {
        body = body.push(container(bar).padding([2, 4]));
    }
    // フッタ右クリック = 背景メニュー (ファイルが多く一覧に空白が無いときの導線)。
    // 当たり判定はフッタ全幅 (テキスト部分だけだと狙いにくい)
    let footer_area =
        iced::widget::mouse_area(container(footer).padding([2, 6]).width(Length::Fill))
            .on_right_press(Msg::FooterRightClicked(id));
    let body = body.push(list).push(footer_area);
    // フォーカスペインの青枠 (複数ペイン時のみ強調 — GPUI と同じ視覚言語)
    let border_color = if focused && multi {
        iced::Color::from_rgb(0.25, 0.55, 1.0)
    } else {
        iced::Color::TRANSPARENT
    };
    container(body)
        .style(move |_| container::Style {
            border: iced::Border {
                color: border_color,
                width: if focused && multi { 2.0 } else { 0.0 },
                radius: 2.0.into(),
            },
            ..container::Style::default()
        })
        .width(Length::Fill)
        .height(Length::Fill)
        .into()
}

/// 中央寄せのダイアログカード (背景を薄く暗くする)。
fn dialog_card(title: String, body: Element<'_, Msg>, max_width: f32) -> Element<'_, Msg> {
    let panel = container(column![text(title).size(16), body].spacing(12))
        .padding(16)
        .max_width(max_width)
        .style(container::rounded_box);
    container(panel)
        .center(Length::Fill)
        .style(|_| container::Style {
            background: Some(iced::Color::from_rgba(0.0, 0.0, 0.0, 0.35).into()),
            ..container::Style::default()
        })
        .into()
}

// FileList の HEADER_H / TabBar の CELL_H は将来のレイアウト計算用に re-export
#[allow(unused)]
const _: (f32, f32) = (HEADER_H, CELL_H);

#[cfg(test)]
mod tests {
    use super::*;
    use fastfiler_core::transfer::TransferOp;
    use fastfiler_core::Effect;

    /// 転送ジョブを 1 件起動し、(App, job_id, 元のパス) を返す。元は存在しないので、
    /// ジョブは何も書かずに終わる (一時フォルダを消した後に書かれることがない)。
    fn app_running(op: TransferOp, dir: &Path) -> (App, u64, PathBuf) {
        let (mut app, _) = boot_with(BootOptions {
            start: dir.to_path_buf(),
            persist_session: false,
        });
        let from = dir.join("a.txt");
        let pane = app.model.focused_pane();
        let items = vec![(from.clone(), dir.join("out").join("a.txt"))];
        let _ = app.run_effects(vec![Effect::SpawnJob { pane, op, items }]);
        let job_id = *app.job_owner.keys().next().unwrap();
        (app, job_id, from)
    }

    #[test]
    fn sources_of_an_external_move_are_deleted_only_after_success() {
        let tmp = tempfile::tempdir().unwrap();
        let (mut app, job_id, _) = app_running(TransferOp::ExternalMove, tmp.path());
        assert_eq!(app.finish_job(job_id, false), [], "失敗したのに元を消した");
        assert_eq!(
            app.finish_job(job_id, true),
            [],
            "終わったジョブに 2 度反応した"
        );

        let tmp = tempfile::tempdir().unwrap();
        let (mut app, job_id, from) = app_running(TransferOp::ExternalMove, tmp.path());
        let pane = app.model.focused_pane();
        assert_eq!(
            app.finish_job(job_id, true),
            [Effect::DeleteToTrash {
                pane,
                paths: vec![from],
                moved: true,
            }]
        );
    }

    #[test]
    fn only_a_successful_move_can_be_undone() {
        for (op, ok, undoable) in [
            (TransferOp::Move, true, true),
            (TransferOp::Move, false, false),
            (TransferOp::Copy, true, false),
            (TransferOp::ExternalMove, true, false),
        ] {
            let tmp = tempfile::tempdir().unwrap();
            let (mut app, job_id, _) = app_running(op, tmp.path());
            let fx = app.finish_job(job_id, ok);
            assert_eq!(fx.is_empty(), op != TransferOp::ExternalMove, "{op:?}");
            assert_eq!(app.undo.pop().is_some(), undoable, "{op:?} ok={ok}");
        }
    }
}

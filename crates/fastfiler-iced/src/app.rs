//! iced アプリの組み立て (Phase 3: 縦タブ + BSP 分割ペイン)。
//!
//! この層の仕事は「入力 → core の Msg 変換」「Effect の実行」「view の組み立て」だけ
//! (計画書 §5.1 の薄い皮)。状態遷移のロジックは fastfiler-core に置く。

mod input;
mod ole;
mod placement;
mod run;
mod search_window;
mod settings;
mod test_support;
mod view;

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::Instant;

use fastfiler_core::app_model::{panes_alive, AppModel};
use fastfiler_core::bsp::SplitDir;
use fastfiler_core::update::navigate;
use fastfiler_core::update_app::{update_app, AppMsg, DragMsg, TabMsg};
use fastfiler_core::{domain_event, Entry, PaneId, PaneMsg};
use fastfiler_domain::undo::UndoManager;
use fastfiler_win::window_interop::WindowState;
use iced::keyboard::{self, key::Named, Key};
use iced::widget::{image, text_editor};
use iced::{mouse, window, Event, Size, Subscription, Task};

use crate::effects::{self, domain_channel, IconBytes, Jobs, OpOutcome, PaneWatcher};
use crate::settings_view::SettingsMsg;
use crate::widgets::file_list::ListEvent;
use input::{key_to_msg, overlay_input_kind, search_input_id, type_ahead_msg};
use ole::{ole_diag, OleSnapshot, DIAG_FSCHANGE, DIAG_JOBDONE};
use placement::{main_window_settings, place_window};
use run::AfterJob;
use settings::handle_settings;
use view::Shake;

pub use ole::ole_diag_pub;
pub use test_support::*;
pub use view::{title, view, view_window, window_theme};

/// 複数行モーダル (F7) のヒント文言。ui_smoke がテキスト検索で
/// 「モーダルが開いているか」の判定に使うため公開 const で共有する。
pub const MULTILINE_HINT: &str =
    "1 行につき 1 フォルダを作成します (aaa\\iii\\uuu で階層作成 / 空行は無視 / Ctrl+Enter で作成)";

/// 検索バーと検索の窓の入力欄に薄く出す書き方の例。
pub const SEARCH_HINT: &str = r"名前の一部、*.txt、D:\資料 報告 など…";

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
    /// 最新の検索 job id (CancelSearch のガード — 古い ID で新検索を殺さない)。
    current_search_id: Option<u64>,
    /// 実行中ジョブが成功したら行うこと (job_id → 内容)。
    after_job: HashMap<u64, AfterJob>,
    /// Undo 履歴 (全ペイン共通・直近 20 件 — domain の実装を再利用。ADR 0006/0008)。
    undo: UndoManager,
    /// ウィンドウの論理サイズ (分割リサイズの px→比率換算用)。
    window_size: Size,
    /// 次回に開く位置と大きさ (画面のピクセル)。最大化中や最小化中は、その前の値。
    saved_bounds: Option<[i32; 4]>,
    /// 0.2.8 までの作業状態にあった位置と大きさ。窓を作るときだけ使う。
    old_bounds: Option<[f32; 4]>,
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
    /// ペインの検索ボックスの ★ を押した。
    OpenSavedSearches(PaneId),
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
    /// 窓の状態を添えて保存を実行。
    DoSessionSave(Option<WindowState>),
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
    let (id, open) = window::open(main_window_settings(app.old_bounds));
    app.window_id = Some(id);
    let hotkey = app.register_search_hotkey();
    if app.persist_session {
        crate::hotkeys::add_missing_actions();
    }
    (
        app,
        Task::batch([open.map(Msg::WindowOpened), load, hotkey]),
    )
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
    let (mut model, restored_panes, old_bounds, restore_maximized) = match &session {
        Some(data) => {
            let (m, panes) = fastfiler_core::session::restore(data, start.clone());
            // 0.2.8 までは、最小化したまま閉じると大きさ 0 で保存していた
            let old = data.window.filter(|[.., w, h]| *w > 0.0 && *h > 0.0);
            (m, panes, old, data.maximized)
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
        current_search_id: None,
        after_job: HashMap::new(),
        undo: UndoManager::new(),
        window_size: Size::new(960.0, 640.0),
        saved_bounds: session.as_ref().and_then(|s| s.bounds),
        old_bounds,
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
                domain_event::DomainEvent::SearchHits { job_id, .. }
                | domain_event::DomainEvent::SearchDetails { job_id, .. }
                | domain_event::DomainEvent::SearchDone { job_id, .. } => {
                    match app.searching_pane(*job_id) {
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
        Msg::OpenSavedSearches(pane) => {
            let saved = app.settings.saved_searches.clone();
            app.apply(AppMsg::Pane(pane, PaneMsg::OpenSavedSearches(saved)))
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
                window::Event::Opened { size, .. } => app.window_size = size,
                window::Event::Moved(_) => return app.schedule_save(),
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
            let mut place = place_window(id, app.saved_bounds);
            if app.restore_maximized {
                place = place.chain(window::maximize(id, true));
            }
            // 隠して作った窓を、ここで表示する (main_window_settings の visible と対)
            let show = window::set_mode(id, window::Mode::Windowed);
            Task::batch([place.chain(show), hwnd_task])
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
        Msg::DoSessionSave(state) => {
            app.save_session(state);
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
            // ここでは保存しない。窓の状態を見て保存した直後に来る (query_and_save)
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

    /// フォーカスペインで、検索ボックスの ★ のメニューが開いているか。
    fn star_menu_open(&self) -> bool {
        let pane = self.model.panes.get(self.model.focused_pane());
        pane.is_some_and(|p| {
            matches!(
                p.overlay,
                Some(fastfiler_core::Overlay::SavedSearches { .. })
            )
        })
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
        let star_before = self.star_menu_open();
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
        // ★ のメニューを閉じたら、続きを打てるように戻す (カーソルは末尾に行く)
        let star_closed = star_before && !self.star_menu_open();
        if search_now && (!search_before || star_closed) {
            task = Task::batch([task, iced::widget::operation::focus(search_input_id())]);
        }
        task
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

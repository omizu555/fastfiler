//! 検索の窓 (PC 全体の検索) — 画面、窓の出し入れ、検索などの実行。
//! 状態と操作の解釈は core の `search_window` にある。

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use fastfiler_core::search_window::{Found, Hit, SearchEffect, SearchMsg, SearchWindow, MAX_HITS};
use fastfiler_core::update_app::AppMsg;
use fastfiler_core::{Details, Effect, NavKey, PaneMsg};
use fastfiler_domain::ledger::{self, Scope, Unusable};
use fastfiler_domain::name_order;
use fastfiler_domain::query::{Query, QUOTE_HINT};
use fastfiler_win::global_hotkey::GlobalHotkey;
use fastfiler_win::window_interop::WindowState;
use iced::advanced::widget::operation::{Focusable, Operation};
use iced::advanced::widget::Id;
use iced::keyboard::{self, key::Named, Key};
use iced::widget::{column, container, operation, row, stack, text, text_input};
use iced::{window, Element, Length, Rectangle, Size, Task};

use super::placement::{no_file_drop, place_window, window_state};
use super::view::star_button;
use super::{App, Msg, SEARCH_HINT};
use crate::effects::{self, ChannelSink, IconBytes};
use crate::widgets::context_menu::{ContextMenu, MenuEvent};
use crate::widgets::file_list::{FileList, ListEvent};

/// 打鍵のあと、続きを打つのを待つ時間。
const WAIT: Duration = Duration::from_millis(200);
/// キーが押されたことを伝える domain チャネルのイベント名。
pub(super) const HOTKEY_EVENT: &str = "hotkey:search-window";

/// 開いている検索の窓。閉じると走っている検索も止まる。
pub(super) struct Open {
    pub id: window::Id,
    pub state: SearchWindow,
    pub shake: super::Shake,
    cancel: Arc<AtomicBool>,
}

impl Drop for Open {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

#[derive(Debug, Clone)]
pub enum Event {
    Search(SearchMsg),
    /// 検索ボックスの ★ を押した。
    OpenSaved,
    /// 窓ができた (まだ見えない)。
    Opened,
    /// 位置か大きさが変わった。
    Moved(Option<WindowState>),
    Icons(IconBytes),
    /// 開く前の確認が済んだ。
    Checked(Target, Result<(), String>),
}

/// 選んだ項目の開き方。
#[derive(Debug, Clone)]
pub enum Target {
    File(PathBuf),
    Folder(PathBuf),
    /// 入っているフォルダを開いて選ぶ。
    Reveal(PathBuf),
}

fn input_id() -> Id {
    Id::new("search-window-input")
}

/// 入力欄から外れていれば、戻す。`operation::focus` と違い、本体の入力欄 (名前の変更
/// など) のフォーカスには触らず、当たっているときに選択を消すこともない。
struct FocusInput;

impl<T> Operation<T> for FocusInput {
    fn traverse(&mut self, operate: &mut dyn FnMut(&mut dyn Operation<T>)) {
        operate(self);
    }

    fn focusable(&mut self, id: Option<&Id>, _: Rectangle, state: &mut dyn Focusable) {
        if id == Some(&input_id()) && !state.is_focused() {
            state.focus();
        }
    }
}

fn focus_input() -> Task<Msg> {
    iced::advanced::widget::operate(FocusInput)
}

/// 隠れていても最小化していても、手前に出す。
fn bring_to_front(id: window::Id) -> Task<Msg> {
    window::minimize(id, false).chain(window::gain_focus(id))
}

impl App {
    /// 窓を出す。もう出ていれば手前に出して、続けて打ち直せるようにする。
    pub(super) fn open_search_window(&mut self) -> Task<Msg> {
        if let Some(open) = &self.search_window {
            return bring_to_front(open.id)
                .chain(focus_input())
                .chain(operation::select_all(input_id()));
        }
        let (id, open) = window::open(window::Settings {
            size: Size::new(1000.0, 640.0),
            min_size: Some(Size::new(360.0, 200.0)),
            position: window::Position::Centered,
            // 描き終わる前の黒い窓を見せない (本体と同じ)
            visible: false,
            platform_specific: no_file_drop(),
            ..Default::default()
        });
        let cols = self.search_layout.cols;
        self.search_window = Some(Open {
            id,
            state: SearchWindow::new(cols, self.settings.row_h()),
            shake: Default::default(),
            cancel: Arc::default(),
        });
        open.map(|id| Msg::SearchWindow(id, Event::Opened))
    }

    /// どのアプリからでも効くキーを登録し直す。
    pub(super) fn register_search_hotkey(&mut self) -> Task<Msg> {
        self.search_hotkey = None; // 先に外さないと、同じキーの登録し直しが失敗する
        let Some(keys) = crate::hotkeys::global_keys() else {
            return Task::none();
        };
        let pressed = || {
            use fastfiler_domain::events::EventSink as _;
            ChannelSink::new().emit_json(HOTKEY_EVENT, serde_json::Value::Null);
        };
        match GlobalHotkey::register(&keys, pressed) {
            Ok(hotkey) => {
                self.search_hotkey = Some(hotkey);
                Task::none()
            }
            Err(why) => self.apply(AppMsg::Focused(PaneMsg::StatusMsg(format!(
                "{keys} は、ほかのアプリの使用中には効きません ({why})"
            )))),
        }
    }

    pub(super) fn on_search_event(&mut self, id: window::Id, event: Event) -> Task<Msg> {
        if !self.search_window.as_ref().is_some_and(|w| w.id == id) {
            return Task::none(); // 閉じた窓への遅れた返事
        }
        match event {
            Event::Search(msg) => return self.update_search(msg),
            Event::OpenSaved => {
                let saved = self.settings.saved_searches.clone();
                return self.update_search(SearchMsg::OpenSaved(saved));
            }
            Event::Opened => {
                let place = place_window(id, self.search_layout.bounds);
                let show = window::set_mode(id, window::Mode::Windowed);
                let focus = Task::batch([bring_to_front(id), focus_input()]);
                return place.chain(show).chain(focus);
            }
            // 最大化や最小化の間は、その前の位置を残す
            Event::Moved(Some(WindowState::Normal(bounds))) => {
                self.search_layout.bounds = Some(bounds);
                return self.schedule_save();
            }
            Event::Moved(_) => {}
            Event::Icons(icons) => self.add_icons(icons),
            Event::Checked(target, result) => {
                let note = SearchMsg::Note(result.clone().err());
                let note = self.update_search(note);
                let open = match result {
                    Ok(()) => self.open_target(target),
                    Err(_) => Task::none(),
                };
                return Task::batch([note, open]);
            }
        }
        Task::none()
    }

    /// 検索の窓に届いた OS のイベント。
    pub(super) fn on_search_os_event(&mut self, event: window::Event) -> Task<Msg> {
        let Some(open) = &self.search_window else {
            return Task::none();
        };
        let id = open.id;
        match event {
            window::Event::Closed => {
                self.search_window = None;
                Task::none()
            }
            window::Event::Focused => focus_input(), // 戻ってきたらすぐ打てる
            window::Event::Moved(_) | window::Event::Resized(_) => {
                window_state(id).map(move |state| Msg::SearchWindow(id, Event::Moved(state)))
            }
            _ => Task::none(),
        }
    }

    /// 検索の窓でマウスのボタンを離した。入力欄の外を押すとフォーカスが外れるので戻す。
    pub(super) fn after_search_click(&mut self, window: window::Id) -> Task<Msg> {
        match &self.search_window {
            Some(open) if open.id == window => focus_input(),
            _ => Task::none(),
        }
    }

    /// 検索の窓のキー。`captured` は入力欄が使ったキー (Esc だけは、それでも見る)。
    pub(super) fn on_search_key(&mut self, event: keyboard::Event, captured: bool) -> Task<Msg> {
        let (Some(open), keyboard::Event::KeyPressed { key, modifiers, .. }) =
            (&self.search_window, event)
        else {
            return Task::none();
        };
        let menu_open = open.state.menu.is_some();
        let msg = match key.as_ref() {
            Key::Named(Named::Escape) if menu_open => SearchMsg::MenuClose,
            Key::Named(Named::Escape) => {
                let id = open.id;
                self.search_window = None;
                return window::close(id);
            }
            _ if captured || menu_open => return Task::none(),
            Key::Named(Named::Enter) => SearchMsg::Enter {
                ctrl: modifiers.control(),
            },
            Key::Named(Named::ArrowUp) => SearchMsg::Nav(NavKey::Up),
            Key::Named(Named::ArrowDown) => SearchMsg::Nav(NavKey::Down),
            Key::Named(Named::PageUp) => SearchMsg::Nav(NavKey::PageUp),
            Key::Named(Named::PageDown) => SearchMsg::Nav(NavKey::PageDown),
            _ => return Task::none(),
        };
        self.update_search(msg)
    }

    fn update_search(&mut self, msg: SearchMsg) -> Task<Msg> {
        let Some(open) = &mut self.search_window else {
            return Task::none();
        };
        let menu_closed = matches!(msg, SearchMsg::MenuClose | SearchMsg::MenuClicked(_));
        let resized = matches!(msg, SearchMsg::ColResized { .. });
        let effects = open.state.update(msg);
        let cols = open.state.cols;
        let mut tasks: Vec<Task<Msg>> = Vec::new();
        if resized {
            self.search_layout.cols = cols;
            tasks.push(self.schedule_save());
        }
        if menu_closed {
            tasks.push(focus_input()); // 入力欄は Esc を受けると自分で外れる
        }
        tasks.extend(effects.into_iter().map(|e| self.run_search_effect(e)));
        Task::batch(tasks)
    }

    fn run_search_effect(&mut self, effect: SearchEffect) -> Task<Msg> {
        let Some(open) = &mut self.search_window else {
            return Task::none();
        };
        let id = open.id;
        let reply = move |msg| Msg::SearchWindow(id, Event::Search(msg));
        match effect {
            SearchEffect::Wait(seq) => Task::future(async move {
                tokio::time::sleep(WAIT).await;
                reply(SearchMsg::Waited(seq))
            }),
            SearchEffect::Cancel => {
                open.cancel.store(true, Ordering::Relaxed);
                Task::none()
            }
            SearchEffect::Search { seq, text } => {
                open.cancel.store(true, Ordering::Relaxed);
                open.cancel = Arc::default();
                let cancel = open.cancel.clone();
                let known: HashSet<String> = self.icons.keys().cloned().collect();
                let find = async move {
                    let job = tokio::task::spawn_blocking(move || {
                        let ledger = ledger::default_path();
                        let ledger = ledger.ok_or_else(|| Unusable::Missing.to_string())?;
                        find(&ledger, &text, &cancel)
                    });
                    job.await.unwrap_or_else(|e| Err(e.to_string()))
                };
                Task::future(find).then(move |result| {
                    let hits = result.iter().flat_map(|found| &found.hits);
                    let keys = hits.map(|h| h.entry.icon_key());
                    let wanted = keys.filter(|k| !known.contains(*k)).map(String::from);
                    let icons = load_icons(id, wanted.collect());
                    Task::done(reply(SearchMsg::Found { seq, result })).chain(icons)
                })
            }
            SearchEffect::ReadDetails(items) => {
                // 応答しない共有フォルダが、ほかの場所の分まで待たせないように分ける
                let mut places: BTreeMap<_, Vec<_>> = BTreeMap::new();
                for (n, path) in items {
                    let place = path.components().next().map(|c| c.as_os_str().to_owned());
                    places.entry(place).or_default().push((n, path));
                }
                Task::batch(places.into_values().map(|items| {
                    Task::future(async move {
                        let job = tokio::task::spawn_blocking(move || {
                            let read = |(n, path): (u32, PathBuf)| (n, details(&path));
                            items.into_iter().map(read).collect()
                        });
                        reply(SearchMsg::Details(job.await.unwrap_or_default()))
                    })
                }))
            }
            SearchEffect::Open { path, is_dir: true } => check(id, Target::Folder(path)),
            SearchEffect::Open { path, .. } => check(id, Target::File(path)),
            SearchEffect::Reveal(path) => check(id, Target::Reveal(path)),
            SearchEffect::Keep { text, on } => {
                self.keep_search(&text, on);
                Task::none()
            }
            SearchEffect::CopyPath(path) => {
                let note = SearchMsg::Note(Some("パスをコピーしました".into()));
                let copied = iced::clipboard::write(path.to_string_lossy().into_owned());
                Task::batch([copied, Task::done(reply(note))])
            }
        }
    }

    /// 見つかった項目を開く。フォルダは本体の窓の新しいタブで開いて、手前に出す。
    fn open_target(&mut self, target: Target) -> Task<Msg> {
        let (folder, select) = match target {
            Target::Folder(path) => (path, None),
            Target::File(path) => match effects::folder_shortcut(&path) {
                Some(folder) => (folder, None),
                None => return effects::run(Effect::OpenFile { path }, &self.jobs),
            },
            Target::Reveal(path) => {
                let name = path.file_name().map(|n| n.to_string_lossy().into_owned());
                (containing_folder(&path), name)
            }
        };
        self.show_settings = false;
        let shown = self.apply(AppMsg::ShowLocation { folder, select });
        let front = self.window_id.map_or(Task::none(), bring_to_front);
        Task::batch([shown, front])
    }

    pub(super) fn view_search_window<'a>(&'a self, open: &'a Open) -> Element<'a, Msg> {
        let id = open.id;
        let send = move |msg| Msg::SearchWindow(id, Event::Search(msg));
        let input = text_input(SEARCH_HINT, &open.state.text)
            .id(input_id())
            .on_input(move |v| send(SearchMsg::Input(v)))
            .size(15)
            .padding([5, 8]);
        let star = star_button(self, &open.state.text, 15)
            .on_press(Msg::SearchWindow(id, Event::OpenSaved));
        let list = FileList::search_results(&open.state, &self.icons, move |ev| {
            list_msg(ev).map_or(Msg::RedrawPing(id), send)
        });
        let status = text(open.state.status())
            .size(12)
            .wrapping(text::Wrapping::None);
        let body = column![
            container(row![input, star].align_y(iced::Alignment::Center)).padding(6),
            Element::new(list),
            container(status)
                .padding([3, 8])
                .width(Length::Fill)
                .clip(true),
        ];
        let menu = open.state.menu.as_ref().map(|menu| {
            let on_event = move |ev| {
                send(match ev {
                    MenuEvent::Clicked(path) => SearchMsg::MenuClicked(path[0]),
                    MenuEvent::Close => SearchMsg::MenuClose,
                })
            };
            Element::new(match menu.at {
                Some(at) => ContextMenu::new(&menu.items, at, &[], &self.theme, on_event),
                None => ContextMenu::under_button(&menu.items, &self.theme, on_event),
            })
        });
        // メニューが無いときも重ねておく。形が変わると、入力欄の状態が作り直される
        stack![body, menu].into()
    }
}

/// 一覧の操作 → 検索の窓のメッセージ。ドラッグや範囲選択は使わない。
fn list_msg(event: ListEvent) -> Option<SearchMsg> {
    Some(match event {
        ListEvent::RowPressed { ix, .. } | ListEvent::RowRightPressed { ix } => {
            SearchMsg::Select(ix)
        }
        ListEvent::RowDoubleClicked { ix } => SearchMsg::Activate(ix),
        ListEvent::HeaderClicked(col) => SearchMsg::HeaderClicked(col),
        ListEvent::ColResized { col, width } => SearchMsg::ColResized { col, width },
        ListEvent::Scrolled(offset) => SearchMsg::Scrolled(offset),
        ListEvent::ViewportChanged { height } => SearchMsg::ViewportChanged(height),
        ListEvent::RowRightClicked { ix, x, y } => SearchMsg::OpenMenu { ix, at: (x, y) },
        _ => return None,
    })
}

/// 台帳を検索する (時間がかかるので UI スレッドでは呼ばない)。
fn find(ledger: &Path, text: &str, cancel: &Arc<AtomicBool>) -> Result<Found, String> {
    let query = Query::parse(text).map_err(|e| e.to_string())?;
    let scope = query.folder().map_or(Scope::Everywhere, Scope::Under);
    let found = ledger::search(ledger, &query, scope, MAX_HITS, ledger::now(), cancel);
    match (found, query.folder()) {
        (Ok(found), _) => Ok(to_core(found)),
        (Err(Unusable::NotListed), Some(folder)) => Err(format!(
            "{} は台帳に載っていません。{QUOTE_HINT}",
            folder.display()
        )),
        (Err(why), _) => Err(why.to_string()),
    }
}

fn to_core(found: ledger::Found) -> Found {
    let mut note = vec![ledger::describe(&found.places)];
    note.extend(found.caveats);
    let note = note.join(" ・ ");
    let ranks = name_order::ranks(found.hits.iter().map(|h| h.name.as_str()));
    let hits = found.hits.into_iter().zip(ranks);
    Found {
        hits: hits
            .map(|(h, rank)| Hit::new(h.name, h.is_dir, h.folder, h.reachable, rank))
            .collect(),
        total: found.total as u64,
        note,
    }
}

fn load_icons(id: window::Id, wanted: HashSet<String>) -> Task<Msg> {
    if wanted.is_empty() {
        return Task::none();
    }
    Task::future(async move {
        let job = tokio::task::spawn_blocking(move || effects::load_icons(wanted));
        Msg::SearchWindow(id, Event::Icons(job.await.unwrap_or_default()))
    })
}

fn details(path: &Path) -> Option<Details> {
    let found = fastfiler_domain::fs::details(path)?;
    Some(Details {
        size: found.size,
        modified: found.modified,
    })
}

/// 開く前に、今もあるかを確かめる (台帳に載ったあとで消えていることがある)。
fn check(id: window::Id, target: Target) -> Task<Msg> {
    Task::future(async move {
        let path = match &target {
            Target::File(path) | Target::Folder(path) => path.clone(),
            Target::Reveal(path) => containing_folder(path),
        };
        let job = tokio::task::spawn_blocking(move || exists(&path));
        let result = job.await.unwrap_or_else(|e| Err(e.to_string()));
        Msg::SearchWindow(id, Event::Checked(target, result))
    })
}

fn exists(path: &Path) -> Result<(), String> {
    match std::fs::symlink_metadata(path) {
        Ok(_) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Err(format!(
            "見つかりません。消えたか、移動したようです: {}",
            path.display()
        )),
        Err(e) => Err(format!("開けません ({e}): {}", path.display())),
    }
}

/// 入っているフォルダ。ドライブの直下なら `C:\` (`C:` だけでは今いる場所の意味になる)。
fn containing_folder(path: &Path) -> PathBuf {
    path.parent().unwrap_or(path).to_path_buf()
}

#[cfg(test)]
mod tests {
    use super::super::{boot_with, update, view_window, BootOptions};
    use super::*;
    use crate::widgets::file_list::HEADER_H;
    use fastfiler_core::model::Column;
    use fastfiler_domain::ledger::fixture::Ledger;
    use iced::Point;
    use iced_test::simulator;

    fn boot(start: &Path) -> App {
        let (app, _) = boot_with(BootOptions {
            start: start.to_path_buf(),
            persist_session: false,
        });
        app
    }

    /// ショートカットで窓を出し、`names` (すべて `folder` の中) が見つかった状態にする。
    fn with_results(app: &mut App, folder: &Path, names: &[&str]) -> window::Id {
        let _ = update(app, Msg::Domain(HOTKEY_EVENT.into(), Default::default()));
        let open = app.search_window.as_mut().unwrap();
        let hit = |(n, rank): (&&str, u32)| {
            let folder = folder.to_string_lossy().into_owned();
            Hit::new(n.to_string(), false, folder, true, rank)
        };
        open.state.update(SearchMsg::Input("a".into()));
        let [SearchEffect::Search { seq, .. }] =
            open.state.update(SearchMsg::Enter { ctrl: false })[..]
        else {
            panic!();
        };
        let result = Ok(Found {
            hits: names.iter().zip(1..).map(hit).collect(),
            total: names.len() as u64,
            note: "台帳は最新".into(),
        });
        open.state.update(SearchMsg::Found { seq, result });
        open.id
    }

    fn key(app: &mut App, window: window::Id, named: Named, captured: bool) {
        let event = keyboard::Event::KeyPressed {
            key: Key::Named(named),
            modified_key: Key::Named(named),
            physical_key: keyboard::key::Physical::Unidentified(
                keyboard::key::NativeCode::Unidentified,
            ),
            location: keyboard::Location::Standard,
            repeat: false,
            modifiers: Default::default(),
            text: None,
        };
        let msg = Msg::WindowKey {
            window,
            event,
            captured,
        };
        let _ = update(app, msg);
    }

    /// 画面を操作して出たメッセージを流す。
    fn act(app: &mut App, id: window::Id, events: Vec<iced::Event>, at: Point) {
        let mut ui = simulator(view_window(app, id));
        ui.point_at(at);
        let _ = ui.simulate(events);
        for m in ui.into_messages().collect::<Vec<_>>() {
            let _ = update(app, m);
        }
    }

    fn click(button: iced::mouse::Button) -> Vec<iced::Event> {
        use iced::mouse::Event::{ButtonPressed, ButtonReleased};
        vec![
            iced::Event::Mouse(ButtonPressed(button)),
            iced::Event::Mouse(ButtonReleased(button)),
        ]
    }

    #[test]
    fn the_shortcut_opens_one_window_and_esc_closes_it() {
        let tmp = tempfile::tempdir().unwrap();
        let mut app = boot(tmp.path());
        let main = window::Id::unique();
        app.window_id = Some(main);
        let id = with_results(&mut app, tmp.path(), &["a1"]);
        assert_ne!(id, main);
        let _ = update(
            &mut app,
            Msg::Domain(HOTKEY_EVENT.into(), Default::default()),
        );
        assert_eq!(app.search_window.as_ref().unwrap().id, id, "2 つは開かない");

        let cancel = app.search_window.as_ref().unwrap().cancel.clone();
        key(&mut app, main, Named::Escape, false);
        assert!(app.search_window.is_some(), "本体の Esc では閉じない");
        // 入力欄が使った Esc でも閉じる
        key(&mut app, id, Named::Escape, true);
        assert!(app.search_window.is_none());
        assert!(cancel.load(Ordering::Relaxed), "走っている検索も止める");
    }

    /// 本体で名前を変えている途中に窓を出しても、本体の入力欄はそのままにする。
    #[test]
    fn a_path_in_the_words_limits_the_search() {
        let mut l = Ledger::new();
        let c = l.place("C:");
        let docs = l.folder(c, "docs");
        l.file(c, "a1");
        l.file(docs, "a2");
        let find = |text| find(&l.path(), text, &Arc::default());
        let paths = |text| {
            let hits = find(text).unwrap().hits;
            hits.iter().map(Hit::path).collect::<Vec<_>>()
        };
        assert_eq!(paths("a"), [Path::new(r"C:\a1"), Path::new(r"C:\docs\a2")]);
        assert_eq!(paths(r"C:\docs a"), [Path::new(r"C:\docs\a2")]);

        // 囲み忘れると、空白の前までがフォルダになる
        let why = find(r"C:\my docs").unwrap_err();
        assert!(why.contains(r"C:\my は台帳に載っていません"), "{why}");
        assert!(why.contains("囲"), "直し方も伝える: {why}");
    }

    #[test]
    fn a_saved_search_is_picked_from_the_star() {
        let tmp = tempfile::tempdir().unwrap();
        let mut app = boot(tmp.path());
        let id = with_results(&mut app, tmp.path(), &["a1"]);
        let star = |app: &App, mark: &str| {
            let mut ui = simulator(view_window(app, id));
            ui.find(mark).expect(mark).bounds().center()
        };
        star(&app, "☆");
        app.settings.saved_searches = vec!["a".into(), "*.psd".into()];
        let at = star(&app, "★"); // 今の言葉 (a) は保存済み
        let left = || click(iced::mouse::Button::Left);

        act(&mut app, id, left(), at);
        let menu = |app: &App| app.search_window.as_ref().unwrap().state.menu.is_some();
        assert!(menu(&app));
        // 続けて押してしまっても (ダブルクリック)、先頭の項目は選ばれない
        act(&mut app, id, left(), at);
        assert!(!menu(&app));

        // メニューは押した場所の下に出て、窓の右端からはみ出さない
        act(&mut app, id, left(), at);
        let mut ui = simulator(view_window(&app, id));
        ui.point_at(at);
        let moved = iced::mouse::Event::CursorMoved { position: at };
        let _ = ui.simulate([iced::Event::Mouse(moved)]);
        ui.point_at(Point::new(at.x - 300.0, at.y + 85.0)); // 3 行目
        let _ = ui.simulate(left());
        for m in ui.into_messages().collect::<Vec<_>>() {
            let _ = update(&mut app, m);
        }
        let state = &app.search_window.as_ref().unwrap().state;
        assert_eq!(state.text, "*.psd ");
        assert!(state.menu.is_none());
    }

    #[test]
    fn focusing_the_input_leaves_other_inputs_alone() {
        struct Fake(bool, u32);
        impl Focusable for Fake {
            fn is_focused(&self) -> bool {
                self.0
            }
            fn focus(&mut self) {
                (self.0, self.1) = (true, self.1 + 1);
            }
            fn unfocus(&mut self) {
                self.0 = false;
            }
        }
        let (mut input, mut other) = (Fake(false, 0), Fake(true, 0));
        let visit = |id: Option<Id>, state: &mut Fake| {
            let op: &mut dyn Operation = &mut FocusInput;
            op.focusable(id.as_ref(), Rectangle::default(), state);
        };
        for _ in 0..2 {
            visit(Some(input_id()), &mut input);
            visit(Some(Id::new("rename")), &mut other);
            visit(None, &mut other);
        }
        assert!(input.0 && other.0);
        assert_eq!((input.1, other.1), (1, 0), "当て直すと選択が消える");
    }

    /// 省メモリ描画は背景色が変わると全体を描き直す。片方の窓でマウスを動かしただけで、
    /// もう片方まで描き直さない。
    #[test]
    fn moving_the_mouse_redraws_only_that_window() {
        use super::super::window_theme;
        let tmp = tempfile::tempdir().unwrap();
        let mut app = boot(tmp.path());
        let main = window::Id::unique();
        app.window_id = Some(main);
        let id = with_results(&mut app, tmp.path(), &["a1"]);
        let mut before = [main, id].map(|w| window_theme(&app, w).palette().background);
        let mut redrawn = |msgs: Vec<Msg>| {
            for m in msgs {
                let _ = update(&mut app, m);
            }
            let now = [main, id].map(|w| window_theme(&app, w).palette().background);
            let changed = [now[0] != before[0], now[1] != before[1]];
            before = now;
            changed
        };
        let typed = || Msg::SearchWindow(id, Event::Search(SearchMsg::Input("b".into())));
        for _ in 0..40 {
            assert_eq!(redrawn(vec![Msg::RedrawPing(id)]), [false, true]);
            assert_eq!(redrawn(vec![Msg::RedrawPing(main)]), [true, false]);
            assert_eq!(redrawn(vec![typed(), Msg::RedrawPing(main)]), [true; 2]);
            let both = vec![Msg::RedrawPing(main), Msg::RedrawPing(id)];
            assert_eq!(redrawn(both), [true; 2]);
            // メッセージなしで呼ばれるのは、部品が作り直しを求めたとき
            assert_eq!(redrawn(vec![]), [true; 2]);
        }
    }

    /// 検索の窓で押したキーが、裏の本体の窓のファイルを動かさない。
    #[test]
    fn keys_in_the_search_window_do_not_reach_the_main_window() {
        let tmp = tempfile::tempdir().unwrap();
        let mut app = boot(tmp.path());
        app.window_id = Some(window::Id::unique());
        let pane = app.model.focused_pane();
        let id = with_results(&mut app, tmp.path(), &["a1", "a2"]);
        for named in [Named::F7, Named::Delete, Named::Backspace] {
            key(&mut app, id, named, false);
        }
        let p = &app.model.panes[pane];
        assert!(p.overlay.is_none(), "F7 が届いた");
        assert_eq!(p.cur_path, tmp.path(), "Backspace が届いた");

        key(&mut app, id, Named::ArrowDown, false);
        key(&mut app, id, Named::ArrowDown, false);
        assert_eq!(app.search_window.as_ref().unwrap().state.cursor, Some(1));
        assert_eq!(app.model.panes[pane].cursor, None);
    }

    #[test]
    fn rows_are_picked_with_the_mouse() {
        let tmp = tempfile::tempdir().unwrap();
        let mut app = boot(tmp.path());
        let id = with_results(&mut app, tmp.path(), &["a1", "a2", "a3"]);
        let mut ui = simulator(view_window(&app, id));
        ui.find("3 件 ・ 台帳は最新").expect("件数が出ていない");
        drop(ui);

        // 入力欄 (余白込みで約 42px) の下に見出し、その下に行が並ぶ
        let header_y = 42.0 + HEADER_H / 2.0;
        let row = app.settings.row_h();
        let at = Point::new(60.0, 42.0 + HEADER_H + row * 1.5);
        act(&mut app, id, click(iced::mouse::Button::Right), at);
        let state = &app.search_window.as_ref().unwrap().state;
        assert_eq!(state.cursor, Some(1));
        assert!(state.menu.is_some(), "右クリックでメニューが出る");

        // 見出しの右端は更新日時
        key(&mut app, id, Named::Escape, false);
        let header = Point::new(1024.0 - 60.0, header_y);
        act(&mut app, id, click(iced::mouse::Button::Left), header);
        let state = &app.search_window.as_ref().unwrap().state;
        assert!(state.menu.is_none(), "Esc はまずメニューを閉じる");
        assert_eq!(state.sort.col, Column::Modified);
    }

    #[test]
    fn found_items_open_in_the_main_window() {
        let tmp = tempfile::tempdir().unwrap();
        let sub = tmp.path().join("sub");
        std::fs::create_dir(&sub).unwrap();
        std::fs::write(sub.join("a1"), "").unwrap();
        let mut app = boot(tmp.path());
        let id = with_results(&mut app, &sub, &["a1"]);
        let pane = app.model.focused_pane();

        let gone = sub.join("gone");
        assert!(exists(&gone).unwrap_err().contains("見つかりません"));
        let checked = |target, result| Msg::SearchWindow(id, Event::Checked(target, result));
        let why = Err("見つかりません".to_string());
        let _ = update(&mut app, checked(Target::Folder(gone), why));
        assert_eq!(app.model.panes[pane].cur_path, tmp.path(), "動かさない");
        let status = app.search_window.as_ref().unwrap().state.status();
        assert_eq!(status, "見つかりません");

        app.show_settings = true;
        let target = Target::Reveal(sub.join("a1"));
        let _ = update(&mut app, checked(target, exists(&sub)));
        assert_eq!(
            app.model.panes[pane].cur_path,
            tmp.path(),
            "新しいタブで開く"
        );
        let p = &app.model.panes[app.model.focused_pane()];
        assert_eq!(p.cur_path, sub);
        assert_eq!(p.pending_cursor_name.as_deref(), Some("a1"));
        assert!(!app.show_settings, "設定画面の裏では見えない");
        assert!(app.search_window.is_some(), "検索の窓は開いたまま");
        assert_eq!(containing_folder(Path::new("C:\\a")), Path::new("C:\\"));
    }

    #[test]
    fn position_and_columns_are_remembered() {
        let tmp = tempfile::tempdir().unwrap();
        let mut app = boot(tmp.path());
        let id = with_results(&mut app, tmp.path(), &["a1"]);
        let mut moved = |state| {
            let _ = update(&mut app, Msg::SearchWindow(id, Event::Moved(Some(state))));
            app.search_layout.bounds
        };
        let bounds = [5, 6, 800, 500];
        assert_eq!(moved(WindowState::Normal(bounds)), Some(bounds));
        assert_eq!(moved(WindowState::Maximized), Some(bounds));
        let minimized = WindowState::Minimized { maximized: false };
        assert_eq!(moved(minimized), Some(bounds));

        let (col, width) = (Column::Folder, 500.0);
        let resize = Event::Search(SearchMsg::ColResized { col, width });
        let _ = update(&mut app, Msg::SearchWindow(id, resize));
        key(&mut app, id, Named::Escape, false);
        let id = with_results(&mut app, tmp.path(), &["a1"]);
        let open = app.search_window.as_ref().unwrap();
        assert_eq!((open.id, open.state.cols[0]), (id, 500.0));
    }
}

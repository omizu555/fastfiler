//! 検索の窓 (PC 全体の検索) の状態と更新。
//!
//! 探す・調べる・開くといった実行は `SearchEffect` で GUI 層に頼む。探した結果は、
//! その間に言葉が変わっていれば捨てる (`seq` で見分ける)。

use std::collections::{BTreeSet, HashMap};
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::format::with_commas;
use crate::menu::{MenuAction, MenuItem};
use crate::model::{entry_cmp, Column, Details, Entry, SortState, COL_W_MIN};
use crate::scrollbar::offset_showing;
use crate::selection::NavKey;

/// 一覧に出す件数の上限。
pub const MAX_HITS: usize = 2000;
/// 名前の右に並ぶ列。
pub const COLUMNS: [Column; 3] = [Column::Folder, Column::Size, Column::Modified];
/// フォルダ列は長いパスを見たいので、ペインの列より広くできる。
const COL_W_MAX: f32 = 2000.0;

/// 窓を閉じても残す見た目。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Layout {
    /// 窓の外枠 [左, 上, 幅, 高さ] (画面のピクセル)。
    pub bounds: Option<[i32; 4]>,
    /// `COLUMNS` の幅。
    pub cols: [f32; 3],
}

impl Default for Layout {
    fn default() -> Self {
        Self {
            bounds: None,
            cols: [380.0, 90.0, 140.0],
        }
    }
}

/// 見つかった 1 件。
#[derive(Debug, Clone, PartialEq)]
pub struct Hit {
    /// サイズと日時は、`details` が届くまで空。
    pub entry: Entry,
    pub folder: Box<str>,
    /// サイズと日時を調べに行ってよい場所か (つながらない場所は長く待たされる)。
    pub reachable: bool,
    /// 通し番号。並べ替えても、別の検索の結果とも重ならない。
    id: u32,
    asked: bool,
}

impl Hit {
    pub fn new(name: String, is_dir: bool, folder: String, reachable: bool, rank: u32) -> Self {
        let mut entry = Entry::found(name, is_dir);
        entry.name_rank = rank;
        Self {
            entry,
            folder: folder.into(),
            reachable,
            id: 0,
            asked: false,
        }
    }

    pub fn path(&self) -> PathBuf {
        PathBuf::from(format!("{}\\{}", self.folder, self.entry.name))
    }
}

/// 検索 1 回分の結果。
#[derive(Debug, Clone, PartialEq)]
pub struct Found {
    pub hits: Vec<Hit>,
    pub total: u64,
    /// 台帳がいつの内容か。
    pub note: String,
}

#[derive(Debug, Clone)]
pub enum SearchMsg {
    Input(String),
    /// 打鍵のあとの待ちが終わった。
    Waited(u64),
    Found {
        seq: u64,
        result: Result<Found, String>,
    },
    /// 調べ終えたサイズと日時 (無くなっていれば None)。
    Details(Vec<(u32, Option<Details>)>),
    Enter {
        ctrl: bool,
    },
    Nav(NavKey),
    Select(usize),
    Activate(usize),
    HeaderClicked(Column),
    ColResized {
        col: Column,
        width: f32,
    },
    Scrolled(f32),
    ViewportChanged(f32),
    OpenMenu {
        ix: usize,
        at: (f32, f32),
    },
    /// 検索ボックスの ★ を押した (保存してある言葉を添えて)。
    OpenSaved(Vec<String>),
    MenuClicked(usize),
    MenuClose,
    /// 下の欄に出す知らせ (開けなかったときなど)。None で消す。
    Note(Option<String>),
}

#[derive(Debug, Clone, PartialEq)]
pub enum SearchEffect {
    /// 少し待って `Waited` を返す。
    Wait(u64),
    /// 探して `Found` を返す。前の検索は止める。
    Search {
        seq: u64,
        text: String,
    },
    Cancel,
    /// サイズと日時を調べて `Details` を返す。
    ReadDetails(Vec<(u32, PathBuf)>),
    Open {
        path: PathBuf,
        is_dir: bool,
    },
    /// 入っているフォルダを開いて選択する。
    Reveal(PathBuf),
    CopyPath(PathBuf),
    /// 検索の言葉を保存する (`on` が false なら、保存をやめる)。
    Keep {
        text: String,
        on: bool,
    },
}

#[derive(Debug)]
pub struct Menu {
    pub items: Vec<MenuItem>,
    /// 右クリックした位置。★ のメニューなら None (★ の下に出す)。
    pub at: Option<(f32, f32)>,
}

#[derive(Debug)]
pub struct SearchWindow {
    pub text: String,
    pub hits: Vec<Hit>,
    pub sort: SortState,
    pub cursor: Option<usize>,
    /// 一覧の部品が選択行の集合を借りるための形 (中身は `cursor` だけ)。
    pub selected: BTreeSet<usize>,
    pub menu: Option<Menu>,
    pub cols: [f32; 3],
    pub scroll_offset: f32,
    pub viewport_h: f32,
    pub row_h: f32,
    /// 言葉を変えるたびに進む。`seq` の合わない返事は捨てる。
    seq: u64,
    next_id: u32,
    generation: u64,
    state: State,
    note: Option<String>,
}

#[derive(Debug, PartialEq)]
enum State {
    /// 探す言葉が無い。
    Empty,
    /// 打ち終わるのを待っている。
    Waiting,
    Searching,
    /// `hits` が今の言葉の結果。
    Done {
        total: u64,
        note: String,
    },
    Failed(String),
}

impl SearchWindow {
    pub fn new(cols: [f32; 3], row_h: f32) -> Self {
        Self {
            text: String::new(),
            hits: Vec::new(),
            sort: SortState::default(),
            cursor: None,
            selected: BTreeSet::new(),
            menu: None,
            cols,
            scroll_offset: 0.0,
            viewport_h: 0.0,
            row_h,
            seq: 0,
            next_id: 0,
            generation: 0,
            state: State::Empty,
            note: None,
        }
    }

    /// 一覧の世代 (行の中身か並びが変わると進む)。
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// 下の欄の文字。
    pub fn status(&self) -> String {
        if let Some(note) = &self.note {
            return note.clone();
        }
        match &self.state {
            State::Empty => String::new(),
            State::Waiting | State::Searching => "検索中…".into(),
            State::Failed(why) => why.clone(),
            State::Done { total, note } => {
                let (all, shown) = (with_commas(*total), self.hits.len() as u64);
                if shown < *total {
                    let shown = with_commas(shown);
                    format!("{all} 件中 {shown} 件を表示 ・ {note}")
                } else {
                    format!("{all} 件 ・ {note}")
                }
            }
        }
    }

    pub fn update(&mut self, msg: SearchMsg) -> Vec<SearchEffect> {
        if !matches!(
            msg,
            SearchMsg::Waited(_)
                | SearchMsg::Found { .. }
                | SearchMsg::Details(_)
                | SearchMsg::Scrolled(_)
                | SearchMsg::ViewportChanged(_)
                | SearchMsg::ColResized { .. }
        ) {
            self.note = None;
        }
        let mut fx = match msg {
            SearchMsg::Input(text) => self.input(text),
            SearchMsg::Waited(seq) if seq == self.seq && self.state == State::Waiting => {
                self.start()
            }
            SearchMsg::Waited(_) => vec![],
            SearchMsg::Found { seq, result } => {
                if seq == self.seq && self.state == State::Searching {
                    self.show(result);
                }
                vec![]
            }
            SearchMsg::Details(details) => {
                self.fill(details);
                vec![]
            }
            SearchMsg::Enter { ctrl } => match (&self.state, self.cursor) {
                // 今の言葉の結果がまだ無い。前の結果は開かず、待たずに探し始める
                (State::Waiting | State::Failed(_), _) => self.start(),
                (State::Empty | State::Searching, _) => vec![],
                (State::Done { .. }, None) => {
                    self.select(0);
                    vec![]
                }
                (State::Done { .. }, Some(_)) if ctrl => self.run(MenuAction::Reveal),
                (State::Done { .. }, Some(_)) => self.run(MenuAction::Open),
            },
            SearchMsg::Nav(key) => {
                self.nav(key);
                vec![]
            }
            SearchMsg::Select(ix) => {
                self.select(ix);
                vec![]
            }
            SearchMsg::Activate(ix) => {
                self.select(ix);
                self.run(MenuAction::Open)
            }
            SearchMsg::HeaderClicked(col) => {
                let asc = self.sort.col != col || !self.sort.asc;
                self.sort = SortState { col, asc };
                self.resort();
                match self.cursor {
                    Some(ix) => self.scroll_to(ix),
                    None => self.scroll_offset = 0.0,
                }
                vec![]
            }
            SearchMsg::ColResized { col, width } => {
                if let Some(i) = COLUMNS.iter().position(|c| *c == col) {
                    self.cols[i] = width.clamp(COL_W_MIN, COL_W_MAX);
                }
                vec![]
            }
            SearchMsg::Scrolled(offset) => {
                self.scroll_offset = offset.clamp(0.0, self.max_scroll());
                vec![]
            }
            SearchMsg::ViewportChanged(height) => {
                self.viewport_h = height;
                self.scroll_offset = self.scroll_offset.clamp(0.0, self.max_scroll());
                vec![]
            }
            SearchMsg::OpenMenu { ix, at } => {
                self.select(ix);
                self.menu = self.cursor.map(|_| Menu {
                    items: vec![
                        MenuItem::leaf("開く", MenuAction::Open),
                        MenuItem::leaf("場所を開く", MenuAction::Reveal),
                        MenuItem::leaf("パスをコピー", MenuAction::CopyPath),
                    ],
                    at: Some(at),
                });
                vec![]
            }
            SearchMsg::OpenSaved(saved) => {
                self.menu = Some(Menu {
                    items: crate::saved_searches::menu(&saved, &self.text),
                    at: None,
                });
                vec![]
            }
            SearchMsg::MenuClicked(ix) => {
                let item = self.menu.as_ref().and_then(|m| m.items.get(ix));
                match item.filter(|i| i.enabled).map(|i| i.action.clone()) {
                    Some(action) => {
                        self.menu = None;
                        self.run_menu(action)
                    }
                    None => vec![],
                }
            }
            SearchMsg::MenuClose => {
                self.menu = None;
                vec![]
            }
            SearchMsg::Note(note) => {
                self.note = note;
                vec![]
            }
        };
        fx.extend(self.ask_details());
        fx
    }

    fn input(&mut self, text: String) -> Vec<SearchEffect> {
        self.menu = None;
        let same = text.trim() == self.text.trim();
        self.text = text;
        if same {
            return vec![];
        }
        self.seq += 1;
        if self.text.trim().is_empty() {
            self.state = State::Empty;
            self.set_hits(vec![]);
            return vec![SearchEffect::Cancel];
        }
        self.state = State::Waiting;
        vec![SearchEffect::Cancel, SearchEffect::Wait(self.seq)]
    }

    fn run_menu(&mut self, action: MenuAction) -> Vec<SearchEffect> {
        match action {
            MenuAction::SaveSearch(text) => vec![SearchEffect::Keep { text, on: true }],
            MenuAction::ForgetSearch(text) => vec![SearchEffect::Keep { text, on: false }],
            MenuAction::UseSearch(text) => {
                // 続けて打った言葉がつながらないよう、空白を足しておく
                let mut fx = self.input(text + " ");
                if self.state == State::Waiting {
                    fx.retain(|e| !matches!(e, SearchEffect::Wait(_)));
                    fx.extend(self.start());
                }
                fx
            }
            action => self.run(action),
        }
    }

    fn start(&mut self) -> Vec<SearchEffect> {
        self.state = State::Searching;
        vec![SearchEffect::Search {
            seq: self.seq,
            text: self.text.trim().to_string(),
        }]
    }

    fn show(&mut self, result: Result<Found, String>) {
        match result {
            Ok(Found { hits, total, note }) => {
                self.state = State::Done { total, note };
                self.set_hits(hits);
                self.resort();
            }
            Err(why) => {
                self.state = State::Failed(why);
                self.set_hits(vec![]);
            }
        }
    }

    fn set_hits(&mut self, mut hits: Vec<Hit>) {
        for hit in &mut hits {
            hit.id = self.next_id;
            self.next_id = self.next_id.wrapping_add(1);
        }
        self.hits = hits;
        self.generation += 1;
        self.cursor = None;
        self.selected.clear();
        // 行のメニューは相手の行が無くなる。★ のメニューは一覧と関わりが無い
        self.menu = self.menu.take().filter(|m| m.at.is_none());
        self.scroll_offset = 0.0;
    }

    fn fill(&mut self, details: Vec<(u32, Option<Details>)>) {
        let known: HashMap<u32, Details> = details
            .into_iter()
            .filter_map(|(id, d)| Some((id, d?)))
            .collect();
        for hit in &mut self.hits {
            if let Some(d) = known.get(&hit.id) {
                hit.entry.fill(d);
            }
        }
        if self.sorts_by_details() {
            self.resort();
        }
    }

    fn sorts_by_details(&self) -> bool {
        matches!(self.sort.col, Column::Size | Column::Modified)
    }

    /// まだ調べていないサイズと日時を頼む。ふだんは見えている行だけ、その列で並べる
    /// ときは全部。
    fn ask_details(&mut self) -> Option<SearchEffect> {
        let all = self.sorts_by_details();
        let row = |y: f32| (y / self.row_h) as usize;
        let seen = row(self.scroll_offset)..=row(self.scroll_offset + self.viewport_h);
        let mut items = Vec::new();
        for (ix, hit) in self.hits.iter_mut().enumerate() {
            if hit.reachable && !hit.asked && (all || seen.contains(&ix)) {
                hit.asked = true;
                items.push((hit.id, hit.path()));
            }
        }
        (!items.is_empty()).then_some(SearchEffect::ReadDetails(items))
    }

    fn resort(&mut self) {
        self.generation += 1;
        let chosen = self.cursor.map(|ix| self.hits[ix].id);
        if self.sort.col == Column::Folder {
            self.hits
                .sort_by_cached_key(|h| (h.folder.to_lowercase(), h.entry.name_rank));
            if !self.sort.asc {
                self.hits.reverse();
            }
        } else {
            let sort = self.sort;
            self.hits
                .sort_by(|a, b| entry_cmp(&a.entry, &b.entry, sort));
        }
        if let Some(ix) = self.hits.iter().position(|h| Some(h.id) == chosen) {
            self.select(ix);
        }
    }

    fn select(&mut self, ix: usize) {
        if ix < self.hits.len() {
            self.cursor = Some(ix);
            self.selected = BTreeSet::from([ix]);
        }
    }

    fn nav(&mut self, key: NavKey) {
        let Some(last) = self.hits.len().checked_sub(1) else {
            return;
        };
        let page = ((self.viewport_h / self.row_h) as usize).max(1);
        let ix = match (self.cursor, key) {
            (_, NavKey::End) => last,
            (_, NavKey::Home) | (None, _) => 0,
            (Some(ix), NavKey::Up) => ix.saturating_sub(1),
            (Some(ix), NavKey::Down) => ix + 1,
            (Some(ix), NavKey::PageUp) => ix.saturating_sub(page),
            (Some(ix), NavKey::PageDown) => ix + page,
        };
        self.select(ix.min(last));
        self.scroll_to(ix.min(last));
    }

    fn scroll_to(&mut self, ix: usize) {
        let top = ix as f32 * self.row_h;
        self.scroll_offset = offset_showing(top, self.row_h, self.viewport_h, self.scroll_offset);
    }

    fn max_scroll(&self) -> f32 {
        (self.hits.len() as f32 * self.row_h - self.viewport_h).max(0.0)
    }

    /// 選んでいる行に対して行う。
    fn run(&mut self, action: MenuAction) -> Vec<SearchEffect> {
        let Some(hit) = self.cursor.and_then(|ix| self.hits.get(ix)) else {
            return vec![];
        };
        let path = hit.path();
        if !hit.reachable && action != MenuAction::CopyPath {
            self.note = Some("応答を待っています…".into());
        }
        vec![match action {
            MenuAction::Reveal => SearchEffect::Reveal(path),
            MenuAction::CopyPath => SearchEffect::CopyPath(path),
            _ => SearchEffect::Open {
                path,
                is_dir: hit.entry.is_dir,
            },
        }]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ROW: f32 = 20.0;

    fn window() -> SearchWindow {
        let mut w = SearchWindow::new(Layout::default().cols, ROW);
        assert_eq!(w.update(SearchMsg::ViewportChanged(ROW * 5.0)), []);
        w
    }

    fn hit(name: &str, rank: u32) -> Hit {
        Hit::new(name.into(), false, "C:\\d".into(), true, rank)
    }

    fn found(names: &[&str]) -> Found {
        let hits = names.iter().zip(1..).map(|(n, rank)| hit(n, rank));
        Found {
            hits: hits.collect(),
            total: names.len() as u64,
            note: "台帳は最新".into(),
        }
    }

    /// `text` を打って結果が届いたところまで進める。戻り値はサイズなどの問い合わせ。
    fn search(w: &mut SearchWindow, text: &str, found: Found) -> Vec<SearchEffect> {
        w.update(SearchMsg::Input(text.into()));
        let fx = w.update(SearchMsg::Enter { ctrl: false });
        let [SearchEffect::Search { seq, .. }] = fx[..] else {
            panic!("{fx:?}");
        };
        let result = Ok(found);
        w.update(SearchMsg::Found { seq, result })
    }

    fn names(w: &SearchWindow) -> Vec<&str> {
        w.hits.iter().map(|h| &*h.entry.name).collect()
    }

    fn opened(fx: &[SearchEffect]) -> Option<String> {
        fx.iter().find_map(|e| match e {
            SearchEffect::Open { path, .. } => Some(path.to_string_lossy().into_owned()),
            _ => None,
        })
    }

    #[test]
    fn typing_waits_and_then_searches_once() {
        let mut w = window();
        let fx = w.update(SearchMsg::Input("re".into()));
        let [SearchEffect::Cancel, SearchEffect::Wait(first)] = fx[..] else {
            panic!("{fx:?}");
        };
        let fx = w.update(SearchMsg::Input(" rep ".into()));
        let [SearchEffect::Cancel, SearchEffect::Wait(second)] = fx[..] else {
            panic!("{fx:?}");
        };
        assert_eq!(w.update(SearchMsg::Waited(first)), [], "打ち直した");
        let fx = w.update(SearchMsg::Waited(second));
        let [SearchEffect::Search { seq, text }] = &fx[..] else {
            panic!("{fx:?}");
        };
        assert_eq!(text, "rep");
        assert_eq!(w.status(), "検索中…");

        // 前後の空白だけの違いでは探し直さない
        let seq = *seq;
        assert_eq!(w.update(SearchMsg::Input("rep".into())), []);
        let result = Ok(found(&["report"]));
        w.update(SearchMsg::Found { seq, result });
        assert_eq!(names(&w), ["report"]);
    }

    fn open_star(w: &mut SearchWindow, saved: &[&str]) {
        let saved = saved.iter().map(|s| s.to_string()).collect();
        assert_eq!(w.update(SearchMsg::OpenSaved(saved)), []);
        assert_eq!(w.menu.as_ref().expect("メニューが出る").at, None);
    }

    #[test]
    fn a_saved_search_is_searched_at_once() {
        let mut w = window();
        w.update(SearchMsg::Input("old".into()));
        open_star(&mut w, &["*.psd", r"E:\temp"]);
        let fx = w.update(SearchMsg::MenuClicked(2));
        let [SearchEffect::Cancel, SearchEffect::Search { text, .. }] = &fx[..] else {
            panic!("{fx:?}");
        };
        assert_eq!(text, r"E:\temp");
        // 続けて打った言葉がつながらないよう、空白を足しておく
        assert_eq!(w.text, r"E:\temp ");
        assert!(w.menu.is_none());

        // もう探してある言葉なら、結果をそのまま使う
        let mut w = window();
        search(&mut w, "*.psd", found(&["a.psd"]));
        open_star(&mut w, &["*.psd"]);
        assert_eq!(w.update(SearchMsg::MenuClicked(1)), []);
        assert_eq!(names(&w), ["a.psd"]);
    }

    #[test]
    fn the_star_menu_saves_and_forgets() {
        let click = |text: &str| {
            let mut w = window();
            w.update(SearchMsg::Input(text.into()));
            open_star(&mut w, &["*.psd"]);
            let fx = w.update(SearchMsg::MenuClicked(0));
            assert_eq!(w.text, text);
            (fx, w.menu.is_some())
        };
        let keep = |text: &str, on| {
            let text = text.into();
            (vec![SearchEffect::Keep { text, on }], false)
        };
        assert_eq!(click("報告"), keep("報告", true));
        assert_eq!(click("*.psd"), keep("*.psd", false));
        assert_eq!(click(""), (vec![], true), "選べない項目では閉じない");
    }

    #[test]
    fn results_do_not_close_the_star_menu() {
        let mut w = window();
        w.update(SearchMsg::Input("a".into()));
        let fx = w.update(SearchMsg::Enter { ctrl: false });
        let [SearchEffect::Search { seq, .. }] = fx[..] else {
            panic!("{fx:?}");
        };
        open_star(&mut w, &["b"]);
        let result = Ok(found(&["a1"]));
        w.update(SearchMsg::Found { seq, result });
        assert_eq!(names(&w), ["a1"]);
        assert!(w.menu.is_some());
    }

    #[test]
    fn answers_for_older_words_are_dropped() {
        let mut w = window();
        search(&mut w, "a", found(&["a1", "a2"]));
        let old = w.seq;
        w.update(SearchMsg::Input("ab".into()));
        assert_eq!(names(&w), ["a1", "a2"], "次の結果が出るまで残す");
        assert_eq!(w.status(), "検索中…");
        let result = Ok(found(&["zzz"]));
        w.update(SearchMsg::Found { seq: old, result });
        assert_eq!(names(&w), ["a1", "a2"]);
    }

    #[test]
    fn clearing_the_words_clears_the_list() {
        let mut w = window();
        search(&mut w, "a", found(&["a1"]));
        let fx = w.update(SearchMsg::Input("  ".into()));
        assert_eq!(fx, [SearchEffect::Cancel]);
        assert!(w.hits.is_empty());
        assert_eq!(w.status(), "");
        assert_eq!(w.update(SearchMsg::Enter { ctrl: false }), []);
    }

    #[test]
    fn status_tells_the_count_and_how_old_the_ledger_is() {
        let mut w = window();
        let many = Found {
            total: 6034,
            ..found(&["a", "b"])
        };
        search(&mut w, "a", many);
        assert_eq!(w.status(), "6,034 件中 2 件を表示 ・ 台帳は最新");
        search(&mut w, "b", found(&["a", "b"]));
        assert_eq!(w.status(), "2 件 ・ 台帳は最新");

        w.update(SearchMsg::Input("c".into()));
        let seq = w.seq;
        let result = Err("台帳が見つかりません".into());
        w.update(SearchMsg::Waited(seq));
        let seq = w.seq;
        w.update(SearchMsg::Found { seq, result });
        assert_eq!(w.status(), "台帳が見つかりません");
        assert!(w.hits.is_empty(), "前の結果を残すと、今の結果に見える");
    }

    #[test]
    fn enter_selects_the_first_row_and_then_opens_it() {
        let mut w = window();
        search(&mut w, "a", found(&["a1", "a2"]));
        assert_eq!(opened(&w.update(SearchMsg::Enter { ctrl: false })), None);
        assert_eq!(w.cursor, Some(0));
        let fx = w.update(SearchMsg::Enter { ctrl: false });
        assert_eq!(opened(&fx).as_deref(), Some("C:\\d\\a1"));
        let fx = w.update(SearchMsg::Enter { ctrl: true });
        assert_eq!(fx, [SearchEffect::Reveal("C:\\d\\a1".into())]);
        let fx = w.update(SearchMsg::Activate(1));
        assert_eq!(opened(&fx).as_deref(), Some("C:\\d\\a2"));
    }

    /// 打ち直した直後の Enter で、前の言葉の結果を開いてしまわない。
    #[test]
    fn enter_never_opens_a_result_of_the_previous_words() {
        let mut w = window();
        search(&mut w, "a", found(&["a1"]));
        w.update(SearchMsg::Select(0));
        w.update(SearchMsg::Input("b".into()));
        let waiting = w.seq;
        let fx = w.update(SearchMsg::Enter { ctrl: false });
        assert!(
            matches!(&fx[..], [SearchEffect::Search { text, .. }] if text == "b"),
            "待たずに探し始める: {fx:?}"
        );
        assert_eq!(
            w.update(SearchMsg::Enter { ctrl: false }),
            [],
            "探している間"
        );
        assert_eq!(w.update(SearchMsg::Waited(waiting)), [], "2 回は探さない");
    }

    #[test]
    fn keys_move_the_row_and_scroll_to_it() {
        let mut w = window();
        let list: Vec<String> = (0..20).map(|i| format!("f{i:02}")).collect();
        let list: Vec<&str> = list.iter().map(String::as_str).collect();
        search(&mut w, "f", found(&list));
        let mut go = |key| {
            w.update(SearchMsg::Nav(key));
            assert_eq!(w.selected, w.cursor.into_iter().collect());
            (w.cursor.unwrap(), w.scroll_offset)
        };
        assert_eq!(go(NavKey::Down), (0, 0.0));
        assert_eq!(go(NavKey::Down), (1, 0.0));
        assert_eq!(go(NavKey::PageDown), (6, 2.0 * ROW), "5 行見えている");
        assert_eq!(go(NavKey::End), (19, 15.0 * ROW));
        assert_eq!(go(NavKey::Down), (19, 15.0 * ROW));
        assert_eq!(go(NavKey::PageUp), (14, 14.0 * ROW));
        assert_eq!(go(NavKey::Home), (0, 0.0));
        assert_eq!(go(NavKey::Up), (0, 0.0));
    }

    fn asked(fx: &[SearchEffect]) -> Vec<u32> {
        let ids = fx.iter().flat_map(|e| match e {
            SearchEffect::ReadDetails(items) => items.iter().map(|i| i.0).collect(),
            _ => vec![],
        });
        ids.collect()
    }

    #[test]
    fn details_are_read_only_for_rows_on_screen() {
        let mut w = window();
        let list: Vec<String> = (0..20).map(|i| format!("f{i:02}")).collect();
        let list: Vec<&str> = list.iter().map(String::as_str).collect();
        let mut many = found(&list);
        many.hits[1].reachable = false;
        let fx = search(&mut w, "f", many);
        assert_eq!(asked(&fx), [0, 2, 3, 4, 5], "つながらない場所は調べない");
        let fx = w.update(SearchMsg::Scrolled(2.0 * ROW));
        assert_eq!(asked(&fx), [6, 7], "もう聞いた行は聞かない");

        let known = Details {
            size: 2048,
            modified: 1_700_000_000,
        };
        let details = vec![(2, Some(known)), (3, None)];
        w.update(SearchMsg::Details(details));
        assert_eq!(&*w.hits[2].entry.size_text, "2.0 KB");
        assert!(!w.hits[2].entry.modified_text.is_empty());
        assert_eq!(&*w.hits[3].entry.size_text, "", "無くなっていた");
    }

    /// 前の結果について聞いた返事が、次の結果の行に入らない。
    #[test]
    fn late_details_do_not_reach_the_next_result() {
        let mut w = window();
        let before = asked(&search(&mut w, "a", found(&["a1"])));
        search(&mut w, "b", found(&["b1"]));
        let known = Details {
            size: 1,
            modified: 1,
        };
        w.update(SearchMsg::Details(vec![(before[0], Some(known))]));
        assert_eq!(&*w.hits[0].entry.size_text, "");
    }

    #[test]
    fn opening_from_a_place_that_may_not_answer_says_so() {
        let mut w = window();
        let mut f = found(&["a1"]);
        f.hits[0].reachable = false;
        search(&mut w, "a", f);
        assert!(opened(&w.update(SearchMsg::Activate(0))).is_some());
        assert_eq!(w.status(), "応答を待っています…");
        w.update(SearchMsg::Note(None));
        assert_eq!(w.status(), "1 件 ・ 台帳は最新");
    }

    #[test]
    fn sorting_by_size_reads_everything_first() {
        let mut w = window();
        let list: Vec<String> = (0..20).map(|i| format!("f{i:02}")).collect();
        let list: Vec<&str> = list.iter().map(String::as_str).collect();
        let mut fx = search(&mut w, "f", found(&list));
        w.update(SearchMsg::Select(3));
        fx.extend(w.update(SearchMsg::HeaderClicked(Column::Size)));
        let mut ids = asked(&fx);
        ids.sort();
        assert_eq!(ids, (0..20).collect::<Vec<_>>());

        let size = |id: u32| Details {
            size: 100 - id as u64,
            modified: 1,
        };
        let details = ids.iter().map(|&id| (id, Some(size(id)))).collect();
        w.update(SearchMsg::Details(details));
        assert_eq!(names(&w)[..2], ["f19", "f18"], "小さい順");
        assert_eq!(names(&w)[w.cursor.unwrap()], "f03", "選んだ行は追いかける");
        w.update(SearchMsg::HeaderClicked(Column::Size));
        assert_eq!(names(&w)[..2], ["f00", "f01"], "もう一度押すと逆順");
    }

    #[test]
    fn sorting_by_folder_groups_the_same_place() {
        let mut w = window();
        let mut f = found(&["a", "b", "c"]);
        f.hits[0].folder = "D:\\y".into();
        f.hits[1].folder = "C:\\x".into();
        f.hits[2].folder = "c:\\X".into();
        search(&mut w, "x", f);
        w.update(SearchMsg::HeaderClicked(Column::Folder));
        assert_eq!(names(&w), ["b", "c", "a"]);
        // 並べ方は、次の検索でも続く
        let mut f = found(&["d", "e"]);
        f.hits[0].folder = "E:\\".into();
        search(&mut w, "y", f);
        assert_eq!(names(&w), ["e", "d"]);
    }

    #[test]
    fn the_menu_acts_on_the_row_under_it() {
        let mut w = window();
        search(&mut w, "a", found(&["a1", "a2"]));
        let mut pick = |ix| {
            w.update(SearchMsg::OpenMenu {
                ix: 1,
                at: (3.0, 4.0),
            });
            let menu = w.menu.as_ref().unwrap();
            assert_eq!(menu.items.len(), 3);
            assert_eq!(w.cursor, Some(1));
            let fx = w.update(SearchMsg::MenuClicked(ix));
            assert!(w.menu.is_none());
            fx
        };
        let path = || PathBuf::from("C:\\d\\a2");
        let (is_dir, open) = (false, path());
        assert_eq!(pick(0), [SearchEffect::Open { path: open, is_dir }]);
        assert_eq!(pick(1), [SearchEffect::Reveal(path())]);
        assert_eq!(pick(2), [SearchEffect::CopyPath(path())]);

        // 打ち始めたら閉じる (続きの空白だけでも)
        let at = (3.0, 4.0);
        w.update(SearchMsg::OpenMenu { ix: 1, at });
        w.update(SearchMsg::Input("a ".into()));
        assert!(w.menu.is_none());
    }

    /// 一覧は世代と行番号でダブルクリックを見分ける。1 回目と 2 回目の間に並びが
    /// 変わったら、別のファイルを開かないよう世代も変える。
    #[test]
    fn a_new_order_is_a_new_generation() {
        let mut w = window();
        w.update(SearchMsg::HeaderClicked(Column::Size));
        search(&mut w, "a", found(&["a1", "a2"]));
        let size = |size| Some(Details { size, modified: 0 });
        let ids: Vec<u32> = w.hits.iter().map(|h| h.id).collect();
        let before = w.generation();
        w.update(SearchMsg::Select(0));
        w.update(SearchMsg::Scrolled(0.0));
        assert_eq!(w.generation(), before);
        w.update(SearchMsg::Details(vec![
            (ids[0], size(9)),
            (ids[1], size(1)),
        ]));
        assert_eq!(w.hits[0].id, ids[1]);
        assert_ne!(w.generation(), before);
    }

    #[test]
    fn a_note_stays_until_the_next_action() {
        let mut w = window();
        search(&mut w, "a", found(&["a1"]));
        w.update(SearchMsg::Note(Some("見つかりません".into())));
        w.update(SearchMsg::Scrolled(0.0));
        assert_eq!(w.status(), "見つかりません");
        w.update(SearchMsg::Nav(NavKey::Down));
        assert_eq!(w.status(), "1 件 ・ 台帳は最新");
    }

    #[test]
    fn columns_are_resized_by_name() {
        let mut w = window();
        for (col, width) in [(Column::Folder, 900.0), (Column::Modified, 1.0)] {
            w.update(SearchMsg::ColResized { col, width });
        }
        assert_eq!(w.cols, [900.0, 90.0, COL_W_MIN]);
    }
}

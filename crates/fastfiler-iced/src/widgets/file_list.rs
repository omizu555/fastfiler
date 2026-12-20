//! FileList — 可視範囲だけを直描きする仮想リスト (計画書 §6、GPUI uniform_list の代替)。
//!
//! 設計:
//! - 行を子ウィジェットにしない。可視行だけを `draw` で直接描画する
//!   (Phase 0 S-2 スパイクで 10 万行 60fps を実証済み)。
//! - 状態 (entries / 選択 / ソート / 列幅 / スクロール) は core の `PaneState` が所有し、
//!   本ウィジェットは**借用して描くだけ**。入力は `ListEvent` として publish し、
//!   解釈 (選択・活性化・ナビゲーション) は core の update に任せる。
//! - 列構成: 名前 (残り幅を吸収) と、その右の 3 列 (ペイン: 更新日時 | サイズ | 種類、
//!   検索の窓: フォルダ | サイズ | 更新日時)。仕切りは各列の**左端**にあり、
//!   右端基準で幅を逆算する (GPUI 版 pane.rs on_col_handle_drag と同一)。

use std::collections::HashMap;
use std::time::{Duration, Instant};

use fastfiler_core::model::{Column, Entry, SortState};
use fastfiler_core::search_window::{self, Hit, SearchWindow};
use iced::advanced::image::Renderer as _;
use iced::advanced::layout::{self, Layout};
use iced::advanced::renderer::Quad;
use iced::advanced::text::{
    Alignment as TextAlignment, LineHeight, Renderer as _, Shaping, Text, Wrapping,
};
use iced::advanced::widget::{tree, Tree, Widget};
use iced::advanced::{Clipboard, Shell};
use iced::alignment::Vertical;
use iced::mouse;
use iced::widget::image;

use super::scrollbar::{ScrollbarState, Spec};
use iced::{Border, Color, Element, Event, Length, Pixels, Point, Rectangle, Shadow, Size, Theme};

/// ヘッダ行の高さ。
pub const HEADER_H: f32 = 26.0;
/// アイコン描画サイズ。
const ICON: f32 = 16.0;
/// 列仕切りのつかみ判定幅 (±px)。
const GRIP: f32 = 4.0;
/// ダブルクリック判定間隔。
const DOUBLE_CLICK: Duration = Duration::from_millis(500);
/// 列間ギャップ (GPUI 版 gap_2 相当)。
const GAP: f32 = 8.0;
/// 右端パディング。
const PAD_R: f32 = 8.0;
/// 左パディング。
const PAD_L: f32 = 8.0;
/// スクロールバーのつかみ判定幅 (描画は 6px だが、つかみやすいよう広めに取る)。
const SB_HIT_W: f32 = 12.0;

/// FileList が発行するイベント。解釈は core (update_pane) が行う。
#[derive(Debug, Clone)]
pub enum ListEvent {
    RowPressed {
        ix: usize,
        ctrl: bool,
        shift: bool,
    },
    /// 左ボタンをドラッグに至らず行の上で離した (押下時に保留した
    /// 単一選択への確定用 — core の pending_click を参照)。
    RowReleased {
        ix: usize,
    },
    RowDoubleClicked {
        ix: usize,
    },
    BlankPressed,
    HeaderClicked(Column),
    ColResized {
        col: Column,
        width: f32,
    },
    Scrolled(f32),
    ViewportChanged {
        height: f32,
    },
    /// 右クリック (行 / 背景)。pos はウィンドウ座標 (メニュー表示位置)。
    RowRightClicked {
        ix: usize,
        x: f32,
        y: f32,
    },
    /// 右ボタン押下 (選択追従用 — 押下の瞬間に選択を合わせる)。
    RowRightPressed {
        ix: usize,
    },
    BlankRightClicked {
        x: f32,
        y: f32,
    },
    // ---- 内部 D&D (F-601/F-605) ----
    /// 行ドラッグ開始 (閾値超)。
    DragStarted {
        ix: usize,
        right_button: bool,
    },
    /// ドラッグ中のホバー (このペイン上。row = カーソル下の行)。
    DragHover {
        row: Option<usize>,
    },
    /// このペインへのドロップ。pos はメニュー表示用ウィンドウ座標。
    DragDropped {
        row: Option<usize>,
        x: f32,
        y: f32,
    },
    /// 行ドラッグ中にカーソルがウィンドウ外へ出た (外部への OLE 送信起点 — F-603)。
    DragExitedWindow,
    /// ラバーバンド (空白からの左ドラッグ) の範囲選択 (a..=b、エクスプローラ準拠)。
    BandSelect {
        a: usize,
        b: usize,
    },
}

/// ウィジェット内部状態 (フレーム間で保持したい非・アプリ状態のみ)。
#[derive(Default)]
struct State {
    /// (時刻, 行, 一覧の世代)。世代が変わったクリックはダブルクリックにしない
    /// (別フォルダへ移動した直後の同座標クリックが誤爆する事故の防止)。
    last_click: Option<(Instant, usize, u64)>,
    /// ドラッグ中の列仕切り。
    dragging: Option<Column>,
    /// 行の押下 (D&D 開始判定)。(開始位置, 行, 右ボタンか)。
    row_pressed: Option<(Point, usize, bool)>,
    /// ラバーバンド選択 (空白からの左ドラッグ): (開始, 現在) 位置。
    band: Option<(Point, Point)>,
    /// 直近で通知したバンド範囲 (変化時のみ publish)。
    last_band: Option<(usize, usize)>,
    /// このペイン発の行ドラッグが進行中か (DragStarted 発行済み)。
    row_dragging: bool,
    /// 直近で通知したドラッグホバー行 (変化時のみ publish — DragHover の dedupe)。
    last_hover: Option<Option<usize>>,

    /// スクロールバーの入力状態 (つまみドラッグ / ページ送り / ホバー)。
    sb: ScrollbarState,

    /// 通知済みのビューポート高 (変化時のみ publish)。
    notified_h: f32,
}

/// 行の供給元。
#[derive(Clone, Copy)]
enum Rows<'a> {
    Entries(&'a [Entry]),
    /// 検索の窓の結果 (フォルダも持つ)。
    Hits(&'a [Hit]),
}

impl<'a> Rows<'a> {
    fn len(&self) -> usize {
        match self {
            Rows::Entries(e) => e.len(),
            Rows::Hits(h) => h.len(),
        }
    }

    fn entry(&self, ix: usize) -> &'a Entry {
        match self {
            Rows::Entries(e) => &e[ix],
            Rows::Hits(h) => &h[ix].entry,
        }
    }

    fn cell(&self, ix: usize, col: Column) -> &'a str {
        let e = self.entry(ix);
        match (col, self) {
            (Column::Name, _) => &e.name,
            (Column::Modified, _) => &e.modified_text,
            (Column::Size, _) => &e.size_text,
            (Column::Type, _) => &e.kind_text,
            (Column::Folder, Rows::Hits(h)) => &h[ix].folder,
            (Column::Folder, Rows::Entries(_)) => "",
        }
    }
}

fn header_label(col: Column) -> &'static str {
    match col {
        Column::Name => "名前",
        Column::Folder => "フォルダ",
        Column::Modified => "更新日時",
        Column::Size => "サイズ",
        Column::Type => "種類",
    }
}

pub struct FileList<'a, Message> {
    rows: Rows<'a>,
    /// 名前の右に並ぶ列と、その幅。
    columns: [Column; 3],
    col_widths: [f32; 3],
    icons: &'a HashMap<String, image::Handle>,
    cursor: Option<usize>,
    selected: &'a std::collections::BTreeSet<usize>,
    sort: SortState,
    offset: f32,
    row_h: f32,
    /// 一覧の世代 (pane.load_gen)。ダブルクリック判定の同一性に使う。
    list_gen: u64,
    /// アプリ全体で内部 D&D が進行中か (ドロップ受け入れモード)。
    drag_active: bool,
    /// ドロップ先ハイライト行 (core drag.over から)。
    drop_highlight: Option<usize>,
    /// 空白からのドラッグで範囲選択できるか。
    band_select: bool,
    on_event: Box<dyn Fn(ListEvent) -> Message + 'a>,
}

impl<'a, Message> FileList<'a, Message> {
    pub fn new(
        pane: &'a fastfiler_core::PaneState,
        icons: &'a HashMap<String, image::Handle>,
        on_event: impl Fn(ListEvent) -> Message + 'a,
    ) -> Self {
        Self {
            rows: Rows::Entries(&pane.entries),
            columns: [Column::Modified, Column::Size, Column::Type],
            icons,
            cursor: pane.cursor,
            selected: &pane.selected,
            sort: pane.sort,
            col_widths: pane.col_widths,
            offset: pane.scroll_offset,
            row_h: pane.row_h,
            list_gen: pane.load_gen,
            drag_active: false,
            drop_highlight: None,
            band_select: true,
            on_event: Box::new(on_event),
        }
    }

    /// 検索の窓の一覧 (1 行ずつ選ぶ。フォルダの列がある)。
    pub fn search_results(
        window: &'a SearchWindow,
        icons: &'a HashMap<String, image::Handle>,
        on_event: impl Fn(ListEvent) -> Message + 'a,
    ) -> Self {
        Self {
            rows: Rows::Hits(&window.hits),
            columns: search_window::COLUMNS,
            icons,
            cursor: window.cursor,
            selected: &window.selected,
            sort: window.sort,
            col_widths: window.cols,
            offset: window.scroll_offset,
            row_h: window.row_h,
            list_gen: window.generation(),
            drag_active: false,
            drop_highlight: None,
            band_select: false,
            on_event: Box::new(on_event),
        }
    }

    /// 内部 D&D の受け入れモード (ドラッグ中のみ true。ハイライト行は core から)。
    pub fn drag_context(mut self, active: bool, highlight: Option<usize>) -> Self {
        self.drag_active = active;
        self.drop_highlight = highlight;
        self
    }

    /// 検索結果リスト表示 (F-701): entries を差し替える。
    /// 世代も切り替えてダブルクリック判定の取り違えを防ぐ。
    pub fn entries_override(mut self, entries: &'a [Entry], generation: u64) -> Self {
        self.rows = Rows::Entries(entries);
        self.list_gen = generation;
        self
    }

    fn max_offset(&self, list_h: f32) -> f32 {
        (self.rows.len() as f32 * self.row_h - list_h).max(0.0)
    }

    /// 一覧領域右端の縦スクロールバー。
    fn scroll_spec(&self, list: Rectangle) -> Spec {
        Spec {
            area: list,
            content_h: self.rows.len() as f32 * self.row_h,
            offset: self.offset,
            min_thumb: 24.0,
            hit_w: SB_HIT_W,
        }
    }

    /// 各列の x 座標 (左端)。戻り値: [名前, 右の 3 列] と右端。
    ///
    /// 通常は右端基準 (GPUI 版と同じ)。ウィンドウが狭く名前列が潰れる場合は
    /// 名前列の最小幅を確保して右へ押し出す (はみ出しは clip される)。
    /// これをしないと名前が非表示になり、ヘッダクリックも誤判定になる。
    fn col_x(&self, bounds: &Rectangle) -> ([f32; 4], f32) {
        const NAME_MIN: f32 = 80.0;
        let right = bounds.x + bounds.width - PAD_R;
        let name_x = bounds.x + PAD_L;
        let [w1, w2, w3] = self.col_widths;
        let x1 = (right - w3 - GAP - w2 - GAP - w1).max(name_x + NAME_MIN + GAP);
        let x2 = x1 + w1 + GAP;
        let x3 = x2 + w2 + GAP;
        ([name_x, x1, x2, x3], right)
    }

    /// ヘッダ上の x 座標から仕切り (列) を判定。仕切りは各列の左端。
    fn grip_at(&self, bounds: &Rectangle, x: f32) -> Option<Column> {
        let (xs, _) = self.col_x(bounds);
        let near = xs[1..].iter().position(|left| (x - left).abs() <= GRIP)?;
        Some(self.columns[near])
    }

    /// ヘッダ上の x 座標からクリック対象の列を判定。
    fn header_col_at(&self, bounds: &Rectangle, x: f32) -> Column {
        let (xs, _) = self.col_x(bounds);
        match xs[1..].iter().rposition(|left| x >= *left) {
            Some(i) => self.columns[i],
            None => Column::Name,
        }
    }

    /// ドラッグ中の仕切り位置 x から新しい列幅を逆算 (GPUI 版と同一の右端基準)。
    fn resize_width(&self, bounds: &Rectangle, col: Column, x: f32) -> f32 {
        let right = bounds.x + bounds.width - PAD_R;
        let i = self.columns.iter().position(|c| *c == col).unwrap_or(2);
        let after: f32 = self.col_widths[i + 1..].iter().map(|w| w + GAP).sum();
        right - after - x
    }

    fn list_bounds(&self, bounds: Rectangle) -> Rectangle {
        Rectangle {
            y: bounds.y + HEADER_H,
            height: (bounds.height - HEADER_H).max(0.0),
            ..bounds
        }
    }

    fn row_at(&self, list: &Rectangle, pos: Point) -> Option<usize> {
        if pos.y < list.y {
            return None;
        }
        // draw と同じクランプ後の offset でヒットテストする (生値を使うと
        // リスト切替等で offset が範囲外のとき、見えている行と別の行に当たる)
        let offset = self.offset.clamp(0.0, self.max_offset(list.height));
        let ix = ((pos.y - list.y + offset) / self.row_h) as usize;
        (ix < self.rows.len()).then_some(ix)
    }
}

impl<Message> Widget<Message, Theme, iced::Renderer> for FileList<'_, Message> {
    fn size(&self) -> Size<Length> {
        Size::new(Length::Fill, Length::Fill)
    }

    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<State>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(State::default())
    }

    fn layout(
        &mut self,
        _tree: &mut Tree,
        _renderer: &iced::Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        layout::Node::new(limits.max())
    }

    fn update(
        &mut self,
        tree: &mut Tree,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        _renderer: &iced::Renderer,
        _clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        _viewport: &Rectangle,
    ) {
        let state = tree.state.downcast_mut::<State>();
        let bounds = layout.bounds();
        let list = self.list_bounds(bounds);

        // ドラッグ非アクティブ時はホバー dedupe を初期化 (次のドラッグの
        // 初回ホバーを確実に publish する)
        if !self.drag_active {
            state.last_hover = None;
        }

        // ビューポート高の変化を core へ (PageUp/Dn・ensure_visible 用)
        if (list.height - state.notified_h).abs() > 0.5 {
            state.notified_h = list.height;
            shell.publish((self.on_event)(ListEvent::ViewportChanged {
                height: list.height,
            }));
        }

        // スクロールバーが消費した入力は行・バンド等に渡さない
        let spec = self.scroll_spec(list);
        let on_event = &self.on_event;
        if state.sb.update(&spec, event, cursor, shell, |o| {
            on_event(ListEvent::Scrolled(o))
        }) {
            return;
        }

        match event {
            Event::Mouse(mouse::Event::WheelScrolled { delta })
                if cursor.position_over(bounds).is_some() =>
            {
                let dy = super::wheel_dy(delta, self.row_h);
                let new = (self.offset + dy).clamp(0.0, self.max_offset(list.height));
                if (new - self.offset).abs() > f32::EPSILON {
                    shell.publish((self.on_event)(ListEvent::Scrolled(new)));
                }
                shell.capture_event();
            }
            Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) => {
                let Some(pos) = cursor.position_over(bounds) else {
                    return;
                };
                if pos.y < bounds.y + HEADER_H {
                    // ヘッダ: 仕切り優先、外れたらソートクリック
                    if let Some(col) = self.grip_at(&bounds, pos.x) {
                        state.dragging = Some(col);
                    } else {
                        shell.publish((self.on_event)(ListEvent::HeaderClicked(
                            self.header_col_at(&bounds, pos.x),
                        )));
                    }
                    shell.capture_event();
                    return;
                }
                match self.row_at(&list, pos) {
                    Some(ix) => {
                        let now = Instant::now();
                        let double = matches!(
                            state.last_click,
                            Some((t, last_ix, g))
                                if last_ix == ix && g == self.list_gen && now - t <= DOUBLE_CLICK
                        );
                        if double {
                            state.last_click = None;
                            shell.publish((self.on_event)(ListEvent::RowDoubleClicked { ix }));
                        } else {
                            state.last_click = Some((now, ix, self.list_gen));
                            state.row_pressed = cursor.position().map(|p| (p, ix, false));
                            // 修飾キーはイベントに含まれないため winit 経由の
                            // keyboard::Event::ModifiersChanged を App が保持して
                            // core へ渡す方式もあるが、iced 0.14 はカーソルイベントに
                            // modifiers を持たない。App 側で追跡した修飾キーを
                            // ListEvent へ焼き込むため、ここでは押下だけ通知する。
                            shell.publish((self.on_event)(ListEvent::RowPressed {
                                ix,
                                ctrl: false,
                                shift: false,
                            }));
                        }
                    }
                    None => {
                        // 空白: 選択解除 + ラバーバンド選択の開始 (エクスプローラ準拠)
                        state.band = self.band_select.then_some((pos, pos));
                        state.last_band = None;
                        shell.publish((self.on_event)(ListEvent::BlankPressed));
                    }
                }
                shell.capture_event();
            }
            Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Right)) => {
                let Some(pos) = cursor.position_over(bounds) else {
                    return;
                };
                if pos.y >= bounds.y + HEADER_H {
                    // メニューは Released で出す (右ボタンドラッグと区別するため —
                    // 閾値を超えたらドラッグ、超えなければメニュー)
                    match self.row_at(&list, pos) {
                        // 左ドラッグ進行中の右押下は無視 (ボタン種別の取り違え防止)
                        Some(_) if state.row_pressed.is_some() => {}
                        Some(ix) => {
                            state.row_pressed = Some((pos, ix, true));
                            // 押下の瞬間に選択を追従 (右ドラッグの対象を見えるように)
                            shell.publish((self.on_event)(ListEvent::RowRightPressed { ix }));
                        }
                        None => shell.publish((self.on_event)(ListEvent::BlankRightClicked {
                            x: pos.x,
                            y: pos.y,
                        })),
                    }
                    shell.capture_event();
                }
            }
            Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Right))
                if state.row_pressed.is_some() || self.drag_active =>
            {
                // 発生元ペインでの「ドラッグに至らない右クリック」= メニュー。
                // (drag_active 中は全ペインが Released を受けるため、メニュー判定は
                //  押下を記録した発生元かつ非ドラッグ時のみ)
                if let Some((pos, ix, true)) = state.row_pressed.take() {
                    if !state.row_dragging && !self.drag_active {
                        shell.publish((self.on_event)(ListEvent::RowRightClicked {
                            ix,
                            x: pos.x,
                            y: pos.y,
                        }));
                        shell.capture_event();
                        return;
                    }
                }
                // 右ボタンドラッグのドロップ: 左と同じく「アプリ全体のドラッグ状態」で
                // 判定する — 発生元の state だけ見ると分割相手のペインで離したとき
                // 誰も反応しない (実機報告「分割時の右ドラッグ無反応」の原因)
                let was_dragging = state.row_dragging;
                state.row_dragging = false;
                if self.drag_active || was_dragging {
                    if let Some(now) = cursor.position() {
                        if cursor.position_over(bounds).is_some() {
                            let row = self.row_at(&list, now);
                            shell.publish((self.on_event)(ListEvent::DragDropped {
                                row,
                                x: now.x,
                                y: now.y,
                            }));
                            shell.capture_event();
                        }
                    }
                }
            }
            Event::Mouse(mouse::Event::CursorMoved { .. })
                if state.row_pressed.is_some() || self.drag_active =>
            {
                if let (Some((start, ix, right)), Some(now)) =
                    (state.row_pressed, cursor.position())
                {
                    if !state.row_dragging && now.distance(start) > super::DRAG_THRESHOLD {
                        state.row_dragging = true;
                        shell.publish((self.on_event)(ListEvent::DragStarted {
                            ix,
                            right_button: right,
                        }));
                    }
                }
                // ドラッグ受け入れモード: 自ペイン上のホバー行を通知。
                // 行が変わったときだけ publish する (last_band と同じ dedupe —
                // 毎マウスイベントで update+view 全再構築を起こさない)
                if self.drag_active {
                    if cursor.position_over(bounds).is_some() {
                        if let Some(pos) = cursor.position() {
                            let row = self.row_at(&list, pos);
                            if state.last_hover != Some(row) {
                                state.last_hover = Some(row);
                                shell.publish((self.on_event)(ListEvent::DragHover { row }));
                            }
                        }
                    } else {
                        // ペイン外へ出たらリセット — 再入時に必ず publish し直し、
                        // ハイライトの残留を防ぐ
                        state.last_hover = None;
                    }
                }
            }
            Event::Mouse(mouse::Event::CursorMoved { .. }) if state.band.is_some() => {
                if let (Some((start, _)), Some(now)) = (state.band, cursor.position()) {
                    state.band = Some((start, now));
                    // バンドの y 範囲に交差する行を選択 (詳細リストなので x は全幅扱い)
                    let (y0, y1) = (start.y.min(now.y), start.y.max(now.y));
                    let len = self.rows.len();
                    if len > 0 && y1 >= list.y {
                        let row_of = |y: f32| ((y - list.y + self.offset) / self.row_h).floor();
                        let a = row_of(y0).max(0.0) as usize;
                        let b_raw = row_of(y1);
                        if (a as f32) < len as f32 && b_raw >= 0.0 {
                            let b = (b_raw as usize).min(len - 1);
                            let a = a.min(len - 1);
                            if state.last_band != Some((a, b)) {
                                state.last_band = Some((a, b));
                                shell.publish((self.on_event)(ListEvent::BandSelect { a, b }));
                            }
                        }
                    }
                    shell.request_redraw();
                    shell.capture_event();
                }
            }
            Event::Mouse(mouse::Event::CursorLeft)
                if state.row_pressed.is_some()
                    || state.band.is_some()
                    || state.dragging.is_some() =>
            {
                // 閾値未満のままウィンドウ外へ出た場合も押下状態を破棄する
                // (外での Released は届かないため、残すと幽霊ドラッグが始まる)。
                // ラバーバンド・列リサイズも同様に破棄しないと、窓外で離した後の
                // マウス移動で選択範囲や列幅が勝手に動き続ける
                let was_dragging = state.row_dragging;
                state.row_dragging = false;
                state.row_pressed = None;
                state.dragging = None;
                if state.band.take().is_some() {
                    state.last_band = None;
                    shell.request_redraw(); // バンド矩形を消す
                }
                if was_dragging {
                    shell.publish((self.on_event)(ListEvent::DragExitedWindow));
                    shell.capture_event();
                }
            }
            Event::Mouse(mouse::Event::CursorMoved { .. }) if state.dragging.is_some() => {
                if let (Some(col), Some(pos)) = (state.dragging, cursor.position()) {
                    let width = self.resize_width(&bounds, col, pos.x);
                    shell.publish((self.on_event)(ListEvent::ColResized { col, width }));
                    shell.capture_event();
                }
            }
            // 左ボタンの Released は 1 か所で処理する。押下の起点は
            // ラバーバンド (空白) / 列仕切り / 行 の 3 種で相互排他
            Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)) => {
                if state.band.take().is_some() {
                    state.last_band = None;
                    shell.request_redraw();
                    shell.capture_event();
                } else if state.dragging.take().is_some() {
                    shell.capture_event();
                } else if state.row_pressed.is_some() || self.drag_active {
                    let pressed = state.row_pressed.take();
                    let was_dragging = state.row_dragging;
                    state.row_dragging = false;
                    if self.drag_active || was_dragging {
                        if let Some(pos) = cursor.position() {
                            if cursor.position_over(bounds).is_some() {
                                let row = self.row_at(&list, pos);
                                shell.publish((self.on_event)(ListEvent::DragDropped {
                                    row,
                                    x: pos.x,
                                    y: pos.y,
                                }));
                                shell.capture_event();
                            }
                        }
                    } else if let Some((_, ix, false)) = pressed {
                        // ドラッグに至らなかった左クリック: 押下時に保留した選択の
                        // 確定を core へ通知する
                        shell.publish((self.on_event)(ListEvent::RowReleased { ix }));
                        shell.capture_event();
                    }
                }
            }
            _ => {}
        }
    }

    fn mouse_interaction(
        &self,
        tree: &Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        _viewport: &Rectangle,
        _renderer: &iced::Renderer,
    ) -> mouse::Interaction {
        let state = tree.state.downcast_ref::<State>();
        if state.dragging.is_some() {
            return mouse::Interaction::ResizingHorizontally;
        }
        let bounds = layout.bounds();
        if let Some(pos) = cursor.position_over(bounds) {
            if pos.y < bounds.y + HEADER_H && self.grip_at(&bounds, pos.x).is_some() {
                return mouse::Interaction::ResizingHorizontally;
            }
        }
        mouse::Interaction::None
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut iced::Renderer,
        theme: &Theme,
        style: &iced::advanced::renderer::Style,
        layout: Layout<'_>,
        _cursor: mouse::Cursor,
        _viewport: &Rectangle,
    ) {
        use iced::advanced::Renderer as _;

        let state = tree.state.downcast_ref::<State>();
        let bounds = layout.bounds();
        let list = self.list_bounds(bounds);
        let palette = theme.extended_palette();
        let text_color = style.text_color;
        let dim = Color {
            a: 0.65,
            ..text_color
        };
        let ([name_x, x1, x2, x3], right) = self.col_x(&bounds);
        // 右の 3 列の (左端, 幅)
        let cols = [(x1, x2 - GAP - x1), (x2, x3 - GAP - x2), (x3, right - x3)];

        // レイアウト幅を実幅に制限 (ソフトウェアレンダラは clip 引数を
        // 完全なマスクとして使わないため、無限幅だと列外へ実際に描かれる)
        let cell = |content: String, size: f32, w: f32| Text {
            content,
            bounds: Size::new(w.max(0.0), self.row_h),
            size: Pixels(size),
            line_height: LineHeight::default(),
            font: crate::theme::ui_font(),
            align_x: TextAlignment::Left,
            align_y: Vertical::Center,
            shaping: Shaping::Advanced,
            wrapping: Wrapping::None,
        };
        // 列のクリップ矩形 (幅を列に制限して `…` 相当の切り落とし)。
        // widget 境界とも交差させ、最下行の部分表示がフッタへはみ出さないようにする
        // (start_layer によるクリップはテキストアトラスと干渉して文字化けするため
        //  使わない — 実機で 1 行目の文字化け・重なりを確認済み)
        let clip = move |x: f32, w: f32, y: f32, h: f32| {
            Rectangle {
                x,
                y,
                width: w.max(0.0),
                height: h,
            }
            .intersection(&bounds)
            .unwrap_or(Rectangle {
                x,
                y,
                width: 0.0,
                height: 0.0,
            })
        };

        // ---- ヘッダ ----
        renderer.fill_quad(
            Quad {
                bounds: Rectangle {
                    height: HEADER_H,
                    ..bounds
                },
                border: Border::default(),
                shadow: Shadow::default(),
                snap: true,
            },
            palette.background.weak.color,
        );
        let arrow = |col: Column| {
            if self.sort.col == col {
                if self.sort.asc {
                    " ▲"
                } else {
                    " ▼"
                }
            } else {
                ""
            }
        };
        let hy = bounds.y + HEADER_H / 2.0;
        let headers = [
            (name_x, x1 - GAP - name_x, Column::Name),
            (cols[0].0, cols[0].1, self.columns[0]),
            (cols[1].0, cols[1].1, self.columns[1]),
            (cols[2].0, cols[2].1, self.columns[2]),
        ];
        for (x, w, col) in headers {
            renderer.fill_text(
                cell(
                    super::ellipsize(&format!("{}{}", header_label(col), arrow(col)), w, 13.0),
                    13.0,
                    w,
                ),
                Point::new(x, hy),
                dim,
                clip(x, w, bounds.y, HEADER_H),
            );
        }
        // 仕切り線
        for x in [x1, x2, x3] {
            renderer.fill_quad(
                Quad {
                    bounds: Rectangle {
                        x: x - GAP / 2.0,
                        y: bounds.y + 4.0,
                        width: 1.0,
                        height: HEADER_H - 8.0,
                    },
                    border: Border::default(),
                    shadow: Shadow::default(),
                    snap: true,
                },
                palette.background.strong.color,
            );
        }

        // ---- 行 (可視範囲のみ) ----
        let offset = self.offset.clamp(0.0, self.max_offset(list.height));
        let first = (offset / self.row_h) as usize;
        let visible = (list.height / self.row_h).ceil() as usize + 1;
        let last = (first + visible).min(self.rows.len());

        for ix in first..last {
            let y = list.y + (ix as f32 * self.row_h - offset);
            // 完全に見えている行だけ文字とアイコンを描く (部分行は背景のみ —
            // ソフトウェアレンダラのはみ出しをレイアウト段階で断つ)
            let fully_visible = y >= list.y - 0.5 && y + self.row_h <= list.y + list.height + 0.5;
            let entry = self.rows.entry(ix);
            let is_sel = self.selected.contains(&ix);
            let is_cur = self.cursor == Some(ix);
            let is_drop = self.drop_highlight == Some(ix);

            // 選択=強 / カーソル=弱 / 縞 (GPUI 版の優先順位と同じ)
            let row_bg = if is_drop {
                Some(palette.success.weak.color)
            } else if is_sel {
                Some(if is_cur {
                    palette.primary.strong.color
                } else {
                    palette.primary.base.color
                })
            } else if is_cur {
                Some(palette.background.strong.color)
            } else if ix % 2 == 1 {
                Some(Color {
                    a: 0.03,
                    ..palette.background.base.text
                })
            } else {
                None
            };
            if let Some(bg) = row_bg {
                let row_rect = Rectangle {
                    x: list.x,
                    y,
                    width: list.width,
                    height: self.row_h,
                };
                if let Some(visible) = row_rect.intersection(&bounds) {
                    renderer.fill_quad(
                        Quad {
                            bounds: visible,
                            border: Border::default(),
                            shadow: Shadow::default(),
                            snap: true,
                        },
                        bg,
                    );
                }
            }
            let fg = if is_sel {
                palette.primary.base.text
            } else {
                text_color
            };
            let fg_dim = Color { a: 0.75, ..fg };
            let cy = y + self.row_h / 2.0;

            // アイコン (部分行はスキップ)
            if !fully_visible {
                continue;
            }
            if let Some(handle) = self.icons.get(entry.icon_key()) {
                renderer.draw_image(
                    iced::advanced::image::Image {
                        handle: handle.clone(),
                        filter_method: image::FilterMethod::Linear,
                        rotation: iced::Radians(0.0),
                        opacity: 1.0,
                        snap: true,
                        border_radius: 0.0.into(),
                    },
                    Rectangle {
                        x: name_x,
                        y: cy - ICON / 2.0,
                        width: ICON,
                        height: ICON,
                    },
                    list,
                );
            }
            let name_text_x = name_x + ICON + 6.0;
            let name_w = x1 - GAP - name_text_x;
            renderer.fill_text(
                cell(super::ellipsize(&entry.name, name_w, 14.0), 14.0, name_w),
                Point::new(name_text_x, cy),
                fg,
                clip(name_text_x, name_w, y, self.row_h),
            );
            for ((x, w), col) in cols.into_iter().zip(self.columns) {
                renderer.fill_text(
                    cell(super::ellipsize(self.rows.cell(ix, col), w, 13.0), 13.0, w),
                    Point::new(x, cy),
                    fg_dim,
                    clip(x, w, y, self.row_h),
                );
            }
        }

        // ---- ラバーバンド矩形 (空白からの左ドラッグ中) ----
        if let Some((a, b)) = state.band {
            let rect = Rectangle {
                x: a.x.min(b.x),
                y: a.y.min(b.y).max(list.y),
                width: (a.x - b.x).abs(),
                height: 0.0f32
                    .max(a.y.max(b.y).min(list.y + list.height) - a.y.min(b.y).max(list.y)),
            };
            if let Some(visible) = rect.intersection(&bounds) {
                renderer.fill_quad(
                    Quad {
                        bounds: visible,
                        border: Border {
                            color: palette.primary.base.color,
                            width: 1.0,
                            radius: 0.0.into(),
                        },
                        shadow: Shadow::default(),
                        snap: true,
                    },
                    Color {
                        a: 0.15,
                        ..palette.primary.base.color
                    },
                );
            }
        }

        // ---- スクロールバー ----
        state.sb.draw(
            &self.scroll_spec(list),
            renderer,
            6.0,
            2.0,
            Color {
                a: 0.35,
                ..palette.background.base.text
            },
        );
    }
}

impl<'a, Message: 'a> From<FileList<'a, Message>> for Element<'a, Message, Theme, iced::Renderer> {
    fn from(w: FileList<'a, Message>) -> Self {
        Element::new(w)
    }
}

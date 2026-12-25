//! 本体の窓の画面。

use std::path::{Path, PathBuf};

use fastfiler_core::app_model::AppModel;
use fastfiler_core::bsp::{PaneNode, SplitDir, PANE_MIN_PX};
use fastfiler_core::model::ModalKind;
use fastfiler_core::transfer::ConflictChoice;
use fastfiler_core::tree::TreeMsg;
use fastfiler_core::update_app::{AppMsg, TabMsg};
use fastfiler_core::{saved_searches, Overlay, PaneId, PaneMsg};
use iced::widget::{button, column, container, row, stack, text, text_editor, text_input};
use iced::{window, Element, Length, Size};

use super::input::{modal_editor_key_binding, modal_input_id, path_input_id, search_input_id};
use super::{App, Msg, MULTILINE_HINT, SEARCH_HINT};
use crate::settings_view::{self, SettingsMsg};
use crate::widgets::context_menu::{ContextMenu, MenuEvent};
use crate::widgets::drag_handle::DragHandle;
use crate::widgets::file_list::FileList;
use crate::widgets::tab_bar::{TabBar, TabBarEvent, TabItem};
use crate::widgets::tree_list::{TreeEvent, TreeList};

/// 省メモリ描画 (tiny-skia) で、窓の全体を描き直させるための背景の揺らし (窓ごと)。
///
/// 背景色を人間には識別不能な量 (1〜2×1e-5) だけ変える。compositor は「背景色が
/// 前フレームと同一のときだけ差分描画」するため、これで全画面パスに落ちる —
/// 差分描画の damage 取りこぼし (タブ切替/階層移動後の文字化け、フッタや
/// コンボボックスの残像) を根絶する。描画はイベント時にしか走らないので、
/// アイドル時のコストは増えない。
#[derive(Default)]
pub(super) struct Shake {
    tick: std::cell::Cell<u32>,
    /// 前に描いてから届いたものが、ほかの窓でのマウスの動きだけか (何も届いていなければ None)。
    only_elsewhere: std::cell::Cell<Option<bool>>,
}

impl Shake {
    pub(super) fn note(&self, elsewhere: bool) {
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

pub fn view(app: &App) -> Element<'_, Msg> {
    // 設定画面 (独立 view — F-1101)
    if app.show_settings {
        let search_keys = crate::hotkeys::search_window_label(app.search_hotkey.is_some());
        return settings_view::view(&app.settings, &app.font_list, &app.font_filter, search_keys)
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
        Some(Overlay::SavedSearches { items }) => {
            let pane = focused;
            let menu = ContextMenu::under_button(items, &app.theme, move |ev| match ev {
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

/// BSP からペイン矩形を計算する (render_node の分配式のレイアウト版 —
/// 外部 D&D のヒットテスト用。ヘッダ/フッタ込みのペイン全域 = ADR 0009)。
pub(super) fn collect_pane_rects(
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
/// 保存した検索を開くボタン。検索ボックスの内容が保存済みなら ★。
pub(super) fn star_button<'a>(app: &App, words: &str, size: u32) -> button::Button<'a, Msg> {
    let saved = saved_searches::contains(&app.settings.saved_searches, words);
    button(text(if saved { "★" } else { "☆" }).size(size))
        .style(button::text)
        .padding([1, 6])
}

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
            star_button(app, &sui.query, 13).on_press(Msg::OpenSavedSearches(id)),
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

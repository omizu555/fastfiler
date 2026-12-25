//! 右クリックメニューの描画 (F-904)。stack 最上段の全画面レイヤ (直描き)。
//!
//! - パネルは指定座標に表示 (画面端では内側へフリップ)
//! - サブメニュー ▸ はクリック開閉 (USAGE.md §2 — hover では開かない)
//! - パネル外クリックで閉じる。項目クリックで index チェーンを publish

use fastfiler_core::menu::MenuItem;
use iced::advanced::layout::{self, Layout};
use iced::advanced::renderer::Quad;
use iced::advanced::text::{
    Alignment as TextAlignment, LineHeight, Renderer as _, Shaping, Text, Wrapping,
};
use std::cell::Cell;

use iced::advanced::widget::{tree, Tree, Widget};
use iced::advanced::{Clipboard, Shell};
use iced::alignment::Vertical;
use iced::mouse;
use iced::{Border, Color, Element, Event, Length, Pixels, Point, Rectangle, Shadow, Size, Theme};

const ITEM_H: f32 = 26.0;
const PANEL_W: f32 = 220.0;
/// 検索の言葉を並べるメニューの幅 (フォルダのパスが入る)。
const WIDE_W: f32 = 380.0;
/// ボタンを押したカーソルから、下に出すメニューまでの間。
const BUTTON_GAP: f32 = 18.0;

/// widget 内部状態: at が負 (位置指定なし) のとき、最初に観測したカーソル位置を
/// 記憶してそこで開く (フッタ右クリック等、呼び出し側が座標を知らないケース)。
#[derive(Default)]
struct State {
    opened_at: Cell<Option<(f32, f32)>>,
}

#[derive(Debug, Clone)]
pub enum MenuEvent {
    Clicked(Vec<usize>),
    Close,
}

pub struct ContextMenu<'a, Message> {
    // 借用で受ける — 所有 Vec だと view() 再構築 (メニュー表示中はマウス移動毎)
    // のたびにメニューツリー全体の deep clone を呼び出し側に強いる
    items: &'a [MenuItem],
    at: (f32, f32),
    open_path: &'a [usize],
    width: f32,
    /// カーソル位置で開くときに、下へずらす量。
    gap: f32,
    /// テーマの 37 色キーから直接渡される配色 (bg, hover, border, text)。
    /// iced palette 経由だとライトテーマでハイライトが背景に溶けるため直結する
    colors: (Color, Color, Color, Color),
    on_event: Box<dyn Fn(MenuEvent) -> Message + 'a>,
}

impl<'a, Message> ContextMenu<'a, Message> {
    pub fn new(
        items: &'a [MenuItem],
        at: (f32, f32),
        open_path: &'a [usize],
        theme: &crate::theme::Theme,
        on_event: impl Fn(MenuEvent) -> Message + 'a,
    ) -> Self {
        Self {
            items,
            at,
            open_path,
            width: PANEL_W,
            gap: 0.0,
            colors: (
                theme.surface_bg,
                theme.menu_hover,
                theme.separator,
                theme.text,
            ),
            on_event: Box::new(on_event),
        }
    }

    /// 今押したボタンの下に出す、幅の広いメニュー。カーソルに重ねないのは、続けて
    /// 押したとき (ダブルクリック) に先頭の項目を選ばないため。
    pub fn under_button(
        items: &'a [MenuItem],
        theme: &crate::theme::Theme,
        on_event: impl Fn(MenuEvent) -> Message + 'a,
    ) -> Self {
        Self {
            width: WIDE_W,
            gap: BUTTON_GAP,
            ..Self::new(items, (-1.0, -1.0), &[], theme, on_event)
        }
    }

    /// 開いている各パネル (ルート + open_path のサブ) の矩形と項目列。
    /// 戻り値: (パネル矩形, 項目列, このパネルへの index チェーン接頭辞)。
    /// at が負のときの解決値 (State に記憶されたカーソル位置)。
    fn resolve_at(&self, state: &State, cursor: mouse::Cursor) -> (f32, f32) {
        if self.at.0 >= 0.0 {
            return self.at;
        }
        if let Some(p) = state.opened_at.get() {
            return p;
        }
        let p = cursor
            .position()
            .map(|p| (p.x, p.y + self.gap))
            .unwrap_or((100.0, 100.0));
        state.opened_at.set(Some(p));
        p
    }

    fn panels(
        &self,
        at: (f32, f32),
        viewport: &Rectangle,
    ) -> Vec<(Rectangle, &[MenuItem], Vec<usize>)> {
        let mut out = Vec::new();
        let mut items: &[MenuItem] = self.items;
        let mut prefix: Vec<usize> = Vec::new();
        let (mut x, mut y) = at;
        // 右端で折り返したら以降のサブも左へ展開し続ける (右往左往させない)
        let mut open_left = false;
        let width = self.width.min(viewport.width);
        loop {
            let h = items.len() as f32 * ITEM_H + 8.0;
            let px;
            (px, open_left) =
                place_panel_x(x, width, viewport.width, !prefix.is_empty(), open_left);
            // 下端は上へずらす (フリップではなく clamp)
            let py = if y + h > viewport.height {
                (viewport.height - h).max(0.0)
            } else {
                y
            };
            let rect = Rectangle {
                x: px,
                y: py,
                width,
                height: h,
            };
            out.push((rect, items, prefix.clone()));
            // open_path が伸びていればサブパネルを続ける (最大 3 階層 — F-904)
            if prefix.len() >= 3 || prefix.len() >= self.open_path.len() {
                break;
            }
            let ix = self.open_path[prefix.len()];
            let Some(item) = items.get(ix) else { break };
            if item.children.is_empty() {
                break;
            }
            x = if open_left {
                rect.x - width + 4.0
            } else {
                rect.x + width - 4.0
            };
            y = rect.y + 4.0 + ix as f32 * ITEM_H;
            prefix.push(ix);
            items = &item.children;
        }
        out
    }
}

/// パネル x 座標の決定 (純関数)。基本は右へ展開し、右端に収まらないときだけ
/// 左へ折り返す (エクスプローラ準拠):
/// - ルート: カーソルの左側へ
/// - サブ: 親パネルの左隣へ (以前は `x - width` で親の真上に重なっていた —
///   実機報告「右端でサブメニューが重なる」の原因)
///
/// 戻り値: (確定 x, 以降のサブを左展開するか)。
fn place_panel_x(
    x: f32,
    width: f32,
    viewport_w: f32,
    is_sub: bool,
    open_left: bool,
) -> (f32, bool) {
    if open_left {
        return (x.max(0.0), true);
    }
    if x + width > viewport_w {
        let flipped = if is_sub {
            // x = 親の右端 - 4 なので、親の左隣 = x - 2*width + 8
            x - 2.0 * width + 8.0
        } else {
            x - width
        };
        (flipped.max(0.0), true)
    } else {
        (x, false)
    }
}

impl<Message> Widget<Message, Theme, iced::Renderer> for ContextMenu<'_, Message> {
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
        let bounds = layout.bounds();
        let at = self.resolve_at(tree.state.downcast_ref::<State>(), cursor);
        // メニュー表示中は最上位レイヤがすべてのマウス操作を受ける (常に 1 か所)。
        // CursorMoved はホバーの再描画要求も兼ねる (差分描画の残像対策)
        match event {
            Event::Mouse(mouse::Event::CursorMoved { .. }) => {
                shell.request_redraw();
                shell.capture_event();
                return;
            }
            Event::Mouse(mouse::Event::WheelScrolled { .. }) => {
                shell.capture_event();
                return;
            }
            _ => {}
        }
        if let Event::Mouse(mouse::Event::ButtonPressed(
            mouse::Button::Left | mouse::Button::Right,
        )) = event
        {
            {
                let Some(pos) = cursor.position_over(bounds) else {
                    shell.publish((self.on_event)(MenuEvent::Close));
                    shell.capture_event();
                    return;
                };
                // 後ろのパネル (サブ) が優先
                for (rect, items, prefix) in self.panels(at, &bounds).into_iter().rev() {
                    if rect.contains(pos) {
                        let ix = ((pos.y - rect.y - 4.0) / ITEM_H) as usize;
                        if ix < items.len() {
                            let mut path = prefix;
                            path.push(ix);
                            shell.publish((self.on_event)(MenuEvent::Clicked(path)));
                        }
                        shell.capture_event();
                        return;
                    }
                }
                // 全パネル外 → 閉じる (このクリックは他へ渡さない — 常に 1 か所のみ表示)
                shell.publish((self.on_event)(MenuEvent::Close));
                shell.capture_event();
            }
        }
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut iced::Renderer,
        theme: &Theme,
        style: &iced::advanced::renderer::Style,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        _viewport: &Rectangle,
    ) {
        use iced::advanced::Renderer as _;
        let bounds = layout.bounds();
        let at = self.resolve_at(tree.state.downcast_ref::<State>(), cursor);
        let (bg, hover, border_c, text_color) = self.colors;
        let _ = theme;
        // 注意: 全域の半透明覆いは描かない — 差分描画は前フレームの上へ重ねる
        // ため、半透明 quad は毎フレーム累積してどんどん黒ずむ (実機で確認済み)。
        // 残像対策は update 側の CursorMoved capture + request_redraw で行う
        for (rect, items, _prefix) in self.panels(at, &bounds) {
            renderer.fill_quad(
                Quad {
                    bounds: rect,
                    border: Border {
                        color: border_c,
                        width: 1.0,
                        radius: fastfiler_iced_radius_md(),
                    },
                    // 影なし: ソフトウェアレンダラの影描画がパネル全体を
                    // 黒ずませる症状の回避 (境界線で十分メニューに見える)
                    shadow: Shadow::default(),
                    snap: true,
                },
                bg,
            );
            for (i, item) in items.iter().enumerate() {
                let y = rect.y + 4.0 + i as f32 * ITEM_H;
                let row = Rectangle {
                    x: rect.x + 4.0,
                    y,
                    width: rect.width - 8.0,
                    height: ITEM_H,
                };
                if item.enabled && cursor.position_over(row).is_some() {
                    renderer.fill_quad(
                        Quad {
                            bounds: row,
                            border: Border {
                                radius: fastfiler_iced_radius_sm(),
                                ..Border::default()
                            },
                            shadow: Shadow::default(),
                            snap: true,
                        },
                        hover,
                    );
                }
                let _ = style;
                let fg = if item.enabled {
                    text_color
                } else {
                    Color {
                        a: 0.4,
                        ..text_color
                    }
                };
                let cell = |content: String, align: TextAlignment| Text {
                    content,
                    // 実幅制限 (ソフトレンダラは clip を完全マスクにしない)
                    bounds: Size::new(row.width - 12.0, ITEM_H),
                    size: Pixels(13.0),
                    line_height: LineHeight::default(),
                    font: crate::theme::ui_font(),
                    align_x: align,
                    align_y: Vertical::Center,
                    shaping: Shaping::Advanced,
                    wrapping: Wrapping::None,
                };
                renderer.fill_text(
                    cell(
                        super::ellipsize(&item.label, row.width - 24.0, 13.0),
                        TextAlignment::Left,
                    ),
                    Point::new(row.x + 8.0, y + ITEM_H / 2.0),
                    fg,
                    row,
                );
                if !item.children.is_empty() {
                    renderer.fill_text(
                        cell("▸".into(), TextAlignment::Left),
                        Point::new(row.x + row.width - 16.0, y + ITEM_H / 2.0),
                        Color { a: 0.6, ..fg },
                        row,
                    );
                }
            }
        }
    }
}

impl<'a, Message: 'a> From<ContextMenu<'a, Message>>
    for Element<'a, Message, Theme, iced::Renderer>
{
    fn from(w: ContextMenu<'a, Message>) -> Self {
        Element::new(w)
    }
}

/// スタイル (形状プリセット) 連動の角丸 (F-1102)。
fn fastfiler_iced_radius_md() -> iced::border::Radius {
    crate::theme::ui_style().radius_md.into()
}
fn fastfiler_iced_radius_sm() -> iced::border::Radius {
    crate::theme::ui_style().radius_sm.into()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn place_panel_x(x: f32, viewport_w: f32, is_sub: bool, open_left: bool) -> (f32, bool) {
        super::place_panel_x(x, PANEL_W, viewport_w, is_sub, open_left)
    }

    #[test]
    fn panel_opens_right_when_space() {
        assert_eq!(place_panel_x(100.0, 1600.0, false, false), (100.0, false));
        // サブも右に収まるならそのまま
        assert_eq!(
            place_panel_x(100.0 + PANEL_W - 4.0, 1600.0, true, false),
            (100.0 + PANEL_W - 4.0, false)
        );
    }

    #[test]
    fn root_flips_left_of_cursor_at_right_edge() {
        let (x, left) = place_panel_x(1500.0, 1600.0, false, false);
        assert_eq!(x, 1500.0 - PANEL_W);
        assert!(left);
    }

    #[test]
    fn submenu_flips_beside_parent_not_over_it() {
        let vw = 1600.0;
        // 親は x=1300 に収まる
        let (parent_x, left) = place_panel_x(1300.0, vw, false, false);
        assert_eq!((parent_x, left), (1300.0, false));
        // サブの希望位置 (親の右端 - 4) は右端に収まらない → 親の左隣へ
        // (修正前は x - PANEL_W = 親とほぼ同座標に重なっていた — 実機報告)
        let want = parent_x + PANEL_W - 4.0;
        let (sub_x, left) = place_panel_x(want, vw, true, false);
        assert_eq!(sub_x, parent_x - PANEL_W + 4.0);
        assert!(left);
        // 一度左へ折り返したら 3 階層目も左へ展開し続ける
        let want2 = sub_x - PANEL_W + 4.0;
        let (sub2_x, left2) = place_panel_x(want2, vw, true, left);
        assert_eq!(sub2_x, want2);
        assert!(left2);
    }
}

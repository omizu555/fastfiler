//! 直描きリスト (FileList / TreeList) 共通の縦スクロールバー。
//!
//! 幾何と操作の解釈 (ドラッグ逆算・ページ送り) は core の `ScrollGeom`。
//! ここはその上に x 方向のヒットテスト・入力状態 (つかみ / ページ送りの
//! 押し続け / ホバー)・描画を載せ、両ウィジェットで同じ実装を共有する。
//! スクロール量の確定は各ウィジェットの `Scrolled(offset)` 経由で core に任せる。

use std::time::Duration;

use fastfiler_core::scrollbar::{ScrollGeom, PAGE_REPEAT_DELAY_MS, PAGE_REPEAT_INTERVAL_MS};
use iced::advanced::renderer::Quad;
use iced::advanced::Shell;
use iced::time::Instant;
use iced::{mouse, window, Border, Color, Event, Point, Rectangle, Shadow};

/// スクロールバーの配置と内容量 (ウィジェットが毎フレーム組み立てる)。
#[derive(Debug, Clone, Copy)]
pub(crate) struct Spec {
    /// ビューポート (= トラックの縦範囲)。
    pub area: Rectangle,
    pub content_h: f32,
    pub offset: f32,
    pub min_thumb: f32,
    /// つかみ判定幅 (描画幅より広く取る)。
    pub hit_w: f32,
}

impl Spec {
    fn geom(&self) -> Option<ScrollGeom> {
        ScrollGeom::new(
            self.area.y,
            self.area.height,
            self.content_h,
            self.offset,
            self.min_thumb,
        )
    }

    fn track_x(&self) -> f32 {
        self.area.x + self.area.width - self.hit_w
    }

    /// バー上か (x → y の順に安い判定から。幾何は x が当たったときだけ作る)。
    fn hit(&self, p: Point) -> Option<ScrollGeom> {
        if p.x < self.track_x() || !self.area.contains(p) {
            return None;
        }
        self.geom()
    }
}

/// 入力状態 (ウィジェットの tree state に 1 つ持つ)。
#[derive(Debug, Default)]
pub(crate) struct ScrollbarState {
    /// つまみドラッグ中: つまみ上端からのつかみ量。
    grab: Option<f32>,
    /// トラック押し続け中: (カーソル y, 次のページ送り時刻)。
    page_hold: Option<(f32, Instant)>,
    /// カーソルがバー上か (変化時のみ再描画 — ハイライト用)。
    hover: bool,
}

impl ScrollbarState {
    /// イベントを処理する。戻り値 true = スクロールバーが消費した
    /// (呼び出し側はそのイベントの他の処理をしない)。
    pub fn update<M>(
        &mut self,
        spec: &Spec,
        event: &Event,
        cursor: mouse::Cursor,
        shell: &mut Shell<'_, M>,
        on_scroll: impl Fn(f32) -> M,
    ) -> bool {
        let publish = |shell: &mut Shell<'_, M>, new: f32| {
            if (new - spec.offset).abs() > f32::EPSILON {
                shell.publish(on_scroll(new));
            }
        };
        match event {
            Event::Mouse(mouse::Event::CursorMoved { position }) => {
                if let Some(grab) = self.grab {
                    if let Some(g) = spec.geom() {
                        publish(shell, g.offset_for_drag(position.y, grab));
                    }
                    shell.capture_event();
                    return true;
                }
                if let Some((y, _)) = &mut self.page_hold {
                    // リピートの停止判定 (つまみがカーソルに達したか) はこの y で行う
                    *y = position.y;
                    shell.capture_event();
                    return true;
                }
                self.set_hover(spec.hit(*position).is_some(), shell);
                false
            }
            Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) => {
                let Some(pos) = cursor.position_over(spec.area) else {
                    return false;
                };
                let Some(g) = spec.hit(pos) else {
                    return false;
                };
                if g.on_thumb(pos.y) {
                    self.grab = Some(pos.y - g.thumb_y);
                } else {
                    if let Some(new) = g.page_toward(pos.y) {
                        publish(shell, new);
                    }
                    let next = Instant::now() + Duration::from_millis(PAGE_REPEAT_DELAY_MS);
                    self.page_hold = Some((pos.y, next));
                    shell.request_redraw_at(next);
                }
                shell.request_redraw();
                shell.capture_event();
                true
            }
            Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)) if self.is_active() => {
                self.cancel(shell);
                shell.capture_event();
                true
            }
            Event::Mouse(mouse::Event::CursorLeft) => {
                // 窓外での Released は届かないため操作を破棄 (幽霊ドラッグ防止)。
                // 他の押下状態の破棄もあるので消費はしない
                if self.is_active() {
                    self.cancel(shell);
                }
                self.set_hover(false, shell);
                false
            }
            // ページ送りのリピート (request_redraw_at で起こされる)
            Event::Window(window::Event::RedrawRequested(now)) => {
                if let Some((y, next)) = self.page_hold {
                    if *now >= next {
                        if let Some(new) = spec.geom().and_then(|g| g.page_toward(y)) {
                            publish(shell, new);
                        }
                        let next = *now + Duration::from_millis(PAGE_REPEAT_INTERVAL_MS);
                        self.page_hold = Some((y, next));
                        shell.request_redraw_at(next);
                    } else {
                        shell.request_redraw_at(next);
                    }
                }
                false
            }
            _ => false,
        }
    }

    fn is_active(&self) -> bool {
        self.grab.is_some() || self.page_hold.is_some()
    }

    fn cancel<M>(&mut self, shell: &mut Shell<'_, M>) {
        self.grab = None;
        self.page_hold = None;
        shell.request_redraw(); // つまみのハイライトを戻す
    }

    fn set_hover<M>(&mut self, hover: bool, shell: &mut Shell<'_, M>) {
        if hover != self.hover {
            self.hover = hover;
            shell.request_redraw();
        }
    }

    /// つまみを描く。幅 `w` を右端から `inset` 内側に。ホバー/操作中は濃くする。
    pub fn draw(
        &self,
        spec: &Spec,
        renderer: &mut iced::Renderer,
        w: f32,
        inset: f32,
        color: Color,
    ) {
        use iced::advanced::Renderer as _;
        let Some(g) = spec.geom() else {
            return;
        };
        let hot = self.hover || self.is_active();
        renderer.fill_quad(
            Quad {
                bounds: Rectangle {
                    x: spec.area.x + spec.area.width - inset - w,
                    y: g.thumb_y,
                    width: w,
                    height: g.thumb_h,
                },
                border: Border {
                    radius: (w / 2.0).into(),
                    ..Border::default()
                },
                shadow: Shadow::default(),
                snap: true,
            },
            Color {
                a: if hot { color.a + 0.25 } else { color.a },
                ..color
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec() -> Spec {
        Spec {
            area: Rectangle {
                x: 0.0,
                y: 100.0,
                width: 300.0,
                height: 200.0,
            },
            content_h: 800.0,
            offset: 0.0,
            min_thumb: 24.0,
            hit_w: 12.0,
        }
    }

    #[test]
    fn hit_only_in_right_strip() {
        let s = spec();
        assert!(s.hit(Point::new(295.0, 150.0)).is_some());
        assert!(s.hit(Point::new(287.0, 150.0)).is_none()); // 判定幅の外
        assert!(s.hit(Point::new(295.0, 99.0)).is_none()); // ヘッダ等 (領域外)
    }

    #[test]
    fn no_hit_when_content_fits() {
        let s = Spec {
            content_h: 150.0,
            ..spec()
        };
        assert!(s.hit(Point::new(295.0, 150.0)).is_none());
    }

    /// 1 イベントを流す。戻り値: (消費したか, 発行された Scrolled のオフセット)。
    fn feed(st: &mut ScrollbarState, spec: &Spec, ev: Event, at: Point) -> (bool, Vec<f32>) {
        let mut msgs = Vec::new();
        let mut shell = Shell::new(&mut msgs);
        let used = st.update(spec, &ev, mouse::Cursor::Available(at), &mut shell, |o| o);
        (used, msgs)
    }

    fn moved(p: Point) -> Event {
        Event::Mouse(mouse::Event::CursorMoved { position: p })
    }
    const PRESS: Event = Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left));
    const RELEASE: Event = Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left));

    /// ドラッグ中に行数が減っても (自動更新など) 範囲外へスクロールせず、
    /// スクロール不要になったら動かさない。離せば通常状態に戻る。
    #[test]
    fn drag_survives_content_shrinking_midway() {
        let mut st = ScrollbarState::default();
        let thumb = Point::new(295.0, 105.0);
        assert!(feed(&mut st, &spec(), PRESS, thumb).0);

        // 800 → 300 (max_offset 100): 下端までドラッグしても 100 で頭打ち
        let shrunk = Spec {
            content_h: 300.0,
            ..spec()
        };
        let bottom = Point::new(295.0, 290.0);
        let (used, s) = feed(&mut st, &shrunk, moved(bottom), bottom);
        assert!(used);
        assert_eq!(s, vec![100.0]);

        // 内容が収まった: 消費はする (行に化けない) がスクロールは発行しない
        let fits = Spec {
            content_h: 150.0,
            ..spec()
        };
        assert_eq!(feed(&mut st, &fits, moved(thumb), thumb), (true, vec![]));
        assert!(feed(&mut st, &fits, RELEASE, thumb).0);
        // 離した後の移動はスクロールバー操作ではない
        assert!(!feed(&mut st, &spec(), moved(bottom), bottom).0);
    }

    /// ページ送りの押し続け中に行数が減っても、リピートは範囲内に収まり、
    /// スクロール不要になったら何も発行しない。
    #[test]
    fn page_repeat_survives_content_shrinking_midway() {
        let mut st = ScrollbarState::default();
        let track = Point::new(295.0, 290.0);
        let (used, s) = feed(&mut st, &spec(), PRESS, track);
        assert!(used);
        assert_eq!(s, vec![200.0]); // 1 ページ = ビューポート高

        let later = |ms| {
            Event::Window(window::Event::RedrawRequested(
                Instant::now() + Duration::from_millis(ms),
            ))
        };
        // 800 → 250 (max_offset 50)、core 側 offset はまだ古い 200
        let shrunk = Spec {
            content_h: 250.0,
            offset: 200.0,
            ..spec()
        };
        let (_, s) = feed(&mut st, &shrunk, later(1000), track);
        assert!(
            s.iter().all(|&o| (0.0..=50.0).contains(&o)),
            "範囲外: {s:?}"
        );

        let fits = Spec {
            content_h: 150.0,
            ..spec()
        };
        assert_eq!(feed(&mut st, &fits, later(2000), track), (false, vec![]));
        assert!(feed(&mut st, &fits, RELEASE, track).0);
        // 離した後はリピートしない
        assert_eq!(feed(&mut st, &spec(), later(3000), track), (false, vec![]));
    }
}

//! 縦スクロールバーの純ロジック (幾何 + 操作の解釈)。
//!
//! FileList / TreeList (iced 層) が描画・ヒットテスト・ドラッグの全てを
//! この 1 つの幾何から導く (見えている位置と掴める位置がずれないように)。
//! 操作は Windows 標準に揃える:
//! - つまみのドラッグ → つかんだ位置を保ったまま追従
//! - トラック (つまみ以外) の押下 → カーソル側へ 1 ページ送り。押し続けると
//!   つまみがカーソルに達するまで繰り返す (リピートの時間管理は GUI 層)

/// 押し続けたときのリピート開始までの遅延 (ms、Windows 既定のキーリピート相当)。
pub const PAGE_REPEAT_DELAY_MS: u64 = 400;
/// リピート間隔 (ms)。
pub const PAGE_REPEAT_INTERVAL_MS: u64 = 50;

/// 高さ `row_h` の行 (上端 `top`) が見えるようにしたスクロール量。見えていれば変えない。
pub fn offset_showing(top: f32, row_h: f32, viewport_h: f32, offset: f32) -> f32 {
    let bottom = top + row_h;
    if top < offset {
        top
    } else if viewport_h > 0.0 && bottom > offset + viewport_h {
        bottom - viewport_h
    } else {
        offset
    }
}

/// 縦スクロールバーの幾何 (y 方向のみ。x のヒットテストは GUI 層)。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScrollGeom {
    pub track_y: f32,
    pub track_h: f32,
    pub thumb_y: f32,
    pub thumb_h: f32,
    /// 表示中のスクロール量 (0..=max_offset にクランプ済み)。
    pub offset: f32,
    /// スクロール可能量 (content_h - track_h)。
    pub max_offset: f32,
}

impl ScrollGeom {
    /// トラック = ビューポート。内容が収まる (スクロール不要) なら None。
    pub fn new(
        track_y: f32,
        track_h: f32,
        content_h: f32,
        offset: f32,
        min_thumb: f32,
    ) -> Option<Self> {
        if content_h <= track_h || track_h <= 0.0 {
            return None;
        }
        let max_offset = content_h - track_h;
        let thumb_h = (track_h / content_h * track_h).max(min_thumb).min(track_h);
        let offset = offset.clamp(0.0, max_offset);
        let thumb_y = track_y + offset / max_offset * (track_h - thumb_h);
        Some(Self {
            track_y,
            track_h,
            thumb_y,
            thumb_h,
            offset,
            max_offset,
        })
    }

    pub fn on_thumb(&self, y: f32) -> bool {
        y >= self.thumb_y && y <= self.thumb_y + self.thumb_h
    }

    /// つまみのドラッグ: カーソル y とつかみ量 (つまみ上端からの距離) から
    /// 新しいスクロール量を逆算する。
    pub fn offset_for_drag(&self, cursor_y: f32, grab: f32) -> f32 {
        let span = self.track_h - self.thumb_h;
        if span <= 0.0 {
            return 0.0;
        }
        ((cursor_y - grab - self.track_y) / span).clamp(0.0, 1.0) * self.max_offset
    }

    /// トラック押下のページ送り: カーソル側へ 1 ページ (= ビューポート高) 進めた
    /// スクロール量。つまみがカーソルに達している (つまみ上) か、端で動けないなら None
    /// (= リピート停止)。
    pub fn page_toward(&self, cursor_y: f32) -> Option<f32> {
        let new = if cursor_y < self.thumb_y {
            (self.offset - self.track_h).max(0.0)
        } else if cursor_y > self.thumb_y + self.thumb_h {
            (self.offset + self.track_h).min(self.max_offset)
        } else {
            return None;
        };
        ((new - self.offset).abs() > f32::EPSILON).then_some(new)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// track y=100 h=200、content 800 → thumb 50、可動域 150、max_offset 600。
    fn geom(offset: f32) -> ScrollGeom {
        ScrollGeom::new(100.0, 200.0, 800.0, offset, 24.0).unwrap()
    }

    #[test]
    fn none_when_content_fits() {
        assert!(ScrollGeom::new(0.0, 200.0, 200.0, 0.0, 24.0).is_none());
        assert!(ScrollGeom::new(0.0, 0.0, 800.0, 0.0, 24.0).is_none());
    }

    #[test]
    fn thumb_follows_offset_and_clamps() {
        assert_eq!(geom(0.0).thumb_h, 50.0);
        assert_eq!(geom(0.0).thumb_y, 100.0);
        assert_eq!(geom(600.0).thumb_y, 250.0);
        // 範囲外の offset (行数減少直後など) は描画上クランプ
        assert_eq!(geom(9999.0).offset, 600.0);
    }

    #[test]
    fn min_thumb_applies_for_huge_content() {
        let g = ScrollGeom::new(0.0, 200.0, 1_000_000.0, 0.0, 24.0).unwrap();
        assert_eq!(g.thumb_h, 24.0);
    }

    #[test]
    fn drag_maps_cursor_back_to_offset() {
        let g = geom(0.0);
        // つまみ上端 +10 をつかみ、上端を可動域の中央 (y=175) へ → 300
        assert_eq!(g.offset_for_drag(185.0, 10.0), 300.0);
        assert_eq!(g.offset_for_drag(-500.0, 10.0), 0.0);
        assert_eq!(g.offset_for_drag(5000.0, 10.0), 600.0);
    }

    #[test]
    fn page_toward_steps_one_viewport() {
        let g = geom(0.0);
        assert_eq!(g.page_toward(280.0), Some(200.0)); // つまみより下 → 下へ 1 ページ
        let g = geom(300.0);
        assert_eq!(g.page_toward(101.0), Some(100.0)); // 上へ
        assert_eq!(geom(100.0).page_toward(101.0), Some(0.0)); // 端でクランプ
    }

    #[test]
    fn page_toward_stops_on_thumb_and_at_edges() {
        let g = geom(0.0);
        assert_eq!(g.page_toward(120.0), None); // つまみ上 = カーソルに到達
        assert_eq!(g.page_toward(99.0), None); // 既に先頭で上へは動けない
        assert_eq!(geom(600.0).page_toward(299.0), None); // 末尾でつまみ上
    }
}

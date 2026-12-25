//! 画面のテスト (tests/) が中の状態を見るための入口。

use fastfiler_core::PaneId;

use super::App;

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

/// 統合テスト用: フォーカスペインの検索を始めたか。
pub fn search_started_for_test(app: &App) -> bool {
    let pane = app.model.panes.get(app.model.focused_pane());
    let search = pane.and_then(|p| p.search.as_ref());
    search.is_some_and(|s| s.showing)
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

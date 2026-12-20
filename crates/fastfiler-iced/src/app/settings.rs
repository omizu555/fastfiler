//! 設定画面の操作。

use fastfiler_core::update_app::AppMsg;
use fastfiler_core::PaneMsg;
use iced::Task;

use super::{App, Msg};
use crate::settings_view::SettingsMsg;

/// 設定画面の操作 (即保存 + 即時反映できるものは反映 — F-1101〜F-1105)。
pub(super) fn handle_settings(app: &mut App, msg: SettingsMsg) -> Task<Msg> {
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

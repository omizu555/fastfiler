//! 窓の位置と大きさの保存・復元 (作業状態の保存を含む)。

use fastfiler_win::window_interop::{self, WindowState};
use iced::{window, Size, Task};

use super::{App, Msg};

/// winit 既定のファイルドロップの受け取りを切る (本体は自前の OLE 登録を使う)。
pub(super) fn no_file_drop() -> window::settings::PlatformSpecific {
    window::settings::PlatformSpecific {
        drag_and_drop: false,
        ..Default::default()
    }
}

/// 本体の窓の作り方。`old_bounds` は 0.2.8 までの作業状態にあった位置と大きさ。
pub(super) fn main_window_settings(old_bounds: Option<[f32; 4]>) -> window::Settings {
    let (position, size) = match old_bounds {
        Some([x, y, w, h]) => {
            let at = window::Position::Specific(iced::Point::new(x, y));
            (at, Size::new(w, h))
        }
        None => (window::Position::default(), Size::new(960.0, 640.0)),
    };
    window::Settings {
        position,
        size,
        platform_specific: no_file_drop(),
        // 非表示で生成し、位置・サイズ・最大化を適用してから表示する (WindowOpened
        // 側の set_mode(Windowed) と対)。可視で生成すると未描画の黒いウィンドウが
        // 一瞬見える (実機報告「起動時に cmd っぽい窓が見える」)
        visible: false,
        // 終了時セッション保存のため CloseRequested を受ける
        exit_on_close_request: false,
        ..Default::default()
    }
}

/// 窓のハンドルを使う処理。ハンドルが取れなければ None。
fn with_hwnd<T: Send + 'static>(
    id: window::Id,
    run: impl FnOnce(isize) -> T + Send + 'static,
) -> Task<Option<T>> {
    window::run(id, move |w| {
        let handle = w.window_handle().ok().map(|h| h.as_raw());
        handle.and_then(window_interop::hwnd_from_raw).map(run)
    })
}

pub(super) fn window_state(id: window::Id) -> Task<Option<WindowState>> {
    with_hwnd(id, window_interop::window_state).map(Option::flatten)
}

/// 覚えていた位置と大きさに置く。iced の `move_to` と `resize` は使わない (拡大率の違う
/// 画面では、開くたびにずれて縮む)。
pub(super) fn place_window(id: window::Id, bounds: Option<[i32; 4]>) -> Task<Msg> {
    with_hwnd(id, move |hwnd| window_interop::place_window(hwnd, bounds)).discard()
}

impl App {
    /// セッション保存を 800ms デバウンスで予約する。
    pub(super) fn schedule_save(&mut self) -> Task<Msg> {
        self.bump_save_seq()
    }

    pub(super) fn bump_save_seq(&mut self) -> Task<Msg> {
        self.save_seq += 1;
        let seq = self.save_seq;
        Task::future(async move {
            tokio::time::sleep(std::time::Duration::from_millis(800)).await;
            Msg::SessionSaveTick(seq)
        })
    }

    /// 窓の状態を確認してから保存する (exit_after = 終了時保存 → その後閉じる)。
    pub(super) fn query_and_save(&mut self, exit_after: bool) -> Task<Msg> {
        match self.window_id {
            Some(id) => {
                let q = window_state(id).map(Msg::DoSessionSave);
                if exit_after {
                    q.chain(Task::future(async { Msg::AutoClose }))
                } else {
                    q
                }
            }
            None => {
                self.save_session(None);
                if exit_after {
                    Task::future(async { Msg::AutoClose })
                } else {
                    Task::none()
                }
            }
        }
    }

    pub(super) fn save_session(&mut self, state: Option<WindowState>) {
        // 検証モードは保存も抑止する (BootOptions::persist_session)
        if !self.persist_session {
            return;
        }
        crate::settings::flush();
        let maximized = self.note_bounds(state);
        let mut data = fastfiler_core::session::snapshot(&self.model, self.saved_bounds, maximized);
        data.search_window = self.search_layout.clone();
        fastfiler_core::session::save(&data);
    }

    /// 次回に開く位置と大きさを覚え、最大化で開くかを返す。最大化や最小化の間は、
    /// その前に覚えたものを残す。
    fn note_bounds(&mut self, state: Option<WindowState>) -> bool {
        match state {
            Some(WindowState::Normal(bounds)) => {
                self.saved_bounds = Some(bounds);
                false
            }
            Some(WindowState::Maximized) => true,
            Some(WindowState::Minimized { maximized }) => maximized,
            None => self.restore_maximized,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::{boot_with, BootOptions};
    use super::*;

    #[test]
    fn a_minimized_window_keeps_the_bounds_it_had() {
        let tmp = tempfile::tempdir().unwrap();
        let (mut app, _) = boot_with(BootOptions {
            start: tmp.path().to_path_buf(),
            persist_session: false,
        });
        let bounds = [50, 50, 900, 600];
        let mut note = |state| {
            let maximized = app.note_bounds(Some(state));
            (maximized, app.saved_bounds)
        };
        assert_eq!(note(WindowState::Normal(bounds)), (false, Some(bounds)));
        assert_eq!(note(WindowState::Maximized), (true, Some(bounds)));
        for maximized in [false, true] {
            let state = WindowState::Minimized { maximized };
            assert_eq!(
                note(state),
                (maximized, Some(bounds)),
                "最大化から最小化したなら、次も最大化"
            );
        }
    }
}

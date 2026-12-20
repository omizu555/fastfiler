//! ウィンドウハンドルから Win32 HWND を取り出すヘルパ。
//!
//! **これが HWND 取得の正規経路** (Phase 5 の本実装もこれを使う):
//! iced 0.14 の `window::run(id, |w| ..)` でクロージャに渡る `&dyn Window` は
//! `HasWindowHandle` を実装しており、`w.window_handle()?.as_raw()` を本関数に
//! 渡せば Win32 HWND が取れる。
//!
//! 注意: `window::raw_id` の u64 も現行 winit (0.30.x) では HWND 値と一致するが、
//! それは winit の**非公開の内部表現**への依存 (WindowId のカウンタ化提案あり)。
//! スパイクで実証済みだが、恒久コードでは本経路を使うこと。
//!
//! domain へは `isize` で渡す流儀 (GPUI 版 pane.rs `hwnd_of` の先例を踏襲。
//! windows crate のバージョン差で型が割れないようにするため)。

use raw_window_handle::RawWindowHandle;

/// raw-window-handle の値から Win32 HWND を `isize` で取り出す。
/// Win32 以外のハンドル (他プラットフォーム) は `None`。
pub fn hwnd_from_raw(handle: RawWindowHandle) -> Option<isize> {
    match handle {
        RawWindowHandle::Win32(h) => Some(h.hwnd.get()),
        _ => None,
    }
}

/// スクリーン座標 → クライアント座標 (物理 px)。OLE D&D コールバックの
/// POINTL (スクリーン) をペインヒットテスト用のウィンドウ座標へ変換する。
/// iced の論理座標にするには呼び出し側で scale factor で割ること。
pub fn screen_to_client(hwnd: isize, x: i32, y: i32) -> Option<(i32, i32)> {
    use windows::Win32::Foundation::{HWND, POINT};
    use windows::Win32::Graphics::Gdi::ScreenToClient;
    let mut pt = POINT { x, y };
    let ok = unsafe { ScreenToClient(HWND(hwnd as *mut _), &mut pt) };
    ok.as_bool().then_some((pt.x, pt.y))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowState {
    /// 最大化も最小化もしていない。外枠の [左, 上, 幅, 高さ] (画面のピクセル)。
    Normal([i32; 4]),
    Maximized,
    /// 位置は画面の外、大きさは 0 になっている。
    Minimized {
        /// 元に戻すと最大化になる。
        maximized: bool,
    },
}

pub fn window_state(hwnd: isize) -> Option<WindowState> {
    use windows::Win32::Foundation::{HWND, RECT};
    use windows::Win32::UI::WindowsAndMessaging::{
        GetWindowPlacement, GetWindowRect, SW_SHOWMAXIMIZED, SW_SHOWMINIMIZED, WINDOWPLACEMENT,
        WPF_RESTORETOMAXIMIZED,
    };
    let hwnd = HWND(hwnd as *mut _);
    let mut place = WINDOWPLACEMENT {
        length: std::mem::size_of::<WINDOWPLACEMENT>() as u32,
        ..Default::default()
    };
    unsafe { GetWindowPlacement(hwnd, &mut place) }.ok()?;
    if place.showCmd == SW_SHOWMAXIMIZED.0 as u32 {
        return Some(WindowState::Maximized);
    }
    if place.showCmd == SW_SHOWMINIMIZED.0 as u32 {
        let maximized = place.flags.contains(WPF_RESTORETOMAXIMIZED);
        return Some(WindowState::Minimized { maximized });
    }
    let mut r = RECT::default();
    unsafe { GetWindowRect(hwnd, &mut r) }.ok()?;
    Some(WindowState::Normal([
        r.left,
        r.top,
        r.right - r.left,
        r.bottom - r.top,
    ]))
}

/// 窓を、覚えていた位置と大きさ (`WindowState::Normal` の値) に置く。どの画面にも
/// 重ならないとき (モニタを外したなど) は、メインの画面の左上へ出す。
pub fn place_window(hwnd: isize, bounds: Option<[i32; 4]>) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::Graphics::Gdi::{MonitorFromWindow, MONITOR_DEFAULTTONULL};
    use windows::Win32::UI::WindowsAndMessaging::{
        SetWindowPos, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER,
    };
    let hwnd = HWND(hwnd as *mut _);
    let keep = SWP_NOZORDER | SWP_NOACTIVATE;
    // 失敗しても、作ったときの位置で開くだけなので続ける
    unsafe {
        if let Some([x, y, w, h]) = bounds {
            // 拡大率の違う画面へ移ると、大きさもその分だけ変わる。移ってからもう一度合わせる
            for _ in 0..2 {
                let _ = SetWindowPos(hwnd, None, x, y, w, h, keep);
            }
        }
        if MonitorFromWindow(hwnd, MONITOR_DEFAULTTONULL).is_invalid() {
            let _ = SetWindowPos(hwnd, None, 100, 100, 0, 0, keep | SWP_NOSIZE);
        }
    }
}

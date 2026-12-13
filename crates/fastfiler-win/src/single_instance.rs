//! 多重起動防止 (Named Mutex) + 既存ウィンドウの前面化 (F-1106)。
//!
//! GPUI 版 win32_single_instance.rs の移植 + 堅牢化:
//! - GPUI 版はタイトル文字列 `FindWindowW(NULL, "FastFiler")` に依存していた。
//!   本実装は mutex 獲得側 (先行プロセス) が **共有メモリに自分の HWND を書き**、
//!   後発プロセスはそれを読んで前面化する — タイトル変更に影響されない。
//! - mutex 名は iced 版専用 (開発期は GPUI 版と並行起動できるよう別名。
//!   Phase 7 の切替時に統一を判断)。

use std::sync::atomic::{AtomicBool, Ordering};

use windows::core::PCWSTR;
use windows::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS, HANDLE, HWND};
use windows::Win32::System::Memory::{
    CreateFileMappingW, MapViewOfFile, OpenFileMappingW, FILE_MAP_READ, FILE_MAP_WRITE,
    PAGE_READWRITE,
};
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::WindowsAndMessaging::{
    IsIconic, SetForegroundWindow, ShowWindow, SW_RESTORE,
};

// NUL 終端は wstr 側が付ける (定数への \0 埋め込み頼みをやめる)
use fastfiler_domain::wstr::to_wide_z as wide;

static APP: SingleInstance = SingleInstance::new(
    "Local\\FastFiler-Iced-SingleInstance-Mutex-v1",
    "Local\\FastFiler-Iced-MainWindow-Hwnd-v1",
);

/// Named Mutex を取得して多重起動の有無を判定する。
/// `true` = 最初のインスタンス (続行可)。`false` = 既に起動中 (終了すべき)。
pub fn acquire_single_instance() -> bool {
    APP.acquire()
}

/// 自分のメインウィンドウ HWND を、後発プロセスが前面化できるよう公開する。
/// (ウィンドウ生成後に一度呼ぶ)。`acquire_single_instance` が true を返していなければ
/// 何もしない — 検証用の起動が、使用中の FastFiler の HWND を上書きしないように。
pub fn publish_main_hwnd(hwnd: isize) {
    APP.publish(hwnd);
}

/// 起動済みインスタンスのウィンドウを前面化する (後発プロセスが終了直前に呼ぶ)。
/// 公開された HWND が無ければ何もしない。失敗は黙って無視。
pub fn activate_existing_window() {
    let Some(hwnd) = APP.published() else {
        return;
    };
    let hwnd = HWND(hwnd as *mut _);
    unsafe {
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        }
        let _ = SetForegroundWindow(hwnd);
    }
}

/// 多重起動の判定と HWND の受け渡し。テストが起動中の FastFiler に触れないよう、
/// 名前を差し替えられる形にしてある。
struct SingleInstance {
    mutex_name: &'static str,
    shm_name: &'static str,
    /// 最初のインスタンスとして起動したか (HWND を公開してよいか)。
    is_first: AtomicBool,
}

impl SingleInstance {
    const fn new(mutex_name: &'static str, shm_name: &'static str) -> Self {
        Self {
            mutex_name,
            shm_name,
            is_first: AtomicBool::new(false),
        }
    }

    fn acquire(&self) -> bool {
        let name = wide(self.mutex_name);
        let is_first = unsafe {
            match CreateMutexW(None, false, PCWSTR(name.as_ptr())) {
                // ハンドルは CloseHandle を呼ばない限りプロセス終了まで OS が保持する
                Ok(_keep_alive) => GetLastError() != ERROR_ALREADY_EXISTS,
                Err(_) => true, // mutex 作成に失敗した場合は通常起動を許可
            }
        };
        self.is_first.store(is_first, Ordering::Relaxed);
        is_first
    }

    fn publish(&self, hwnd: isize) {
        if !self.is_first.load(Ordering::Relaxed) {
            return;
        }
        let name = wide(self.shm_name);
        unsafe {
            let Ok(mapping) = CreateFileMappingW(
                HANDLE::default(),
                None,
                PAGE_READWRITE,
                0,
                std::mem::size_of::<isize>() as u32,
                PCWSTR(name.as_ptr()),
            ) else {
                return;
            };
            let view = MapViewOfFile(mapping, FILE_MAP_WRITE, 0, 0, 0);
            if !view.Value.is_null() {
                (view.Value as *mut isize).write_unaligned(hwnd);
            }
            // mapping ハンドルは保持し続ける (プロセス終了まで有効)
            let _keep_alive = mapping;
        }
    }

    /// 先行プロセスが公開した HWND。
    fn published(&self) -> Option<isize> {
        let name = wide(self.shm_name);
        unsafe {
            let mapping = OpenFileMappingW(FILE_MAP_READ.0, false, PCWSTR(name.as_ptr())).ok()?;
            let view = MapViewOfFile(mapping, FILE_MAP_READ, 0, 0, 0);
            if view.Value.is_null() {
                return None;
            }
            Some((view.Value as *const isize).read_unaligned()).filter(|&h| h != 0)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 検証用の起動 (acquire を呼ばない) や後発の起動が、使用中の FastFiler の HWND を
    /// 上書きすると、二重起動しても前面に出なくなる。
    #[test]
    fn only_the_first_instance_publishes_its_window() {
        const NAMES: (&str, &str) = (
            "Local\\FastFiler-Test-SingleInstance-Mutex",
            "Local\\FastFiler-Test-MainWindow-Hwnd",
        );
        let start = || SingleInstance::new(NAMES.0, NAMES.1);

        let dev_run = start();
        dev_run.publish(1);
        assert_eq!(dev_run.published(), None, "検証用の起動は公開しない");

        let first = start();
        assert!(first.acquire());
        first.publish(2);
        assert_eq!(start().published(), Some(2));

        let second = start();
        assert!(!second.acquire());
        second.publish(3);
        dev_run.publish(4);
        assert_eq!(start().published(), Some(2), "最初の起動のまま");
    }
}

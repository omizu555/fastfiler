//! 本物の窓を出して、操作から保存までを確かめる。窓が手前に出るので、ふだんは動かさない:
//!
//! ```text
//! cargo test -p fastfiler-iced --test real_window -- --ignored --test-threads=1
//! ```
//!
//! 設定・作業状態・台帳はテストごとの一時フォルダに置き、使用中の FastFiler や
//! FileDaicho には触れない。キーは窓へのメッセージで送るので、ほかのアプリには届かない
//! (修飾キーは送れない)。

#![cfg(windows)]

use std::path::Path;
use std::process::{Child, Command};
use std::time::{Duration, Instant};

use fastfiler_domain::ledger::fixture::Ledger;
use serde_json::{json, Value};
use windows::Win32::Foundation::{CloseHandle, BOOL, HWND, LPARAM, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, MonitorFromWindow, HDC, HMONITOR, MONITORINFO,
    MONITOR_DEFAULTTONULL,
};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Thread32First, Thread32Next, TH32CS_SNAPTHREAD, THREADENTRY32,
};
use windows::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    MapVirtualKeyW, VkKeyScanW, MAPVK_VK_TO_VSC, VK_DOWN, VK_ESCAPE, VK_F2, VK_RETURN,
};
use windows::Win32::UI::WindowsAndMessaging::*;

const MAIN: &str = "FastFiler (iced)";
const SEARCH: &str = "FastFiler 検索";
/// キーを押す・離すの間。処理が追いつかないうちに次を送ると、文字が抜ける (送ったキーの
/// 文字はメッセージの列の最後に付くので、次のメッセージに追い越される)。
const KEY_INTERVAL: Duration = Duration::from_millis(if cfg!(debug_assertions) { 200 } else { 30 });

/// テスト 1 つ分の、隔離した置き場所。
struct Home {
    /// 設定と作業状態 (`%APPDATA%` の代わり)。
    config: tempfile::TempDir,
    /// `%LOCALAPPDATA%` の代わりにもなる。
    ledger: Ledger,
    /// 最初に開くフォルダ。台帳にも載せてある。
    files: tempfile::TempDir,
    files_id: i64,
}

impl Home {
    fn new() -> Self {
        let (config, files) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let mut ledger = Ledger::new();
        // 拡大率の違う画面でも、座標をそのままやり取りする (2 回目からは失敗してよい)
        let aware = DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2;
        let _ = unsafe { SetProcessDpiAwarenessContext(aware) };
        let files_id = ledger.place(&files.path().to_string_lossy());
        ledger.run("UPDATE place SET checked_at = strftime('%s', 'now')");
        std::fs::create_dir(config.path().join("FastFiler")).unwrap();
        let home = Self {
            config,
            ledger,
            files,
            files_id,
        };
        // 使用中の FastFiler が登録しているキーとは別にする
        home.write(
            "hotkeys.json",
            &json!({"search-window": "ctrl+alt+shift+f12"}),
        );
        home.write_session(json!({}));
        home
    }

    fn write(&self, name: &str, value: &Value) {
        let path = self.config.path().join("FastFiler").join(name);
        std::fs::write(path, value.to_string()).unwrap();
    }

    /// `window` は位置についての項目。
    fn write_session(&self, window: Value) {
        let tab = json!({"type": "Leaf", "path": self.files.path(), "focused": true});
        let mut session = json!({"active": 0, "tabs": [tab]});
        let items = window.as_object().unwrap().clone();
        session.as_object_mut().unwrap().extend(items);
        self.write("session.json", &session);
    }

    /// 保存された作業状態。書いている途中なら None。
    fn session(&self) -> Option<Value> {
        let path = self.config.path().join("FastFiler").join("session.json");
        serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()
    }

    fn start(&self) -> Running {
        let child = Command::new(env!("CARGO_BIN_EXE_fastfiler"))
            .env("APPDATA", self.config.path())
            .env("LOCALAPPDATA", self.ledger.dir.path())
            // 使用中の FastFiler があっても起動し、テストが途中で落ちても残らない
            .env("FASTFILER_AUTOCLOSE_MS", "60000")
            .spawn()
            .unwrap();
        let mut app = Running {
            child,
            main: HWND::default(),
        };
        app.main = app.window(MAIN);
        // 位置を戻し、最初の一覧を読み終えるまで
        std::thread::sleep(Duration::from_secs(2));
        app
    }
}

struct Running {
    child: Child,
    main: HWND,
}

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Running {
    fn find(&self, title: &str) -> Option<HWND> {
        let mut search = (self.child.id(), title.to_string(), None);
        // 見つけて止めたときも Err が返る
        let _ = unsafe { EnumWindows(Some(visit), LPARAM(&mut search as *mut _ as isize)) };
        search.2
    }

    fn window(&self, title: &str) -> HWND {
        wait_for(title, || self.find(title))
    }

    /// 検索の窓のショートカットが押されたことにする。
    fn press_shortcut(&self) -> HWND {
        for thread in threads(self.child.id()) {
            // 待ち受けのないスレッドには届かない
            let _ = unsafe { PostThreadMessageW(thread, WM_HOTKEY, WPARAM(0), LPARAM(0)) };
        }
        let window = self.window(SEARCH);
        std::thread::sleep(Duration::from_millis(500));
        window
    }

    /// 窓を閉じ、正常に終わったことを確かめる。
    fn close(mut self) {
        post(self.main, WM_CLOSE, 0, 0);
        let status = wait_for("終了", || self.child.try_wait().unwrap());
        assert!(status.success(), "{status}");
    }
}

/// `search` は (プロセス, 題名, 見つけた窓)。
unsafe extern "system" fn visit(window: HWND, search: LPARAM) -> BOOL {
    let (wanted, title, found) = &mut *(search.0 as *mut (u32, String, Option<HWND>));
    let (mut process, mut text) = (0, [0u16; 64]);
    GetWindowThreadProcessId(window, Some(&mut process));
    let len = GetWindowTextW(window, &mut text) as usize;
    if process == *wanted
        && IsWindowVisible(window).as_bool()
        && String::from_utf16_lossy(&text[..len]) == *title
    {
        *found = Some(window);
    }
    found.is_none().into()
}

/// 全部の画面の左上 (タスクバーなどを除く)。
fn screens() -> Vec<[i32; 2]> {
    unsafe extern "system" fn visit(m: HMONITOR, _: HDC, _: *mut RECT, out: LPARAM) -> BOOL {
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetMonitorInfoW(m, &mut info).as_bool() {
            let out = &mut *(out.0 as *mut Vec<[i32; 2]>);
            out.push([info.rcWork.left, info.rcWork.top]);
        }
        true.into()
    }
    let mut out: Vec<[i32; 2]> = Vec::new();
    let _ = unsafe {
        EnumDisplayMonitors(None, None, Some(visit), LPARAM(&mut out as *mut _ as isize))
    };
    assert!(!out.is_empty());
    out
}

fn threads(process: u32) -> Vec<u32> {
    let mut out = Vec::new();
    unsafe {
        let all = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0).unwrap();
        let mut entry = THREADENTRY32 {
            dwSize: std::mem::size_of::<THREADENTRY32>() as u32,
            ..Default::default()
        };
        let mut more = Thread32First(all, &mut entry);
        while more.is_ok() {
            if entry.th32OwnerProcessID == process {
                out.push(entry.th32ThreadID);
            }
            more = Thread32Next(all, &mut entry);
        }
        CloseHandle(all).unwrap();
    }
    out
}

fn wait_for<T>(what: &str, mut check: impl FnMut() -> Option<T>) -> T {
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(15) {
        if let Some(value) = check() {
            return value;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!("待っても変わらない: {what}");
}

fn post(window: HWND, message: u32, w: usize, l: isize) {
    unsafe { PostMessageW(window, message, WPARAM(w), LPARAM(l)) }.unwrap();
}

fn press(window: HWND, key: u16) {
    let scan = unsafe { MapVirtualKeyW(key.into(), MAPVK_VK_TO_VSC) } as isize;
    // 矢印などは、テンキーと区別する印が要る
    let extended = if (0x21..=0x2E).contains(&key) {
        1 << 24
    } else {
        0
    };
    let down = 1 | scan << 16 | extended;
    post(window, WM_KEYDOWN, key.into(), down);
    std::thread::sleep(KEY_INTERVAL);
    // Esc で閉じた窓には、もう届かない
    let up = LPARAM(down | 0xC000_0000);
    let _ = unsafe { PostMessageW(window, WM_KEYUP, WPARAM(key.into()), up) };
    std::thread::sleep(KEY_INTERVAL);
}

/// 半角の小文字と数字を打つ。
fn type_text(window: HWND, text: &str) {
    for c in text.encode_utf16() {
        press(window, unsafe { VkKeyScanW(c) } as u16 & 0xFF);
    }
}

fn rect(window: HWND) -> [i32; 4] {
    let mut r = RECT::default();
    unsafe { GetWindowRect(window, &mut r) }.unwrap();
    [r.left, r.top, r.right - r.left, r.bottom - r.top]
}

/// 窓を動かし、保存されるまで待つ。`saved` は作業状態から保存先を選ぶ。戻り値は実際の
/// 位置と大きさ (拡大率の違う画面へ動かすと、その分だけ大きくなる)。
fn place(home: &Home, window: HWND, to: [i32; 4], saved: fn(&Value) -> &Value) -> [i32; 4] {
    let before = saved(&home.session().unwrap()).clone();
    let flags = SWP_NOZORDER | SWP_NOACTIVATE;
    unsafe { SetWindowPos(window, None, to[0], to[1], to[2], to[3], flags) }.unwrap();
    wait_for("位置の保存", || {
        home.session().filter(|s| *saved(s) != before)
    });
    rect(window)
}

/// 拡大率で割って戻すときの端数は許す。
fn assert_same_place(a: [i32; 4], b: [i32; 4]) {
    let near = a.iter().zip(b).all(|(a, b)| (a - b).abs() <= 2);
    assert!(near, "{a:?} と {b:?}");
}

#[test]
#[ignore = "本物の窓を出す"]
fn windows_come_back_where_they_were() {
    // 拡大率の違う画面をまたぐと、大きさが変わりやすい
    for [x, y] in screens() {
        come_back([x + 120, y + 90, 1100, 800], [x + 240, y + 160, 1000, 700]);
    }
}

fn come_back(main_to: [i32; 4], search_to: [i32; 4]) {
    let home = Home::new();
    let app = home.start();
    let main_at = place(&home, app.main, main_to, |s| &s["bounds"]);
    let search = app.press_shortcut();
    let search_at = place(&home, search, search_to, |s| &s["search_window"]["bounds"]);
    // 最小化中の窓は、画面の外の大きさ 0 の場所にある
    for window in [search, app.main] {
        let _ = unsafe { ShowWindow(window, SW_MINIMIZE) };
    }
    std::thread::sleep(Duration::from_millis(1500));
    app.close();

    let app = home.start();
    assert_same_place(rect(app.main), main_at);
    assert_same_place(rect(app.press_shortcut()), search_at);
    app.close();

    // 動かさずに閉じても忘れず、開くたびにずれてもいかない
    for _ in 0..2 {
        let app = home.start();
        assert_same_place(rect(app.main), main_at);
        assert_same_place(rect(app.press_shortcut()), search_at);
        app.close();
    }
}

#[test]
#[ignore = "本物の窓を出す"]
fn a_maximized_window_comes_back_maximized() {
    let home = Home::new();
    let app = home.start();
    let at = place(&home, app.main, [120, 90, 900, 600], |s| &s["bounds"]);
    let _ = unsafe { ShowWindow(app.main, SW_MAXIMIZE) };
    std::thread::sleep(Duration::from_millis(1500));
    app.close();

    let app = home.start();
    assert!(unsafe { IsZoomed(app.main) }.as_bool());
    let _ = unsafe { ShowWindow(app.main, SW_RESTORE) };
    std::thread::sleep(Duration::from_millis(500));
    assert_same_place(rect(app.main), at);
    app.close();
}

#[test]
#[ignore = "本物の窓を出す"]
fn a_window_saved_off_screen_opens_on_screen() {
    // 0.2.8 までが最小化中に覚えた位置と、外したモニタの位置
    for saved in [
        json!({"window": [-32000.0, -32000.0, 0.0, 0.0]}),
        json!({"window": [30000.0, 30000.0, 900.0, 600.0]}),
        json!({"bounds": [30000, 30000, 900, 600]}),
    ] {
        let home = Home::new();
        home.write_session(saved.clone());
        let app = home.start();
        let monitor = unsafe { MonitorFromWindow(app.main, MONITOR_DEFAULTTONULL) };
        let [.., w, h] = rect(app.main);
        assert!(!monitor.is_invalid(), "{saved} が画面の外に出た");
        assert!(w > 400 && h > 300, "{saved} が小さすぎる: {w}x{h}");
        app.close();
    }
}

#[test]
#[ignore = "本物の窓を出す"]
fn a_folder_found_in_the_search_window_opens_in_a_new_tab() {
    let mut home = Home::new();
    let target = home.files.path().join("sub").join("target");
    std::fs::create_dir_all(&target).unwrap();
    let sub = home.ledger.folder(home.files_id, "sub");
    home.ledger.folder(sub, "target");

    let app = home.start();
    let search = app.press_shortcut();
    type_text(search, "target");
    // 検索を急がせる、1 件目を選ぶ、開く。押し続けると、そのたびに保存が先送りになる
    for _ in 0..3 {
        press(search, VK_RETURN.0);
        std::thread::sleep(Duration::from_secs(1));
    }
    wait_for("フォルダが開く", || {
        let session = home.session()?;
        let tabs = session["tabs"].as_array()?;
        let path = |tab: &Value| Path::new(tab["path"].as_str().unwrap()).to_path_buf();
        assert_eq!(path(&tabs[0]), home.files.path(), "見ていたタブはそのまま");
        (path(tabs.last()?) == target).then_some(())
    });
    assert!(app.find(SEARCH).is_some(), "検索の窓は開いたまま");
    app.close();
}

#[test]
#[ignore = "本物の窓を出す"]
fn actions_missing_from_the_key_settings_are_added() {
    let home = Home::new();
    home.start().close();
    let path = home.config.path().join("FastFiler").join("hotkeys.json");
    let keys: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    assert_eq!(keys["rename"], "f2");
    assert_eq!(
        keys["search-window"], "ctrl+alt+shift+f12",
        "変えたキーはそのまま"
    );
}

#[test]
#[ignore = "本物の窓を出す"]
fn the_search_window_does_not_interrupt_renaming() {
    let home = Home::new();
    let names = |dir: &Path| -> Vec<String> {
        let entries = std::fs::read_dir(dir).unwrap();
        let mut names: Vec<_> = entries
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    };
    std::fs::write(home.files.path().join("old.txt"), "").unwrap();

    let app = home.start();
    press(app.main, VK_DOWN.0);
    press(app.main, VK_F2.0);
    std::thread::sleep(Duration::from_millis(500));
    let search = app.press_shortcut();
    type_text(search, "a");
    press(search, VK_ESCAPE.0);
    wait_for("検索の窓が閉じる", || {
        app.find(SEARCH).is_none().then_some(())
    });
    type_text(app.main, "new");
    press(app.main, VK_RETURN.0);
    wait_for("名前の変更", || {
        (names(home.files.path()) == ["new.txt"]).then_some(())
    });
    app.close();
}

//! どのアプリを使っていても効くキー (`RegisterHotKey`)。
//!
//! 押されたことはウィンドウかスレッドへのメッセージで届く。winit のウィンドウに
//! 割り込まずに済むよう、待つだけのスレッドを 1 つ持つ。

use std::fmt;
use std::sync::mpsc;
use std::thread::JoinHandle;

use windows::Win32::Foundation::{LPARAM, WPARAM};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    RegisterHotKey, VkKeyScanW, HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetMessageW, PeekMessageW, PostThreadMessageW, MSG, PM_NOREMOVE, WM_HOTKEY, WM_QUIT,
};

/// キーの組み合わせ。`key` は hotkeys.json と同じ呼び名 (`f` / `f3` / `space` など)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Keys {
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
    pub key: String,
}

impl fmt::Display for Keys {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (on, name) in [
            (self.ctrl, "Ctrl+"),
            (self.alt, "Alt+"),
            (self.shift, "Shift+"),
        ] {
            f.write_str(if on { name } else { "" })?;
        }
        f.write_str(&self.key.to_uppercase())
    }
}

/// 登録中のキー。手放すと登録を外す。
pub struct GlobalHotkey {
    thread_id: u32,
    thread: Option<JoinHandle<()>>,
}

impl GlobalHotkey {
    /// 登録する。`on_press` は待ち受け用のスレッドで呼ばれる。ほかのアプリが同じ
    /// 組み合わせを使っていると失敗する。
    pub fn register(keys: &Keys, on_press: impl Fn() + Send + 'static) -> Result<Self, String> {
        let code = key_code(&keys.key).ok_or("使えないキーです")?;
        let mut mods = MOD_NOREPEAT;
        for (on, flag) in [
            (keys.ctrl, MOD_CONTROL),
            (keys.shift, MOD_SHIFT),
            (keys.alt, MOD_ALT),
        ] {
            if on {
                mods |= flag;
            }
        }
        let (tx, rx) = mpsc::channel();
        let thread = std::thread::Builder::new()
            .name("global-hotkey".into())
            .spawn(move || wait_for_presses(mods, code, on_press, tx))
            .map_err(|e| e.to_string())?;
        let thread_id = rx.recv().map_err(|e| e.to_string())??;
        Ok(Self {
            thread_id,
            thread: Some(thread),
        })
    }
}

impl Drop for GlobalHotkey {
    fn drop(&mut self) {
        let asked = unsafe { PostThreadMessageW(self.thread_id, WM_QUIT, WPARAM(0), LPARAM(0)) };
        // 届かなかったのに待つと、終わらなくなる
        if let (Ok(()), Some(thread)) = (asked, self.thread.take()) {
            let _ = thread.join();
        }
    }
}

/// 登録の結果 (成功なら自分のスレッド番号) を `ready` に返し、終わりの合図まで待つ。
/// 登録はスレッドの終わりとともに外れる。
fn wait_for_presses(
    mods: HOT_KEY_MODIFIERS,
    code: u32,
    on_press: impl Fn(),
    ready: mpsc::Sender<Result<u32, String>>,
) {
    let mut msg = MSG::default();
    unsafe {
        // メッセージの受け口は最初に覗いたときに作られる。先に作らないと、直後の
        // 終わりの合図が届かない
        let _ = PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE);
        if let Err(e) = RegisterHotKey(None, 0, mods, code) {
            let _ = ready.send(Err(e.message()));
            return;
        }
        let _ = ready.send(Ok(GetCurrentThreadId()));
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            if msg.message == WM_HOTKEY {
                on_press();
            }
        }
    }
}

/// hotkeys.json のキーの呼び名 → 仮想キーコード。
fn key_code(name: &str) -> Option<u32> {
    let named = match name {
        "backspace" => 0x08,
        "tab" => 0x09,
        "enter" => 0x0D,
        "space" => 0x20,
        "pageup" => 0x21,
        "pagedown" => 0x22,
        "end" => 0x23,
        "home" => 0x24,
        "left" => 0x25,
        "up" => 0x26,
        "right" => 0x27,
        "down" => 0x28,
        "insert" => 0x2D,
        "delete" => 0x2E,
        _ => 0,
    };
    if named != 0 {
        return Some(named);
    }
    let mut chars = name.chars();
    match (chars.next()?, chars.as_str()) {
        // 記号の位置はキーボードの配列で違うので、OS に聞く
        (c, "") if c.is_ascii() => {
            let found = unsafe { VkKeyScanW(c as u16) };
            (found != -1).then_some(found as u32 & 0xFF)
        }
        ('f', n) => n
            .parse()
            .ok()
            .filter(|n| (1..=12).contains(n))
            .map(|n: u32| 0x6F + n),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn key_names_become_key_codes() {
        for (name, code) in [
            ("f", 0x46),
            ("7", 0x37),
            ("f1", 0x70),
            ("f12", 0x7B),
            ("space", 0x20),
            ("pageup", 0x21),
            ("left", 0x25),
            ("delete", 0x2E),
        ] {
            assert_eq!(key_code(name), Some(code), "{name}");
        }
        for name in ["none", "", "f25", "f0", "あ"] {
            assert_eq!(key_code(name), None, "{name}");
        }
    }

    /// 使っている人がいなさそうな組み合わせで、登録・通知・解除を確かめる。
    #[test]
    fn registers_notifies_and_lets_go() {
        let keys = Keys {
            ctrl: true,
            shift: true,
            alt: true,
            key: "f11".into(),
        };
        assert_eq!(keys.to_string(), "Ctrl+Alt+Shift+F11");
        let (tx, rx) = mpsc::channel();
        let hotkey = GlobalHotkey::register(&keys, move || tx.send(()).unwrap()).unwrap();
        assert!(
            GlobalHotkey::register(&keys, || {}).is_err(),
            "使用中なら失敗を返す"
        );
        unsafe {
            PostThreadMessageW(hotkey.thread_id, WM_HOTKEY, WPARAM(0), LPARAM(0)).unwrap();
        }
        rx.recv_timeout(Duration::from_secs(5)).unwrap();
        drop(hotkey);
        GlobalHotkey::register(&keys, || {}).expect("手放せばまた使える");
    }
}

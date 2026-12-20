//! ホットキー設定 (コマンド系キー割り当てのカスタマイズ — GPUI 版 hotkeys.rs 互換)。
//!
//! 設定ファイル: `%APPDATA%\FastFiler\hotkeys.json` (無ければ旧ファイル
//! (iced_/gpui_ 接頭辞) から自動移行 (N-05)、それも無ければ既定値で自動生成)。
//! 形式: `{ "action": "combo", ... }`。combo は `ctrl+shift+n` / `f2` / `alt+left` など。
//! 反映: 設定画面の「再読み込み」または再起動。
//!
//! 矢印などの移動系 (Shift で範囲選択拡張) とモーダル内の Enter/Esc は固定。

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::RwLock;

use fastfiler_win::global_hotkey::Keys;
use iced::keyboard::{key::Named, Key, Modifiers};

/// カスタマイズ可能なコマンド。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum HotAction {
    Open,
    Parent,
    Delete,
    Rename,
    NewFolder,
    NewFile,
    Refresh,
    Search,
    Undo,
    Copy,
    Cut,
    Paste,
    SelectAll,
    Back,
    Forward,
    NextPane,
    NextTab,
    PrevTab,
    /// 検索の窓を出す。ほかのアプリを使っていても効く (`global_keys`)。
    SearchWindow,
}

/// (設定キー名, アクション, 既定 combo)。
const ACTIONS: &[(&str, HotAction, &str)] = &[
    ("open", HotAction::Open, "enter"),
    ("parent", HotAction::Parent, "backspace"),
    ("delete", HotAction::Delete, "delete"),
    ("rename", HotAction::Rename, "f2"),
    ("new-folder", HotAction::NewFolder, "f7"),
    ("new-file", HotAction::NewFile, "f8"),
    ("refresh", HotAction::Refresh, "f5"),
    ("search", HotAction::Search, "ctrl+f"),
    ("undo", HotAction::Undo, "ctrl+z"),
    ("copy", HotAction::Copy, "ctrl+c"),
    ("cut", HotAction::Cut, "ctrl+x"),
    ("paste", HotAction::Paste, "ctrl+v"),
    ("select-all", HotAction::SelectAll, "ctrl+a"),
    ("back", HotAction::Back, "alt+left"),
    ("forward", HotAction::Forward, "alt+right"),
    ("next-pane", HotAction::NextPane, "f6"),
    ("next-tab", HotAction::NextTab, "ctrl+tab"),
    ("prev-tab", HotAction::PrevTab, "ctrl+shift+tab"),
    ("search-window", HotAction::SearchWindow, "ctrl+alt+f"),
];

/// 正規化した combo → アクション。
static MAP: std::sync::LazyLock<RwLock<HashMap<Combo, HotAction>>> =
    std::sync::LazyLock::new(|| RwLock::new(load()));

/// 正規化済みキー組み合わせ。文字キーは小文字 1 文字、特殊キーは名前。
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
struct Combo {
    ctrl: bool,
    shift: bool,
    alt: bool,
    key: String,
}

/// `ctrl+shift+n` / `f2` / `alt+left` を正規化する。
fn parse_combo(s: &str) -> Option<Combo> {
    let mut ctrl = false;
    let mut shift = false;
    let mut alt = false;
    let mut key = None;
    for part in s.split('+') {
        match part.trim().to_ascii_lowercase().as_str() {
            "ctrl" | "control" => ctrl = true,
            "shift" => shift = true,
            "alt" => alt = true,
            "" => return None,
            k => key = Some(k.to_string()),
        }
    }
    key.map(|key| Combo {
        ctrl,
        shift,
        alt,
        key,
    })
}

/// iced のキーイベントを正規化キー名へ (parse_combo と同じ語彙)。
fn key_name(key: &Key<&str>) -> Option<String> {
    Some(match key {
        Key::Character(c) => c.to_ascii_lowercase(),
        Key::Named(n) => match n {
            Named::Enter => "enter".into(),
            Named::Backspace => "backspace".into(),
            Named::Delete => "delete".into(),
            Named::Tab => "tab".into(),
            Named::Space => "space".into(),
            Named::ArrowLeft => "left".into(),
            Named::ArrowRight => "right".into(),
            Named::ArrowUp => "up".into(),
            Named::ArrowDown => "down".into(),
            Named::Home => "home".into(),
            Named::End => "end".into(),
            Named::PageUp => "pageup".into(),
            Named::PageDown => "pagedown".into(),
            Named::Insert => "insert".into(),
            Named::F1 => "f1".into(),
            Named::F2 => "f2".into(),
            Named::F3 => "f3".into(),
            Named::F4 => "f4".into(),
            Named::F5 => "f5".into(),
            Named::F6 => "f6".into(),
            Named::F7 => "f7".into(),
            Named::F8 => "f8".into(),
            Named::F9 => "f9".into(),
            Named::F10 => "f10".into(),
            Named::F11 => "f11".into(),
            Named::F12 => "f12".into(),
            _ => return None,
        },
        _ => return None,
    })
}

fn config_dir() -> Option<PathBuf> {
    fastfiler_core::persist::config_dir()
}

fn defaults_json() -> serde_json::Value {
    let mut m = serde_json::Map::new();
    for (name, _, combo) in ACTIONS {
        m.insert(name.to_string(), serde_json::json!(combo));
    }
    serde_json::Value::Object(m)
}

fn load() -> HashMap<Combo, HotAction> {
    let raw: HashMap<String, String> = (|| {
        let dir = config_dir()?;
        let own = dir.join("hotkeys.json");
        if let Ok(text) = std::fs::read_to_string(&own) {
            return serde_json::from_str(&text).ok();
        }
        // 初回: 開発期の iced_ 名 → GPUI 版から自動移行して hotkeys.json を生成
        let migrated: Option<HashMap<String, String>> = ["iced_hotkeys.json", "gpui_hotkeys.json"]
            .iter()
            .find_map(|n| {
                std::fs::read_to_string(dir.join(n))
                    .ok()
                    .and_then(|t| serde_json::from_str(&t).ok())
            });
        let value = match &migrated {
            Some(m) => serde_json::to_value(m).unwrap_or_else(|_| defaults_json()),
            None => defaults_json(),
        };
        if let Ok(json) = serde_json::to_string_pretty(&value) {
            let _ = std::fs::create_dir_all(&dir);
            let _ = fastfiler_core::persist::write_atomic(&own, &json);
        }
        // 既定値の適用は下の per-action ループ (unwrap_or(default)) が担う —
        // defaults_json() を Value 経由で再パースする往復は不要
        migrated
    })()
    .unwrap_or_default();

    build_map(&raw)
}

fn build_map(raw: &HashMap<String, String>) -> HashMap<Combo, HotAction> {
    let mut map = HashMap::new();
    let mut unset = Vec::new();
    for (name, action, default) in ACTIONS {
        // 不正な combo (例 "ctrl+shift" — キー部分が無い) は黙って無効化せず
        // 既定のキーへフォールバックする (旧ファイルの編集ミスの救済)
        match raw.get(*name).and_then(|s| parse_combo(s)) {
            Some(c) => _ = map.insert(c, *action),
            None => unset.extend(parse_combo(default).map(|c| (c, *action))),
        }
    }
    // 既定値は空いているキーにだけ入れる。後から足した操作が、利用者の割り当てを奪わない
    for (c, action) in unset {
        map.entry(c).or_insert(action);
    }
    map
}

/// キー入力からコマンドを解決する (見つからなければ None = 固定キー処理へ)。
pub fn action_for(key: &Key<&str>, m: Modifiers) -> Option<HotAction> {
    let combo = Combo {
        ctrl: m.control(),
        shift: m.shift(),
        alt: m.alt(),
        key: key_name(key)?,
    };
    MAP.read().ok()?.get(&combo).copied()
}

/// 検索の窓のキーのうち、ほかのアプリでも効くように登録するもの。`f3` のように
/// Ctrl も Alt も無い指定は、ほかのアプリのキーを奪うので登録しない。
pub fn global_keys() -> Option<Keys> {
    global_keys_in(&*MAP.read().ok()?)
}

fn global_keys_in(map: &HashMap<Combo, HotAction>) -> Option<Keys> {
    search_keys_in(map).filter(|k| k.ctrl || k.alt)
}

/// 検索の窓のキー。使わない指定 (`none`) なら None。
fn search_keys_in(map: &HashMap<Combo, HotAction>) -> Option<Keys> {
    let (c, _) = map.iter().find(|(_, a)| **a == HotAction::SearchWindow)?;
    (c.key != "none").then(|| Keys {
        ctrl: c.ctrl,
        shift: c.shift,
        alt: c.alt,
        key: c.key.clone(),
    })
}

/// 設定画面に出す、検索の窓のキーと効く範囲。`registered` はほかのアプリの使用中も
/// 効くように登録できたか。
pub fn search_window_label(registered: bool) -> String {
    let keys = MAP.read().ok().and_then(|map| search_keys_in(&map));
    describe(keys, registered)
}

fn describe(keys: Option<Keys>, registered: bool) -> String {
    match keys {
        Some(keys) if registered => format!("{keys} (ほかのアプリの使用中も効く)"),
        Some(keys) => format!("{keys} (FastFiler の使用中だけ効く)"),
        None => "なし".into(),
    }
}

/// 設定ファイルに無い操作を書き足す。後から増えた操作も、ファイルを見れば変えられる。
pub fn add_missing_actions() {
    let Some(path) = config_path() else { return };
    let text = std::fs::read_to_string(&path).unwrap_or_default();
    if let Some(text) = with_missing(&text) {
        let _ = fastfiler_core::persist::write_atomic(&path, &text);
    }
}

/// 足りない操作を末尾に足した設定ファイルの中身。足りているときと、読めないときは None。
fn with_missing(text: &str) -> Option<String> {
    let raw: HashMap<String, String> = serde_json::from_str(text).ok()?;
    let used: Vec<Combo> = raw.values().filter_map(|s| parse_combo(s)).collect();
    let missing = ACTIONS.iter().filter(|(name, ..)| !raw.contains_key(*name));
    let lines: Vec<String> = missing
        .map(|(name, _, default)| {
            // 既定のキーを別の操作に使っているなら、奪わない
            let taken = parse_combo(default).is_some_and(|c| used.contains(&c));
            format!("  \"{name}\": \"{}\"", if taken { "none" } else { default })
        })
        .collect();
    if lines.is_empty() {
        return None;
    }
    // 利用者が書いた部分は、並びも空行もそのまま残す
    let body = text.trim_end().strip_suffix('}')?.trim_end();
    let comma = if raw.is_empty() { "" } else { "," };
    Some(format!("{body}{comma}\n{}\n}}\n", lines.join(",\n")))
}

/// hotkeys.json を再読込する。
pub fn reload() {
    let new = load();
    if let Ok(mut g) = MAP.write() {
        *g = new;
    }
}

/// 設定ファイルパス (設定画面の「ファイルを開く」用)。
pub fn config_path() -> Option<PathBuf> {
    Some(config_dir()?.join("hotkeys.json"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn combo_parse_normalizes() {
        assert_eq!(
            parse_combo("Ctrl+Shift+N"),
            Some(Combo {
                ctrl: true,
                shift: true,
                alt: false,
                key: "n".into()
            })
        );
        assert_eq!(
            parse_combo("f2"),
            Some(Combo {
                ctrl: false,
                shift: false,
                alt: false,
                key: "f2".into()
            })
        );
        assert_eq!(
            parse_combo("alt+left"),
            Some(Combo {
                ctrl: false,
                shift: false,
                alt: true,
                key: "left".into()
            })
        );
        assert_eq!(parse_combo(""), None);
    }

    #[test]
    fn only_keys_with_ctrl_or_alt_are_taken_from_other_apps() {
        let global = |combo| {
            let map = HashMap::from([(parse_combo(combo).unwrap(), HotAction::SearchWindow)]);
            global_keys_in(&map).map(|k| k.key)
        };
        assert_eq!(global("ctrl+alt+f").as_deref(), Some("f"));
        assert_eq!(global("alt+space").as_deref(), Some("space"));
        assert_eq!(global("f3"), None);
        assert_eq!(global("shift+a"), None);
        assert_eq!(global("none"), None);
        // 既定値は登録できる形
        let (_, _, default) = ACTIONS
            .iter()
            .find(|a| a.1 == HotAction::SearchWindow)
            .unwrap();
        assert!(global(default).is_some());
    }

    /// 後から足した操作の既定のキーが、利用者の割り当てを奪わない。
    #[test]
    fn defaults_do_not_take_keys_the_user_assigned() {
        let build = |pairs: &[(&str, &str)]| {
            let raw = pairs.iter().map(|(a, b)| (a.to_string(), b.to_string()));
            build_map(&raw.collect())
        };
        let taken = parse_combo("ctrl+alt+f").unwrap();
        let map = build(&[("search", "Ctrl+Alt+F")]);
        assert_eq!(map[&taken], HotAction::Search);
        assert!(global_keys_in(&map).is_none());

        let map = build(&[("search-window", "ctrl+shift"), ("copy", "ctrl+insert")]);
        assert_eq!(map[&taken], HotAction::SearchWindow, "読めない指定は既定値");
        assert_eq!(map.len(), ACTIONS.len());
    }

    /// 前からある設定ファイルにも、後から増えた操作が載る。
    #[test]
    fn missing_actions_are_added_without_changing_the_rest() {
        let parse = |s: &str| serde_json::from_str::<HashMap<String, String>>(s).unwrap();
        let old =
            "{\n  \"search\": \"ctrl+k\",\n  \"_help\": \"説明\",\n  \"copy\": \"Ctrl+Alt+F\"\n}\n";
        let new = with_missing(old).unwrap();
        let kept = old.trim_end().trim_end_matches('}').trim_end();
        assert!(new.starts_with(kept), "書いてある行は、並びもそのまま");
        let items = parse(&new);
        assert_eq!(items.len(), ACTIONS.len() + 1);
        assert_eq!(items["rename"], "f2");
        assert_eq!(items["search-window"], "none", "使用中のキーは奪わない");
        assert_eq!(
            build_map(&items)[&parse_combo("ctrl+alt+f").unwrap()],
            HotAction::Copy
        );

        assert_eq!(parse(&with_missing("{}").unwrap()).len(), ACTIONS.len());
        assert!(with_missing(&new).is_none(), "足りていれば書かない");
        assert!(
            with_missing("{ \"copy\": ").is_none(),
            "読めないなら触らない"
        );
    }

    #[test]
    fn settings_show_where_the_search_window_key_works() {
        let label = |combo, registered| {
            let map = HashMap::from([(parse_combo(combo).unwrap(), HotAction::SearchWindow)]);
            describe(search_keys_in(&map), registered)
        };
        assert_eq!(
            label("ctrl+alt+f", true),
            "Ctrl+Alt+F (ほかのアプリの使用中も効く)"
        );
        assert_eq!(
            label("ctrl+alt+f", false),
            "Ctrl+Alt+F (FastFiler の使用中だけ効く)"
        );
        assert_eq!(label("none", false), "なし");
        assert_eq!(describe(search_keys_in(&HashMap::new()), false), "なし");
    }

    #[test]
    fn key_names_match_combo_vocabulary() {
        assert_eq!(
            key_name(&Key::Character("N")).as_deref(),
            Some("n") // CapsLock/Shift でも小文字に正規化
        );
        assert_eq!(key_name(&Key::Named(Named::F2)).as_deref(), Some("f2"));
        assert_eq!(
            key_name(&Key::Named(Named::ArrowLeft)).as_deref(),
            Some("left")
        );
    }
}

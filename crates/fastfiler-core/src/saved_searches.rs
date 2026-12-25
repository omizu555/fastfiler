//! 保存した検索の言葉 (検索ボックスの横の ★)。検索の窓とペインの検索で同じ一覧を使う。

use crate::menu::{MenuAction, MenuItem};

/// 保存できる数。メニューは巻き上げられないので、多いと下が画面からはみ出す。
pub const MAX: usize = 20;

pub fn contains(saved: &[String], text: &str) -> bool {
    saved.iter().any(|s| s == text.trim())
}

/// `text` を保存する (`on` が false なら、保存をやめる)。
pub fn keep(saved: &mut Vec<String>, text: &str, on: bool) {
    let text = text.trim();
    if !on {
        saved.retain(|s| s != text);
    } else if !text.is_empty() && !contains(saved, text) && saved.len() < MAX {
        saved.push(text.to_string());
    }
}

/// 検索ボックスの内容が `text` のときに、★ で開くメニュー。
pub fn menu(saved: &[String], text: &str) -> Vec<MenuItem> {
    let text = text.trim();
    let first = if contains(saved, text) {
        let forget = MenuAction::ForgetSearch(text.into());
        MenuItem::leaf("この検索の保存をやめる", forget)
    } else {
        let full = saved.len() >= MAX;
        let label = if full {
            format!("これ以上は保存できません ({MAX} 件まで)")
        } else {
            "この検索を保存".into()
        };
        let save = MenuAction::SaveSearch(text.into());
        MenuItem::leaf(&label, save).disabled(full || text.is_empty())
    };
    // 設定ファイルに直接書き足して、上限を超えていることがある
    let saved = saved.iter().take(MAX);
    let saved = saved.map(|s| MenuItem::leaf(s, MenuAction::UseSearch(s.clone())));
    std::iter::once(first).chain(saved).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn list(words: &[&str]) -> Vec<String> {
        words.iter().map(|w| w.to_string()).collect()
    }

    fn use_it(text: &str) -> MenuAction {
        MenuAction::UseSearch(text.into())
    }

    fn actions(items: &[MenuItem]) -> Vec<MenuAction> {
        items.iter().map(|i| i.action.clone()).collect()
    }

    #[test]
    fn new_words_can_be_saved() {
        let items = menu(&list(&["*.psd", "a b"]), " 報告 ");
        let labels: Vec<_> = items.iter().map(|i| i.label.as_str()).collect();
        assert_eq!(labels, ["この検索を保存", "*.psd", "a b"]);
        let save = MenuAction::SaveSearch("報告".into());
        assert_eq!(actions(&items), [save, use_it("*.psd"), use_it("a b")]);
        assert!(items.iter().all(|i| i.enabled));
    }

    #[test]
    fn saved_words_can_be_forgotten() {
        let items = menu(&list(&["*.psd", "a"]), "a ");
        assert_eq!(items[0].label, "この検索の保存をやめる");
        assert_eq!(items[0].action, MenuAction::ForgetSearch("a".into()));
        assert_eq!(items.len(), 3, "一覧にも残る");
    }

    #[test]
    fn there_is_nothing_to_save_in_an_empty_box() {
        let items = menu(&list(&["a"]), "  ");
        assert!(!items[0].enabled);
        assert!(items[1].enabled, "呼び出しはできる");
    }

    #[test]
    fn a_full_list_says_so() {
        let full: Vec<String> = (0..MAX).map(|i| i.to_string()).collect();
        let items = menu(&full, "new");
        assert_eq!(items[0].label, "これ以上は保存できません (20 件まで)");
        assert!(!items[0].enabled);
        assert_eq!(items.len(), MAX + 1);
        assert!(menu(&full, "3")[0].enabled, "減らすことはできる");

        let mut saved = full.clone();
        keep(&mut saved, "new", true);
        assert_eq!(saved, full);
    }

    #[test]
    fn words_are_kept_once_in_the_order_they_were_saved() {
        let mut saved = vec![];
        for text in ["b", " a ", "b", "  "] {
            keep(&mut saved, text, true);
        }
        assert_eq!(saved, ["b", "a"]);
        assert!(contains(&saved, " a"));
        assert!(!contains(&saved, "A"), "書いたとおりに見分ける");
        keep(&mut saved, "b ", false);
        assert_eq!(saved, ["a"]);
    }
}

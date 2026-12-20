//! 検索の言葉。空白で区切ったすべてを含む名前を探す。
//!
//! - `"…"` で囲むと、中の空白も文字として扱う
//! - `*` か `?` を含む言葉は名前の全体と比べる。含まない言葉は一部と比べる
//! - 大文字と小文字は区別しない (全角の英字なども)

use regex::{Regex, RegexBuilder};

#[derive(Debug, Clone)]
pub struct Query {
    terms: Vec<Regex>,
    /// 台帳 (SQLite) で先に絞るための `LIKE` の形。`matches` より広く拾うことはあっても、
    /// 取りこぼしはしない。逃がし文字は `\`。
    like: Vec<String>,
    like_is_exact: bool,
}

impl Query {
    /// 探す言葉が無ければ None。
    pub fn parse(text: &str) -> Option<Self> {
        let words = split(text);
        if words.is_empty() {
            return None;
        }
        let mut q = Self {
            terms: Vec::new(),
            like: Vec::new(),
            like_is_exact: true,
        };
        for word in &words {
            q.add(word)?;
        }
        Some(q)
    }

    fn add(&mut self, word: &str) -> Option<()> {
        let whole = word.contains(['*', '?']);
        let (mut re, mut like) = (String::new(), String::new());
        for c in word.chars() {
            match c {
                '*' => {
                    re.push_str(".*");
                    like.push('%');
                }
                '?' => {
                    re.push('.');
                    like.push('_');
                }
                _ => {
                    re.push_str(&regex::escape(c.encode_utf8(&mut [0; 4])));
                    if !c.is_ascii() && (c.is_lowercase() || c.is_uppercase()) {
                        like.push('%');
                        self.like_is_exact = false;
                    } else {
                        if matches!(c, '%' | '_' | '\\') {
                            like.push('\\');
                        }
                        like.push(c);
                    }
                }
            }
        }
        if whole {
            re = format!("^{re}$");
        } else {
            like = format!("%{like}%");
        }
        let mut builder = RegexBuilder::new(&re);
        builder.case_insensitive(true).dot_matches_new_line(true);
        // 失敗するのは、とても長い文字列を貼り付けて正規表現の上限を超えたときだけ
        self.terms.push(builder.build().ok()?);
        self.like.push(like);
        Some(())
    }

    pub fn matches(&self, name: &str) -> bool {
        self.terms.iter().all(|t| t.is_match(name))
    }

    pub fn like(&self) -> &[String] {
        &self.like
    }

    /// `like` だけで `matches` と同じ結果になるか。SQLite が大文字と小文字を同じと
    /// みなすのは半角の英字だけなので、それ以外の英字などがあれば確かめ直しが要る。
    pub fn like_is_exact(&self) -> bool {
        self.like_is_exact
    }
}

/// 空白で区切る。引用符は取り除き、その中の空白では区切らない。
fn split(text: &str) -> Vec<String> {
    let mut words = vec![String::new()];
    let mut quoted = false;
    for c in text.chars() {
        match c {
            '"' => quoted = !quoted,
            c if c.is_whitespace() && !quoted => words.push(String::new()),
            c => words.last_mut().expect("空にはならない").push(c),
        }
    }
    words.retain(|w| !w.is_empty());
    words
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hits(text: &str, names: &[&str]) -> Vec<String> {
        let q = Query::parse(text).unwrap();
        let hit = names.iter().filter(|n| q.matches(n));
        hit.map(|n| n.to_string()).collect()
    }

    #[test]
    fn every_word_must_appear_somewhere_in_the_name() {
        let names = ["2026 見積書.xlsx", "見積書.xlsx", "2026.txt"];
        assert_eq!(hits("見積 2026", &names), ["2026 見積書.xlsx"]);
        assert_eq!(
            hits("見積　2026", &names),
            ["2026 見積書.xlsx"],
            "全角の空白も区切り"
        );
    }

    #[test]
    fn quotes_keep_spaces_together() {
        let names = ["my report.txt", "report my.txt"];
        assert_eq!(hits("\"my report\"", &names), ["my report.txt"]);
        assert_eq!(
            hits("\"my rep", &names),
            ["my report.txt"],
            "閉じ忘れても探せる"
        );
        assert_eq!(hits("\"my r\"eport", &names), ["my report.txt"]);
    }

    #[test]
    fn wildcards_compare_the_whole_name() {
        let names = ["main.rs", "main.rs.bak", "a1.rs", "README"];
        assert_eq!(hits("*.rs", &names), ["main.rs", "a1.rs"]);
        assert_eq!(hits("a?.rs", &names), ["a1.rs"]);
        assert_eq!(
            hits("*.rs main", &names),
            ["main.rs"],
            "ほかの言葉と合わせる"
        );
    }

    #[test]
    fn case_is_ignored_for_wide_letters_too() {
        let names = ["REPORT.TXT", "ＡＢＣ資料.txt", "Ünal.txt"];
        assert_eq!(hits("report", &names), ["REPORT.TXT"]);
        assert_eq!(hits("ａｂｃ", &names), ["ＡＢＣ資料.txt"]);
        assert_eq!(hits("ünal", &names), ["Ünal.txt"]);
    }

    #[test]
    fn regex_and_like_symbols_are_plain_characters() {
        let names = ["a.b", "axb", "100%", "1000", "a_b", "c++ [1].txt", "a\\b"];
        assert_eq!(hits("a.b", &names), ["a.b"]);
        assert_eq!(hits("c++ [1]", &names), ["c++ [1].txt"]);
        assert_eq!(hits("100%", &names), ["100%"]);
        assert_eq!(Query::parse("100%_\\").unwrap().like(), ["%100\\%\\_\\\\%"]);
    }

    #[test]
    fn nothing_to_look_for() {
        for text in ["", "  ", "　", "\"\""] {
            assert!(Query::parse(text).is_none(), "{text:?}");
        }
        assert_eq!(
            hits("\" \"", &["a b", "ab"]),
            ["a b"],
            "空白そのものは探せる"
        );
    }

    #[test]
    fn like_narrows_without_missing() {
        let like = |t: &str| {
            let q = Query::parse(t).unwrap();
            (q.like().to_vec(), q.like_is_exact())
        };
        assert_eq!(
            like("見積 Ab"),
            (vec!["%見積%".into(), "%Ab%".into()], true)
        );
        assert_eq!(like("*.rs"), (vec!["%.rs".into()], true));
        assert_eq!(like("a?c*"), (vec!["a_c%".into()], true));
        // 全角の英字は、SQLite では大文字と小文字が別の文字になる
        assert_eq!(like("Ａx"), (vec!["%%x%".into()], false));
    }
}

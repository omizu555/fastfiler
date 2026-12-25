//! 検索の言葉。空白で区切ったすべてを含む名前を探す。
//!
//! - `"…"` で囲むと、中の空白も文字として扱う
//! - `*` か `?` を含む言葉は名前の全体と比べる。含まない言葉は一部と比べる
//! - 大文字と小文字は区別しない (全角の英字なども)
//! - `E:\…` か `\\…` で始まる言葉は、名前ではなく探すフォルダになる

use std::fmt;
use std::path::{Path, PathBuf};

use regex::{Regex, RegexBuilder};
use regex_syntax::hir::{ClassUnicode, ClassUnicodeRange};

#[derive(Debug, Clone)]
pub struct Query {
    folder: Option<PathBuf>,
    terms: Vec<Regex>,
    /// 台帳 (SQLite) で先に絞るための `LIKE` の形。言葉ごとに、どれかに合えばよい。
    /// `matches` より広く拾うことはあっても、取りこぼしはしない。逃がし文字は `\`。
    like: Vec<Vec<String>>,
    like_is_exact: bool,
}

/// 書いたフォルダが見つからないときに添える、直し方。
pub const QUOTE_HINT: &str = "空白を含むパスは \" で囲んでください";

/// 探せない書き方。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Invalid {
    /// 探す言葉が無い。
    Empty,
    /// 探す場所だけで、名前が無い。
    NoName,
    /// 探す場所が 2 つ以上ある。
    ManyFolders,
}

impl fmt::Display for Invalid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Empty => "探す言葉がありません",
            Self::NoName => "このフォルダの下で探す名前も入れてください (全部なら *)",
            Self::ManyFolders => "探すフォルダは 1 つだけ指定できます",
        })
    }
}

impl Query {
    pub fn parse(text: &str) -> Result<Self, Invalid> {
        let words = split(text);
        if words.is_empty() {
            return Err(Invalid::Empty);
        }
        let mut q = Self {
            folder: None,
            terms: Vec::new(),
            like: Vec::new(),
            like_is_exact: true,
        };
        for word in &words {
            match folder(word) {
                Some(_) if q.folder.is_some() => return Err(Invalid::ManyFolders),
                Some(path) => q.folder = Some(path),
                None => q.add(word).ok_or(Invalid::Empty)?,
            }
        }
        if q.terms.is_empty() {
            return Err(Invalid::NoName);
        }
        Ok(q)
    }

    /// 探す場所。指定が無ければ None。
    pub fn folder(&self) -> Option<&Path> {
        self.folder.as_deref()
    }

    fn add(&mut self, word: &str) -> Option<()> {
        let whole = word.contains(['*', '?']);
        let edge = if whole { "" } else { "%" };
        let (mut re, mut like) = (String::new(), vec![edge.to_string()]);
        for c in word.chars() {
            let (as_re, as_like) = match c {
                '*' => (".*".into(), "%".into()),
                '?' => (".".into(), "_".into()),
                '%' | '_' | '\\' => (regex::escape(&c.to_string()), format!("\\{c}")),
                _ => (regex::escape(&c.to_string()), c.to_string()),
            };
            re.push_str(&as_re);
            let cases = if c.is_ascii() { vec![c] } else { cases(c) };
            if cases.len() > 1 && like.len() == 1 {
                let start = like.remove(0);
                like.extend(cases.iter().map(|c| format!("{start}{c}")));
                continue;
            }
            // 2 文字目からは組み合わせが増えすぎるので、どの文字でもよいことにする
            self.like_is_exact &= cases.len() == 1;
            let next = if cases.len() == 1 { &as_like } else { "_" };
            like.iter_mut().for_each(|l| l.push_str(next));
        }
        like.iter_mut().for_each(|l| l.push_str(edge));
        if whole {
            re = format!("^{re}$");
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

    pub fn like(&self) -> &[Vec<String>] {
        &self.like
    }

    /// `like` だけで `matches` と同じ結果になるか。SQLite が大文字と小文字を同じと
    /// みなすのは半角の英字だけなので、それ以外の英字などがあれば確かめ直しが要る。
    pub fn like_is_exact(&self) -> bool {
        self.like_is_exact
    }
}

/// `matches` が同じとみなす文字 (大文字と小文字)。`c` 自身も入る。
fn cases(c: char) -> Vec<char> {
    let mut class = ClassUnicode::new([ClassUnicodeRange::new(c, c)]);
    class.case_fold_simple();
    class.iter().flat_map(|r| r.start()..=r.end()).collect()
}

/// 言葉が場所の全体のパスなら、そのフォルダ。ファイル名には使えない書き方なので、
/// 名前を探す言葉とは紛れない。
fn folder(word: &str) -> Option<PathBuf> {
    let path = word.trim_end_matches('\\');
    match word.as_bytes() {
        [drive, b':'] | [drive, b':', b'\\', ..] if drive.is_ascii_alphabetic() => {
            // `C:` だけだと、そのドライブで今いるフォルダの意味になる
            let top = if path.len() == 2 { "\\" } else { "" };
            Some(format!("{path}{top}").into())
        }
        [b'\\', b'\\', ..] if !path.is_empty() => Some(path.into()),
        _ => None,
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
        assert_eq!(
            Query::parse("100%_\\").unwrap().like(),
            [["%100\\%\\_\\\\%"]]
        );
    }

    #[test]
    fn nothing_to_look_for() {
        for text in ["", "  ", "　", "\"\""] {
            assert_eq!(Query::parse(text).unwrap_err(), Invalid::Empty, "{text:?}");
        }
        assert_eq!(
            hits("\" \"", &["a b", "ab"]),
            ["a b"],
            "空白そのものは探せる"
        );
    }

    #[test]
    fn a_full_path_says_where_to_look() {
        for (text, folder) in [
            (r"E:\temp 報告", r"E:\temp"),
            (r"報告 E:\temp\", r"E:\temp"),
            (r#""E:\my docs" 報告"#, r"E:\my docs"),
            (r"e: 報告", r"e:\"),
            (r"C:\ 報告", r"C:\"),
            (r"\\sv\share\資料　報告", r"\\sv\share\資料"),
        ] {
            let q = Query::parse(text).unwrap();
            assert_eq!(q.folder(), Some(Path::new(folder)), "{text}");
            assert_eq!(q.like(), [["%報告%"]], "名前としては探さない: {text}");
            assert!(q.matches("報告.txt"), "{text}");
        }
    }

    #[test]
    fn other_words_are_names() {
        for text in ["報告", "E:memo", r"temp\報告", r"\temp", r"\\", "ab:"] {
            assert_eq!(Query::parse(text).unwrap().folder(), None, "{text}");
        }
    }

    #[test]
    fn a_folder_comes_alone_and_with_a_name() {
        let why = |text| Query::parse(text).map(|_| ()).unwrap_err();
        assert_eq!(why(r"E:\temp"), Invalid::NoName);
        assert_eq!(why(r"C:\a 報告 D:\b"), Invalid::ManyFolders);
        assert_eq!(why(r"C:\a D:\b"), Invalid::ManyFolders);
    }

    #[test]
    fn like_narrows_without_missing() {
        let check = |text: &str, like: &[&[&str]], exact: bool| {
            let q = Query::parse(text).unwrap();
            assert_eq!(q.like(), like, "{text}");
            assert_eq!(q.like_is_exact(), exact, "{text}");
        };
        check("見積 Ab", &[&["%見積%"], &["%Ab%"]], true);
        check("*.rs", &[&["%.rs"]], true);
        check("a?c*", &[&["a_c%"]], true);
        // 全角の英字は、SQLite では大文字と小文字が別の文字になる
        check("Ａx", &[&["%Ａx%", "%ａx%"]], true);
        check("xａＢ", &[&["%xＡ_%", "%xａ_%"]], false);
        check("ａ* b", &[&["Ａ%", "ａ%"], &["%b%"]], true);
        check("ς", &[&["%Σ%", "%ς%", "%σ%"]], true);
    }
}

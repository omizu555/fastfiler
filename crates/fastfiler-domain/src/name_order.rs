//! 名前の並び順 — エクスプローラーと同じ「数字は数値として比べる」順序。
//!
//! `StrCmpLogicalW` を比較のたびに呼ぶ代わりに、OS のソートキーを名前ごとに
//! 1 回だけ作ってバイト列で比べる (10 万件で約 40ms。比較が必ず推移的になり、
//! ソートの前提も崩れない)。結果は一般的な名前で `StrCmpLogicalW` と一致する
//! (`'` や `-` などの記号が絡むとまれに前後する)。

use windows::core::PCWSTR;
use windows::Win32::Foundation::LPARAM;
use windows::Win32::Globalization::{
    LCMapStringEx, LCMAP_SORTKEY, NORM_IGNORECASE, SORT_DIGITSASNUMBERS,
};

/// 名前の比較用キー。キー同士のバイト列比較が名前の並び順になる。
/// 作れない名前 (空文字など) は空のキー = 先頭。
pub fn sort_key(name: &str) -> Vec<u8> {
    let src: Vec<u16> = name.encode_utf16().collect();
    let flags = LCMAP_SORTKEY | NORM_IGNORECASE.0 | SORT_DIGITSASNUMBERS.0;
    // ロケール名 NULL = ユーザーの既定 (エクスプローラーと同じ)
    let map = |dst: Option<&mut [u16]>| unsafe {
        LCMapStringEx(PCWSTR::null(), flags, &src, dst, None, None, LPARAM(0))
    };
    let len = map(None).max(0) as usize;
    // LCMAP_SORTKEY の長さは**バイト数** — u16 で len 個確保すれば必ず収まる
    let mut buf = vec![0u16; len];
    let written = map(Some(&mut buf)).clamp(0, len as i32) as usize;
    let mut key: Vec<u8> = buf.iter().flat_map(|u| u.to_ne_bytes()).collect();
    key.truncate(written);
    key
}

/// 各名前の順位 (1 始まり、同順位あり)。一覧はこの数値だけ持てばよく、
/// 並べ替えのたびに文字列を比べずに済む。
pub fn ranks<'a>(names: impl IntoIterator<Item = &'a str>) -> Vec<u32> {
    let mut keyed: Vec<(Vec<u8>, usize)> = names
        .into_iter()
        .enumerate()
        .map(|(i, name)| (sort_key(name), i))
        .collect();
    keyed.sort_unstable();
    let mut ranks = vec![0; keyed.len()];
    let mut rank = 0;
    let mut prev: Option<&[u8]> = None;
    for (key, i) in &keyed {
        if prev != Some(key) {
            rank += 1;
            prev = Some(key);
        }
        ranks[*i] = rank;
    }
    ranks
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wstr::to_wide_z;
    use windows::Win32::UI::Shell::StrCmpLogicalW;

    #[test]
    fn agrees_with_explorer_on_ordinary_names() {
        let names = [
            "file1.txt",
            "File2.txt",
            "file10.txt",
            "file1 (2).txt",
            "v1.9",
            "v1.10",
            "a",
            "B",
            "_memo",
            "第2章",
            "第10章",
            "写真",
            "議事録20240101",
            "議事録20231231",
            "あ",
            "ア",
            "カ",
            "がっこう",
            "２",
            "10",
            "1",
            "100%.txt",
            "[x]",
            "(x)",
            ".gitignore",
            "README.md",
            "資料 最新",
            "資料_最新",
            "999999999999999999999999",
            "龍",
            "亜",
        ];
        for a in names {
            for b in names {
                let (wa, wb) = (to_wide_z(a), to_wide_z(b));
                let shell =
                    unsafe { StrCmpLogicalW(PCWSTR(wa.as_ptr()), PCWSTR(wb.as_ptr())) }.cmp(&0);
                assert_eq!(sort_key(a).cmp(&sort_key(b)), shell, "{a} と {b}");
            }
        }
    }

    #[test]
    fn ranks_follow_input_positions_and_share_ties() {
        assert_eq!(ranks(["b10", "a", "b2", "A"]), [3, 1, 2, 1]);
        assert!(ranks([]).is_empty());
        // 空文字でも落ちない
        assert_eq!(ranks(["x", ""]), [2, 1]);
    }
}

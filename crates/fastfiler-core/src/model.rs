//! アプリ状態の骨格 (計画書 §5.2)。
//!
//! Phase 1: 単一ペインの一覧状態 (`PaneState`) と行モデル (`Entry`)。
//! Phase 3 で `AppModel` (タブ + BSP) がこの上に乗る。

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use slotmap::new_key_type;

use crate::format;

new_key_type! {
    /// ペインの識別子。GPUI 版の `EntityId` に相当する。
    /// 所有は常に `AppModel` の SlotMap にあり、ID はただの参照。
    pub struct PaneId;
}

/// 一覧の 1 行。表示テキストとソートキーは生成時に前計算する (計画書 §9-4)。
///
/// domain の `fs::FileEntry` から GUI 層で変換する (core は domain に依存しない —
/// OS 操作なしで単体テストできる層を保つため。計画書 §5.1)。
#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    // 生成後は不変なので Box<str> (16B) — String (24B) だと 10 万行フォルダで
    // 約 5MB 余計に常駐する (フィールド 6 本 × 8B/行)
    pub name: Box<str>,
    pub is_dir: bool,
    pub size: u64,
    /// unix 秒 (0 以下 = 不明)。
    pub modified: i64,
    /// 拡張子 (小文字、ドットなし)。
    pub ext: Option<Box<str>>,
    pub hidden: bool,
    /// 一覧内での名前順の順位。エクスプローラーと同じ順序は OS の照合機能が要るため
    /// 読み込み側 (GUI 層) が付ける。0 = 未設定 (名前の文字コード順で代替)。
    pub name_rank: u32,
    // ---- 前計算 (表示・ソート用) ----
    pub name_lower: Box<str>,
    pub size_text: Box<str>,
    pub modified_text: Box<str>,
    pub kind_text: Box<str>,
}

/// 名前より後に分かる情報。
#[derive(Debug, Clone, PartialEq)]
pub struct Details {
    pub size: u64,
    /// unix 秒 (0 以下 = 不明)。
    pub modified: i64,
}

impl Entry {
    pub fn new(
        name: String,
        is_dir: bool,
        size: u64,
        modified: i64,
        ext: Option<String>,
        hidden: bool,
    ) -> Self {
        // 供給元は概ね小文字済みだが、検索ヒット等は生の拡張子を渡すため正規化は必須
        let ext = ext.map(|e| e.to_lowercase().into_boxed_str());
        let name_lower = name.to_lowercase().into_boxed_str();
        let size_text = if is_dir {
            "".into()
        } else {
            format::human_size(size).into_boxed_str()
        };
        let modified_text = format::format_modified(modified).into_boxed_str();
        let kind_text = format::kind_text(is_dir, ext.as_deref()).into_boxed_str();
        Self {
            name: name.into_boxed_str(),
            is_dir,
            size,
            modified,
            ext,
            hidden,
            name_rank: 0,
            name_lower,
            size_text,
            modified_text,
            kind_text,
        }
    }

    /// 検索で見つかった項目。サイズと日時は、`fill` するまで空のまま見せる。
    pub fn found(name: String, is_dir: bool) -> Self {
        let ext = (!is_dir)
            .then(|| name.rsplit_once('.').map(|(_, e)| e.to_string()))
            .flatten();
        Self {
            size_text: "".into(),
            ..Self::new(name, is_dir, 0, 0, ext, false)
        }
    }

    pub fn fill(&mut self, details: &Details) {
        self.modified = details.modified;
        self.modified_text = format::format_modified(details.modified).into();
        if !self.is_dir {
            self.size = details.size;
            self.size_text = format::human_size(details.size).into();
        }
    }

    /// アイコン共有キー: フォルダ = "/" / 拡張子あり = ext 小文字 / なし = ""。
    /// ("/" はファイル名に使えない文字なので拡張子と衝突しない)。
    /// is_dir と ext から導出できるためフィールドとしては持たない
    /// (String で持つと 10 万行で約 5-7MB の無駄な常駐になる)。
    pub fn icon_key(&self) -> &str {
        if self.is_dir {
            "/"
        } else {
            self.ext.as_deref().unwrap_or("")
        }
    }
}

/// 一覧の列。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Column {
    Name,
    /// 入っているフォルダ (検索の窓だけ)。
    Folder,
    Modified,
    Size,
    Type,
}

/// ソート状態。列見出しクリックで同列なら昇降トグル、別列なら昇順から。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SortState {
    pub col: Column,
    pub asc: bool,
}

impl Default for SortState {
    fn default() -> Self {
        Self {
            col: Column::Name,
            asc: true,
        }
    }
}

/// 並び順の比較器 (sort_entries と、選択 index を保ったままの並べ替え
/// [update.rs の HeaderClicked] で共用する)。
pub fn entry_cmp(a: &Entry, b: &Entry, sort: SortState) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    let dir_ord = b.is_dir.cmp(&a.is_dir); // dir(true) を先頭へ
    if dir_ord != Ordering::Equal {
        return dir_ord;
    }
    let by_name = || {
        a.name_rank
            .cmp(&b.name_rank)
            .then_with(|| a.name_lower.cmp(&b.name_lower))
    };
    let ord = match sort.col {
        // フォルダは Entry が知らないので、検索の窓が自分で比べる
        Column::Name | Column::Folder => by_name(),
        Column::Modified => a.modified.cmp(&b.modified),
        Column::Size => a.size.cmp(&b.size),
        Column::Type => a.ext.cmp(&b.ext).then_with(by_name),
    };
    if sort.asc {
        ord
    } else {
        ord.reverse()
    }
}

/// フォルダ常に先頭 + 列キー比較 (GPUI 版 pane.rs:525 と同一規則)。
pub fn sort_entries(entries: &mut [Entry], sort: SortState) {
    entries.sort_by(|a, b| entry_cmp(a, b, sort));
}

/// ペインのオーバーレイ状態 (計画書 §10-3: 8 個の Option を 1 enum に)。
/// 常に高々 1 つ。キー入力は「Overlay があれば Overlay へ、なければ一覧へ」。
#[derive(Debug, Clone, PartialEq)]
pub enum Overlay {
    /// パスバー直接入力 (F-304)。
    PathEdit { value: String },
    /// 入力モーダル (F2 リネーム / F7 新規フォルダ / F8 新規ファイル)。
    /// value は kind.is_multiline() のとき複数行を許す (1 行 1 フォルダの一括作成)。
    Modal { kind: ModalKind, value: String },
    /// 同名衝突ダイアログ (F-503)。
    Conflict { plan: crate::transfer::TransferPlan },
    /// 仮想ファイル貼り付け (RDP/Outlook) の同名衝突ダイアログ。ボタンは
    /// Conflict と同じ PaneMsg::Conflict(choice) で確定する。
    VirtualConflict { plan: crate::transfer::VirtualPlan },
    /// ごみ箱に入らない項目を完全に削除してよいかの確認。
    DeleteForever { paths: Vec<std::path::PathBuf> },
    /// 右ボタン D&D のドロップメニュー (F-605)。
    DropMenu {
        items: Vec<crate::menu::MenuItem>,
        at: (f32, f32),
        paths: Vec<std::path::PathBuf>,
        dest: std::path::PathBuf,
    },
    /// 検索ボックスの ★ のメニュー。
    SavedSearches { items: Vec<crate::menu::MenuItem> },
    /// 右クリックメニュー (F-904)。at はウィンドウ座標。
    ContextMenu {
        items: Vec<crate::menu::MenuItem>,
        at: (f32, f32),
        /// クリックで開いているサブメニューの index チェーン (最大 3 階層)。
        open_path: Vec<usize>,
        /// 行の上で開いた場合の行 index (開く/リネーム等の対象)。
        target_row: Option<usize>,
        /// テンプレートフォルダのパス (OpenTemplatesDir 用)。
        templates_dir: String,
    },
}

/// 入力モーダルの種類 (GPUI 版 ModalKind と同じ 3 種)。
#[derive(Debug, Clone, PartialEq)]
pub enum ModalKind {
    Rename { original: String },
    NewFolder,
    NewFile,
}

impl ModalKind {
    /// 複数行入力を許すモーダルか (現状 NewFolder のみ — 1 行 1 フォルダの
    /// 一括作成)。core の確定経路 (update.rs の ModalCommit) と GUI のエディタ
    /// 選択 (fastfiler-iced app.rs) の両方がこの述語から導出される —
    /// 新たな複数行モーダルを足すときはここを true にするだけで両層が揃う。
    pub fn is_multiline(&self) -> bool {
        matches!(self, ModalKind::NewFolder)
    }
}

/// 検索バーの状態 (F-701/F-702)。
#[derive(Debug, Clone, PartialEq, Default)]
pub struct SearchUi {
    pub query: String,
    /// 実行中の検索 job id (結果の突き合わせ)。
    pub job_id: Option<u64>,
    pub running: bool,
    /// Enter 済み = 結果リスト表示中 (一覧と切替)。
    pub showing: bool,
    /// 結果 (Entry 化して FileList で表示)。フルパスは search_paths と同順。
    pub hits: Vec<Entry>,
    pub hit_paths: Vec<(std::path::PathBuf, bool)>,
    pub summary: Option<String>,
    /// 結果が欠けているかもしれない理由など (フッタに出す。検索を閉じると消える)。
    pub note: Option<String>,
}

/// 実行中のファイルジョブ (フッタの進捗表示 + キャンセル対象)。
#[derive(Debug, Clone, PartialEq)]
pub struct JobStatus {
    pub id: u64,
    pub kind: String,
    pub done_files: u64,
    /// 0 = まだ数えている。
    pub total_files: u64,
    pub done_bytes: u64,
    pub total_bytes: u64,
    pub current: String,
}

impl JobStatus {
    /// フッタの進捗表示。
    pub fn summary(&self) -> String {
        let label = match self.kind.as_str() {
            "move" => "移動中",
            "delete" => "削除中",
            _ => "コピー中",
        };
        let count = if self.total_files == 0 {
            format!("{} 件 (全体を計算中)", self.done_files)
        } else {
            format!("{}/{}", self.done_files, self.total_files)
        };
        let name = Path::new(&self.current)
            .file_name()
            .map_or(self.current.as_str().into(), |n| n.to_string_lossy());
        format!("{label}: {count} — {name}")
    }
}

/// 1 ペインの一覧状態 (Phase 1〜2 スコープ)。
#[derive(Debug)]
pub struct PaneState {
    pub cur_path: PathBuf,
    pub entries: Vec<Entry>,
    /// 読み込み中 (連続ナビゲーションのキャンセルは世代番号で行う)。
    pub loading: bool,
    /// 読み込み世代。navigate のたびに +1 し、古い世代の結果は捨てる。
    pub load_gen: u64,
    pub load_error: Option<String>,
    pub sort: SortState,
    // ---- ナビゲーション履歴 (F-303。ペイン単位、GPUI 版と同じ) ----
    pub history_back: Vec<PathBuf>,
    pub history_fwd: Vec<PathBuf>,
    // ---- オーバーレイ (モーダル系。§10-3) ----
    pub overlay: Option<Overlay>,
    /// watcher デバウンスの通し番号 (150ms 以内の連続変化を 1 回の reload に潰す)。
    pub reload_seq: u64,
    /// 実行中ジョブ (高々 1 つ — GPUI 版と同じ)。
    pub job: Option<JobStatus>,
    /// 検索バー (F-701)。Some = バー表示中。一覧は表示されたまま。
    pub search: Option<SearchUi>,
    /// フッタの一時メッセージ (エラー / 完了通知)。
    pub status_msg: Option<String>,
    // ---- 選択モデル (selection.rs に操作を実装) ----
    pub cursor: Option<usize>,
    pub selected: BTreeSet<usize>,
    pub anchor: Option<usize>,
    /// 次回 Loaded 時にこの名前へカーソルを合わせる (親へ戻ったとき等)。
    pub pending_cursor_name: Option<String>,
    /// 修飾なしで選択済み行を押下したとき、単一選択への確定を Release まで
    /// 保留している行 (エクスプローラ準拠 — 複数選択のままドラッグを始めるため)。
    pub pending_click: Option<usize>,
    /// 文字キージャンプの入力途中の文字列 (小文字) と最後の打鍵時刻 ms。
    pub typed: (String, u64),
    /// 現在 `entries` に表示している一覧のパス (Loaded 時に確定)。
    /// 移動先の読み込みに失敗したとき、ここへ cur_path を戻す。
    pub loaded_path: Option<PathBuf>,
    /// 最後に分かった空き容量と、それを調べたパス。表示は `disk_free()` を使う
    /// (別ドライブの値を出さないため)。
    pub free_space: Option<(PathBuf, u64)>,
    // ---- ビュー幾何 (スクロールは core が所有し、単体テスト可能にする) ----
    /// 列幅 [更新日時, サイズ, 種類] px (F-402。名前列が残りを吸収)。
    pub col_widths: [f32; 3],
    pub scroll_offset: f32,
    /// 一覧ビューポートの高さ px (FileList から通知される)。
    pub viewport_h: f32,
    /// 行高 px (Phase 6 でフォントサイズ追従)。
    pub row_h: f32,
}

/// GPUI 版の既定列幅 (セッション未保存時)。
pub const DEFAULT_COL_WIDTHS: [f32; 3] = [140.0, 90.0, 90.0];
pub const DEFAULT_ROW_H: f32 = 24.0;
/// 列幅ドラッグの範囲 (USAGE.md §2: 40〜400px)。
pub const COL_W_MIN: f32 = 40.0;
pub const COL_W_MAX: f32 = 400.0;

/// パス区切りの正規化 (連続 `\` を 1 つに / `/` を `\` に / 末尾区切り・`.` を除去)。
///
/// ドライブ列挙 (`"D:\"`) 由来の組み立てミスやユーザー入力の表記ゆれで
/// `D:\\AI` のようなパスが cur_path に入ると、Path 同士の比較 (components
/// ベース) は通るのに文字列比較 (watcher の一致判定・表示) だけが狂う。
/// cur_path に入るパスは必ずここを通す (PaneState::new / set_path_and_load)。
pub fn normalize_path(path: &Path) -> PathBuf {
    path.components().collect()
}

/// 同じドライブ (または同じ共有フォルダ) のパスか。
pub fn same_drive(a: &Path, b: &Path) -> bool {
    a.components().next() == b.components().next()
}

impl PaneState {
    pub fn new(cur_path: PathBuf) -> Self {
        Self {
            cur_path: normalize_path(&cur_path),
            entries: Vec::new(),
            loading: false,
            load_gen: 0,
            load_error: None,
            sort: SortState::default(),
            history_back: Vec::new(),
            history_fwd: Vec::new(),
            overlay: None,
            reload_seq: 0,
            job: None,
            search: None,
            status_msg: None,
            cursor: None,
            selected: BTreeSet::new(),
            anchor: None,
            pending_cursor_name: None,
            pending_click: None,
            typed: Default::default(),
            loaded_path: None,
            free_space: None,
            col_widths: DEFAULT_COL_WIDTHS,
            scroll_offset: 0.0,
            viewport_h: 0.0,
            row_h: DEFAULT_ROW_H,
        }
    }

    /// 表示中リストの行数 (検索結果リスト表示中は hits — F-701)。
    /// 選択・キーナビ・スクロールはこの長さを基準にする。
    pub fn visible_len(&self) -> usize {
        match &self.search {
            Some(s) if s.showing => s.hits.len(),
            _ => self.entries.len(),
        }
    }

    /// 検索結果リストを表示中か。
    pub fn showing_search(&self) -> bool {
        self.search.as_ref().is_some_and(|s| s.showing)
    }

    /// フッタの既定表示 (項目数と、選択中なら個数と合計サイズ)。
    pub fn footer_summary(&self) -> String {
        let mut s = format!("{} 項目", self.entries.len());
        if self.selected.is_empty() {
            return s;
        }
        s += &format!(" / {} 個を選択", self.selected.len());
        if self.showing_search() {
            return s; // 検索結果の行はサイズを持たない
        }
        let (mut files, mut bytes) = (0, 0u64);
        for e in self.selected.iter().filter_map(|&i| self.entries.get(i)) {
            if !e.is_dir {
                files += 1;
                bytes += e.size;
            }
        }
        if files > 0 {
            let note = if files < self.selected.len() {
                "、フォルダを除く"
            } else {
                ""
            };
            s += &format!(" ({}{note})", format::human_size(bytes));
        }
        s
    }

    /// フッタに件数の代わりに出す知らせ。
    pub fn footer_note(&self) -> Option<&str> {
        let search = self.search.as_ref().and_then(|s| s.note.as_ref());
        self.status_msg.as_ref().or(search).map(String::as_str)
    }

    /// 表示中フォルダのあるドライブの空き容量 (まだ分からなければ None)。
    pub fn disk_free(&self) -> Option<u64> {
        let (path, bytes) = self.free_space.as_ref()?;
        same_drive(path, &self.cur_path).then_some(*bytes)
    }

    /// スクロール可能量の上限。
    pub fn max_scroll(&self) -> f32 {
        (self.visible_len() as f32 * self.row_h - self.viewport_h).max(0.0)
    }

    /// 一覧の高さが変わった。見えていたカーソル行は、見えたままにする (自分でスクロールして
    /// 見えなくした行へは戻さない)。高さがまだ分からなかった間は、見えていたものとみなす。
    pub fn set_viewport_h(&mut self, height: f32) {
        let was_visible = self.cursor.is_some_and(|ix| {
            let y = ix as f32 * self.row_h - self.scroll_offset;
            // 1px は計算の端数の分
            self.viewport_h == 0.0 || (y > -1.0 && y + self.row_h < self.viewport_h + 1.0)
        });
        self.viewport_h = height;
        if was_visible {
            self.ensure_cursor_visible();
        }
        self.scroll_offset = self.scroll_offset.clamp(0.0, self.max_scroll());
    }

    /// カーソル行が可視範囲に入るよう scroll_offset を調整する。
    pub fn ensure_cursor_visible(&mut self) {
        let Some(ix) = self.cursor else { return };
        let offset = crate::scrollbar::offset_showing(
            ix as f32 * self.row_h,
            self.row_h,
            self.viewport_h,
            self.scroll_offset,
        );
        self.scroll_offset = offset.clamp(0.0, self.max_scroll());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(crate) fn e(name: &str, is_dir: bool) -> Entry {
        let ext = (!is_dir)
            .then(|| name.rsplit_once('.').map(|(_, e)| e.to_string()))
            .flatten();
        Entry::new(name.to_string(), is_dir, 10, 1_700_000_000, ext, false)
    }

    #[test]
    fn normalize_path_fixes_separator_variants() {
        // 実機報告: ドライブ列挙由来の "D:\\AI" (二重区切り) が cur_path に入り、
        // パスバー表示と文字列比較が狂う。文字列レベルで正すことを確認する
        let s = |p: &str| normalize_path(Path::new(p)).to_string_lossy().to_string();
        assert_eq!(s("D:\\\\AI\\comfy\\output"), "D:\\AI\\comfy\\output");
        assert_eq!(s("D:/AI/comfy"), "D:\\AI\\comfy"); // スラッシュ入力
        assert_eq!(s("D:\\AI\\"), "D:\\AI"); // 末尾区切り
        assert_eq!(s("C:\\"), "C:\\"); // ドライブルートは不変
        assert_eq!(s("\\\\nas\\share\\a"), "\\\\nas\\share\\a"); // UNC は不変

        // PaneState::new も同じ正規化を通す
        let p = PaneState::new(PathBuf::from("D:\\\\AI"));
        assert_eq!(p.cur_path.to_string_lossy(), "D:\\AI");
    }

    #[test]
    fn sort_dirs_first_then_name_case_insensitive() {
        let mut v = vec![e("b.txt", false), e("Alpha", true), e("A.txt", false)];
        sort_entries(&mut v, SortState::default());
        let names: Vec<_> = v.iter().map(|x| x.name.as_ref()).collect();
        assert_eq!(names, ["Alpha", "A.txt", "b.txt"]);
    }

    #[test]
    fn sort_desc_keeps_dirs_first() {
        let mut v = vec![e("a.txt", false), e("dir", true), e("z.txt", false)];
        sort_entries(
            &mut v,
            SortState {
                col: Column::Name,
                asc: false,
            },
        );
        let names: Vec<_> = v.iter().map(|x| x.name.as_ref()).collect();
        assert_eq!(names, ["dir", "z.txt", "a.txt"]);
    }

    #[test]
    fn sort_by_type_uses_ext_then_name() {
        let mut v = vec![e("b.zip", false), e("a.txt", false), e("c.txt", false)];
        sort_entries(
            &mut v,
            SortState {
                col: Column::Type,
                asc: true,
            },
        );
        let names: Vec<_> = v.iter().map(|x| x.name.as_ref()).collect();
        assert_eq!(names, ["a.txt", "c.txt", "b.zip"]);
    }

    #[test]
    fn footer_shows_total_size_of_selected_files() {
        let file = |n: &str, size| Entry::new(n.into(), false, size, 0, None, false);
        let mut p = PaneState::new(PathBuf::from("C:\\"));
        p.entries = vec![e("d", true), file("a", 1024), file("b", 512), file("c", 0)];
        assert_eq!(p.footer_summary(), "4 項目");
        p.selected = [1, 2].into();
        assert_eq!(p.footer_summary(), "4 項目 / 2 個を選択 (1.5 KB)");
        // フォルダの中身は数えないので、含むときはそう書く
        p.selected = [0, 1].into();
        assert_eq!(
            p.footer_summary(),
            "4 項目 / 2 個を選択 (1.0 KB、フォルダを除く)"
        );
        p.selected = [0].into();
        assert_eq!(p.footer_summary(), "4 項目 / 1 個を選択");
        p.selected = [3].into();
        assert_eq!(p.footer_summary(), "4 項目 / 1 個を選択 (0 B)");
        // 検索結果の行はサイズを持たない (選択番号も一覧のものではない)
        p.selected = [1].into();
        p.search = Some(SearchUi {
            showing: true,
            hits: vec![file("x", 0), file("y", 0)],
            ..Default::default()
        });
        assert_eq!(p.footer_summary(), "4 項目 / 1 個を選択");
    }

    #[test]
    fn ensure_cursor_visible_scrolls_both_directions() {
        let mut p = PaneState::new(PathBuf::from("C:\\"));
        p.entries = (0..100).map(|i| e(&format!("f{i}.txt"), false)).collect();
        p.viewport_h = 240.0; // 10 行
        p.row_h = 24.0;
        // 下方向
        p.cursor = Some(50);
        p.ensure_cursor_visible();
        assert_eq!(p.scroll_offset, 50.0 * 24.0 + 24.0 - 240.0);
        // 上方向
        p.cursor = Some(3);
        p.ensure_cursor_visible();
        assert_eq!(p.scroll_offset, 72.0);
        // 可視内なら動かない
        let before = p.scroll_offset;
        p.cursor = Some(5);
        p.ensure_cursor_visible();
        assert_eq!(p.scroll_offset, before);
    }

    #[test]
    fn entry_precomputes_display_fields() {
        let x = Entry::new(
            "Read Me.TXT".into(),
            false,
            2048,
            0,
            Some("TXT".into()),
            false,
        );
        assert_eq!(&*x.name_lower, "read me.txt");
        assert_eq!(&*x.size_text, "2.0 KB");
        assert_eq!(&*x.modified_text, "");
        assert_eq!(&*x.kind_text, "TXT");
        assert_eq!(x.icon_key(), "txt");
        let d = Entry::new("dir".into(), true, 0, 0, None, false);
        assert_eq!(&*d.size_text, "");
        assert_eq!(&*d.kind_text, "フォルダ");
        assert_eq!(d.icon_key(), "/");
    }
}

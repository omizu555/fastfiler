//! 貼り付け / 転送の計画と同名衝突の解決 (F-501/F-503)。純ロジック — テスト対象。
//!
//! 規則 (USAGE.md §2 / GPUI 版パリティ):
//! - 衝突ダイアログは [上書き] [別名で保存] [キャンセル] の 3 択、複数件は一括適用
//! - 別名は `名前 (2).拡張子` の連番 (空きが出るまで 2,3,… と進める)

use std::collections::{BTreeSet, HashSet};
use std::path::{Path, PathBuf};

/// フォルダ内の名前の集合。Windows のファイル名と同じく**大文字小文字を区別しない**
/// (区別すると `Report.txt` がある所へ `report.txt` を確認なしで上書きしてしまう)。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct NameSet(HashSet<String>);

impl NameSet {
    // 小文字化は文脈依存 (語末の Σ → ς) で同じ名前が食い違うため大文字へ揃える
    fn key(name: &str) -> String {
        name.to_uppercase()
    }

    pub fn contains(&self, name: &str) -> bool {
        self.0.contains(&Self::key(name))
    }

    /// 追加できたら true (既に同じ名前があれば false)。
    pub fn insert(&mut self, name: &str) -> bool {
        self.0.insert(Self::key(name))
    }
}

impl<S: AsRef<str>> Extend<S> for NameSet {
    fn extend<I: IntoIterator<Item = S>>(&mut self, names: I) {
        self.0
            .extend(names.into_iter().map(|n| Self::key(n.as_ref())));
    }
}

impl<S: AsRef<str>> FromIterator<S> for NameSet {
    fn from_iter<I: IntoIterator<Item = S>>(names: I) -> Self {
        let mut set = Self::default();
        set.extend(names);
        set
    }
}

/// パス比較用に大文字小文字の違いを消す。
fn fold_case(p: &Path) -> PathBuf {
    PathBuf::from(p.to_string_lossy().to_uppercase())
}

/// 貼り付け / ドロップの元に、宛先フォルダ自身かその親が含まれるか。
/// 実行すると自分の中へ自分を入れ続けて終わらないため、呼び出し側で拒否する
/// (junction 経由の遠回りは domain の `copy_tree::refuse_nesting` が止める)。
pub fn nests_into_itself(sources: &[PathBuf], dest: &Path) -> bool {
    let dest = fold_case(dest);
    sources.iter().any(|src| dest.starts_with(fold_case(src)))
}

/// 大文字小文字を無視して同じフォルダの中にあるか。
pub fn is_directly_in(src: &Path, dir: &Path) -> bool {
    src.parent()
        .is_some_and(|parent| fold_case(parent) == fold_case(dir))
}

/// 転送の種別。clipboard の op ("copy"/"cut") から決まる。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransferOp {
    Copy,
    Move,
    /// 外部 (エクスプローラ) から持ち込まれた移動。受信側が元を動かすと、ドラッグ
    /// 直後のエクスプローラーが掴んでいて失敗するため、元を残して写し、成功したら消す。
    ExternalMove,
}

/// 1 転送項目。`to_name` は宛先フォルダ直下のファイル名 (別名解決で変わり得る)。
#[derive(Debug, Clone, PartialEq)]
pub struct TransferItem {
    pub from: PathBuf,
    pub to_name: String,
}

/// 衝突解決前の転送計画。conflicts は items のうち同名が既にある
/// (宛先にある / 同じ転送の先の項目と重なる) index。
#[derive(Debug, Clone, PartialEq)]
pub struct TransferPlan {
    pub op: TransferOp,
    pub dest: PathBuf,
    pub items: Vec<TransferItem>,
    pub conflicts: Vec<usize>,
    /// 宛先に既にある名前。宛先は表示中フォルダとは限らない (フォルダ行への
    /// ドロップ) ため、解決時に使えるよう計画と一緒に持つ。
    pub existing: NameSet,
}

/// ドロップで頼まれた転送 (宛先の中身を調べる前)。
#[derive(Debug, Clone, PartialEq)]
pub struct DropRequest {
    pub op: TransferOp,
    pub paths: Vec<PathBuf>,
    pub dest: PathBuf,
}

/// 衝突ダイアログの選択肢。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConflictChoice {
    Overwrite,
    RenameBoth,
    Cancel,
}

/// 貼り付け元パスと宛先の既存名から転送計画を作る。
/// - 同一フォルダへの移動は no-op として除外。
/// - 同一フォルダへのコピー (自己複製) は**ダイアログを出さず**その場で
///   `名前 (2).拡張子` を振る (GPUI 版 build_job_items の挙動と同じ)。
pub fn plan_transfer(
    op: TransferOp,
    sources: &[PathBuf],
    dest: &Path,
    existing: NameSet,
) -> TransferPlan {
    let mut items = Vec::new();
    let mut conflicts = Vec::new();
    // 既存名 + この転送で確定した名前
    let mut taken = existing.clone();
    for src in sources {
        let Some(name) = src.file_name().map(|s| s.to_string_lossy().to_string()) else {
            continue;
        };
        if is_directly_in(src, dest) {
            if op != TransferOp::Copy {
                continue; // 同一フォルダへの移動は no-op
            }
            // 同一フォルダへのコピー = 即複製 (衝突ダイアログなし)
            let unique = unique_name(&name, &taken);
            taken.insert(&unique);
            items.push(TransferItem {
                from: src.clone(),
                to_name: unique,
            });
            continue;
        }
        if !taken.insert(&name) {
            conflicts.push(items.len());
        }
        items.push(TransferItem {
            from: src.clone(),
            to_name: name,
        });
    }
    TransferPlan {
        op,
        dest: dest.to_path_buf(),
        items,
        conflicts,
        existing,
    }
}

/// 衝突の一括解決。確定した (from, to) の組を返す。Cancel は空。
pub fn resolve_conflicts(plan: &TransferPlan, choice: ConflictChoice) -> Vec<(PathBuf, PathBuf)> {
    match choice {
        ConflictChoice::Cancel => vec![],
        ConflictChoice::Overwrite => plan
            .items
            .iter()
            .filter(|it| it.from != plan.dest.join(&it.to_name)) // 自分自身への上書きは除外
            .map(|it| (it.from.clone(), plan.dest.join(&it.to_name)))
            .collect(),
        ConflictChoice::RenameBoth => {
            let conflicted: BTreeSet<usize> = plan.conflicts.iter().copied().collect();
            // 既存名 + そのままの名前で持ち込む項目の両方を避けて連番を振る
            let mut taken = plan.existing.clone();
            taken.extend(
                plan.items
                    .iter()
                    .enumerate()
                    .filter(|(i, _)| !conflicted.contains(i))
                    .map(|(_, it)| &it.to_name),
            );
            plan.items
                .iter()
                .enumerate()
                .map(|(i, it)| {
                    let name = if conflicted.contains(&i) {
                        let unique = unique_name(&it.to_name, &taken);
                        taken.insert(&unique);
                        unique
                    } else {
                        it.to_name.clone()
                    };
                    (it.from.clone(), plan.dest.join(name))
                })
                .collect()
        }
    }
}

// =================================================================
// 仮想ファイル貼り付け (RDP/Outlook — FileGroupDescriptorW) の計画
// =================================================================

/// 仮想ファイル 1 件。`index` はクリップボード内の FILECONTENTS lindex、
/// `rel_path` は宛先相対の `dir\file.txt` 形式 (GUI 層でサニタイズ済み)。
/// core は domain 非依存のため domain::virtual_files と同形の別定義。
#[derive(Debug, Clone, PartialEq)]
pub struct VirtualEntry {
    pub index: u32,
    pub rel_path: String,
    pub is_dir: bool,
    pub size: Option<u64>,
}

/// 仮想貼り付けの計画。conflicts は宛先に同名が存在する**トップレベル名**
/// (rel_path の先頭成分) — ダイアログ表示と解決の単位。
#[derive(Debug, Clone, PartialEq)]
pub struct VirtualPlan {
    pub dest: PathBuf,
    pub entries: Vec<VirtualEntry>,
    pub conflicts: Vec<String>,
}

/// rel_path の先頭成分 (衝突判定・リネームの単位)。
fn top_level_name(rel_path: &str) -> &str {
    rel_path.split('\\').next().unwrap_or(rel_path)
}

/// 仮想ファイル貼り付けの計画を作る。ソースパスが無いので同一フォルダ規則
/// (no-op move / 即複製) は無く、衝突検出のみ (常にコピー動作)。
pub fn plan_virtual_paste(
    entries: Vec<VirtualEntry>,
    dest: &Path,
    existing_names: &NameSet,
) -> VirtualPlan {
    let mut conflicts: Vec<String> = Vec::new();
    for e in &entries {
        let top = top_level_name(&e.rel_path);
        if existing_names.contains(top) && !conflicts.iter().any(|c| c == top) {
            conflicts.push(top.to_string());
        }
    }
    VirtualPlan {
        dest: dest.to_path_buf(),
        entries,
        conflicts,
    }
}

/// 仮想貼り付けの衝突解決。rel_path のトップレベル成分を書き換えた
/// entries を返す (Overwrite はそのまま / Cancel は空)。
pub fn resolve_virtual_conflicts(
    plan: &VirtualPlan,
    choice: ConflictChoice,
    existing_names: &NameSet,
) -> Vec<VirtualEntry> {
    match choice {
        ConflictChoice::Cancel => vec![],
        ConflictChoice::Overwrite => plan.entries.clone(),
        ConflictChoice::RenameBoth => {
            // 既存名 + 今回持ち込む非衝突トップレベル名の両方を避けて連番を振る
            let mut taken = existing_names.clone();
            for e in &plan.entries {
                let top = top_level_name(&e.rel_path);
                if !plan.conflicts.iter().any(|c| c == top) {
                    taken.insert(top);
                }
            }
            // 同一トップレベル配下の全 entry が同じ新名を共有する (フォルダの中身)
            let mut renames: std::collections::BTreeMap<String, String> =
                std::collections::BTreeMap::new();
            for c in &plan.conflicts {
                let unique = unique_name(c, &taken);
                taken.insert(&unique);
                renames.insert(c.clone(), unique);
            }
            plan.entries
                .iter()
                .map(|e| {
                    let top = top_level_name(&e.rel_path);
                    match renames.get(top) {
                        Some(new_top) => {
                            let rest = &e.rel_path[top.len()..]; // "\..." または ""
                            VirtualEntry {
                                rel_path: format!("{new_top}{rest}"),
                                ..e.clone()
                            }
                        }
                        None => e.clone(),
                    }
                })
                .collect()
        }
    }
}

/// F-604 の修飾キー規則 (内部 D&D と外部 OLE D&D で共通の唯一の定義):
/// Ctrl = コピー / Shift or 同一ボリューム = 移動 / それ以外 = コピー。
pub fn decide_op(ctrl: bool, shift: bool, same_vol: bool) -> TransferOp {
    if ctrl {
        TransferOp::Copy
    } else if shift || same_vol {
        // Shift 明示 or 同一ドライブの既定 = 移動 (F-604)
        TransferOp::Move
    } else {
        TransferOp::Copy
    }
}

/// 外部 D&D (OLE) の希望 DROPEFFECT を決める (F-604。spike_ole の TODO 回収)。
/// keys は MK_* フラグ、allowed は許可マスク。マスク外を返すと NONE に丸められ
/// ドロップ拒否になるため、必ず allowed 内から選ぶ。
/// 値は Win32 定義: MK_SHIFT=0x04 / MK_CONTROL=0x08、COPY=1 / MOVE=2。
pub fn decide_drop_effect(keys: u32, allowed: u32, src: Option<&Path>, dest: &Path) -> u32 {
    const MK_SHIFT: u32 = 0x04;
    const MK_CONTROL: u32 = 0x08;
    const COPY: u32 = 1;
    const MOVE: u32 = 2;
    let same_vol = src.is_some_and(|s| same_volume(s, dest));
    let desired = match decide_op(keys & MK_CONTROL != 0, keys & MK_SHIFT != 0, same_vol) {
        TransferOp::Copy => COPY,
        TransferOp::Move | TransferOp::ExternalMove => MOVE,
    };
    if desired & allowed != 0 {
        desired
    } else if allowed & COPY != 0 {
        COPY
    } else if allowed & MOVE != 0 {
        MOVE
    } else {
        0
    }
}

/// 同一ボリューム判定 (F-604: 修飾キーなしの既定 = 同一ドライブなら移動)。
/// ドライブレター (大文字小文字無視) または UNC の `\\server\share` を比較する。
/// GPUI 版は domain path_util::volume_key — core は domain 非依存のため同等実装。
pub fn same_volume(a: &Path, b: &Path) -> bool {
    match (volume_key(a), volume_key(b)) {
        (Some(x), Some(y)) => x.eq_ignore_ascii_case(&y),
        _ => false,
    }
}

fn volume_key(p: &Path) -> Option<String> {
    let s = p.to_string_lossy();
    if let Some(rest) = s.strip_prefix("\\\\?\\") {
        return volume_key(Path::new(rest));
    }
    if let Some(rest) = s.strip_prefix("\\\\") {
        let mut it = rest.split('\\');
        let (server, share) = (it.next()?, it.next()?);
        if server.is_empty() || share.is_empty() {
            return None;
        }
        return Some(format!("\\\\{server}\\{share}"));
    }
    let mut chars = s.chars();
    let drive = chars.next()?;
    if drive.is_ascii_alphabetic() && chars.next() == Some(':') {
        return Some(format!("{drive}:"));
    }
    None
}

/// `名前 (2).拡張子` 形式の空き連番名 (USAGE.md §2)。
pub fn unique_name(name: &str, taken: &NameSet) -> String {
    if !taken.contains(name) {
        return name.to_string();
    }
    let (stem, ext) = split_name(name);
    for n in 2.. {
        let candidate = if ext.is_empty() {
            format!("{stem} ({n})")
        } else {
            format!("{stem} ({n}).{ext}")
        };
        if !taken.contains(&candidate) {
            return candidate;
        }
    }
    unreachable!()
}

/// "a.tar.gz" → ("a.tar", "gz") / "dir" → ("dir", "") / ".gitignore" → (".gitignore", "")。
pub fn split_name(name: &str) -> (&str, &str) {
    match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() => (stem, ext),
        _ => (name, ""),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn taken(names: &[&str]) -> NameSet {
        names.iter().collect()
    }

    #[test]
    fn unique_name_numbers_like_explorer() {
        let t = taken(&["a.txt", "a (2).txt", "dir"]);
        assert_eq!(unique_name("a.txt", &t), "a (3).txt");
        assert_eq!(unique_name("b.txt", &t), "b.txt");
        assert_eq!(unique_name("dir", &t), "dir (2)");
        assert_eq!(
            unique_name(".gitignore", &taken(&[".gitignore"])),
            ".gitignore (2)"
        );
    }

    #[test]
    fn plan_flags_conflicts_and_skips_same_folder_move() {
        let dest = PathBuf::from("C:\\dest");
        let existing = taken(&["a.txt"]);
        let plan = plan_transfer(
            TransferOp::Move,
            &[
                PathBuf::from("C:\\src\\a.txt"),  // 衝突
                PathBuf::from("C:\\src\\b.txt"),  // 衝突なし
                PathBuf::from("C:\\dest\\c.txt"), // 同一フォルダ move → 除外
            ],
            &dest,
            existing.clone(),
        );
        assert_eq!(plan.items.len(), 2);
        assert_eq!(plan.conflicts, vec![0]);
    }

    #[test]
    fn copy_into_same_folder_duplicates_immediately_without_dialog() {
        // GPUI 版パリティ: 同一フォルダの Ctrl+C→Ctrl+V はダイアログなしで即 (2)
        let dest = PathBuf::from("C:\\dest");
        let existing = taken(&["a.txt"]);
        let plan = plan_transfer(
            TransferOp::Copy,
            &[PathBuf::from("C:\\dest\\a.txt")],
            &dest,
            existing.clone(),
        );
        assert!(plan.conflicts.is_empty()); // ダイアログ不要
        assert_eq!(plan.items[0].to_name, "a (2).txt");
        // 2 個目の自己複製は (3) に散る
        let plan2 = plan_transfer(
            TransferOp::Copy,
            &[
                PathBuf::from("C:\\dest\\a.txt"),
                PathBuf::from("C:\\dest\\a.txt"),
            ],
            &dest,
            existing.clone(),
        );
        assert_eq!(plan2.items[1].to_name, "a (3).txt");
    }

    #[test]
    fn rename_both_avoids_batch_internal_collisions() {
        let dest = PathBuf::from("C:\\dest");
        let existing = taken(&["x.txt"]);
        // 異なるフォルダから同名 2 件 → (2) と (3) に散る
        let plan = plan_transfer(
            TransferOp::Copy,
            &[
                PathBuf::from("C:\\s1\\x.txt"),
                PathBuf::from("C:\\s2\\x.txt"),
            ],
            &dest,
            existing.clone(),
        );
        assert_eq!(plan.conflicts, vec![0, 1]);
        let resolved = resolve_conflicts(&plan, ConflictChoice::RenameBoth);
        assert_eq!(resolved[0].1, PathBuf::from("C:\\dest\\x (2).txt"));
        assert_eq!(resolved[1].1, PathBuf::from("C:\\dest\\x (3).txt"));
    }

    #[test]
    fn same_name_twice_in_one_batch_is_a_conflict() {
        // 検索結果などから別フォルダの同名 2 件を持ち込むと、後の 1 件が先の 1 件を
        // 黙って上書きしていた
        let dest = PathBuf::from("C:\\dest");
        let plan = plan_transfer(
            TransferOp::Copy,
            &[
                PathBuf::from("C:\\s1\\x.txt"),
                PathBuf::from("C:\\s2\\X.TXT"),
            ],
            &dest,
            taken(&[]),
        );
        assert_eq!(plan.conflicts, vec![1]);
    }

    #[test]
    fn same_folder_is_recognized_regardless_of_case() {
        let dest = PathBuf::from("C:\\Dest");
        let src = [PathBuf::from("c:\\dest\\a.txt")];
        let existing = taken(&["a.txt"]);
        // コピー = その場で複製 / 移動 = 何もしない
        let plan = plan_transfer(TransferOp::Copy, &src, &dest, existing.clone());
        assert!(plan.conflicts.is_empty());
        assert_eq!(plan.items[0].to_name, "a (2).txt");
        let plan = plan_transfer(TransferOp::Move, &src, &dest, existing.clone());
        assert!(plan.items.is_empty());
    }

    #[test]
    fn rename_both_avoids_incoming_names_that_stay_as_is() {
        // x.txt → "x (2).txt" にすると、同時に持ち込む本物の "x (2).txt" と重なる
        let plan = plan_transfer(
            TransferOp::Copy,
            &[
                PathBuf::from("C:\\s\\x.txt"),
                PathBuf::from("C:\\s\\x (2).txt"),
            ],
            Path::new("C:\\dest"),
            taken(&["x.txt"]),
        );
        let resolved = resolve_conflicts(&plan, ConflictChoice::RenameBoth);
        assert_eq!(resolved[0].1, PathBuf::from("C:\\dest\\x (3).txt"));
        assert_eq!(resolved[1].1, PathBuf::from("C:\\dest\\x (2).txt"));
    }

    #[test]
    fn drop_effect_rules() {
        const COPY: u32 = 1;
        const MOVE: u32 = 2;
        let c = Path::new("C:\\src\\a.txt");
        let dest_same = Path::new("C:\\dst");
        let dest_other = Path::new("D:\\dst");
        // 修飾キーなし: 同一ドライブ=MOVE / 別ドライブ=COPY
        assert_eq!(decide_drop_effect(0, COPY | MOVE, Some(c), dest_same), MOVE);
        assert_eq!(
            decide_drop_effect(0, COPY | MOVE, Some(c), dest_other),
            COPY
        );
        // Ctrl=COPY / Shift=MOVE が優先
        assert_eq!(
            decide_drop_effect(0x08, COPY | MOVE, Some(c), dest_same),
            COPY
        );
        assert_eq!(
            decide_drop_effect(0x04, COPY | MOVE, Some(c), dest_other),
            MOVE
        );
        // allowed マスク外は許可側へフォールバック
        assert_eq!(decide_drop_effect(0x04, COPY, Some(c), dest_other), COPY);
        assert_eq!(decide_drop_effect(0, 0, Some(c), dest_same), 0);
    }

    #[test]
    fn same_volume_rules() {
        assert!(same_volume(Path::new("C:\\a\\b"), Path::new("c:\\x")));
        assert!(!same_volume(Path::new("C:\\a"), Path::new("D:\\a")));
        assert!(same_volume(
            Path::new("\\\\nas\\media\\x"),
            Path::new("\\\\NAS\\media\\y")
        ));
        assert!(!same_volume(
            Path::new("\\\\nas\\media"),
            Path::new("\\\\nas\\docs")
        ));
        assert!(!same_volume(Path::new("C:\\a"), Path::new("\\\\nas\\m")));
    }

    fn ventry(index: u32, rel: &str, is_dir: bool) -> VirtualEntry {
        VirtualEntry {
            index,
            rel_path: rel.to_string(),
            is_dir,
            size: None,
        }
    }

    #[test]
    fn virtual_plan_flags_top_level_conflicts_once() {
        let dest = PathBuf::from("C:\\dest");
        let existing = taken(&["a.txt", "dir"]);
        let plan = plan_virtual_paste(
            vec![
                ventry(0, "a.txt", false),      // 衝突
                ventry(1, "b.txt", false),      // 衝突なし
                ventry(2, "dir", true),         // 衝突 (フォルダ)
                ventry(3, "dir\\c.txt", false), // 同じトップレベル → 重複計上しない
                ventry(4, "dir\\sub\\d.txt", false),
            ],
            &dest,
            &existing,
        );
        assert_eq!(plan.conflicts, vec!["a.txt".to_string(), "dir".to_string()]);
        assert_eq!(plan.entries.len(), 5);
    }

    #[test]
    fn virtual_rename_both_renames_folder_and_children_consistently() {
        let dest = PathBuf::from("C:\\dest");
        let existing = taken(&["dir", "b.txt"]);
        let plan = plan_virtual_paste(
            vec![
                ventry(0, "dir", true),
                ventry(1, "dir\\c.txt", false),
                ventry(2, "b.txt", false),
            ],
            &dest,
            &existing,
        );
        let resolved = resolve_virtual_conflicts(&plan, ConflictChoice::RenameBoth, &existing);
        assert_eq!(resolved[0].rel_path, "dir (2)");
        assert_eq!(resolved[1].rel_path, "dir (2)\\c.txt"); // 中身も同じ新名の下へ
        assert_eq!(resolved[2].rel_path, "b (2).txt");
    }

    #[test]
    fn virtual_rename_avoids_incoming_non_conflicted_names() {
        // 既存 "x.txt" と衝突する "x.txt" のリネームが、同時に持ち込む
        // "x (2).txt" (非衝突) を踏まないこと
        let dest = PathBuf::from("C:\\dest");
        let existing = taken(&["x.txt"]);
        let plan = plan_virtual_paste(
            vec![ventry(0, "x.txt", false), ventry(1, "x (2).txt", false)],
            &dest,
            &existing,
        );
        let resolved = resolve_virtual_conflicts(&plan, ConflictChoice::RenameBoth, &existing);
        assert_eq!(resolved[0].rel_path, "x (3).txt");
        assert_eq!(resolved[1].rel_path, "x (2).txt");
    }

    #[test]
    fn virtual_overwrite_and_cancel() {
        let dest = PathBuf::from("C:\\dest");
        let existing = taken(&["a.txt"]);
        let plan = plan_virtual_paste(vec![ventry(0, "a.txt", false)], &dest, &existing);
        let ow = resolve_virtual_conflicts(&plan, ConflictChoice::Overwrite, &existing);
        assert_eq!(ow, plan.entries);
        assert!(resolve_virtual_conflicts(&plan, ConflictChoice::Cancel, &existing).is_empty());
    }

    #[test]
    fn overwrite_and_cancel() {
        let dest = PathBuf::from("C:\\dest");
        let existing = taken(&["a.txt"]);
        let plan = plan_transfer(
            TransferOp::Copy,
            &[PathBuf::from("C:\\src\\a.txt")],
            &dest,
            existing.clone(),
        );
        let ow = resolve_conflicts(&plan, ConflictChoice::Overwrite);
        assert_eq!(
            ow,
            vec![(
                PathBuf::from("C:\\src\\a.txt"),
                PathBuf::from("C:\\dest\\a.txt")
            )]
        );
        assert!(resolve_conflicts(&plan, ConflictChoice::Cancel).is_empty());
    }
}

// Phase 1+3: 基本ファイル操作
//
// - mkdir (std::fs)。コピー・移動・完全な削除のジョブは file_jobs / copy_tree、ごみ箱は trash
// - rename_path_no_overwrite / move_path_no_overwrite: Undo 経路用 (ADR 0008)

use crate::copy_tree;
use crate::error::{AppError, AppResult};
use std::fs;
use std::path::Path;

pub fn create_dir(path: &Path) -> AppResult<()> {
    fs::create_dir_all(path)?;
    Ok(())
}

// ─────────────────────────────────────────────────────────────
// Undo 用 API (ADR 0008)
// ─────────────────────────────────────────────────────────────

/// 上書き禁止版 rename。`to` が既に存在したら失敗扱い。
/// リネームと、Undo の逆 rename に使う。大文字小文字だけの変更は許す。
pub fn rename_path_no_overwrite(from: &Path, to: &Path) -> AppResult<()> {
    if to.exists() && !is_case_change(from, to) {
        return Err(AppError::Other(format!(
            "destination exists: {}",
            to.display()
        )));
    }
    fs::rename(from, to)?;
    Ok(())
}

/// `to` が `from` の大文字小文字だけを変えた名前か (`a.txt` → `A.txt`)。Windows では
/// 変更前から `to` が「存在する」ことになるため、別のファイルと区別する。
/// 大文字小文字を区別する設定のフォルダに両方あるときは、実体が違うので false。
fn is_case_change(from: &Path, to: &Path) -> bool {
    let fold = |p: &Path| p.to_string_lossy().to_uppercase();
    fold(from) == fold(to)
        && matches!((fs::canonicalize(from), fs::canonicalize(to)), (Ok(a), Ok(b)) if a == b)
}

/// 上書き禁止版 move。`to` が存在すれば失敗、親フォルダは必要なら作成する。
/// ドライブ跨ぎはコピー + 削除 (`copy_tree::move_by_copy` — 日時・属性・リンクを保つ)。
pub fn move_path_no_overwrite(from: &Path, to: &Path) -> AppResult<()> {
    if to.exists() {
        return Err(AppError::Other(format!(
            "destination exists: {}",
            to.display()
        )));
    }
    if let Some(parent) = to.parent() {
        fs::create_dir_all(parent)?;
    }
    if fs::rename(from, to).is_ok() {
        return Ok(());
    }
    // ドライブ跨ぎ等で rename が失敗した場合は copy + remove で擬似 move。
    // 上書きしない (dst 存在チェックは冒頭で済み)。
    let skipped = copy_tree::move_by_copy(from, to)?;
    match skipped.first() {
        None => Ok(()),
        Some(link) => Err(AppError::NotSupported(format!(
            "リンクを作れませんでした: {}",
            link.display()
        ))),
    }
}

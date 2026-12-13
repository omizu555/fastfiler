//! パスがどのドライブ (またはネットワークの共有フォルダ) にあるか。

use std::collections::HashMap;
use std::fs;
use std::path::{Component, Path, PathBuf, Prefix};

/// 置き場所ごとの調べた結果。1 回の操作の項目は大抵同じフォルダにあるため、
/// 項目ごとに問い合わせない (ネットワークでは 1 回ずつが遅い)。
#[derive(Default)]
pub(crate) struct Volumes(HashMap<PathBuf, PathBuf>);

impl Volumes {
    /// `path` が置かれている場所 (`\\?\C:` や `\\?\UNC\server\share`)。割り当てた
    /// ネットワークドライブや、ネットワークを指すリンクの中も、実体の場所になる。
    pub(crate) fn of(&mut self, path: &Path) -> &Path {
        let folder = path.parent().unwrap_or(path);
        self.0
            .entry(folder.to_path_buf())
            .or_insert_with(|| real_volume(folder))
    }
}

fn real_volume(folder: &Path) -> PathBuf {
    // まだ無いフォルダは、存在する一番近い親で見る
    let real = folder.ancestors().find_map(|p| fs::canonicalize(p).ok());
    let path = real.as_deref().unwrap_or(folder);
    path.components().take(1).collect()
}

/// `Volumes::of` の場所がドライブなら、その先頭 (`C:\`)。ネットワークなら None。
pub(crate) fn drive_root(volume: &Path) -> Option<String> {
    let Some(Component::Prefix(prefix)) = volume.components().next() else {
        return None;
    };
    match prefix.kind() {
        Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => {
            Some(format!("{}:\\", letter as char))
        }
        _ => None,
    }
}

/// `Volumes::of` の場所で、削除した項目がごみ箱に入るか。ごみ箱があるのは
/// 内蔵・外付けのディスクだけで、ネットワークや USB メモリでは完全に消える。
/// (例外: ドキュメント等をサーバーに置く設定ではごみ箱が使えるが、見分けを誤ると
/// 確認なしに完全に消えるため、ネットワークは一律に「入らない」とする)
pub(crate) fn has_trash(volume: &Path) -> bool {
    const DRIVE_FIXED: u32 = 3;
    let Some(root) = drive_root(volume) else {
        return false;
    };
    let root = crate::wstr::to_wide_z(root);
    // SAFETY: root は NUL 終端で、呼び出しの間生きる。
    let kind = unsafe {
        windows::Win32::Storage::FileSystem::GetDriveTypeW(windows::core::PCWSTR(root.as_ptr()))
    };
    kind == DRIVE_FIXED
}

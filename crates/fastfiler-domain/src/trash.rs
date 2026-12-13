//! ごみ箱: 入るかどうかの見分け・削除・復元 (ADR 0008)。
//!
//! ごみ箱に入らないものの完全な削除は file_jobs (`run_delete`)。

use crate::error::{AppError, AppResult};
use crate::undo::TrashedItem;
use crate::volume::{self, Volumes};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{FILETIME, HWND};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER,
    COINIT_APARTMENTTHREADED,
};
use windows::Win32::UI::Shell::PropertiesSystem::{
    IPropertyStore, PSGetPropertyKeyFromName, PROPERTYKEY,
};
use windows::Win32::UI::Shell::{
    BHID_EnumItems, BHID_PropertyStore, FOLDERID_RecycleBinFolder, FileOperation, IEnumShellItems,
    IFileOperation, IShellItem, SHCreateItemFromParsingName, SHFileOperationW,
    SHGetKnownFolderItem, SHQueryRecycleBinW, FILEOPERATION_FLAGS, FOF_ALLOWUNDO,
    FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT, FOF_WANTNUKEWARNING, FO_DELETE, KF_FLAG_DEFAULT,
    SHFILEOPSTRUCTW, SHQUERYRBINFO, SIGDN_NORMALDISPLAY,
};

/// 削除したときごみ箱に入る項目と、入らず完全に消える項目 (ネットワークや USB
/// メモリの上) に分ける。一緒に `delete_to_trash` へ渡すと、前者まで完全に消える。
pub fn split_by_trash(paths: Vec<PathBuf>) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let mut volumes = Volumes::default();
    paths
        .into_iter()
        .partition(|p| volume::has_trash(volumes.of(p)))
}

/// `delete_to_trash` の結果。
pub struct Trashed {
    /// ごみ箱に入った件数。大きすぎる項目はごみ箱に入らず完全に消える。
    pub kept: usize,
    /// 利用者が OS の確認画面で断った。残りの項目は消えていない。
    pub canceled: bool,
}

/// 利用者が取り消した (ERROR_CANCELLED / SHFileOperationW 独自の DE_OPCANCELLED)。
const CANCELED: [i32; 2] = [1223, 0x75];

/// `roots` (`C:\` など) のごみ箱にある件数の合計。調べられなければ None。
fn count_in_trash(roots: &BTreeSet<String>) -> Option<i64> {
    roots.iter().try_fold(0, |sum, root| {
        let root = crate::wstr::to_wide_z(root);
        let mut info = SHQUERYRBINFO {
            cbSize: std::mem::size_of::<SHQUERYRBINFO>() as u32,
            ..Default::default()
        };
        // SAFETY: root は NUL 終端、info は cbSize 設定済みで、呼び出しの間生きる。
        unsafe { SHQueryRecycleBinW(PCWSTR(root.as_ptr()), &mut info) }.ok()?;
        Some(sum + info.i64NumItems)
    })
}

/// 複数ファイルをゴミ箱へ送る (SHFileOperationW)。大きすぎてごみ箱に入らない項目が
/// あると、`ask` が Some (確認画面の親ウィンドウ) なら OS が尋ね、None なら尋ねずに
/// 完全に消す。
pub fn delete_to_trash(paths: Vec<String>, ask: Option<isize>) -> AppResult<Trashed> {
    // ごみ箱に入らなかった項目を OS は教えてくれないので、前後の件数から求める
    let mut volumes = Volumes::default();
    let roots: BTreeSet<String> = paths
        .iter()
        .filter_map(|p| volume::drive_root(volumes.of(Path::new(p))))
        .collect();
    let before = count_in_trash(&roots);
    let total = paths.len();
    // SHFileOperationW は呼び出しスレッドの COM 状態に依存しない安定 API。
    // 文字列はダブル NUL 終端の wide リスト ('/' 正規化込み — wstr に集約)。
    let wide = crate::wstr::wide_path_list_double_nul(&paths);

    // catch_unwind で Rust panic は受ける (FFI 由来 SEH は別途ガード対象だが
    // SHFileOperationW は HRESULT/int を返すため通常は SEH を起こさない)。
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
        let mut op: SHFILEOPSTRUCTW = std::mem::zeroed();
        op.hwnd = HWND(ask.unwrap_or(0) as *mut _);
        op.wFunc = FO_DELETE;
        op.pFrom = windows::core::PCWSTR(wide.as_ptr());
        op.pTo = windows::core::PCWSTR::null();
        let warn = if ask.is_some() {
            FOF_WANTNUKEWARNING.0
        } else {
            0
        };
        op.fFlags =
            (FOF_ALLOWUNDO.0 | FOF_NOCONFIRMATION.0 | warn | FOF_NOERRORUI.0 | FOF_SILENT.0) as u16;
        let code = SHFileOperationW(&mut op as *mut _);
        (code, op.fAnyOperationsAborted.as_bool())
    }));

    match result {
        Ok((code, aborted)) if code == 0 || aborted || CANCELED.contains(&code) => {
            let kept = match (before, count_in_trash(&roots)) {
                (Some(a), Some(b)) => usize::try_from(b - a).unwrap_or(0).min(total),
                _ => total,
            };
            Ok(Trashed {
                kept,
                canceled: code != 0 || aborted,
            })
        }
        Ok((code, _)) => Err(AppError::Win32(format!(
            "SHFileOperationW failed (code=0x{:X})",
            code
        ))),
        Err(_) => Err(AppError::Win32(
            "SHFileOperationW panicked (unwind caught)".into(),
        )),
    }
}

/// ゴミ箱から `item.original_path` の場所へ復元する。
/// 元場所が空でない場合は上書きせず失敗する。
///
/// ごみ箱を列挙し、元の親フォルダ (`System.Recycle.DeletedFrom`) と元のパスの両方が
/// 一致する項目から、`newest_candidate` が削除日時で 1 つ選ぶ。見つからなければ
/// `AppError::NotFound` (呼び出し側は Undo の履歴に残し、再試行できるようにする)。
pub fn restore_from_trash(item: &TrashedItem) -> AppResult<()> {
    if item.original_path.exists() {
        return Err(AppError::Other(format!(
            "destination exists: {}",
            item.original_path.display()
        )));
    }
    let parent = item
        .original_path
        .parent()
        .ok_or_else(|| AppError::InvalidPath(item.original_path.display().to_string()))?
        .to_path_buf();

    // catch_unwind は不要 (HRESULT で返るため)。CoInitialize は本スレッド限定で in-out。
    unsafe {
        // フラグは他の STA 初期化 (win_com) と同じ (OLE1 DDE 無効化は推奨設定)
        let _ = CoInitializeEx(
            None,
            COINIT_APARTMENTTHREADED | windows::Win32::System::Com::COINIT_DISABLE_OLE1DDE,
        );
    }
    // CoUninitialize は restore 終了後に呼ぶ (Drop ガード)
    struct ComGuard;
    impl Drop for ComGuard {
        fn drop(&mut self) {
            unsafe { CoUninitialize() };
        }
    }
    let _com = ComGuard;

    let res = (|| -> AppResult<()> {
        // 復元先親フォルダの IShellItem
        let parent_wide: Vec<u16> = crate::wstr::to_wide_z(&parent);
        let dest_folder: IShellItem = unsafe {
            SHCreateItemFromParsingName(PCWSTR(parent_wide.as_ptr()), None)
                .map_err(|e| AppError::Win32(format!("dest IShellItem: {e}")))?
        };

        // ゴミ箱の IShellItem
        let bin: IShellItem = unsafe {
            SHGetKnownFolderItem(&FOLDERID_RecycleBinFolder, KF_FLAG_DEFAULT, None)
                .map_err(|e| AppError::Win32(format!("RecycleBin folder: {e}")))?
        };
        let enumer: IEnumShellItems = unsafe { bin.BindToHandler(None, &BHID_EnumItems) }
            .map_err(|e| AppError::Win32(format!("EnumItems: {e}")))?;

        // PKEY: System.Recycle.DeletedFrom
        let mut pkey_from = PROPERTYKEY::default();
        unsafe {
            PSGetPropertyKeyFromName(
                windows::core::w!("System.Recycle.DeletedFrom"),
                &mut pkey_from,
            )
            .map_err(|e| AppError::Win32(format!("PSGetPropertyKeyFromName: {e}")))?;
        }
        // PKEY: System.Recycle.DateDeleted (同名・同パスのゴミ箱エントリを区別するために使う)
        let mut pkey_date = PROPERTYKEY::default();
        unsafe {
            PSGetPropertyKeyFromName(
                windows::core::w!("System.Recycle.DateDeleted"),
                &mut pkey_date,
            )
            .map_err(|e| AppError::Win32(format!("PSGetPropertyKeyFromName: {e}")))?;
        }
        let target_ft = systemtime_to_filetime_100ns(item.deleted_at);

        // 親ディレクトリと元フルパス (display name と比較)
        let parent_str = parent.to_string_lossy().to_string();
        let parent_norm = normalize_path_compare(&parent_str);
        let original_norm = normalize_path_compare(&item.original_path.to_string_lossy());

        // 列挙ループ
        // (IShellItem, DateDeleted を 100ns 単位 FILETIME に変換した u64 (取得できなければ None))
        let mut matches: Vec<(IShellItem, Option<u64>)> = Vec::new();
        loop {
            let mut fetched: u32 = 0;
            let mut buf: [Option<IShellItem>; 8] = Default::default();
            let hr = unsafe { enumer.Next(&mut buf, Some(&mut fetched)) };
            if hr.is_err() || fetched == 0 {
                break;
            }
            for slot in buf.iter_mut().take(fetched as usize) {
                let Some(it) = slot.take() else { continue };
                // PropertyStore から DeletedFrom (= 親ディレクトリ) と DateDeleted を取得。
                // 一部 (画像など WIC が絡む) エントリでは取得に失敗するが、ゴミ箱本体の
                // メタデータ取得とは無関係 (WINCODEC_ERR_COMPONENTNOTFOUND) なので無視。
                let ps_res: Result<IPropertyStore, _> =
                    unsafe { it.BindToHandler(None, &BHID_PropertyStore) };
                let Ok(ps) = ps_res else {
                    continue;
                };
                let Some(from_str) = read_string_prop(&ps, &pkey_from) else {
                    continue;
                };
                if normalize_path_compare(&from_str) != parent_norm {
                    continue;
                }
                // 元ファイル名は SIGDN_NORMALDISPLAY (ゴミ箱では元フルパスを返す挙動)
                let name_str = unsafe { it.GetDisplayName(SIGDN_NORMALDISPLAY) }
                    .ok()
                    .map(|p| unsafe { pwstr_to_string_and_free(p) })
                    .unwrap_or_default();
                if normalize_path_compare(&name_str) == original_norm {
                    let ft = read_filetime_prop(&ps, &pkey_date).map(filetime_to_u64);
                    matches.push((it, ft));
                }
            }
        }

        // 同じパスの項目が複数あり得る (過去にも同名を削除した) ので、時刻で選ぶ
        let dates: Vec<Option<u64>> = matches.iter().map(|(_, ft)| *ft).collect();
        let Some(chosen_idx) = newest_candidate(&dates, target_ft) else {
            return Err(AppError::NotFound(format!(
                "trash entry not found for: {}",
                item.original_path.display()
            )));
        };

        let chosen = &matches[chosen_idx].0;

        // IFileOperation::MoveItem で復元
        let op: IFileOperation = unsafe {
            CoCreateInstance(&FileOperation, None, CLSCTX_INPROC_SERVER)
                .map_err(|e| AppError::Win32(format!("FileOperation: {e}")))?
        };
        unsafe {
            op.SetOperationFlags(FILEOPERATION_FLAGS(
                FOF_NOCONFIRMATION.0 | FOF_NOERRORUI.0 | FOF_SILENT.0,
            ))
            .map_err(|e| AppError::Win32(format!("SetOperationFlags: {e}")))?;

            // file_name は元のまま戻したい → NewName に元のファイル名を指定
            let name_wide: Vec<u16> = crate::wstr::to_wide_z(&item.file_name);
            op.MoveItem(chosen, &dest_folder, PCWSTR(name_wide.as_ptr()), None)
                .map_err(|e| AppError::Win32(format!("MoveItem: {e}")))?;
            op.PerformOperations()
                .map_err(|e| AppError::Win32(format!("PerformOperations: {e}")))?;
        }
        Ok(())
    })();

    res
}

/// ごみ箱の候補のうち、`target` に削除した項目。`dates` は候補ごとの削除日時
/// (読めなければ None)。`target` より前に削除されたものは**別の版**なので選ばない
/// (今回の項目がごみ箱に入っていないのに、古い版を戻してしまう)。
fn newest_candidate(dates: &[Option<u64>], target: u64) -> Option<usize> {
    const TOLERANCE: u64 = 2 * 10_000_000; // 時刻の丸め分 (2 秒、100ns 単位)
    let dated = (0..dates.len())
        .filter_map(|i| Some((i, dates[i]?)))
        .filter(|(_, date)| date + TOLERANCE >= target)
        .min_by_key(|(_, date)| date.abs_diff(target));
    dated
        .map(|(i, _)| i)
        .or_else(|| dates.iter().rposition(Option::is_none))
}

fn read_string_prop(store: &IPropertyStore, key: &PROPERTYKEY) -> Option<String> {
    use windows::Win32::System::Com::StructuredStorage::{PropVariantClear, PropVariantToString};
    unsafe {
        let mut pv = store.GetValue(key).ok()?;
        // PropVariantToString は呼び出し側 buffer を要求する。
        // 1024 文字 (長いパス \\?\ 形式も概ねカバー)
        let mut buf = [0u16; 1024];
        let res = PropVariantToString(&pv, &mut buf);
        let _ = PropVariantClear(&mut pv);
        res.ok()?;
        Some(crate::wstr::from_wide_z(&buf))
    }
}

/// `IPropertyStore` から FILETIME (VT_FILETIME) を読む。
/// 失敗時や型不一致時は None。
fn read_filetime_prop(store: &IPropertyStore, key: &PROPERTYKEY) -> Option<FILETIME> {
    use windows::Win32::System::Com::StructuredStorage::{PropVariantClear, PropVariantToFileTime};
    use windows::Win32::System::Variant::PSTF_UTC;
    unsafe {
        let mut pv = store.GetValue(key).ok()?;
        let res = PropVariantToFileTime(&pv, PSTF_UTC);
        let _ = PropVariantClear(&mut pv);
        res.ok()
    }
}

fn filetime_to_u64(ft: FILETIME) -> u64 {
    ((ft.dwHighDateTime as u64) << 32) | (ft.dwLowDateTime as u64)
}

/// `SystemTime` を FILETIME 相当 (1601-01-01 UTC からの 100ns ticks) に変換する。
fn systemtime_to_filetime_100ns(t: std::time::SystemTime) -> u64 {
    // UNIX エポック (1970-01-01) と FILETIME エポック (1601-01-01) の差
    const EPOCH_DIFF_100NS: u64 = 116_444_736_000_000_000;
    match t.duration_since(std::time::UNIX_EPOCH) {
        Ok(d) => {
            let secs = d.as_secs();
            let sub = (d.subsec_nanos() as u64) / 100;
            secs.saturating_mul(10_000_000)
                .saturating_add(sub)
                .saturating_add(EPOCH_DIFF_100NS)
        }
        Err(_) => EPOCH_DIFF_100NS,
    }
}

fn normalize_path_compare(s: &str) -> String {
    let mut out: String = s.chars().map(|c| if c == '/' { '\\' } else { c }).collect();
    out = out.to_lowercase();
    // 末尾 '\\' を取り除く (ディレクトリ表記揺れ吸収)
    while out.ends_with('\\') && out.len() > 3 {
        out.pop();
    }
    out
}

/// COM が確保した PWSTR (null 終端 UTF-16) を Rust String にコピーし、
/// CoTaskMemFree で解放する。null ポインタなら空文字を返す。
unsafe fn pwstr_to_string_and_free(p: windows::core::PWSTR) -> String {
    use windows::Win32::System::Com::CoTaskMemFree;
    if p.is_null() {
        return String::new();
    }
    let mut len = 0usize;
    while *p.0.add(len) != 0 {
        len += 1;
    }
    let slice = std::slice::from_raw_parts(p.0, len);
    let s = String::from_utf16_lossy(slice);
    CoTaskMemFree(Some(p.0 as *const _));
    s
}

#[cfg(test)]
mod tests {
    use super::newest_candidate;

    #[test]
    fn restore_never_picks_an_older_deletion_of_the_same_path() {
        const SEC: u64 = 10_000_000; // FILETIME は 100ns 単位
        let t = 1_000 * SEC;
        // 今回の削除がごみ箱に入っていなければ、以前の版を戻さずに失敗させる
        assert_eq!(newest_candidate(&[Some(t - 60 * SEC)], t), None);
        assert_eq!(
            newest_candidate(&[Some(t - 60 * SEC), Some(t + SEC)], t),
            Some(1)
        );
        // 時刻の丸めで少し前になることがある
        assert_eq!(newest_candidate(&[Some(t - SEC)], t), Some(0));
        // 近い方を選ぶ (後でまた同じ名前を削除したとき)
        assert_eq!(
            newest_candidate(&[Some(t + 90 * SEC), Some(t + SEC)], t),
            Some(1)
        );
        // 日時を読めない項目は、ほかに候補が無いときだけ使う
        assert_eq!(newest_candidate(&[None, Some(t)], t), Some(1));
        assert_eq!(
            newest_candidate(&[Some(t - 60 * SEC), None, None], t),
            Some(2)
        );
        assert_eq!(newest_candidate(&[], t), None);
    }
}

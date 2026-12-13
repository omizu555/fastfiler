//! ファイル / フォルダ木のコピー本体。コピージョブ・ドライブ跨ぎの移動・
//! Undo の逆移動 (file_jobs / file_ops) が共有する。
//!
//! 基準はエクスプローラの挙動 (2026-12-13 実測):
//! - ファイルの更新日時・属性・代替データストリーム (Zone.Identifier 等) を保つ。
//!   自前の read/write ループではどれも落ちるため `CopyFileExW` に任せる
//! - フォルダの属性も保つ。更新日時はコピーなら現在、移動なら元のまま
//! - 移動では作成日時も保つ
//!
//! **エクスプローラから意図的に外している点**: フォルダの中にある junction /
//! フォルダへのシンボリックリンクは、エクスプローラだと空フォルダになり中身が
//! 黙って消える。ここでは同じリンク先を指すリンクとして作り直す (中身を辿ると
//! 循環リンクで終わらなくなるため、実体化はしない)。
//!
//! 小さいファイルは溜めておき、数本のスレッドでまとめてコピーする (`flush`)。
//! `CopyFileExW` は 1 件ごとの固定費が大きく、1 件ずつだと read/write の自作より遅い。

use crate::error::{AppError, AppResult};
use crate::wstr::to_wide_z;
use std::collections::HashSet;
use std::ffi::c_void;
use std::fs::{self, Metadata};
use std::io;
use std::os::windows::fs::{FileTimesExt, FileTypeExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Mutex;
use windows::core::PCWSTR;
use windows::Win32::Foundation::HANDLE;
use windows::Win32::Storage::FileSystem::{
    CopyFileExW, CreateDirectoryExW, SetFileAttributesW, FILE_ATTRIBUTE_HIDDEN,
    FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_READONLY, FILE_FLAGS_AND_ATTRIBUTES,
    FILE_FLAG_BACKUP_SEMANTICS, FILE_WRITE_ATTRIBUTES, LPPROGRESS_ROUTINE_CALLBACK_REASON,
};

// Win32_System_WindowsProgramming の定数 (この 3 つのためだけに feature を足さない)
const PROGRESS_CONTINUE: u32 = 0;
const PROGRESS_CANCEL: u32 = 1;
/// EFS 暗号化ファイルを、暗号化できない宛先へも (復号して) コピーする。
/// 無いと USB メモリ等へのコピーが失敗する。
const COPY_FILE_ALLOW_DECRYPTED_DESTINATION: u32 = 0x8;

const ERROR_ACCESS_DENIED: i32 = 5;

/// これ以下のファイルを並列にコピーする。大きいファイルは 1 件ずつでも十分速く、
/// HDD では同時に読むとかえって遅くなり得る。
const SMALL_FILE: u64 = 1024 * 1024;
/// 並列数 (実測: SSD / HDD とも 4 でほぼ頭打ち。3000 件で 1 並列の半分以下の時間)。
const THREADS: usize = 4;
/// 溜める件数の上限 (件数の多いフォルダでもメモリを使い過ぎないように)。
const BATCH: usize = 256;

/// 転送の種類。
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Mode {
    Copy,
    Move,
    /// 移動と同じ写し方をして、元は残す。成功したら呼び出し側が消す。
    MoveKeepingSource,
}

/// 進捗の通知。
pub(crate) enum CopyEvent<'a> {
    /// 前回の通知から増えたバイト数。
    Bytes(u64, &'a Path),
    /// ファイル (または作り直したリンク) が 1 件終わった。
    FileDone,
    /// 項目全体が rename だけで移動できた。
    Renamed(&'a Path),
    /// 1 件とみなしていた項目を 1 ファイルずつ写すことになったので、数えた
    /// (件数, バイト数)。
    Counted((u64, u64)),
}

/// 通知の受け手。コピーのスレッドから (排他して) 呼ばれる。
pub(crate) type Notify<'a> = &'a mut (dyn FnMut(CopyEvent) + Send);

/// コピーしてから元を消す移動を 1 件だけ行う (進捗・中止なし — Undo 用)。
/// 戻り値は `Transfer::finish` と同じ。
pub(crate) fn move_by_copy(src: &Path, dst: &Path) -> AppResult<Vec<PathBuf>> {
    let cancel = AtomicBool::new(false);
    let mut ignore = |_: CopyEvent| {};
    let mut t = Transfer::new(Mode::Move, &cancel, &mut ignore);
    let meta = t.prepare(src, dst)?;
    t.by_copy(src, dst, meta)?;
    t.finish()
}

/// 進捗表示の分母 (件数, バイト数)。`Transfer` が `FileDone` を出す件数と揃える。
/// `follow_top` = 先頭がリンクのとき中身を数える (コピーのとき)。`stop` が true を
/// 返したら途中でやめる。
pub(crate) fn scan(path: &Path, follow_top: bool, stop: &dyn Fn() -> bool) -> (u64, u64) {
    let mut total = (0, 0);
    if let Ok(meta) = fs::symlink_metadata(path) {
        scan_entry(path, &meta, follow_top, stop, &mut total);
    }
    total
}

/// `meta` は列挙 (FindNextFile) で得た分をそのまま使う — 1 件ずつ開き直すと、
/// 小さいファイルが多いフォルダで走査だけで数割遅くなる。
fn scan_entry(
    path: &Path,
    meta: &Metadata,
    follow: bool,
    stop: &dyn Fn() -> bool,
    total: &mut (u64, u64),
) {
    if stop() {
        return;
    }
    if meta.is_dir() || (follow && is_dir_link(meta)) {
        for ent in fs::read_dir(path).into_iter().flatten().flatten() {
            if let Ok(m) = ent.metadata() {
                scan_entry(&ent.path(), &m, false, stop, total);
            }
        }
    } else {
        total.0 += 1;
        total.1 += content_len(path, meta);
    }
}

/// 中身を読み進めるフォルダの実体パス。ファイルは None。リンクを動かすときも、中身に
/// 触れないので None (リンク先の中へ動かしてもよい)。
fn source_root(src: &Path, meta: &Metadata, moving: bool) -> Option<PathBuf> {
    let reads_children = meta.is_dir() || (is_dir_link(meta) && !moving);
    reads_children.then(|| fs::canonicalize(src).ok())?
}

/// `dst` が `root` (コピー元の実体パス) の中に当たるなら拒否する。許すと、作った
/// そばからそれを読んで無限に入れ子になり、アプリごと落ちる。表記ゆれ
/// (大文字小文字・リンク経由) を吸収するため実体のパスで比べる。`dst` は
/// まだ無いことが多いので、存在する一番近い親で判定する。
fn refuse_inside(root: &Path, src: &Path, dst: &Path) -> AppResult<()> {
    let real = dst.ancestors().find_map(|p| fs::canonicalize(p).ok());
    if real.is_some_and(|p| p.starts_with(root)) {
        return Err(AppError::InvalidPath(format!(
            "「{}」を自分自身の中へは入れられません",
            src.display()
        )));
    }
    Ok(())
}

/// junction またはフォルダへのシンボリックリンクか。
fn is_dir_link(meta: &Metadata) -> bool {
    meta.file_type().is_symlink_dir()
}

/// リンクの文字列 `target` (実体は `real`) をそのまま `folder` の中に写しても、同じものを
/// 指し続けるか。`inside` = `real` が、転送する項目の中にある。
fn target_survives(target: &Path, real: &Path, inside: bool, moving: bool, folder: &Path) -> bool {
    if inside {
        if !target.has_root() {
            return true; // リンク先も一緒に写る
        }
        if moving {
            return false; // 元のリンク先は、移動が終わると消える
        }
    }
    fs::canonicalize(folder.join(target)).is_ok_and(|p| p == real)
}

/// 進捗に数える長さ (ファイルへのリンクはリンク先を読むのでその長さ)。
fn content_len(path: &Path, meta: &Metadata) -> u64 {
    let ft = meta.file_type();
    if ft.is_symlink_dir() {
        0
    } else if ft.is_symlink() {
        fs::metadata(path).map(|m| m.len()).unwrap_or(0)
    } else {
        meta.len()
    }
}

/// コピー待ちのファイル。
struct FileTask {
    src: PathBuf,
    dst: PathBuf,
    /// 読む中身の情報 (ファイルへのリンクならリンク先のもの)。
    meta: Metadata,
    /// コピーできたら元を消す (選んだ項目そのものがファイルの移動)。
    remove_source: bool,
}

/// 1 回のコピー / 移動ジョブ。項目ごとに `transfer` を呼び、最後に必ず `finish` を
/// 呼ぶ (溜めた小さいファイルはそこで書き終わる)。
pub(crate) struct Transfer<'a> {
    mode: Mode,
    cancel: &'a AtomicBool,
    notify: Mutex<Notify<'a>>,
    skipped: Vec<PathBuf>,
    pending: Vec<FileTask>,
    /// `pending` の宛先 (大文字に揃えた文字列)。
    pending_names: HashSet<String>,
    /// 直前の項目の宛先フォルダ (作成済み)。
    parent: Option<PathBuf>,
    /// 処理中の項目の実体パス (`source_root`)。
    root: Option<PathBuf>,
    /// 処理中の項目で新しく作ったフォルダ。中身を書き終えてから日時を合わせる。
    folders: Vec<(PathBuf, Metadata)>,
    /// 元を消す直前に呼ぶ (件数を数え終えるのを待つため)。
    pub(crate) before_delete: Option<&'a (dyn Fn() + Sync)>,
}

impl<'a> Transfer<'a> {
    pub(crate) fn new(mode: Mode, cancel: &'a AtomicBool, notify: Notify<'a>) -> Self {
        Self {
            mode,
            cancel,
            notify: Mutex::new(notify),
            skipped: Vec::new(),
            pending: Vec::new(),
            pending_names: HashSet::new(),
            parent: None,
            root: None,
            folders: Vec::new(),
            before_delete: None,
        }
    }

    /// `src` を `dst` としてコピー / 移動する (既存のフォルダへは統合、既存の
    /// ファイルは上書き)。`counted` = 件数を呼び出し側で数えている項目か。false なら
    /// 1 件とみなしているので、rename で済まなければ数えて `CopyEvent::Counted` で知らせる。
    pub(crate) fn transfer(&mut self, src: &Path, dst: &Path, counted: bool) -> AppResult<()> {
        let meta = self.prepare(src, dst)?;
        if self.mode == Mode::Move && fs::rename(src, dst).is_ok() {
            self.notify(CopyEvent::Renamed(dst));
            return Ok(());
        }
        if !counted {
            let size = scan(src, !self.moving(), &|| self.check_cancel().is_err());
            self.notify(CopyEvent::Counted(size));
        }
        self.by_copy(src, dst, meta)
    }

    fn delete_source(&self, src: &Path) -> AppResult<()> {
        if let Some(wait) = self.before_delete {
            wait();
            // 中止すると待ちも解ける — そのまま消さない
            self.check_cancel()?;
        }
        remove_entry(src)
    }

    /// 溜めた分を書き終える。戻り値は作り直せなかったリンク (宛先がリンク非対応
    /// など)。それ以外は終わっている。移動では、そのリンクを含む項目の**元は残る**。
    pub(crate) fn finish(mut self) -> AppResult<Vec<PathBuf>> {
        self.flush()?;
        Ok(self.skipped)
    }

    fn notify(&self, ev: CopyEvent) {
        (self.notify.lock().unwrap())(ev);
    }

    /// 移動 = 作成日時とフォルダの更新日時も引き継ぎ、リンクはリンクのまま写す。
    fn moving(&self) -> bool {
        self.mode != Mode::Copy
    }

    fn check_cancel(&self) -> AppResult<()> {
        if self.cancel.load(Ordering::SeqCst) {
            return Err(AppError::Canceled);
        }
        Ok(())
    }

    /// `dst` へ書く予定のファイルが溜まっていたら、先に書き終える (「上書き」を選んだ
    /// 同名の項目など)。後から来た方が勝つ順番を守り、同時に書いて失敗するのも防ぐ。
    /// 戻り値は照合に使う名前。
    fn settle(&mut self, dst: &Path) -> AppResult<String> {
        let name = dst.to_string_lossy().to_uppercase();
        if self.pending_names.contains(&name) {
            self.flush()?;
        }
        Ok(name)
    }

    /// 項目ごとの検査と準備。戻り値は `src` 自身の情報 (リンクを辿らない)。
    fn prepare(&mut self, src: &Path, dst: &Path) -> AppResult<Metadata> {
        self.check_cancel()?;
        self.settle(dst)?;
        let meta = fs::symlink_metadata(src)?;
        self.root = source_root(src, &meta, self.moving());
        self.refuse_source(src, dst)?;
        // 大抵は全項目が同じフォルダへ行くので、確かめるのは変わったときだけでよい
        if dst.parent() != self.parent.as_deref() {
            self.parent = dst.parent().map(Path::to_path_buf);
            if let Some(parent) = &self.parent {
                fs::create_dir_all(parent)?;
            }
        }
        Ok(meta)
    }

    /// 1 項目を、コピーして (移動なら) 元を消す方法で処理する。
    fn by_copy(&mut self, src: &Path, dst: &Path, meta: Metadata) -> AppResult<()> {
        if !self.moving() {
            if !is_dir_link(&meta) {
                return self.entry(src, dst, meta);
            }
            // 選んだ項目そのものがリンクなら中身を実体としてコピーする
            // (エクスプローラ準拠。一覧でもリンクは普通のフォルダに見えている)
            fs::create_dir_all(dst)?;
            return self.children(src, dst);
        }
        if !meta.is_dir() && !is_dir_link(&meta) {
            return self.file(src, dst, meta, self.mode == Mode::Move);
        }
        // 先に選ばれたファイルの移動が残っていると、それを含むフォルダを二重に扱う
        self.flush()?;
        let skipped_before = self.skipped.len();
        self.entry(src, dst, meta)?;
        // 元を消すのは、中身を全部書き終えたのを確かめてから
        self.flush()?;
        for (folder, meta) in self.folders.drain(..) {
            carry_times(&meta, &folder);
        }
        if self.mode == Mode::Move && self.skipped.len() == skipped_before {
            self.delete_source(src)?;
        }
        Ok(())
    }

    /// 書き込み先がコピー元の中なら拒否する。
    fn refuse_source(&self, src: &Path, dst: &Path) -> AppResult<()> {
        match &self.root {
            Some(root) => refuse_inside(root, src, dst),
            None => Ok(()),
        }
    }

    /// `link` を `dst` に作り直しても、転送の後に元と同じものを指すか。
    fn link_survives(&self, link: &Path, dst: &Path) -> bool {
        let (Ok(target), Ok(real), Some(folder)) =
            (fs::read_link(link), fs::canonicalize(link), dst.parent())
        else {
            return true; // 元から切れているリンクは、切れたまま作り直す
        };
        let inside = self.root.as_ref().is_some_and(|r| real.starts_with(r));
        target_survives(&target, &real, inside, self.moving(), folder)
    }

    /// `meta` は `src` 自身のもの (リンクを辿らない)。
    fn entry(&mut self, src: &Path, dst: &Path, meta: Metadata) -> AppResult<()> {
        self.check_cancel()?;
        if is_dir_link(&meta) {
            if self.link_survives(src, dst) && recreate_dir_link(src, dst) {
                self.notify(CopyEvent::FileDone);
            } else {
                self.skipped.push(src.to_path_buf());
            }
            return Ok(());
        }
        if !meta.is_dir() {
            return self.file(src, dst, meta, false);
        }
        // 統合先に元からあるリンクが、コピー元の中へ戻っていることがある
        if fs::symlink_metadata(dst).is_ok_and(|m| is_dir_link(&m)) {
            self.refuse_source(src, dst)?;
        }
        // 統合先に元からあるフォルダの日時は変えない
        let created = create_dir_like(src, dst)?;
        self.children(src, dst)?;
        if self.moving() && created {
            self.folders.push((dst.to_path_buf(), meta));
        }
        Ok(())
    }

    fn children(&mut self, src: &Path, dst: &Path) -> AppResult<()> {
        for ent in fs::read_dir(src)? {
            let ent = ent?;
            self.entry(&ent.path(), &dst.join(ent.file_name()), ent.metadata()?)?;
        }
        Ok(())
    }

    /// 小さければ溜め、大きければその場でコピーする。
    fn file(
        &mut self,
        src: &Path,
        dst: &Path,
        meta: Metadata,
        remove_source: bool,
    ) -> AppResult<()> {
        let name = self.settle(dst)?;
        let meta = if meta.file_type().is_symlink() {
            // リンク先が無いリンクは読めない — 1 件で全体を止めない
            let Ok(real) = fs::metadata(src) else {
                self.skipped.push(src.to_path_buf());
                return Ok(());
            };
            real
        } else {
            meta
        };
        let task = FileTask {
            src: src.to_path_buf(),
            dst: dst.to_path_buf(),
            meta,
            remove_source,
        };
        if task.meta.len() > SMALL_FILE {
            return self.run_task(&task);
        }
        self.pending.push(task);
        self.pending_names.insert(name);
        if self.pending.len() >= BATCH {
            self.flush()?;
        }
        Ok(())
    }

    /// 溜めたファイルを並列にコピーし、全部終わるまで待つ。1 件でも失敗したら
    /// 残りは始めず、最初のエラーを返す。
    fn flush(&mut self) -> AppResult<()> {
        let tasks = std::mem::take(&mut self.pending);
        self.pending_names.clear();
        let this = &*self;
        let next = AtomicUsize::new(0);
        let error = Mutex::new(None);
        let work = || {
            while let Some(task) = tasks.get(next.fetch_add(1, Ordering::Relaxed)) {
                if let Err(e) = this.run_task(task) {
                    next.store(tasks.len(), Ordering::Relaxed);
                    error.lock().unwrap().get_or_insert(e);
                }
            }
        };
        std::thread::scope(|s| {
            for _ in 1..THREADS.min(tasks.len()) {
                s.spawn(work);
            }
            work();
        });
        error.into_inner().unwrap().map_or(Ok(()), Err)
    }

    fn run_task(&self, task: &FileTask) -> AppResult<()> {
        self.check_cancel()?;
        let mut sent = 0;
        let mut r = self.copy_file(task, &mut sent);
        // CopyFileExW は読み取り専用 / 隠しの既存ファイルを上書きできない。
        // 上書きは確認済みなので属性を外してやり直す
        if matches!(&r, Err(AppError::Io(e)) if e.raw_os_error() == Some(ERROR_ACCESS_DENIED)) {
            if let Some(original) = clear_blocking_attributes(&task.dst) {
                r = self.copy_file(task, &mut sent);
                if r.is_err() {
                    set_attributes(&task.dst, original);
                }
            }
        }
        r?;
        if self.moving() {
            carry_times(&task.meta, &task.dst);
        }
        if task.remove_source {
            self.delete_source(&task.src)?;
        }
        self.notify(CopyEvent::Bytes(
            task.meta.len().saturating_sub(sent),
            &task.src,
        ));
        self.notify(CopyEvent::FileDone);
        Ok(())
    }

    /// 1 ファイルをコピーする。`sent` は通知済みバイト数 (代替ストリームの分は
    /// 進捗に数えず、本体の長さで頭打ちにする)。キャンセル時、書きかけの `dst` は
    /// CopyFileExW が消す。
    fn copy_file(&self, task: &FileTask, sent: &mut u64) -> AppResult<()> {
        struct Ctx<'c, 'n> {
            transfer: &'c Transfer<'n>,
            task: &'c FileTask,
            sent: &'c mut u64,
        }
        unsafe extern "system" fn on_progress(
            _total: i64,
            transferred: i64,
            _stream_size: i64,
            _stream_transferred: i64,
            _stream_no: u32,
            _reason: LPPROGRESS_ROUTINE_CALLBACK_REASON,
            _src: HANDLE,
            _dst: HANDLE,
            data: *const c_void,
        ) -> u32 {
            // SAFETY: data は下の CopyFileExW 呼び出しの間だけ生きる Ctx。コールバックは
            // 呼び出したスレッドで逐次に呼ばれるため、可変参照は常に 1 つ。
            let ctx = unsafe { &mut *(data as *mut Ctx) };
            if ctx.transfer.check_cancel().is_err() {
                return PROGRESS_CANCEL;
            }
            let now = (transferred.max(0) as u64).min(ctx.task.meta.len());
            if now > *ctx.sent {
                let grown = now - *ctx.sent;
                ctx.transfer.notify(CopyEvent::Bytes(grown, &ctx.task.src));
                *ctx.sent = now;
            }
            PROGRESS_CONTINUE
        }

        let (wsrc, wdst) = (wide_path(&task.src), wide_path(&task.dst));
        let mut ctx = Ctx {
            transfer: self,
            task,
            sent,
        };
        // SAFETY: 文字列バッファと ctx はこの呼び出しより長く生きる。
        let r = unsafe {
            CopyFileExW(
                PCWSTR(wsrc.as_ptr()),
                PCWSTR(wdst.as_ptr()),
                Some(on_progress),
                Some(&mut ctx as *mut Ctx as *const c_void),
                None,
                COPY_FILE_ALLOW_DECRYPTED_DESTINATION,
            )
        };
        r.map_err(|e| match self.check_cancel() {
            Err(canceled) => canceled,
            Ok(()) => win32_io(e).into(),
        })
    }
}

/// `src` (junction / フォルダへのシンボリックリンク) と同じ先を指すリンクを作る。
/// 同名の実フォルダがある、宛先がリンク非対応、権限が無い場合は false。
/// 宛先に元からあるリンクは、新しいリンクを作れたときだけ差し替える。
fn recreate_dir_link(src: &Path, dst: &Path) -> bool {
    let is_link = |p: &Path| fs::symlink_metadata(p).is_ok_and(|m| is_dir_link(&m));
    let make = |at: &Path| {
        if create_dir_from_template(src, at).is_err() {
            return false;
        }
        // ただの空フォルダになっていたら「コピーできた」ことにしない
        let made = is_link(at);
        if !made {
            let _ = fs::remove_dir(at);
        }
        made
    };
    if !is_link(dst) {
        return make(dst);
    }
    let mut name = dst.file_name().unwrap_or_default().to_os_string();
    name.push(format!(".{}.tmp", std::process::id()));
    let temp = dst.with_file_name(name);
    if !make(&temp) {
        return false;
    }
    let replaced = fs::remove_dir(dst).is_ok() && fs::rename(&temp, dst).is_ok();
    if !replaced {
        let _ = fs::remove_dir(&temp);
    }
    replaced
}

/// `src` の属性 (隠し・読み取り専用・圧縮など) を引き継いだフォルダを作る。
/// 既にあればそのまま使う。戻り値は新しく作ったか。
fn create_dir_like(src: &Path, dst: &Path) -> io::Result<bool> {
    if dst.is_dir() {
        return Ok(false);
    }
    if create_dir_from_template(src, dst).is_err() {
        // 属性を引き継げない宛先 (一部の NAS 等) では普通のフォルダとして作る
        fs::create_dir_all(dst)?;
    }
    Ok(true)
}

/// `CreateDirectoryExW`: 雛形フォルダの属性ごと作る。雛形がリンクならリンクになる。
fn create_dir_from_template(template: &Path, dst: &Path) -> io::Result<()> {
    let (wsrc, wdst) = (wide_path(template), wide_path(dst));
    // SAFETY: 文字列バッファは呼び出しの間生きる。
    unsafe { CreateDirectoryExW(PCWSTR(wsrc.as_ptr()), PCWSTR(wdst.as_ptr()), None) }
        .map_err(win32_io)
}

/// 更新日時・作成日時を引き継ぐ。日時を保てない宛先でも移動自体は成功扱い。
fn carry_times(meta: &Metadata, dst: &Path) {
    let (Ok(created), Ok(modified)) = (meta.created(), meta.modified()) else {
        return;
    };
    let times = fs::FileTimes::new()
        .set_created(created)
        .set_modified(modified);
    // 属性の書き込み権だけで開く = 読み取り専用ファイルとフォルダの両方に効く
    let _ = fs::OpenOptions::new()
        .access_mode(FILE_WRITE_ATTRIBUTES.0)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0)
        .open(dst)
        .and_then(|f| f.set_times(times));
}

/// 完全に消す。リンクはリンク自体だけを消す (リンク先には触れない)。
/// `fs::remove_dir_all` は、ネットワーク上の読み取り専用の項目で失敗するため使わない。
pub(crate) fn remove_entry(path: &Path) -> AppResult<()> {
    let meta = fs::symlink_metadata(path)?;
    if meta.is_dir() {
        for ent in fs::read_dir(path)? {
            remove_entry(&ent?.path())?;
        }
    }
    let remove = || {
        if meta.is_dir() || is_dir_link(&meta) {
            fs::remove_dir(path)
        } else {
            fs::remove_file(path)
        }
    };
    // 属性は、消せなかったときだけ外す (ハードリンクの相手と共有しているため、
    // 先に外すと残る側の読み取り専用まで消える)
    let Err(e) = remove() else { return Ok(()) };
    let Some(original) = clear_blocking_attributes(path) else {
        return Err(e.into());
    };
    Ok(remove().inspect_err(|_| {
        set_attributes(path, original);
    })?)
}

/// 上書き・削除を妨げる属性 (読み取り専用 / 隠し) を外し、元の属性を返す。
/// 外す必要が無い / 対象が無いときは None。
fn clear_blocking_attributes(path: &Path) -> Option<u32> {
    let attrs = fs::symlink_metadata(path).ok()?.file_attributes();
    let blocking = FILE_ATTRIBUTE_READONLY.0 | FILE_ATTRIBUTE_HIDDEN.0;
    (attrs & blocking != 0 && set_attributes(path, FILE_ATTRIBUTE_NORMAL.0)).then_some(attrs)
}

fn set_attributes(path: &Path, attrs: u32) -> bool {
    let w = wide_path(path);
    // SAFETY: 文字列バッファは呼び出しの間生きる。
    unsafe { SetFileAttributesW(PCWSTR(w.as_ptr()), FILE_FLAGS_AND_ATTRIBUTES(attrs)) }.is_ok()
}

/// Win32 API へ直接渡すパス。std::fs が内部でしているのと同じく、MAX_PATH に
/// 届きそうなら `\\?\` 形式にする (素のままだと長いパスで失敗する)。
fn wide_path(path: &Path) -> Vec<u16> {
    /// CreateDirectory の上限 (MAX_PATH - 12)。
    const LONG: usize = 248;
    let wide = to_wide_z(path);
    if wide.len() <= LONG {
        return wide;
    }
    let Ok(abs) = std::path::absolute(path) else {
        return wide;
    };
    let wide = to_wide_z(&abs);
    let starts = |p: &str| p.encode_utf16().eq(wide.iter().copied().take(p.len()));
    let (prefix, rest) = if starts(r"\\?\") || starts(r"\\.\") {
        ("", &wide[..])
    } else if starts(r"\\") {
        (r"\\?\UNC\", &wide[2..]) // \\server\share → \\?\UNC\server\share
    } else {
        (r"\\?\", &wide[..])
    };
    prefix.encode_utf16().chain(rest.iter().copied()).collect()
}

/// windows クレートのエラーを std の io::Error へ (文言とエラー番号を揃える)。
fn win32_io(e: windows::core::Error) -> io::Error {
    io::Error::from_raw_os_error(e.code().0 & 0xFFFF)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wstr::from_wide_z;
    use std::time::{Duration, SystemTime};

    /// rename を使わずに 1 項目進める (同じドライブの上でドライブ跨ぎを試すため)。
    fn step(t: &mut Transfer, src: &Path, dst: &Path) -> AppResult<()> {
        let meta = t.prepare(src, dst)?;
        t.by_copy(src, dst, meta)
    }

    fn run_with(
        mode: Mode,
        src: &Path,
        dst: &Path,
        cancel: &AtomicBool,
        notify: Notify,
    ) -> AppResult<Vec<PathBuf>> {
        let mut t = Transfer::new(mode, cancel, notify);
        step(&mut t, src, dst)?;
        t.finish()
    }

    fn run(mode: Mode, src: &Path, dst: &Path) -> AppResult<Vec<PathBuf>> {
        run_with(mode, src, dst, &AtomicBool::new(false), &mut |_| {})
    }

    const COPY: Mode = Mode::Copy;
    const MOVE: Mode = Mode::Move;

    fn set_times(p: &Path, t: SystemTime) {
        let f = fs::OpenOptions::new()
            .access_mode(FILE_WRITE_ATTRIBUTES.0)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0)
            .open(p)
            .unwrap();
        f.set_times(fs::FileTimes::new().set_created(t).set_modified(t))
            .unwrap();
    }

    fn junction(link: &Path, target: &Path) {
        let out = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .output()
            .unwrap();
        assert!(out.status.success(), "mklink /J に失敗: {out:?}");
    }

    /// 作成日時と更新日時が揃って t か。
    fn has_times(p: &Path, t: SystemTime) -> bool {
        let m = fs::metadata(p).unwrap();
        m.created().unwrap() == t && m.modified().unwrap() == t
    }

    #[test]
    fn move_by_copy_carries_times_and_removes_readonly_source() {
        let tmp = tempfile::tempdir().unwrap();
        let src = tmp.path().join("src");
        fs::create_dir_all(src.join("sub")).unwrap();
        fs::write(src.join("sub").join("a.txt"), b"a").unwrap();
        let old = SystemTime::now() - Duration::from_secs(86_400 * 365);
        set_times(&src.join("sub").join("a.txt"), old);
        assert!(set_attributes(
            &src.join("sub").join("a.txt"),
            FILE_ATTRIBUTE_READONLY.0
        ));
        set_times(&src.join("sub"), old);
        set_times(&src, old);

        let dst = tmp.path().join("dst");
        assert!(run(MOVE, &src, &dst).unwrap().is_empty());

        assert!(!src.exists());
        let file = dst.join("sub").join("a.txt");
        for p in [&dst, &dst.join("sub"), &file] {
            assert!(has_times(p, old), "日時が変わった: {}", p.display());
        }
        assert!(fs::metadata(&file).unwrap().permissions().readonly());
        set_attributes(&file, FILE_ATTRIBUTE_NORMAL.0);
    }

    #[test]
    fn move_by_copy_removes_a_single_readonly_file() {
        let tmp = tempfile::tempdir().unwrap();
        let (src, dst) = (tmp.path().join("a.txt"), tmp.path().join("b.txt"));
        fs::write(&src, b"a").unwrap();
        assert!(set_attributes(&src, FILE_ATTRIBUTE_READONLY.0));
        run(MOVE, &src, &dst).unwrap();
        assert!(!src.exists());
        set_attributes(&dst, FILE_ATTRIBUTE_NORMAL.0);
    }

    #[test]
    fn moving_a_junction_never_touches_its_target() {
        let tmp = tempfile::tempdir().unwrap();
        let real = tmp.path().join("real");
        fs::create_dir(&real).unwrap();
        fs::write(real.join("keep.txt"), b"k").unwrap();
        let tree = tmp.path().join("tree");
        fs::create_dir(&tree).unwrap();
        junction(&tree.join("inner"), &real);
        let top = tmp.path().join("top");
        junction(&top, &real);

        run(MOVE, &tree, &tmp.path().join("tree2")).unwrap();
        run(MOVE, &top, &tmp.path().join("top2")).unwrap();

        assert_eq!(fs::read(real.join("keep.txt")).unwrap(), b"k");
        assert!(!tree.exists() && fs::symlink_metadata(&top).is_err());
        for link in ["tree2/inner", "top2"] {
            let m = fs::symlink_metadata(tmp.path().join(link)).unwrap();
            assert!(is_dir_link(&m), "{link} がリンクでない");
        }
    }

    #[test]
    fn move_keeps_the_source_when_a_link_cannot_be_recreated() {
        let tmp = tempfile::tempdir().unwrap();
        let real = tmp.path().join("real");
        fs::create_dir(&real).unwrap();
        let src = tmp.path().join("src");
        fs::create_dir(&src).unwrap();
        junction(&src.join("link"), &real);
        // 宛先に同名の実フォルダがあるとリンクを作れない
        let dst = tmp.path().join("dst");
        fs::create_dir_all(dst.join("link")).unwrap();
        fs::write(dst.join("link").join("mine.txt"), b"m").unwrap();

        let skipped = run(MOVE, &src, &dst).unwrap();
        assert_eq!(skipped, vec![src.join("link")]);
        assert!(src.join("link").exists(), "元が消えている");
        assert!(dst.join("link").join("mine.txt").exists());
    }

    #[test]
    fn replacing_a_link_keeps_the_old_one_if_the_new_one_cannot_be_made() {
        let tmp = tempfile::tempdir().unwrap();
        let [a, b] = ["a", "b"].map(|n| tmp.path().join(n));
        fs::create_dir(&a).unwrap();
        fs::create_dir(&b).unwrap();
        // 作れるときは新しい先へ差し替わり、作業用の名前も残らない
        let (src, out) = (tmp.path().join("link"), tmp.path().join("out"));
        fs::create_dir(&out).unwrap();
        junction(&src, &b);
        junction(&out.join("link"), &a);
        assert!(recreate_dir_link(&src, &out.join("link")));
        assert_eq!(fs::read_link(out.join("link")).unwrap(), b);
        assert_eq!(fs::read_dir(&out).unwrap().count(), 1);
        // どの Windows にもあるフォルダへのシンボリックリンク。作成権限が無い環境
        // (既定) では作り直せないので、元からあるリンクが残らないといけない
        let symlink = Path::new(r"C:\Users\All Users");
        if !recreate_dir_link(symlink, &out.join("link")) {
            assert_eq!(fs::read_link(out.join("link")).unwrap(), b);
        }
        assert_eq!(fs::read_dir(&out).unwrap().count(), 1);
    }

    #[test]
    fn move_keeps_the_source_when_a_link_points_inside_it() {
        // 元を消すとリンク切れになる (pnpm の node_modules など)
        let tmp = tempfile::tempdir().unwrap();
        let src = tmp.path().join("proj");
        fs::create_dir_all(src.join("store")).unwrap();
        fs::write(src.join("store").join("x.js"), b"x").unwrap();
        junction(&src.join("x"), &src.join("store"));
        let dst = tmp.path().join("moved");
        let skipped = run(MOVE, &src, &dst).unwrap();
        assert_eq!(skipped, vec![src.join("x")]);
        assert!(src.join("x").join("x.js").exists(), "元が消えている");
        assert!(dst.join("store").join("x.js").exists());
    }

    #[test]
    fn a_link_itself_can_move_into_its_target() {
        let tmp = tempfile::tempdir().unwrap();
        let [data, link] = ["data", "link"].map(|n| tmp.path().join(n));
        fs::create_dir(&data).unwrap();
        junction(&link, &data);
        run(MOVE, &link, &data.join("link")).unwrap();
        assert!(fs::symlink_metadata(&link).is_err());
        assert_eq!(fs::read_link(data.join("link")).unwrap(), data);
        // コピーは中身を実体化するので、リンク先の中へは入れられない
        junction(&link, &data);
        assert!(run(COPY, &link, &data.join("copy")).is_err());
    }

    #[test]
    fn existing_link_back_into_the_source_is_refused() {
        // 宛先に元からあるリンクが移動元の中を指していると、移動元へ書き込んでから
        // それを消すことになる
        for link_at in ["", "sub"] {
            let tmp = tempfile::tempdir().unwrap();
            let src = tmp.path().join("a");
            fs::create_dir_all(src.join("sub").join("deep")).unwrap();
            fs::write(src.join("sub").join("keep.txt"), b"k").unwrap();
            let dst = tmp.path().join("out").join("a");
            let link = dst.join(link_at);
            fs::create_dir_all(link.parent().unwrap()).unwrap();
            junction(&link, &src.join("sub").join("deep"));
            for mode in [COPY, MOVE] {
                let r = run(mode, &src, &dst);
                assert!(
                    matches!(r, Err(AppError::InvalidPath(_))),
                    "{link_at}: {r:?}"
                );
                assert!(src.join("sub").join("keep.txt").exists());
                let inside = fs::read_dir(src.join("sub").join("deep")).unwrap();
                assert_eq!(inside.count(), 0, "{link_at}: 移動元へ書き込んだ");
            }
        }
    }

    #[test]
    fn cancel_in_the_middle_of_a_file_leaves_no_partial_file() {
        let tmp = tempfile::tempdir().unwrap();
        let (src, dst) = (tmp.path().join("big.bin"), tmp.path().join("out.bin"));
        fs::write(&src, vec![7u8; 32 * 1024 * 1024]).unwrap();
        let cancel = AtomicBool::new(false);
        let mut bytes = 0;
        let r = run_with(COPY, &src, &dst, &cancel, &mut |ev| {
            if let CopyEvent::Bytes(n, _) = ev {
                bytes += n;
                cancel.store(true, Ordering::SeqCst); // 最初の進捗で中止
            }
        });
        assert!(matches!(r, Err(AppError::Canceled)), "{r:?}");
        assert!(
            bytes > 0 && bytes < 32 * 1024 * 1024,
            "途中で止まっていない"
        );
        assert!(!dst.exists(), "書きかけが残っている");
    }

    #[test]
    fn reported_bytes_match_the_scan_even_with_streams() {
        let tmp = tempfile::tempdir().unwrap();
        let src = tmp.path().join("d");
        fs::create_dir(&src).unwrap();
        fs::write(src.join("a.bin"), vec![1u8; 300_000]).unwrap();
        fs::write(src.join("a.bin:extra"), vec![2u8; 200_000]).unwrap();
        fs::write(src.join("empty"), b"").unwrap();
        let (tf, tb) = scan(&src, true, &|| false);
        let (mut df, mut db) = (0, 0);
        run_with(
            COPY,
            &src,
            &tmp.path().join("out"),
            &AtomicBool::new(false),
            &mut |ev| match ev {
                CopyEvent::Bytes(n, _) => db += n,
                CopyEvent::FileDone => df += 1,
                CopyEvent::Renamed(_) | CopyEvent::Counted(_) => unreachable!(),
            },
        )
        .unwrap();
        assert_eq!((df, db), (tf, tb));
        assert_eq!((tf, tb), (2, 300_000));
    }

    /// 溜める上限をまたぐ件数の小さいファイルと、大きいファイル 1 件。
    fn many_files(root: &Path) -> usize {
        for i in 0..BATCH + 50 {
            let dir = root.join(format!("d{}", i % 7));
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join(format!("{i}.txt")), i.to_string()).unwrap();
        }
        fs::write(root.join("big.bin"), vec![1u8; SMALL_FILE as usize + 1]).unwrap();
        BATCH + 51
    }

    #[test]
    fn many_small_files_all_arrive_intact() {
        for mode in [COPY, MOVE] {
            let tmp = tempfile::tempdir().unwrap();
            let (src, dst) = (tmp.path().join("s"), tmp.path().join("d"));
            let count = many_files(&src);
            let mut done = 0;
            let mut notify = |ev: CopyEvent| done += matches!(ev, CopyEvent::FileDone) as usize;
            run_with(mode, &src, &dst, &AtomicBool::new(false), &mut notify).unwrap();
            assert_eq!(done, count);
            for i in 0..BATCH + 50 {
                let got =
                    fs::read_to_string(dst.join(format!("d{}", i % 7)).join(format!("{i}.txt")));
                assert_eq!(got.unwrap(), i.to_string());
            }
            assert_eq!(src.exists(), mode == COPY);
        }
    }

    #[test]
    fn a_failed_small_file_never_costs_the_source() {
        let tmp = tempfile::tempdir().unwrap();
        let (src, dst) = (tmp.path().join("s"), tmp.path().join("d"));
        let count = many_files(&src);
        // ほかのアプリが掴んでいて読めないファイル
        let locked = fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(src.join("d3").join("3.txt"))
            .unwrap();
        assert!(run(MOVE, &src, &dst).is_err());
        drop(locked);
        assert_eq!(
            scan(&src, false, &|| false).0 as usize,
            count,
            "元が減っている"
        );
    }

    #[test]
    fn canceling_between_small_files_keeps_the_source() {
        let tmp = tempfile::tempdir().unwrap();
        let (src, dst) = (tmp.path().join("s"), tmp.path().join("d"));
        let count = many_files(&src);
        let cancel = AtomicBool::new(false);
        let r = run_with(MOVE, &src, &dst, &cancel, &mut |_| {
            cancel.store(true, Ordering::SeqCst)
        });
        assert!(matches!(r, Err(AppError::Canceled)), "{r:?}");
        assert_eq!(
            scan(&src, false, &|| false).0 as usize,
            count,
            "元が減っている"
        );
        assert!(
            (scan(&dst, false, &|| false).0 as usize) < count,
            "止まっていない"
        );
    }

    #[test]
    fn the_later_item_wins_when_two_go_to_the_same_name() {
        // 同名の 2 件で「上書き」を選んだとき。並列でも順番は変わらない
        for mode in [COPY, MOVE] {
            let tmp = tempfile::tempdir().unwrap();
            let items: Vec<PathBuf> = (0..40).map(|i| tmp.path().join(format!("s{i}"))).collect();
            let out = tmp.path().join("out");
            let cancel = AtomicBool::new(false);
            let mut ignore = |_: CopyEvent| {};
            let mut t = Transfer::new(mode, &cancel, &mut ignore);
            for (i, item) in items.iter().enumerate() {
                fs::create_dir(item).unwrap();
                fs::write(item.join("x.txt"), i.to_string()).unwrap();
                // ファイル同士と、フォルダ同士 (統合されて中の同名が重なる)
                let name = if i % 2 == 0 { "X.TXT" } else { "x.txt" };
                step(&mut t, &item.join("x.txt"), &out.join(name)).unwrap();
                fs::create_dir(item.join("f")).unwrap();
                fs::write(item.join("f").join("y.txt"), i.to_string()).unwrap();
                step(&mut t, &item.join("f"), &out.join("f")).unwrap();
            }
            t.finish().unwrap();
            assert_eq!(fs::read_to_string(out.join("x.txt")).unwrap(), "39");
            assert_eq!(
                fs::read_to_string(out.join("f").join("y.txt")).unwrap(),
                "39"
            );
        }
    }

    #[test]
    fn moving_a_file_and_then_its_folder_works() {
        let tmp = tempfile::tempdir().unwrap();
        let (src, out) = (tmp.path().join("s"), tmp.path().join("out"));
        fs::create_dir(&src).unwrap();
        fs::write(src.join("a.txt"), b"a").unwrap();
        fs::write(src.join("b.txt"), b"b").unwrap();
        let cancel = AtomicBool::new(false);
        let mut ignore = |_: CopyEvent| {};
        let mut t = Transfer::new(MOVE, &cancel, &mut ignore);
        for (from, to) in [(src.join("a.txt"), "a.txt"), (src.clone(), "s")] {
            step(&mut t, &from, &out.join(to)).unwrap();
        }
        t.finish().unwrap();
        assert!(!src.exists());
        assert!(out.join("a.txt").exists() && out.join("s").join("b.txt").exists());
        assert!(!out.join("s").join("a.txt").exists(), "2 か所に分かれた");
    }

    #[test]
    fn links_are_recreated_only_if_they_keep_their_target() {
        let tmp = tempfile::tempdir().unwrap();
        let work = tmp.path().join("work");
        let (store, shared) = (work.join("proj").join("store"), work.join("shared"));
        // 写す先: 元と同じ親の中 / 別の場所
        let (near, far) = (work.join("copy"), tmp.path().join("far").join("copy"));
        for dir in [&store, &shared, &near, &far] {
            fs::create_dir_all(dir).unwrap();
        }
        // ドライブ名の無い `\...` 形式
        let rooted = |p: &Path| PathBuf::from(&p.to_str().unwrap()[2..]);
        let up = PathBuf::from(r"..\shared");
        // (リンクの文字列, 実体, 写す先, コピーで作り直すか, 移動で作り直すか)
        for (target, real, folder, copy, mv) in [
            (shared.clone(), &shared, &far, true, true),
            (rooted(&shared), &shared, &far, true, true),
            (up.clone(), &shared, &near, true, true), // 宛先からも同じ所へ届く
            (up, &shared, &far, false, false),        // 宛先からは届かない
            (store.clone(), &store, &far, true, false), // 移動すると元ごと消える
            (rooted(&store), &store, &far, true, false),
            ("store".into(), &store, &far, true, true), // 中身ごと写る
        ] {
            let (real, inside) = (fs::canonicalize(real).unwrap(), real == &store);
            for (moving, ok) in [(false, copy), (true, mv)] {
                let got = target_survives(&target, &real, inside, moving, folder);
                assert_eq!(got, ok, "{target:?} → {folder:?} moving={moving}");
            }
        }
    }

    /// シンボリックリンクを作る権限 (管理者か開発者モード) が無い環境では何も確かめない。
    #[test]
    fn moved_file_link_becomes_a_file_with_the_targets_times() {
        let tmp = tempfile::tempdir().unwrap();
        let real = tmp.path().join("real.txt");
        fs::write(&real, b"r").unwrap();
        let old = SystemTime::now() - Duration::from_secs(86_400 * 365);
        set_times(&real, old);
        let src = tmp.path().join("s");
        fs::create_dir(&src).unwrap();
        if std::os::windows::fs::symlink_file(&real, src.join("l.txt")).is_err() {
            eprintln!("シンボリックリンクを作れないため省略");
            return;
        }
        let dst = tmp.path().join("d");
        run(MOVE, &src, &dst).unwrap();
        assert!(has_times(&dst.join("l.txt"), old));
        assert!(real.exists());
    }

    #[test]
    fn names_differing_only_in_case_are_written_in_order() {
        // 大文字小文字を区別するフォルダ (WSL など) の Makefile と makefile
        let tmp = tempfile::tempdir().unwrap();
        let out = tmp.path().join("out");
        fs::create_dir(&out).unwrap();
        let cancel = AtomicBool::new(false);
        let mut ignore = |_: CopyEvent| {};
        let mut t = Transfer::new(COPY, &cancel, &mut ignore);
        for i in 0..40 {
            let src = tmp.path().join(format!("{i}"));
            // 大きいファイルはその場で書くので、溜めた分を追い越さないことも見る
            let len = if i % 5 == 4 { SMALL_FILE + 1 } else { 1 };
            fs::write(&src, vec![i as u8; len as usize]).unwrap();
            let name = if i % 2 == 0 { "Makefile" } else { "makefile" };
            let meta = fs::symlink_metadata(&src).unwrap();
            t.file(&src, &out.join(name), meta, false).unwrap();
            let same = fs::read(out.join(name)).is_ok_and(|b| b[0] == i as u8);
            assert!(same || len == 1, "大きいファイルが書けていない");
        }
        t.finish().unwrap();
        assert_eq!(fs::read(out.join("makefile")).unwrap()[0], 39);
    }

    #[test]
    fn merging_into_an_existing_folder_keeps_its_created_time() {
        let tmp = tempfile::tempdir().unwrap();
        let (src, dst) = (tmp.path().join("s"), tmp.path().join("d"));
        fs::create_dir_all(src.join("new")).unwrap();
        fs::write(src.join("new").join("a.txt"), b"a").unwrap();
        fs::create_dir(&dst).unwrap();
        let day = Duration::from_secs(86_400);
        let (old, mine) = (SystemTime::now() - day * 3650, SystemTime::now() - day * 30);
        set_times(&src.join("new"), old);
        set_times(&src, old);
        set_times(&dst, mine);
        run(MOVE, &src, &dst).unwrap();
        let m = fs::metadata(&dst).unwrap();
        assert_eq!(
            m.created().unwrap(),
            mine,
            "元からあるフォルダの日時が変わった"
        );
        assert!(
            m.modified().unwrap() > mine,
            "中身が増えたのに更新日時が古い"
        );
        assert!(has_times(&dst.join("new"), old));
    }

    #[test]
    fn counting_finishes_before_any_source_is_deleted() {
        // 数えている最中に元を消すと、件数が狂うだけでなく、開いている途中の
        // フォルダを消せずに失敗し得る
        let tmp = tempfile::tempdir().unwrap();
        let folder = tmp.path().join("s");
        fs::create_dir(&folder).unwrap();
        fs::write(folder.join("a.txt"), b"a").unwrap();
        let file = tmp.path().join("b.txt");
        fs::write(&file, b"b").unwrap();
        for src in [&folder, &file] {
            let seen = Mutex::new(Vec::new());
            let wait = || seen.lock().unwrap().push(src.exists());
            let cancel = AtomicBool::new(false);
            let mut ignore = |_: CopyEvent| {};
            let mut t = Transfer::new(MOVE, &cancel, &mut ignore);
            t.before_delete = Some(&wait);
            step(
                &mut t,
                src,
                &tmp.path().join("out").join(src.file_name().unwrap()),
            )
            .unwrap();
            t.finish().unwrap();
            assert_eq!(*seen.lock().unwrap(), [true]);
            assert!(!src.exists());
        }
    }

    #[test]
    fn canceling_while_waiting_for_the_count_keeps_the_source() {
        let tmp = tempfile::tempdir().unwrap();
        let src = tmp.path().join("s");
        fs::create_dir(&src).unwrap();
        fs::write(src.join("a.txt"), b"a").unwrap();
        let cancel = AtomicBool::new(false);
        let wait = || cancel.store(true, Ordering::SeqCst);
        let mut ignore = |_: CopyEvent| {};
        let mut t = Transfer::new(MOVE, &cancel, &mut ignore);
        t.before_delete = Some(&wait);
        let r = step(&mut t, &src, &tmp.path().join("d"));
        assert!(matches!(r, Err(AppError::Canceled)), "{r:?}");
        assert!(src.join("a.txt").exists(), "中止したのに元が消えた");
    }

    #[test]
    fn removing_one_hard_link_leaves_the_other_read_only() {
        // git の複製は、読み取り専用のファイルを元のリポジトリと共有する
        let tmp = tempfile::tempdir().unwrap();
        let (a, b) = (tmp.path().join("a"), tmp.path().join("b"));
        fs::write(&a, b"x").unwrap();
        fs::hard_link(&a, &b).unwrap();
        assert!(set_attributes(&a, FILE_ATTRIBUTE_READONLY.0));
        remove_entry(&a).unwrap();
        assert!(!a.exists());
        assert!(fs::metadata(&b).unwrap().permissions().readonly());
        set_attributes(&b, FILE_ATTRIBUTE_NORMAL.0);
    }

    #[test]
    fn counting_can_be_stopped() {
        let tmp = tempfile::tempdir().unwrap();
        for i in 0..10 {
            fs::write(tmp.path().join(i.to_string()), b"x").unwrap();
        }
        assert_eq!(scan(tmp.path(), false, &|| false).0, 10);
        assert_eq!(scan(tmp.path(), false, &|| true).0, 0);
    }

    #[test]
    fn wide_path_prefixes_only_long_paths() {
        let long = "x".repeat(260);
        let w = |p: String| from_wide_z(&wide_path(Path::new(&p)));
        assert_eq!(w(r"C:\a\b".into()), r"C:\a\b");
        assert_eq!(w(format!(r"C:\{long}")), format!(r"\\?\C:\{long}"));
        assert_eq!(
            w(format!(r"\\srv\share\{long}")),
            format!(r"\\?\UNC\srv\share\{long}")
        );
        assert_eq!(w(format!(r"\\?\C:\{long}")), format!(r"\\?\C:\{long}"));
    }
}

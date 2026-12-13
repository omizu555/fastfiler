// v3.2: ファイル操作の進捗イベント / キャンセル対応 (Phase 2B-4: Tauri 非依存化)
//
// frontend が job_id を採番して invoke する。
// 操作中は "fs:job:progress" を、完了時に "fs:job:done" をペイロード付きで emit する。
// cancel(job_id) を呼ぶと AtomicBool が立ち、ループが中断されエラー (Cancelled) を返す。
//
// AppHandle/State は持たず、純粋に EventSink へ emit する。
// 呼び出し元は fastfiler-iced の effects.rs (spawn_job)。

use crate::copy_tree::{self, CopyEvent, Mode, Transfer};
use crate::error::{AppError, AppResult};
use crate::events::{self, EventSink};
use crate::volume::Volumes;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;

#[derive(Default)]
pub struct JobRegistry {
    inner: Mutex<HashMap<u64, Arc<AtomicBool>>>,
}

impl JobRegistry {
    fn register(&self, id: u64) -> Arc<AtomicBool> {
        let flag = Arc::new(AtomicBool::new(false));
        self.inner.lock().unwrap().insert(id, flag.clone());
        flag
    }
    fn unregister(&self, id: u64) {
        self.inner.lock().unwrap().remove(&id);
    }
    pub fn cancel(&self, id: u64) -> bool {
        if let Some(f) = self.inner.lock().unwrap().get(&id) {
            f.store(true, Ordering::SeqCst);
            true
        } else {
            false
        }
    }

    pub fn run_copy(
        &self,
        sink: &dyn EventSink,
        job_id: u64,
        items: Vec<JobItem>,
    ) -> AppResult<()> {
        self.run_transfer(sink, job_id, &items, Mode::Copy)
    }

    pub fn run_move(
        &self,
        sink: &dyn EventSink,
        job_id: u64,
        items: Vec<JobItem>,
    ) -> AppResult<()> {
        self.run_transfer(sink, job_id, &items, Mode::Move)
    }

    /// 外部 (エクスプローラー) からのドロップによる移動。元は残し、成功したら
    /// 呼び出し側が消す — ドラッグ直後はエクスプローラーが元を掴んでいて動かせない。
    pub fn run_external_move(
        &self,
        sink: &dyn EventSink,
        job_id: u64,
        items: Vec<JobItem>,
    ) -> AppResult<()> {
        self.run_transfer(sink, job_id, &items, Mode::MoveKeepingSource)
    }

    fn run_transfer(
        &self,
        sink: &dyn EventSink,
        job_id: u64,
        items: &[JobItem],
        mode: Mode,
    ) -> AppResult<()> {
        let copying = mode == Mode::Copy;
        let kind = if copying { "copy" } else { "move" };
        // 同じドライブの中の移動は、名前の付け替えだけで済む見込み。中身は数えず
        // 1 件とみなす (数えている最中のフォルダは名前を変えられない、という事情もある)
        let mut volumes = Volumes::default();
        let mut renames = |it: &JobItem| {
            let from = volumes.of(Path::new(&it.from)).to_path_buf();
            mode == Mode::Move && from == volumes.of(Path::new(&it.to))
        };
        let items: Vec<(&JobItem, bool)> = items.iter().map(|it| (it, !renames(it))).collect();
        let total = OnceLock::new();
        run_job(self, sink, job_id, kind, &total, |cancel, sink, c| {
            c.uncounted = (
                items.iter().filter(|(_, counted)| !counted).count() as u64,
                0,
            );
            let failed = AtomicBool::new(false);
            // 件数の多いフォルダでもすぐ動き出せるよう、数えながら写す
            std::thread::scope(|s| {
                let counting = Mutex::new(Some(s.spawn(|| {
                    let stop = || cancel.load(Ordering::SeqCst) || failed.load(Ordering::SeqCst);
                    let paths = items.iter().filter(|(_, counted)| *counted);
                    let _ = total.set(scan_all(paths.map(|(it, _)| &it.from), copying, &stop));
                })));
                let wait = || {
                    if let Some(thread) = counting.lock().unwrap().take() {
                        let _ = thread.join();
                    }
                };
                let mut notify = |ev: CopyEvent| c.on_copy_event(ev, sink, kind, job_id);
                let mut transfer = Transfer::new(mode, cancel, &mut notify);
                transfer.before_delete = Some(&wait);
                let all = items.iter().try_for_each(|(it, counted)| {
                    transfer.transfer(Path::new(&it.from), Path::new(&it.to), *counted)
                });
                // 途中の項目で失敗しても、それより前に選んだ分は書き終える
                let skipped = transfer.finish();
                failed.store(all.is_err() || skipped.is_err(), Ordering::SeqCst);
                all?;
                check_skipped_links(&skipped?)
            })
        })
    }

    /// 仮想ファイル貼り付け (RDP/Outlook — virtual_files.rs)。クリップボードの
    /// FILECONTENTS を dest 配下へ書き出す。実パスのコピーと同じ進捗イベント
    /// (kind="copy") を emit するので、UI のジョブ表示はそのまま流用できる。
    /// OLE 初期化を含むため専用スレッドから呼ぶこと (spawn_job と同じ実行形態)。
    #[cfg(windows)]
    pub fn run_virtual_paste(
        &self,
        sink: &dyn EventSink,
        job_id: u64,
        dest: PathBuf,
        items: Vec<VirtualPasteItem>,
    ) -> AppResult<()> {
        // 事前スキャン相当: 記述子のサイズ合計 (FD_FILESIZE が無い項目は 0 —
        // バイト進捗が過小になるだけでファイル数進捗は正しい)
        let total_files = items.iter().filter(|i| !i.is_dir).count() as u64;
        let total_bytes: u64 = items.iter().filter_map(|i| i.size).sum();
        run_job(
            self,
            sink,
            job_id,
            "copy",
            &OnceLock::from((total_files, total_bytes)),
            |cancel, sink, c| {
                crate::virtual_files::with_ole_clipboard(|data| {
                    for it in &items {
                        if cancel.load(Ordering::SeqCst) {
                            return Err(AppError::Canceled);
                        }
                        let target = dest.join(&it.rel_path);
                        if it.is_dir {
                            fs::create_dir_all(&target)?;
                            continue;
                        }
                        if let Some(parent) = target.parent() {
                            fs::create_dir_all(parent)?;
                        }
                        crate::virtual_files::extract_contents_to_file(
                            data,
                            it.index,
                            &target,
                            cancel,
                            &mut |n| {
                                c.done_bytes += n;
                                maybe_emit(sink, "copy", job_id, c, &it.rel_path, false);
                            },
                        )?;
                        c.done_files += 1;
                        maybe_emit(sink, "copy", job_id, c, &it.rel_path, false);
                    }
                    Ok(())
                })
            },
        )
    }

    /// ごみ箱を使わずに消す (元には戻せない)。
    pub fn run_delete(
        &self,
        sink: &dyn EventSink,
        job_id: u64,
        paths: Vec<String>,
    ) -> AppResult<()> {
        let total = OnceLock::new();
        run_job(self, sink, job_id, "delete", &total, |cancel, sink, c| {
            let stop = || cancel.load(Ordering::SeqCst);
            let _ = total.set(scan_all(paths.iter(), false, &stop));
            // 消せない項目があっても残りは続け、最後にまとめて知らせる
            let mut failed = Vec::new();
            for p in &paths {
                match delete_recursive(Path::new(p), cancel, sink, job_id, c) {
                    Ok(()) => {}
                    Err(AppError::Canceled) => return Err(AppError::Canceled),
                    Err(e) => failed.push((p, e)),
                }
            }
            match failed.first() {
                None => Ok(()),
                Some((p, e)) => Err(AppError::Other(format!(
                    "{} 項目を削除できませんでした: {p}: {e}",
                    failed.len()
                ))),
            }
        })
    }
}

#[derive(Debug, Deserialize, Clone)]
pub struct JobItem {
    pub from: String,
    pub to: String,
}

/// 仮想ファイル貼り付けの 1 項目 (リネーム解決済み)。
/// index はクリップボードの FILECONTENTS lindex、rel_path は宛先相対パス。
#[derive(Debug, Clone)]
pub struct VirtualPasteItem {
    pub index: u32,
    pub rel_path: String,
    pub is_dir: bool,
    pub size: Option<u64>,
}

#[derive(Debug, Serialize, Clone)]
pub struct JobProgress {
    pub job_id: u64,
    pub kind: String,
    pub phase: String,
    pub total_files: u64,
    pub done_files: u64,
    pub total_bytes: u64,
    pub done_bytes: u64,
    pub current: String,
}

#[derive(Debug, Serialize, Clone)]
pub struct JobDone {
    pub job_id: u64,
    pub kind: String,
    pub ok: bool,
    pub canceled: bool,
    pub error: Option<String>,
    pub total_files: u64,
    pub done_files: u64,
    pub total_bytes: u64,
    pub done_bytes: u64,
}

/// `paths` 全部の (件数, バイト数)。
fn scan_all<'a>(
    paths: impl Iterator<Item = &'a String>,
    follow_top: bool,
    stop: &dyn Fn() -> bool,
) -> (u64, u64) {
    paths.fold((0, 0), |sum, p| {
        let (files, bytes) = copy_tree::scan(Path::new(p), follow_top, stop);
        (sum.0 + files, sum.1 + bytes)
    })
}

fn emit_progress(sink: &dyn EventSink, p: &JobProgress) {
    events::emit(sink, "fs:job:progress", p);
}

struct Counters<'a> {
    /// 全体の (件数, バイト数)。数え終わるまで空。
    total: &'a OnceLock<(u64, u64)>,
    /// `total` とは別に加える分 (中身を数えずに 1 件とみなした項目)。
    uncounted: (u64, u64),
    done_files: u64,
    done_bytes: u64,
    last_emit: Instant,
}

fn maybe_emit(
    sink: &dyn EventSink,
    kind: &str,
    job_id: u64,
    c: &mut Counters,
    current: &str,
    force: bool,
) {
    if !force && c.last_emit.elapsed().as_millis() < 80 {
        return;
    }
    c.last_emit = Instant::now();
    let (total_files, total_bytes) = c.totals();
    emit_progress(
        sink,
        &JobProgress {
            job_id,
            kind: kind.into(),
            phase: "run".into(),
            total_files,
            done_files: c.done_files,
            total_bytes,
            done_bytes: c.done_bytes,
            current: current.into(),
        },
    );
}

impl Counters<'_> {
    /// 全体の (件数, バイト数)。まだ数えている間は 0。
    fn totals(&self) -> (u64, u64) {
        self.total
            .get()
            .map_or((0, 0), |t| (t.0 + self.uncounted.0, t.1 + self.uncounted.1))
    }

    /// copy_tree の通知をカウンタと進捗イベントへ反映する。
    fn on_copy_event(&mut self, ev: CopyEvent, sink: &dyn EventSink, kind: &str, job_id: u64) {
        match ev {
            CopyEvent::Bytes(n, path) => {
                self.done_bytes += n;
                maybe_emit(sink, kind, job_id, self, &path.display().to_string(), false);
            }
            CopyEvent::FileDone => self.done_files += 1,
            CopyEvent::Renamed(path) => {
                self.done_files += 1;
                maybe_emit(sink, kind, job_id, self, &path.display().to_string(), false);
            }
            CopyEvent::Counted((files, bytes)) => {
                self.uncounted.0 = self.uncounted.0 + files - 1;
                self.uncounted.1 += bytes;
            }
        }
    }
}

/// 作り直せなかったリンクがあれば、残りが終わった後にまとめて知らせる。
fn check_skipped_links(skipped: &[PathBuf]) -> AppResult<()> {
    match skipped.first() {
        None => Ok(()),
        Some(first) => Err(AppError::NotSupported(format!(
            "リンク {} 件は宛先に作れませんでした (他はコピー済み): {}",
            skipped.len(),
            first.display()
        ))),
    }
}

fn delete_recursive(
    path: &Path,
    cancel: &AtomicBool,
    sink: &dyn EventSink,
    job_id: u64,
    c: &mut Counters,
) -> AppResult<()> {
    if cancel.load(Ordering::SeqCst) {
        return Err(AppError::Canceled);
    }
    let meta = fs::symlink_metadata(path)?;
    if meta.is_dir() {
        for ent in fs::read_dir(path)? {
            let ent = ent?;
            delete_recursive(&ent.path(), cancel, sink, job_id, c)?;
        }
        return copy_tree::remove_entry(path);
    }
    copy_tree::remove_entry(path)?;
    c.done_bytes += meta.len();
    c.done_files += 1;
    let current = path.display().to_string();
    maybe_emit(sink, "delete", job_id, c, &current, false);
    Ok(())
}

fn run_job<F>(
    reg: &JobRegistry,
    sink: &dyn EventSink,
    job_id: u64,
    kind: &str,
    total: &OnceLock<(u64, u64)>,
    body: F,
) -> AppResult<()>
where
    F: FnOnce(&Arc<AtomicBool>, &dyn EventSink, &mut Counters) -> AppResult<()>,
{
    let cancel = reg.register(job_id);
    let mut c = Counters {
        total,
        uncounted: (0, 0),
        done_files: 0,
        done_bytes: 0,
        last_emit: Instant::now(),
    };
    let (total_files, total_bytes) = c.totals();
    emit_progress(
        sink,
        &JobProgress {
            job_id,
            kind: kind.into(),
            phase: "scan".into(),
            total_files,
            done_files: 0,
            total_bytes,
            done_bytes: 0,
            current: String::new(),
        },
    );

    let result = body(&cancel, sink, &mut c);

    let canceled = cancel.load(Ordering::SeqCst);
    reg.unregister(job_id);

    let (total_files, total_bytes) = c.totals();
    let (ok, err) = match &result {
        Ok(_) => (true, None),
        Err(e) => (false, Some(e.to_string())),
    };
    events::emit(
        sink,
        "fs:job:done",
        &JobDone {
            job_id,
            kind: kind.into(),
            ok,
            canceled,
            error: err,
            total_files,
            done_files: c.done_files,
            total_bytes,
            done_bytes: c.done_bytes,
        },
    );
    if canceled {
        return Err(AppError::Canceled);
    }
    result
}

//! core の `Effect` を iced の `Task` / domain 呼び出しへ変換する層 (計画書 §5.3)。
//! I/O はすべてここ (と domain) に閉じる。

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use fastfiler_core::transfer::TransferOp;
use fastfiler_core::update_app::{AppMsg, DragMsg};
use fastfiler_core::{Effect, Entry, PaneId, PaneMsg};
use fastfiler_domain::events::EventSink;
use fastfiler_domain::file_jobs::{JobItem, JobRegistry};
use fastfiler_domain::search::{SearchOptions, SearchState};
use fastfiler_domain::undo::{TrashedItem, UndoOp};
use fastfiler_domain::watcher::WatcherCore;
use fastfiler_domain::{file_ops, fs as dfs, icons, shell, templates, trash};
use iced::Task;

use crate::app::Msg;

/// アイコンの生バイト列 (key → PNG)。ハンドル化は UI 側で行う。
pub type IconBytes = Vec<(String, Vec<u8>)>;

/// domain → GUI のイベント配管 (計画書 §5.3)。
/// 送信端は watcher 等の sink、受信端は `Subscription::run` が 1 回だけ取り出す。
pub mod domain_channel {
    use std::sync::Mutex;

    use async_channel::{Receiver, Sender};
    use serde_json::Value;

    pub type DomainRawEvent = (String, Value);
    type ChannelPair = (
        Sender<DomainRawEvent>,
        Mutex<Option<Receiver<DomainRawEvent>>>,
    );

    static CHANNEL: std::sync::LazyLock<ChannelPair> = std::sync::LazyLock::new(|| {
        let (tx, rx) = async_channel::unbounded();
        (tx, Mutex::new(Some(rx)))
    });

    pub fn sender() -> Sender<DomainRawEvent> {
        CHANNEL.0.clone()
    }

    /// Subscription 用の受信ストリーム (1 回だけ取り出せる)。
    pub fn take_receiver() -> Receiver<DomainRawEvent> {
        CHANNEL
            .1
            .lock()
            .unwrap()
            .take()
            .expect("domain_channel receiver already taken")
    }
}

/// `EventSink` → アプリ単一チャネルのブリッジ (GPUI 版 sink.rs の移植)。
pub struct ChannelSink(async_channel::Sender<domain_channel::DomainRawEvent>);

impl ChannelSink {
    pub fn new() -> Self {
        Self(domain_channel::sender())
    }
}

impl Default for ChannelSink {
    fn default() -> Self {
        Self::new()
    }
}

impl EventSink for ChannelSink {
    fn emit_json(&self, event: &str, payload: serde_json::Value) {
        let _ = self.0.try_send((event.to_string(), payload));
    }
}

/// ペインが持つ watcher 資源。navigate のたびに監視先を付け替え、
/// drop で監視が止まる (メモリ健全性 N-02 の検証対象)。
pub struct PaneWatcher {
    core: WatcherCore,
    sink: Arc<dyn EventSink>,
    watching: Option<String>,
}

impl PaneWatcher {
    pub fn new() -> Self {
        Self {
            core: WatcherCore::default(),
            sink: Arc::new(ChannelSink::new()),
            watching: None,
        }
    }

    /// 監視先を path へ付け替える (同一パスなら何もしない)。
    pub fn watch(&mut self, path: &Path) {
        let path = path.to_string_lossy().to_string();
        if self.watching.as_deref() == Some(path.as_str()) {
            return;
        }
        if let Some(old) = self.watching.take() {
            self.core.unwatch(&old);
        }
        // ネットワークドライブ等で watch できない場合は自動更新なし (F5 で手動更新 —
        // USAGE.md §6 のトラブルシューティングと同じ縮退)
        if self
            .core
            .watch_with_sink(path.clone(), self.sink.clone())
            .is_ok()
        {
            self.watching = Some(path);
        }
    }
}

impl Default for PaneWatcher {
    fn default() -> Self {
        Self::new()
    }
}

/// ファイルジョブの共有資源 (キャンセル用レジストリ + 通し番号)。
pub struct Jobs {
    pub registry: Arc<JobRegistry>,
    next_id: AtomicU64,
}

impl Jobs {
    pub fn new() -> Self {
        Self {
            registry: Arc::new(JobRegistry::default()),
            next_id: AtomicU64::new(1),
        }
    }

    /// ジョブ id の採番 (呼び出し側が id を先に知り、Undo 候補の登録を
    /// **スレッド起動前に**済ませられるようにする — JobDone との競合防止)。
    pub fn next_id(&self) -> u64 {
        self.next_id.fetch_add(1, Ordering::Relaxed)
    }
}

impl Default for Jobs {
    fn default() -> Self {
        Self::new()
    }
}

/// Undo 実行や操作完了の通知。record は成功時に UndoManager へ積む操作。
#[derive(Debug, Clone)]
pub enum OpOutcome {
    Done {
        record: Option<UndoOp>,
        message: Option<String>,
    },
    /// 一括操作の部分失敗 — 一部は成功しているので、通知した上で
    /// 結果の反映 (reload) も行う (Failed は「何も変わっていない」前提で
    /// reload しない。この区別が UI の出し分けの土台)。
    PartialFailure {
        message: String,
    },
    Failed(String),
}

impl OpOutcome {
    /// フッタ通知の文言 (整形の一元化 — 表示側は出すだけ)。
    pub fn status_message(&self) -> Option<String> {
        match self {
            OpOutcome::Done { message, .. } => message.clone(),
            OpOutcome::PartialFailure { message } => Some(message.clone()),
            OpOutcome::Failed(e) => Some(format!("エラー: {e}")),
        }
    }

    /// 結果反映の明示 reload を行うか (watcher が効かないフォルダ対策 —
    /// Failed だけは「何も変わっていない」前提で行わない)。
    pub fn reloads(&self) -> bool {
        !matches!(self, OpOutcome::Failed(_))
    }
}

/// pane 文脈が不要な Effect の実行。LoadDir/SpawnJob/PaneClosed/ScheduleSessionSave は
/// App 側 (run_effects) が資源登録と併せて処理する。
pub fn run(effect: Effect, jobs: &Jobs) -> Task<Msg> {
    match effect {
        Effect::LoadDir { .. }
        | Effect::SpawnJob { .. }
        | Effect::PasteVirtual { .. } // app.rs run_effects 側で処理 (job 登録が要る)
        | Effect::PaneClosed(_)
        | Effect::OpenTabFor { .. }
        | Effect::StartSearch { .. }
        | Effect::CancelSearch { .. }
        | Effect::DropTransfer { .. } // update_app 内で展開済み (ここには来ない)
        | Effect::DeleteToTrash { .. } // app.rs run_effects 側で処理 (hwnd が要る)
        | Effect::DeleteForever { .. } // 同上 (job 登録が要る)
        | Effect::ScheduleSessionSave => Task::none(),
        Effect::ListDropDest { pane, req } => Task::future(async move {
            let dest = req.dest.clone();
            let names = tokio::task::spawn_blocking(move || list_names(&dest))
                .await
                .unwrap_or_else(|e| Err(e.to_string()));
            Msg::Core(AppMsg::Drag(DragMsg::DestListed { pane, req, names }))
        }),
        Effect::LoadDrives => Task::future(async {
            let drives = tokio::task::spawn_blocking(dfs::list_drives).await;
            let list = match drives {
                Ok(Ok(v)) => v.into_iter().map(|d| (d.letter, d.label)).collect(),
                _ => vec![],
            };
            Msg::Core(AppMsg::Tree(fastfiler_core::tree::TreeMsg::DrivesLoaded(
                list,
            )))
        }),
        Effect::LoadTreeChildren { path } => Task::future(async move {
            let p = path.clone();
            let dirs = tokio::task::spawn_blocking(move || {
                dfs::list_dirs(p.to_string_lossy().to_string(), Some(false))
            })
            .await;
            let children = match dirs {
                Ok(Ok(v)) => v
                    .into_iter()
                    .filter(|e| e.kind == "dir")
                    .map(|e| fastfiler_core::tree::TreeChild {
                        path: path.join(&e.name),
                        name: e.name,
                    })
                    .collect(),
                _ => vec![], // アクセス不可は空 (矢印が消える)
            };
            Msg::Core(AppMsg::Tree(
                fastfiler_core::tree::TreeMsg::ChildrenLoaded {
                    path,
                    dirs: children,
                },
            ))
        }),
        Effect::OpenFile { path } => {
            // フォルダを指すショートカットはエクスプローラでなく新規タブで開く
            // (実機要望)。resolve_shortcut は COM 必須だが、ここは update と同じ
            // UI スレッド (main 冒頭で OLE/COM 初期化済み) なので同期解決してよい。
            // 解決できなければ従来どおり shell へ (エクスプローラ起動等)
            if path
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("lnk"))
            {
                if let Some(link) = shell::resolve_shortcut(&path.to_string_lossy()) {
                    let target = PathBuf::from(&link.target);
                    if target.is_dir() {
                        return Task::done(Msg::Core(AppMsg::Tab(
                            fastfiler_core::update_app::TabMsg::OpenFor(target),
                        )));
                    }
                }
            }
            // domain 側が専用スレッドで ShellExecuteW する (UI 再入なし)
            shell::open_with_shell_async(path.to_string_lossy().to_string());
            Task::none()
        }
        Effect::ShowProperties { path } => {
            // SHObjectProperties はダイアログを閉じるまでブロックするため、
            // 専用 STA スレッドで投げっぱなし (ADR 0007 追記の GPUI 版と同じ)
            let _ = shell::show_properties_async(path.to_string_lossy().to_string());
            Task::none()
        }
        Effect::Debounce { pane, seq, millis } => Task::future(async move {
            tokio::time::sleep(std::time::Duration::from_millis(millis)).await;
            Msg::Core(AppMsg::Pane(pane, PaneMsg::ReloadTick(seq)))
        }),
        Effect::ClipboardWrite { paths, op } => blocking_op(move || {
            let n = paths.len();
            let paths: Vec<String> = paths
                .iter()
                .map(|p| p.to_string_lossy().to_string())
                .collect();
            fastfiler_domain::win_clipboard::clipboard_write_paths(paths, op.clone())?;
            Ok(OpOutcome::Done {
                record: None,
                message: Some(if op == "cut" {
                    format!("{n} 項目を切り取りました")
                } else {
                    format!("{n} 項目をコピーしました")
                }),
            })
        }),
        Effect::ClipboardRead { pane } => Task::future(async move {
            // CF_HDROP (実パス) を優先し、無ければ仮想ファイル (RDP/Outlook の
            // FileGroupDescriptorW) へフォールバックする
            enum Clip {
                Paths(fastfiler_domain::win_clipboard::ClipboardPaths),
                Virtual(Vec<fastfiler_domain::virtual_files::VirtualFileEntry>),
                Empty,
            }
            let read = tokio::task::spawn_blocking(|| -> Result<Clip, fastfiler_domain::error::AppError> {
                match fastfiler_domain::win_clipboard::clipboard_read_paths()? {
                    Some(cb) => Ok(Clip::Paths(cb)),
                    None => {
                        match fastfiler_domain::virtual_files::clipboard_read_virtual_entries()? {
                            Some(entries) => Ok(Clip::Virtual(entries)),
                            None => Ok(Clip::Empty),
                        }
                    }
                }
            })
            .await;
            let to_pane = |m: PaneMsg| Msg::Core(AppMsg::Pane(pane, m));
            match read {
                Ok(Ok(Clip::Paths(cb))) => to_pane(PaneMsg::PasteRead {
                    paths: cb.paths,
                    op: cb.op,
                }),
                Ok(Ok(Clip::Virtual(entries))) => to_pane(PaneMsg::PasteVirtualRead {
                    entries: entries
                        .into_iter()
                        .map(|e| fastfiler_core::transfer::VirtualEntry {
                            index: e.index,
                            rel_path: e.rel_path,
                            is_dir: e.is_dir,
                            size: e.size,
                        })
                        .collect(),
                }),
                // クリップボードにファイルなし → 無言 (貼り付け淡色相当)
                Ok(Ok(Clip::Empty)) => to_pane(PaneMsg::StatusMsg(
                    "クリップボードにファイルがありません".into(),
                )),
                Ok(Err(e)) => to_pane(PaneMsg::StatusMsg(format!("貼り付けエラー: {e}"))),
                Err(e) => to_pane(PaneMsg::StatusMsg(format!("貼り付けエラー: {e}"))),
            }
        }),
        Effect::CancelJob { id } => {
            jobs.registry.cancel(id);
            Task::none()
        }
        Effect::Rename { from, to } => blocking_op(move || {
            file_ops::rename_path_no_overwrite(&from, &to)?;
            Ok(OpOutcome::Done {
                record: Some(UndoOp::Rename { from, to }),
                message: None,
            })
        }),
        Effect::CreateDirs { dir, names } => {
            blocking_op(move || Ok(create_dirs_outcome(&dir, &names)))
        }
        Effect::CreateFromTemplate { dir, template } => blocking_op(move || {
            templates::create_file_from_template(
                template,
                dir.to_string_lossy().to_string(),
                None,
            )?;
            Ok(OpOutcome::Done {
                record: None,
                message: None,
            })
        }),
        Effect::RunUserCommand { id, paths, cwd } => blocking_op(move || {
            let ctx = fastfiler_domain::user_commands::RunCtx {
                paths: paths
                    .iter()
                    .map(|p| p.to_string_lossy().to_string())
                    .collect(),
                cwd: cwd.to_string_lossy().to_string(),
            };
            fastfiler_domain::user_commands::run_user_command(id, ctx)?;
            Ok(OpOutcome::Done {
                record: None,
                message: None,
            })
        }),
        // ShowShellMenu は UI スレッド同期実行が必要 → app.rs run_effects 側で処理
        Effect::ShowShellMenu { .. } => Task::none(),
        Effect::CreateFile { dir, name } => blocking_op(move || {
            templates::create_empty_file(dir.to_string_lossy().to_string(), name, None)?;
            Ok(OpOutcome::Done {
                record: None,
                message: None,
            })
        }),
        // PerformUndo は App が UndoManager を所有するため app.rs 側で処理する
        Effect::PerformUndo => Task::done(Msg::PerformUndo),
    }
}

/// 項目をごみ箱へ送る。ごみ箱に入らない場所の項目は消さずに `AppMsg::NoTrash` で
/// 返す。`owner` は OS が確認画面を出すときの親ウィンドウ。
pub fn delete_task(
    pane: PaneId,
    paths: Vec<PathBuf>,
    moved: bool,
    owner: Option<isize>,
) -> Task<Msg> {
    let split =
        async move { tokio::task::spawn_blocking(move || trash::split_by_trash(paths)).await };
    Task::future(split).then(move |r| {
        let (trash, forever) = match r {
            Ok(parts) => parts,
            Err(e) => return Task::done(Msg::OpDone(OpOutcome::Failed(e.to_string()))),
        };
        let mut tasks = Vec::new();
        if !trash.is_empty() {
            // 移動の後始末なら、写し終えているので OS にも尋ねさせない
            let ask = (!moved).then_some(owner.unwrap_or(0));
            tasks.push(blocking_op(move || send_to_trash(trash, ask)));
        }
        if !forever.is_empty() {
            let paths = forever;
            tasks.push(Task::done(Msg::Core(AppMsg::NoTrash {
                pane,
                paths,
                moved,
            })));
        }
        Task::batch(tasks)
    })
}

fn send_to_trash(
    paths: Vec<PathBuf>,
    ask: Option<isize>,
) -> Result<OpOutcome, fastfiler_domain::error::AppError> {
    // Undo 用のメタデータをごみ箱送り前に採取 (restore_from_trash の照合キー)
    let mut items: Vec<TrashedItem> = paths
        .iter()
        .filter_map(|p| {
            let meta = std::fs::symlink_metadata(p).ok()?;
            Some(TrashedItem {
                original_path: p.clone(),
                file_name: p.file_name()?.to_os_string(),
                size: meta.len(),
                modified: meta.modified().ok()?,
                is_dir: meta.is_dir(),
                deleted_at: std::time::SystemTime::now(),
            })
        })
        .collect();
    let names = paths.iter().map(|p| p.to_string_lossy().to_string());
    let result = trash::delete_to_trash(names.collect(), ask)?;
    let mut gone = paths.len();
    if result.canceled {
        items.retain(|it| std::fs::symlink_metadata(&it.original_path).is_err());
        gone = items.len();
    }
    let kept = result.kept.min(gone);
    let recorded = kept > 0 && !items.is_empty();
    Ok(OpOutcome::Done {
        message: Some(trash_message(gone, kept, items.len(), result.canceled)),
        record: recorded.then_some(UndoOp::Trash { items }),
    })
}

/// 削除の結果の文言。`gone` = 消えた件数、`kept` = そのうちごみ箱に入った件数、
/// `undoable` = Ctrl+Z 用の情報を取れた件数。
fn trash_message(gone: usize, kept: usize, undoable: usize, canceled: bool) -> String {
    let lost = gone - kept;
    let done = if lost > 0 {
        format!("{gone} 項目を削除しました (うち {lost} 項目はごみ箱に入らず、元に戻せません)")
    } else if undoable < gone {
        let n = gone - undoable;
        format!("{gone} 項目をごみ箱へ移動しました ({n} 件は Ctrl+Z で戻せません)")
    } else {
        format!("{gone} 項目をごみ箱へ移動しました")
    };
    match (canceled, gone) {
        (false, _) => done,
        (true, 0) => "削除をやめました".into(),
        (true, _) => format!("残りの削除をやめました。{done}"),
    }
}

/// フォルダ直下の名前だけの一覧 (ドロップ先の同名確認用)。1 件でも読めなければ Err。
fn list_names(dir: &Path) -> Result<Vec<String>, String> {
    std::fs::read_dir(dir)
        .and_then(|rd| {
            rd.map(|ent| Ok(ent?.file_name().to_string_lossy().into_owned()))
                .collect()
        })
        .map_err(|e| e.to_string())
}

/// ブロッキングなファイル操作を背景スレッドで実行し、結果を OpDone で返す。
/// CreateDirs (F7 複数行の一括作成) の実体。blocking closure から分離して
/// 部分失敗の集計を単体テスト可能にする。失敗した (名前, エラー) を集め、
/// 成功分はそのまま活かす。モーダルは確定時点で閉じていて再入力できないため、
/// 失敗名は列挙して 1 通で知らせる (エラー本文は最後の 1 件を代表にする)。
/// names は dir 相対 — 失敗通知には入力行の表記 (`aaa\iii\uuu`) のまま出す。
fn create_dirs_outcome(dir: &std::path::Path, names: &[String]) -> OpOutcome {
    let failed: Vec<(&String, fastfiler_domain::error::AppError)> = names
        .iter()
        .filter_map(|name| {
            file_ops::create_dir(&dir.join(name))
                .err()
                .map(|e| (name, e))
        })
        .collect();
    match failed.last() {
        None => OpOutcome::Done {
            record: None,
            message: None,
        },
        Some((_, last_err)) => {
            let names: String = failed.iter().map(|(n, _)| format!("「{n}」")).collect();
            OpOutcome::PartialFailure {
                message: format!("{names}を作成できませんでした ({last_err})"),
            }
        }
    }
}

fn blocking_op(
    f: impl FnOnce() -> Result<OpOutcome, fastfiler_domain::error::AppError> + Send + 'static,
) -> Task<Msg> {
    Task::future(async move {
        let outcome = tokio::task::spawn_blocking(f).await;
        match outcome {
            Ok(Ok(o)) => Msg::OpDone(o),
            Ok(Err(e)) => Msg::OpDone(OpOutcome::Failed(e.to_string())),
            Err(e) => Msg::OpDone(OpOutcome::Failed(format!("操作タスクの失敗: {e}"))),
        }
    })
}

/// 右クリックメニューの文脈を同期採取する (templates / commands / can_paste)。
/// いずれも軽量なローカル I/O (GPUI 版もメニュー展開時に同期取得)。
pub fn collect_menu_context() -> (
    Vec<fastfiler_core::menu::TemplateInfo>,
    Vec<fastfiler_core::menu::CommandInfo>,
    String,
    bool,
) {
    let templates = templates::list_templates()
        .map(|v| {
            v.into_iter()
                .map(|t| fastfiler_core::menu::TemplateInfo {
                    name: t.name,
                    path: t.path,
                })
                .collect()
        })
        .unwrap_or_default();
    let commands = fastfiler_domain::user_commands::list_user_commands()
        .map(|v| {
            v.into_iter()
                .map(|c| fastfiler_core::menu::CommandInfo {
                    id: c.id,
                    label: c.label,
                    when: c.when,
                    extensions: c.extensions,
                    submenu: c.submenu,
                    hidden: c.hidden,
                })
                .collect()
        })
        .unwrap_or_default();
    let tdir = templates::templates_dir().unwrap_or_default();
    // 実パス (CF_HDROP) か仮想ファイル (RDP/Outlook) のどちらかがあれば貼り付け可。
    // どちらも IsClipboardFormatAvailable の軽量チェック (全パス列挙はしない)
    let can_paste = fastfiler_domain::win_clipboard::clipboard_has_files()
        || fastfiler_domain::virtual_files::virtual_files_available();
    (templates, commands, tdir, can_paste)
}

/// 検索を開始する (Everything → 内蔵の自動フォールバックは domain 側 — F-702)。
/// 前回の検索は domain が自動キャンセルする。戻り値: job_id (結果ルーティング用)。
pub fn start_search(
    state: &SearchState,
    root: std::path::PathBuf,
    query: String,
    everything_port: u16,
) -> Option<u64> {
    let opts = SearchOptions {
        case_sensitive: false,
        use_regex: false,
        include_hidden: true,
        max_results: 2000,
        backend: "everything".into(),
        everything_port,
        everything_scope: true,
    };
    state
        .start_with_sink(
            Arc::new(ChannelSink::new()),
            root.to_string_lossy().to_string(),
            query,
            opts,
        )
        .ok()
}

/// コピー/移動ジョブを専用スレッドで起動する (GPUI 版と同じ実行形態)。
/// id は呼び出し側が採番済み — Undo 候補の登録をこの呼び出し**前**に行うこと
/// (スレッドは即走るため、後から登録すると JobDone に追い越されるレースになる)。
pub fn spawn_job(jobs: &Jobs, job_id: u64, op: TransferOp, items: Vec<(PathBuf, PathBuf)>) {
    let items: Vec<JobItem> = items
        .iter()
        .map(|(from, to)| JobItem {
            from: from.to_string_lossy().to_string(),
            to: to.to_string_lossy().to_string(),
        })
        .collect();
    run_in_thread(jobs, job_id, move |registry, sink| match op {
        TransferOp::Copy => registry.run_copy(sink, job_id, items),
        TransferOp::Move => registry.run_move(sink, job_id, items),
        TransferOp::ExternalMove => registry.run_external_move(sink, job_id, items),
    });
}

/// 完全に削除するジョブを専用スレッドで起動する (規約は spawn_job と同じ)。
pub fn spawn_delete(jobs: &Jobs, job_id: u64, paths: Vec<PathBuf>) {
    let paths = paths
        .iter()
        .map(|p| p.to_string_lossy().to_string())
        .collect();
    run_in_thread(jobs, job_id, move |registry, sink| {
        registry.run_delete(sink, job_id, paths)
    });
}

/// 仮想ファイル貼り付けジョブ (RDP/Outlook) を専用スレッドで起動する。
/// spawn_job と同じ規約: id 採番と job_owner 登録を**この呼び出し前**に行うこと。
pub fn spawn_virtual_paste(
    jobs: &Jobs,
    job_id: u64,
    dest: PathBuf,
    entries: Vec<fastfiler_core::transfer::VirtualEntry>,
) {
    let items: Vec<fastfiler_domain::file_jobs::VirtualPasteItem> = entries
        .into_iter()
        .map(|e| fastfiler_domain::file_jobs::VirtualPasteItem {
            index: e.index,
            rel_path: e.rel_path,
            is_dir: e.is_dir,
            size: e.size,
        })
        .collect();
    run_in_thread(jobs, job_id, move |registry, sink| {
        registry.run_virtual_paste(sink, job_id, dest, items)
    });
}

fn run_in_thread(
    jobs: &Jobs,
    job_id: u64,
    job: impl FnOnce(&JobRegistry, &ChannelSink) -> fastfiler_domain::error::AppResult<()>
        + Send
        + 'static,
) {
    let registry = Arc::clone(&jobs.registry);
    std::thread::spawn(move || {
        let sink = ChannelSink::new();
        if let Err(e) = job(&registry, &sink) {
            // run_job 内で done は emit 済みのはずだが、起動前失敗の保険
            sink.emit_json(
                "fs:job:done",
                serde_json::json!({
                    "job_id": job_id, "kind": "job", "ok": false,
                    "canceled": false, "error": e.to_string(),
                    "total_files": 0, "done_files": 0,
                    "total_bytes": 0, "done_bytes": 0,
                }),
            );
        }
    });
}

/// Undo の逆操作を実行する (Ctrl+Z)。App が pop した op を受け取る。
///
/// 部分失敗時は**未処理分 + 失敗項目を新しい UndoOp として record に返す**
/// (ADR 0008 S2: 履歴に積み直して再 Ctrl+Z で再試行できる)。
pub fn perform_undo(op: UndoOp) -> Task<Msg> {
    blocking_op(move || {
        let label = op.label();
        let (record, failed): (Option<UndoOp>, usize) = match op {
            UndoOp::Rename { from, to } => match file_ops::rename_path_no_overwrite(&to, &from) {
                Ok(()) => (None, 0),
                Err(e) => return Err(e),
            },
            UndoOp::Move { items } => {
                let mut remaining = Vec::new();
                for it in items.into_iter().rev() {
                    if file_ops::move_path_no_overwrite(&it.to, &it.from).is_err() {
                        remaining.push(it);
                    }
                }
                remaining.reverse();
                let failed = remaining.len();
                (
                    (!remaining.is_empty()).then_some(UndoOp::Move { items: remaining }),
                    failed,
                )
            }
            UndoOp::Trash { items } => {
                let mut remaining = Vec::new();
                for it in items {
                    if trash::restore_from_trash(&it).is_err() {
                        remaining.push(it);
                    }
                }
                let failed = remaining.len();
                (
                    (!remaining.is_empty()).then_some(UndoOp::Trash { items: remaining }),
                    failed,
                )
            }
        };
        let message = if failed == 0 {
            format!("{label}を元に戻しました")
        } else {
            format!("{label}を元に戻しました (失敗 {failed} 件 — Ctrl+Z で再試行できます)")
        };
        Ok(OpOutcome::Done {
            record,
            message: Some(message),
        })
    })
}

/// 一覧読み込みタスク (pane 宛に DirLoaded を返す)。
pub fn load_dir_task(
    pane: fastfiler_core::PaneId,
    generation: u64,
    path: PathBuf,
    known_icons: HashSet<String>,
    synth: Option<usize>,
) -> Task<Msg> {
    Task::future(load_dir(pane, generation, path, known_icons, synth))
}

/// 空き容量の取得。一覧とは別タスクにして、応答の遅いドライブでも一覧を待たせない。
/// 取れなければ何も返さない (フッタに出ないだけ)。
pub fn disk_free_task(pane: fastfiler_core::PaneId, path: PathBuf) -> Task<Msg> {
    Task::future(async move {
        let query = path.to_string_lossy().into_owned();
        let job = tokio::task::spawn_blocking(move || dfs::disk_free(query));
        let bytes = job.await.ok()?.ok()?.available;
        let msg = PaneMsg::DiskFree { path, bytes };
        Some(Msg::Core(AppMsg::Pane(pane, msg)))
    })
    .and_then(Task::done)
}

async fn load_dir(
    pane: fastfiler_core::PaneId,
    generation: u64,
    path: PathBuf,
    known_icons: HashSet<String>,
    synth: Option<usize>,
) -> Msg {
    let job = tokio::task::spawn_blocking(move || {
        let entries = match synth {
            Some(n) => Ok(synth_entries(n)),
            None => list_real(&path),
        };
        match entries {
            Ok(entries) => {
                let icons = fetch_icons(&entries, &known_icons);
                (Ok(entries), icons)
            }
            Err(e) => (Err(e), Vec::new()),
        }
    });
    match job.await {
        Ok((result, icons)) => Msg::DirLoaded {
            pane,
            generation,
            result,
            icons,
        },
        Err(e) => Msg::DirLoaded {
            pane,
            generation,
            result: Err(format!("load task panicked: {e}")),
            icons: Vec::new(),
        },
    }
}

fn list_real(path: &Path) -> Result<Vec<Entry>, String> {
    let raw = dfs::list_dir(path.to_string_lossy().to_string()).map_err(|e| e.to_string())?;
    let ranks = fastfiler_domain::name_order::ranks(raw.iter().map(|f| f.name.as_str()));
    Ok(raw
        .into_iter()
        .zip(ranks)
        .map(|(f, rank)| Entry {
            name_rank: rank,
            ..Entry::new(f.name, f.kind == "dir", f.size, f.modified, f.ext, f.hidden)
        })
        .collect())
}

/// B-2 用の合成一覧 (FASTFILER_SYNTH=n)。FS を介さず件数スケールだけを測る。
fn synth_entries(n: usize) -> Vec<Entry> {
    (0..n)
        .map(|i| {
            Entry::new(
                format!("合成ファイル_{i:06}.txt"),
                i % 50 == 0,
                (i as u64 * 37) % 9_999_999,
                1_700_000_000 + i as i64,
                Some("txt".into()),
                false,
            )
        })
        .collect()
}

/// 一覧に現れる未知のアイコンキーだけ取得する (拡張子単位の共有 — GPUI 版と同じ)。
fn fetch_icons(entries: &[Entry], known: &HashSet<String>) -> IconBytes {
    let mut keys: HashSet<&str> = HashSet::new();
    for e in entries {
        if !known.contains(e.icon_key()) {
            keys.insert(e.icon_key());
        }
    }
    keys.into_iter()
        .filter_map(|key| {
            let bytes = if key == "/" {
                icons::folder_icon_png(false).ok()?
            } else if key.is_empty() {
                icons::system_icon_png("file", false, true).ok()?
            } else {
                icons::system_icon_png(&format!("f.{key}"), false, true).ok()?
            };
            Some((key.to_string(), bytes.as_ref().clone()))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trash_message_never_calls_a_permanent_deletion_trashed() {
        let m = |gone, kept, canceled| trash_message(gone, kept, gone, canceled);
        assert_eq!(m(2, 2, false), "2 項目をごみ箱へ移動しました");
        for lost in [m(1, 0, false), m(3, 2, false), m(3, 2, true)] {
            assert!(lost.contains("元に戻せません"), "{lost}");
            assert!(!lost.contains("ごみ箱へ移動しました"), "{lost}");
        }
        assert_eq!(m(0, 0, true), "削除をやめました");
        assert!(m(1, 1, true).starts_with("残りの削除をやめました"));
        assert!(trash_message(2, 2, 1, false).contains("1 件は Ctrl+Z で戻せません"));
    }

    #[test]
    fn create_dirs_outcome_collects_partial_failures() {
        let names = |v: &[&str]| -> Vec<String> { v.iter().map(|s| s.to_string()).collect() };
        let base = std::env::temp_dir().join(format!("ff_cdirs_{}", std::process::id()));
        std::fs::create_dir_all(&base).unwrap();
        // 同名ファイルを置いて 1 件だけ失敗させる
        std::fs::write(base.join("block"), b"x").unwrap();
        let outcome = create_dirs_outcome(&base, &names(&["block", "ok1", "ok2"]));
        match &outcome {
            OpOutcome::PartialFailure { message } => {
                assert!(message.contains("「block」"), "失敗名が入らない: {message}");
                assert!(
                    !message.contains("「ok1」"),
                    "成功した名前まで失敗扱い: {message}"
                );
            }
            other => panic!("PartialFailure にならない: {other:?}"),
        }
        // 失敗があっても成功分は作られる (部分成功)
        assert!(base.join("ok1").is_dir());
        assert!(base.join("ok2").is_dir());
        // 全成功なら Done (message なし)
        let outcome = create_dirs_outcome(&base, &names(&["ok3"]));
        assert!(matches!(
            outcome,
            OpOutcome::Done {
                record: None,
                message: None
            }
        ));
        // 階層 (aaa\iii\uuu) は create_dir_all で一括作成される。
        // 既存の中間フォルダ (aaa) があっても冪等
        let outcome = create_dirs_outcome(&base, &names(&["aaa\\iii\\uuu", "aaa\\second"]));
        assert!(matches!(outcome, OpOutcome::Done { .. }));
        assert!(base.join("aaa").join("iii").join("uuu").is_dir());
        assert!(base.join("aaa").join("second").is_dir());
        // 階層行の失敗は入力行の表記のまま通知される (葉の名前だけにしない)
        let outcome = create_dirs_outcome(&base, &names(&["block\\child"]));
        match &outcome {
            OpOutcome::PartialFailure { message } => {
                assert!(
                    message.contains("「block\\child」"),
                    "階層の失敗行が相対パスで出ない: {message}"
                );
            }
            other => panic!("PartialFailure にならない: {other:?}"),
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn listing_sorts_numbers_by_value() {
        let dir = std::env::temp_dir().join(format!("ff_order_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for n in ["file10.txt", "file2.txt", "File1.txt", "file1 (2).txt"] {
            std::fs::write(dir.join(n), b"").unwrap();
        }
        let mut entries = list_real(&dir).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        fastfiler_core::model::sort_entries(&mut entries, Default::default());
        let names: Vec<_> = entries.iter().map(|e| &*e.name).collect();
        assert_eq!(
            names,
            ["file1 (2).txt", "File1.txt", "file2.txt", "file10.txt"]
        );
    }

    #[test]
    fn drop_dest_names_are_listed_or_the_failure_is_reported() {
        let dir = std::env::temp_dir().join(format!("ff_dest_{}", std::process::id()));
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::write(dir.join("a.txt"), b"").unwrap();
        let listed = list_names(&dir);
        std::fs::remove_dir_all(&dir).unwrap();
        let mut names = listed.unwrap();
        names.sort();
        assert_eq!(names, ["a.txt", "sub"]);
        assert!(list_names(&dir).is_err());
    }
}

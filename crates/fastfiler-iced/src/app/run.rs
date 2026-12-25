//! core が返した `Effect` の実行と、終わったジョブの後始末。

use std::collections::HashSet;
use std::path::PathBuf;

use fastfiler_core::update_app::{update_app, AppMsg};
use fastfiler_core::{saved_searches, PaneId, PaneMsg, PaneState};
use fastfiler_domain::query::Query;
use iced::Task;

use super::ole::ole_diag;
use super::{App, Msg};
use crate::effects;

/// ジョブが成功したら行うこと。
#[derive(Debug)]
pub(super) enum AfterJob {
    /// 移動を Ctrl+Z で戻せるように記録する (ADR 0008)。
    RecordUndo(Vec<fastfiler_domain::undo::MoveItem>),
    /// 外部からの移動の仕上げに、写し終えた元を消す。
    DeleteSources(Vec<PathBuf>),
}

impl AfterJob {
    fn of(op: fastfiler_core::transfer::TransferOp, items: &[(PathBuf, PathBuf)]) -> Option<Self> {
        use fastfiler_core::transfer::TransferOp;
        match op {
            TransferOp::Copy => None,
            TransferOp::Move => Some(AfterJob::RecordUndo(
                items
                    .iter()
                    .map(|(from, to)| fastfiler_domain::undo::MoveItem {
                        from: from.clone(),
                        to: to.clone(),
                    })
                    .collect(),
            )),
            TransferOp::ExternalMove => Some(AfterJob::DeleteSources(
                items.iter().map(|(from, _)| from.clone()).collect(),
            )),
        }
    }
}

impl App {
    /// 検索の言葉を保存する (`on` が false なら、保存をやめる)。
    pub(super) fn keep_search(&mut self, text: &str, on: bool) {
        let change = |s: &mut crate::settings::AppSettings| {
            saved_searches::keep(&mut s.saved_searches, text, on);
        };
        self.settings = crate::settings::update(change);
    }

    /// ジョブが終わった。成功していれば後始末をする (失敗や中止なら、写せていない
    /// ものがあるかもしれないので、元には触らない)。
    pub(super) fn finish_job(
        &mut self,
        job_id: u64,
        succeeded: bool,
    ) -> Vec<fastfiler_core::Effect> {
        match self.after_job.remove(&job_id) {
            Some(AfterJob::RecordUndo(items)) if succeeded => {
                self.undo
                    .push(fastfiler_domain::undo::UndoOp::Move { items });
                vec![]
            }
            Some(AfterJob::DeleteSources(paths)) if succeeded => {
                let pane = self.job_owner.get(&job_id).copied();
                vec![fastfiler_core::Effect::DeleteToTrash {
                    pane: pane.unwrap_or_else(|| self.model.focused_pane()),
                    paths,
                    moved: true,
                }]
            }
            _ => vec![],
        }
    }

    /// この検索の結果を出しているペイン (検索を閉じたか、次を始めていれば無い)。
    pub(super) fn searching_pane(&self, job_id: u64) -> Option<PaneId> {
        let mut panes = self.model.panes.iter();
        let shows = |p: &PaneState| p.search.as_ref().and_then(|s| s.job_id) == Some(job_id);
        panes.find(|(_, p)| shows(p)).map(|(id, _)| id)
    }

    pub(super) fn run_effects(&mut self, effects: Vec<fastfiler_core::Effect>) -> Task<Msg> {
        use fastfiler_core::Effect;
        if effects.is_empty() {
            return Task::none();
        }
        let known: HashSet<String> = self.icons.keys().cloned().collect();
        let mut tasks = Vec::new();
        for e in effects {
            match e {
                Effect::LoadDir {
                    pane,
                    generation,
                    path,
                } => {
                    // watcher の監視先をこのペインの新フォルダへ追従
                    self.watchers
                        .entry(pane)
                        .or_default()
                        .watch(std::path::Path::new(&path));
                    tasks.push(effects::disk_free_task(pane, path.clone()));
                    tasks.push(effects::load_dir_task(
                        pane,
                        generation,
                        path,
                        known.clone(),
                        self.synth,
                    ));
                }
                Effect::PaneClosed(id) => {
                    // watcher 等の付随リソースを解放 (N-02)
                    self.watchers.remove(&id);
                    // このペインが現行の検索を走らせていたら止める
                    if let Some(cur) = self.current_search_id {
                        if self.searching_pane(cur).is_none() {
                            self.search.cancel();
                            self.current_search_id = None;
                        }
                    }
                }
                Effect::CancelSearch { job_id } => {
                    // 最新の検索と一致するときだけ止める (古い ID で新検索を殺さない)
                    if self.current_search_id == Some(job_id) {
                        self.search.cancel();
                        self.current_search_id = None;
                    }
                }
                // ジョブ起動: id 採番 → Undo 候補 + 所属ペイン登録 → スレッド起動の順
                // (起動後の登録だと速いジョブの JobDone に追い越されるレース)
                Effect::SpawnJob { pane, op, items } => {
                    let job_id = self.jobs.next_id();
                    ole_diag(&format!(
                        "spawn job={job_id} op={op:?} items={} first={:?}",
                        items.len(),
                        items.first()
                    ));
                    self.job_owner.insert(job_id, pane);
                    if let Some(after) = AfterJob::of(op, &items) {
                        self.after_job.insert(job_id, after);
                    }
                    effects::spawn_job(&self.jobs, job_id, op, items);
                }
                Effect::DeleteToTrash { pane, paths, moved } => {
                    tasks.push(effects::delete_task(pane, paths, moved, self.hwnd));
                }
                Effect::DeleteForever { pane, paths } => {
                    let job_id = self.jobs.next_id();
                    self.job_owner.insert(job_id, pane);
                    effects::spawn_delete(&self.jobs, job_id, paths);
                }
                Effect::PasteVirtual {
                    pane,
                    dest,
                    entries,
                } => {
                    // 仮想ファイル貼り付け (RDP/Outlook)。常にコピー動作なので
                    // Undo 候補の登録はない (ソースは相手側マシンに残る)
                    let job_id = self.jobs.next_id();
                    ole_diag(&format!(
                        "spawn virtual-paste job={job_id} items={} dest={dest:?}",
                        entries.len()
                    ));
                    self.job_owner.insert(job_id, pane);
                    effects::spawn_virtual_paste(&self.jobs, job_id, dest, entries);
                }
                Effect::StartSearch { pane, root, query } => {
                    let job_id = effects::start_search(&self.search, root, &query);
                    self.current_search_id = Some(job_id);
                    // job_id を core に確定させる (旧検索の遅延イベント混入ガード)。
                    // 同期に反映したいので update_app を直接回す (Effect は出ない)
                    let _ = update_app(
                        &mut self.model,
                        AppMsg::Pane(pane, PaneMsg::SearchStarted(job_id)),
                    );
                }
                Effect::SearchFilled { pane } => {
                    let search = self.model.panes.get(pane).and_then(|p| p.search.as_ref());
                    let ready = search.is_some_and(|s| Query::parse(&s.query).is_ok());
                    if ready {
                        tasks.push(self.apply(AppMsg::Pane(pane, PaneMsg::SearchCommit)));
                    }
                }
                Effect::KeepSearch { text, on } => self.keep_search(&text, on),
                Effect::ShowShellMenu { paths } => {
                    if let Some(hwnd) = self.hwnd {
                        let paths: Vec<String> = paths
                            .iter()
                            .map(|p| p.to_string_lossy().to_string())
                            .collect();
                        // TrackPopupMenu はウィンドウ所有スレッド (=UI) で回す必要がある。
                        // メニュー表示中は自前のメッセージループが回る (GPUI 版と同じ)
                        let _ = fastfiler_domain::shell::show_shell_context_menu(hwnd, paths);
                    }
                }
                Effect::ScheduleSessionSave => {
                    tasks.push(self.bump_save_seq());
                }
                other => tasks.push(effects::run(other, &self.jobs)),
            }
        }
        Task::batch(tasks)
    }
}

#[cfg(test)]
mod tests {
    use super::super::{boot_with, BootOptions};
    use super::*;
    use fastfiler_core::transfer::TransferOp;
    use fastfiler_core::Effect;
    use std::path::Path;

    /// 転送ジョブを 1 件起動し、(App, job_id, 元のパス) を返す。元は存在しないので、
    /// ジョブは何も書かずに終わる (一時フォルダを消した後に書かれることがない)。
    fn app_running(op: TransferOp, dir: &Path) -> (App, u64, PathBuf) {
        let (mut app, _) = boot_with(BootOptions {
            start: dir.to_path_buf(),
            persist_session: false,
        });
        let from = dir.join("a.txt");
        let pane = app.model.focused_pane();
        let items = vec![(from.clone(), dir.join("out").join("a.txt"))];
        let _ = app.run_effects(vec![Effect::SpawnJob { pane, op, items }]);
        let job_id = *app.job_owner.keys().next().unwrap();
        (app, job_id, from)
    }

    #[test]
    fn sources_of_an_external_move_are_deleted_only_after_success() {
        let tmp = tempfile::tempdir().unwrap();
        let (mut app, job_id, _) = app_running(TransferOp::ExternalMove, tmp.path());
        assert_eq!(app.finish_job(job_id, false), [], "失敗したのに元を消した");
        assert_eq!(
            app.finish_job(job_id, true),
            [],
            "終わったジョブに 2 度反応した"
        );

        let tmp = tempfile::tempdir().unwrap();
        let (mut app, job_id, from) = app_running(TransferOp::ExternalMove, tmp.path());
        let pane = app.model.focused_pane();
        assert_eq!(
            app.finish_job(job_id, true),
            [Effect::DeleteToTrash {
                pane,
                paths: vec![from],
                moved: true,
            }]
        );
    }

    #[test]
    fn only_a_successful_move_can_be_undone() {
        for (op, ok, undoable) in [
            (TransferOp::Move, true, true),
            (TransferOp::Move, false, false),
            (TransferOp::Copy, true, false),
            (TransferOp::ExternalMove, true, false),
        ] {
            let tmp = tempfile::tempdir().unwrap();
            let (mut app, job_id, _) = app_running(op, tmp.path());
            let fx = app.finish_job(job_id, ok);
            assert_eq!(fx.is_empty(), op != TransferOp::ExternalMove, "{op:?}");
            assert_eq!(app.undo.pop().is_some(), undoable, "{op:?} ok={ok}");
        }
    }
}

//! フォルダの下の検索。FileDaicho の台帳を引き、使えなければその場でたどって探す。
//! 結果はイベント (`search-hits` / `search-done`) で少しずつ届ける。

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use ignore::WalkBuilder;
use parking_lot::Mutex;
use serde::Serialize;

use crate::events::{self, EventSink};
use crate::ledger::{self, Unusable};
use crate::query::Query;

#[derive(Serialize, Clone)]
pub struct SearchHit {
    pub path: String,
    pub name: String,
    pub is_dir: bool,
}

#[derive(Serialize, Clone)]
pub struct SearchHits {
    pub job_id: u64,
    pub hits: Vec<SearchHit>,
}

#[derive(Serialize, Clone)]
pub struct SearchDone {
    pub job_id: u64,
    /// 条件に合う件数 (届けた件数より多いことがある)。
    pub total: usize,
    /// 上限まで届けて途中でやめた。`total` より多いかもしれない。
    pub more: bool,
    pub canceled: bool,
    /// 台帳を使わなかった理由。
    pub note: Option<String>,
}

#[derive(Clone)]
pub struct SearchOptions {
    pub ledger: Option<PathBuf>,
    pub max_results: usize,
}

/// 検索の実行係。同時に 1 つだけ走り、次を始めると前は止まる。
#[derive(Default)]
pub struct SearchState {
    current: Mutex<Option<Arc<AtomicBool>>>,
    next_id: AtomicU64,
}

impl SearchState {
    /// 別スレッドで検索を始め、結果のイベントに付く番号を返す。探す言葉が無ければ
    /// 0 件で終わる。
    pub fn start_with_sink(
        &self,
        sink: Arc<dyn EventSink>,
        root: PathBuf,
        text: &str,
        opts: SearchOptions,
    ) -> u64 {
        let cancel = Arc::new(AtomicBool::new(false));
        if let Some(previous) = self.current.lock().replace(cancel.clone()) {
            previous.store(true, Ordering::Relaxed);
        }
        let job_id = self.next_id.fetch_add(1, Ordering::Relaxed) + 1;
        let query = Query::parse(text);
        let job = Job {
            job_id,
            sink,
            cancel,
            root,
            opts,
        };
        std::thread::spawn(move || job.run(query));
        job_id
    }

    pub fn cancel(&self) {
        if let Some(c) = self.current.lock().take() {
            c.store(true, Ordering::Relaxed);
        }
    }
}

struct Job {
    job_id: u64,
    sink: Arc<dyn EventSink>,
    cancel: Arc<AtomicBool>,
    root: PathBuf,
    opts: SearchOptions,
}

impl Job {
    fn run(&self, query: Option<Query>) {
        let (mut total, mut more, mut note) = (0, false, None);
        if let Some(query) = query {
            match self.ask_ledger(&query) {
                Ok(found) => {
                    total = found.total;
                    note = (!found.caveats.is_empty()).then(|| found.caveats.join("。"));
                }
                Err(Unusable::Canceled) => {}
                Err(why) => {
                    (total, more) = self.walk(&query);
                    note = Some(format!("{why}。その場で探しました"));
                }
            }
        }
        let done = SearchDone {
            job_id: self.job_id,
            total,
            more,
            canceled: self.canceled(),
            note,
        };
        events::emit(self.sink.as_ref(), "search-done", &done);
    }

    fn canceled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }

    fn send(&self, hits: Vec<SearchHit>) {
        let hits = SearchHits {
            job_id: self.job_id,
            hits,
        };
        events::emit(self.sink.as_ref(), "search-hits", &hits);
    }

    fn ask_ledger(&self, query: &Query) -> Result<ledger::Found, Unusable> {
        let path = self.opts.ledger.as_deref().ok_or(Unusable::Missing)?;
        let (max, now) = (self.opts.max_results, ledger::now());
        let found = ledger::search(path, query, Some(&self.root), max, now, &self.cancel)?;
        let hits = found.hits.iter().map(|h| SearchHit {
            path: h.path(),
            name: h.name.clone(),
            is_dir: h.is_dir,
        });
        self.send(hits.collect());
        Ok(found)
    }

    /// フォルダの下を順にたどって探す。戻り値は件数と、上限でやめたか。
    fn walk(&self, query: &Query) -> (usize, bool) {
        /// 見つかった分を画面へ送る間隔。
        const INTERVAL: Duration = Duration::from_millis(100);
        let (mut total, mut more) = (0, false);
        let (mut found, mut sent_at) = (Vec::new(), Instant::now());
        let walker = WalkBuilder::new(&self.root).standard_filters(false).build();
        for entry in walker {
            if self.canceled() {
                break;
            }
            if !found.is_empty() && sent_at.elapsed() >= INTERVAL {
                self.send(std::mem::take(&mut found));
                sent_at = Instant::now();
            }
            let Ok(entry) = entry else { continue };
            let Some(name) = entry.file_name().to_str() else {
                continue;
            };
            if entry.depth() == 0 || !query.matches(name) {
                continue;
            }
            if total == self.opts.max_results {
                more = true;
                break;
            }
            total += 1;
            found.push(SearchHit {
                path: entry.path().to_string_lossy().into_owned(),
                name: name.to_owned(),
                is_dir: entry.file_type().is_some_and(|t| t.is_dir()),
            });
        }
        self.send(found);
        (total, more)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ledger::fixture::Ledger;
    use serde_json::Value;
    use std::path::Path;
    use std::sync::mpsc;

    struct Sink(Mutex<mpsc::Sender<(String, Value)>>);
    impl EventSink for Sink {
        fn emit_json(&self, event: &str, payload: Value) {
            let _ = self.0.lock().send((event.to_string(), payload));
        }
    }

    /// 検索して、(見つかったパス, 完了の知らせ) を返す。
    fn run(root: &Path, text: &str, ledger: Option<PathBuf>, max: usize) -> (Vec<String>, Value) {
        let (tx, rx) = mpsc::channel();
        let opts = SearchOptions {
            ledger,
            max_results: max,
        };
        let state = SearchState::default();
        let sink = Arc::new(Sink(Mutex::new(tx)));
        let id = state.start_with_sink(sink, root.to_path_buf(), text, opts);
        let mut paths = Vec::new();
        for (event, payload) in rx {
            assert_eq!(payload["job_id"], id);
            if event == "search-done" {
                paths.sort();
                return (paths, payload);
            }
            for h in payload["hits"].as_array().unwrap() {
                paths.push(h["path"].as_str().unwrap().to_string());
            }
        }
        panic!("完了の知らせが届かない");
    }

    /// `root` を置き場所として載せた、最新の台帳。
    fn ledger_for(root: &Path) -> (Ledger, i64) {
        let mut l = Ledger::new();
        let top = l.place(&root.to_string_lossy());
        l.run("UPDATE place SET checked_at = strftime('%s', 'now')");
        (l, top)
    }

    #[test]
    fn asks_the_ledger_when_the_folder_is_listed() {
        let tmp = tempfile::tempdir().unwrap();
        let (l, top) = ledger_for(tmp.path());
        for name in ["a1.txt", "a2.txt", "a3.txt", "b.txt"] {
            l.file(top, name);
        }
        // ディスクには無いファイルなので、見つかれば台帳を引いている
        let (paths, done) = run(tmp.path(), "a .txt", Some(l.path()), 2);
        let path = |name| tmp.path().join(name).to_string_lossy().into_owned();
        assert_eq!(paths, [path("a1.txt"), path("a2.txt")]);
        assert_eq!(done["total"], 3);
        assert_eq!(done["more"], false);
        assert_eq!(done["note"], Value::Null);

        l.run("UPDATE place SET excludes = 'node_modules'");
        let (_, done) = run(tmp.path(), "a .txt", Some(l.path()), 2);
        let note = done["note"].as_str().unwrap();
        assert!(note.contains("node_modules"), "{note}");
    }

    #[test]
    fn walks_the_folder_when_the_ledger_cannot_answer() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("report");
        std::fs::create_dir_all(root.join("sub").join("report old")).unwrap();
        std::fs::write(root.join("sub").join("2026 Report.txt"), "").unwrap();
        std::fs::write(root.join("other.txt"), "").unwrap();

        let (l, _) = ledger_for(&root);
        l.run("UPDATE place SET checked_at = checked_at - 172800");
        let sub = root.join("sub");
        let path = |name| sub.join(name).to_string_lossy().into_owned();
        for (ledger, why) in [
            (None, "見つかりません"),
            (Some(tmp.path().join("none.db")), "見つかりません"),
            (Some(l.path()), "2日前"),
        ] {
            let (paths, done) = run(&root, "report", ledger.clone(), 100);
            assert_eq!(
                paths,
                [path("2026 Report.txt"), path("report old")],
                "探し始めのフォルダ自身は入れない"
            );
            assert_eq!(done["total"], 2);
            let note = done["note"].as_str().unwrap();
            assert!(note.contains(why), "{note}");
            let (paths, _) = run(&root, "report 2026", ledger, 100);
            assert_eq!(paths, [path("2026 Report.txt")], "言葉の書き方は台帳と同じ");
        }
    }

    #[test]
    fn says_so_when_the_walk_stops_at_the_limit() {
        let tmp = tempfile::tempdir().unwrap();
        for i in 0..5 {
            std::fs::write(tmp.path().join(format!("f{i}")), "").unwrap();
        }
        let more = |max| {
            let (paths, done) = run(tmp.path(), "f", None, max);
            (paths.len(), done["more"].as_bool().unwrap())
        };
        assert_eq!(more(3), (3, true));
        assert_eq!(more(5), (5, false), "ちょうど全部");
        assert_eq!(more(9), (5, false));
    }

    #[test]
    fn starting_another_search_stops_the_previous_one() {
        let tmp = tempfile::tempdir().unwrap();
        let state = SearchState::default();
        let (tx, _rx) = mpsc::channel();
        let sink = Arc::new(Sink(Mutex::new(tx)));
        let start = |text: &str| {
            let opts = SearchOptions {
                ledger: None,
                max_results: 1,
            };
            state.start_with_sink(sink.clone(), tmp.path().into(), text, opts)
        };
        start("a");
        let first = state.current.lock().clone().unwrap();
        assert!(!first.load(Ordering::Relaxed));
        start("b");
        assert!(first.load(Ordering::Relaxed));
    }

    #[test]
    fn nothing_to_look_for_finishes_at_once() {
        let (paths, done) = run(&std::env::temp_dir(), "\"\"", None, 10);
        assert!(paths.is_empty());
        assert_eq!(done["total"], 0);
        assert_eq!(done["note"], Value::Null);
    }
}

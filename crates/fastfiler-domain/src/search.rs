//! フォルダの下の検索。FileDaicho の台帳を引き、使えなければその場でたどって探す。
//! 言葉の中にフォルダのパスがあれば、渡されたフォルダの代わりにその下を探す。
//! 結果はイベント (`search-hits` / `search-done` / `search-details`) で少しずつ届ける。

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use ignore::WalkBuilder;
use parking_lot::Mutex;
use serde::Serialize;

use crate::events::{self, EventSink};
use crate::fs::{self, Details};
use crate::ledger::{self, Scope, Unusable};
use crate::query::{Invalid, Query, QUOTE_HINT};

#[derive(Serialize, Clone)]
pub struct SearchHit {
    pub path: String,
    pub name: String,
    pub is_dir: bool,
    /// まだ調べていなければ None (あとから `SearchDetails` で届く)。
    pub details: Option<Details>,
}

#[derive(Serialize, Clone)]
pub struct SearchHits {
    pub job_id: u64,
    pub hits: Vec<SearchHit>,
}

/// 届けた項目のサイズと日時。完了の知らせのあとに届く。
#[derive(Serialize, Clone)]
pub struct SearchDetails {
    pub job_id: u64,
    /// 届けた項目の何番目からか。
    pub start: usize,
    /// 無くなっていた項目は None。
    pub details: Vec<Option<Details>>,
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
    fn run(&self, query: Result<Query, Invalid>) {
        let (mut total, mut more, mut note) = (0, false, None);
        let mut listed = Vec::new();
        match query {
            Ok(query) => match self.ask_ledger(&query) {
                Ok(found) => {
                    total = found.total;
                    note = (!found.caveats.is_empty()).then(|| found.caveats.join("。"));
                    listed = found.hits;
                }
                Err(Unusable::Canceled) => {}
                Err(why) => match query.folder().filter(|f| !f.is_dir()) {
                    Some(f) => {
                        note = Some(format!("{} が見つかりません。{QUOTE_HINT}", f.display()))
                    }
                    None => {
                        (total, more) = self.walk(&query);
                        note = Some(format!("{why}。その場で探しました"));
                    }
                },
            },
            Err(Invalid::Empty) => {}
            Err(why) => note = Some(why.to_string()),
        }
        let done = SearchDone {
            job_id: self.job_id,
            total,
            more,
            canceled: self.canceled(),
            note,
        };
        events::emit(self.sink.as_ref(), "search-done", &done);
        self.send_details(&listed);
    }

    /// 台帳に無いサイズと日時を、ディスクで調べて届ける。
    fn send_details(&self, hits: &[ledger::Hit]) {
        /// 1 度に届ける件数。共有フォルダでは 1 件に数ミリ秒かかる。
        const CHUNK: usize = 100;
        for (i, hits) in hits.chunks(CHUNK).enumerate() {
            let mut details = Vec::with_capacity(hits.len());
            for hit in hits {
                if self.canceled() {
                    return;
                }
                let path = hit.reachable.then(|| hit.path());
                details.push(path.and_then(|p| fs::details(Path::new(&p))));
            }
            let chunk = SearchDetails {
                job_id: self.job_id,
                start: i * CHUNK,
                details,
            };
            events::emit(self.sink.as_ref(), "search-details", &chunk);
        }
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

    /// 探すフォルダ。
    fn top<'a>(&'a self, query: &'a Query) -> &'a Path {
        query.folder().unwrap_or(&self.root)
    }

    fn ask_ledger(&self, query: &Query) -> Result<ledger::Found, Unusable> {
        let path = self.opts.ledger.as_deref().ok_or(Unusable::Missing)?;
        let (max, now) = (self.opts.max_results, ledger::now());
        let scope = Scope::UnderIfCurrent(self.top(query));
        let found = ledger::search(path, query, scope, max, now, &self.cancel)?;
        let hits = found.hits.iter().map(|h| SearchHit {
            path: h.path(),
            name: h.name.clone(),
            is_dir: h.is_dir,
            details: None,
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
        let walker = WalkBuilder::new(self.top(query))
            .standard_filters(false)
            .build();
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
                details: entry.metadata().ok().map(|m| Details::from(&m)),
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
    use std::sync::mpsc;

    struct Sink(Mutex<mpsc::Sender<(String, Value)>>);
    impl EventSink for Sink {
        fn emit_json(&self, event: &str, payload: Value) {
            let _ = self.0.lock().send((event.to_string(), payload));
        }
    }

    /// 検索して、届いたイベントを全部返す。
    fn events(
        root: &Path,
        text: &str,
        ledger: Option<PathBuf>,
        max: usize,
    ) -> Vec<(String, Value)> {
        let (tx, rx) = mpsc::channel();
        let opts = SearchOptions {
            ledger,
            max_results: max,
        };
        let state = SearchState::default();
        let sink = Arc::new(Sink(Mutex::new(tx)));
        let id = state.start_with_sink(sink, root.to_path_buf(), text, opts);
        let all: Vec<_> = rx.into_iter().collect();
        assert!(all.iter().all(|(_, payload)| payload["job_id"] == id));
        all
    }

    /// 検索して、(見つかったパス, 完了の知らせ) を返す。
    fn run(root: &Path, text: &str, ledger: Option<PathBuf>, max: usize) -> (Vec<String>, Value) {
        let mut paths = Vec::new();
        for (event, payload) in events(root, text, ledger, max) {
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
    fn a_path_in_the_words_replaces_the_folder() {
        let tmp = tempfile::tempdir().unwrap();
        let (mut l, top) = ledger_for(tmp.path());
        let (here, there) = (tmp.path().join("here"), tmp.path().join("my docs"));
        for (dir, name) in [(&here, "a-here"), (&there, "a-there")] {
            std::fs::create_dir(dir).unwrap();
            std::fs::write(dir.join(name), "").unwrap();
        }
        let id = l.folder(top, "my docs");
        l.file(id, "a-ledger");
        let text = format!("a \"{}\"", there.display());
        let path = |name| there.join(name).to_string_lossy().into_owned();

        let (paths, done) = run(&here, &text, Some(l.path()), 10);
        assert_eq!(paths, [path("a-ledger")], "台帳を引く");
        assert_eq!(done["note"], Value::Null);
        let (paths, _) = run(&here, &text, None, 10);
        assert_eq!(paths, [path("a-there")], "その場でたどる");
    }

    #[test]
    fn says_so_when_the_folder_in_the_words_does_not_exist() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("docs"), "").unwrap();
        // 囲み忘れると、空白の前までがフォルダになる
        let text = format!("{}\\my docs", tmp.path().display());
        let (paths, done) = run(tmp.path(), &text, None, 10);
        assert!(paths.is_empty());
        let note = done["note"].as_str().unwrap();
        assert!(note.contains("\\my が見つかりません"), "{note}");
        assert!(note.contains("囲"), "直し方も伝える: {note}");
    }

    #[test]
    fn says_what_is_missing_when_there_is_only_a_folder() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("a"), "").unwrap();
        let text = tmp.path().display().to_string();
        let (paths, done) = run(tmp.path(), &text, None, 10);
        assert!(paths.is_empty());
        assert_eq!(done["note"], crate::query::Invalid::NoName.to_string());
    }

    #[test]
    fn tells_size_and_date_without_delaying_the_names() {
        let tmp = tempfile::tempdir().unwrap();
        let (l, top) = ledger_for(tmp.path());
        for name in ["a1", "a2", "a3"] {
            l.file(top, name);
        }
        std::fs::write(tmp.path().join("a1"), "12345").unwrap();
        std::fs::write(tmp.path().join("a3"), "1").unwrap();

        // 台帳には名前しか無い。件数まで伝えてから、ディスクを見に行く
        let got = events(tmp.path(), "a", Some(l.path()), 10);
        let order: Vec<_> = got.iter().map(|(event, _)| event.as_str()).collect();
        assert_eq!(order, ["search-hits", "search-done", "search-details"]);
        assert_eq!(got[0].1["hits"][0]["details"], Value::Null);
        assert_eq!(got[2].1["start"], 0);
        let details = &got[2].1["details"];
        assert_eq!(details[0]["size"], 5);
        assert!(details[0]["modified"].as_i64().unwrap() > 1_700_000_000);
        assert_eq!(details[1], Value::Null, "もう無いファイル");
        assert_eq!(details[2]["size"], 1);

        // たどって探すときは、その場で分かる
        let got = events(tmp.path(), "a1", None, 10);
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].1["hits"][0]["details"]["size"], 5);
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

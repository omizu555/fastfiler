// Phase 2C-1: file_jobs の進捗 emit / キャンセルを NullSink + キャプチャ sink で検証。
use fastfiler_domain::events::EventSink;
use fastfiler_domain::file_jobs::{JobItem, JobRegistry};
use parking_lot::Mutex;
use std::fs;
use std::sync::Arc;
use tempfile::TempDir;

fn s(p: &std::path::Path) -> String {
    p.to_string_lossy().into_owned()
}

/// 受信した event 名を順に積むテスト用 sink。
#[derive(Default)]
struct CaptureSink(Mutex<Vec<String>>);

impl EventSink for CaptureSink {
    fn emit_json(&self, event: &str, _payload: serde_json::Value) {
        self.0.lock().push(event.to_string());
    }
}

#[test]
fn run_copy_emits_progress_and_done() {
    let tmp = TempDir::new().unwrap();
    let src = tmp.path().join("a.txt");
    let dst = tmp.path().join("b.txt");
    fs::write(&src, b"hello world").unwrap();

    let sink = Arc::new(CaptureSink::default());
    let reg = JobRegistry::default();
    let item = JobItem {
        from: s(&src),
        to: s(&dst),
    };
    reg.run_copy(sink.as_ref(), 1, vec![item]).unwrap();

    assert_eq!(fs::read(&dst).unwrap(), b"hello world");
    let evs = sink.0.lock().clone();
    assert!(evs.iter().any(|e| e == "fs:job:progress"));
    assert!(evs.last().map(|e| e.as_str()) == Some("fs:job:done"));
}

#[test]
fn run_move_relocates_file() {
    let tmp = TempDir::new().unwrap();
    let src = tmp.path().join("a.txt");
    let dst = tmp.path().join("moved.txt");
    fs::write(&src, b"x").unwrap();

    let sink = Arc::new(CaptureSink::default());
    let reg = JobRegistry::default();
    let item = JobItem {
        from: s(&src),
        to: s(&dst),
    };
    reg.run_move(sink.as_ref(), 2, vec![item]).unwrap();

    assert!(!src.exists());
    assert_eq!(fs::read(&dst).unwrap(), b"x");
}

#[test]
fn run_delete_removes_file_and_emits_done() {
    let tmp = TempDir::new().unwrap();
    let p = tmp.path().join("x.txt");
    fs::write(&p, b"x").unwrap();

    let sink = Arc::new(CaptureSink::default());
    let reg = JobRegistry::default();
    reg.run_delete(sink.as_ref(), 3, vec![s(&p)]).unwrap();

    assert!(!p.exists());
    let evs = sink.0.lock().clone();
    assert_eq!(evs.last().map(|e| e.as_str()), Some("fs:job:done"));
}

#[test]
fn cancel_returns_false_for_unknown_job() {
    let reg = JobRegistry::default();
    assert!(!reg.cancel(9999));
}

// ─────────────────────────────────────────────────────────────
// コピーの忠実さ (エクスプローラ準拠 — 2026-12-13 の実測が基準)
// ─────────────────────────────────────────────────────────────
#[cfg(windows)]
mod fidelity {
    use super::*;
    use std::os::windows::fs::{FileTypeExt, MetadataExt};
    use std::path::{Path, PathBuf};
    use std::time::{Duration, SystemTime};

    /// JobDone の payload を拾う sink (done_files / total_files の検証用)。
    #[derive(Default)]
    struct DoneSink(Mutex<Option<serde_json::Value>>);
    impl EventSink for DoneSink {
        fn emit_json(&self, event: &str, payload: serde_json::Value) {
            if event == "fs:job:done" {
                *self.0.lock() = Some(payload);
            }
        }
    }

    fn item(from: &Path, to: &Path) -> JobItem {
        JobItem {
            from: s(from),
            to: s(to),
        }
    }

    fn copy(from: &Path, to: &Path) -> (fastfiler_domain::error::AppResult<()>, serde_json::Value) {
        let sink = DoneSink::default();
        let r = JobRegistry::default().run_copy(&sink, 1, vec![item(from, to)]);
        let done = sink.0.lock().take().expect("fs:job:done が出ていない");
        (r, done)
    }

    fn one_year_ago() -> SystemTime {
        SystemTime::now() - Duration::from_secs(86_400 * 365)
    }

    fn set_modified(p: &Path, t: SystemTime) {
        let f = fs::File::options().write(true).open(p).unwrap();
        f.set_modified(t).unwrap();
    }

    fn set_readonly(p: &Path, on: bool) {
        let mut perm = fs::metadata(p).unwrap().permissions();
        perm.set_readonly(on);
        fs::set_permissions(p, perm).unwrap();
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

    fn is_dir_link(p: &Path) -> bool {
        fs::symlink_metadata(p).is_ok_and(|m| m.file_type().is_symlink_dir())
    }

    #[test]
    fn copy_keeps_modified_time_readonly_and_streams() {
        let tmp = TempDir::new().unwrap();
        let (src, dst) = (tmp.path().join("a.txt"), tmp.path().join("b.txt"));
        fs::write(&src, b"hello").unwrap();
        // ダウンロードしたファイルの印 (Zone.Identifier) は代替ストリームに載る
        fs::write(format!("{}:Zone.Identifier", s(&src)), b"ZoneId=3").unwrap();
        set_modified(&src, one_year_ago());
        set_readonly(&src, true);

        copy(&src, &dst).0.unwrap();

        let (sm, dm) = (fs::metadata(&src).unwrap(), fs::metadata(&dst).unwrap());
        assert_eq!(dm.modified().unwrap(), sm.modified().unwrap());
        assert!(dm.permissions().readonly());
        assert_eq!(
            fs::read(format!("{}:Zone.Identifier", s(&dst))).unwrap(),
            b"ZoneId=3"
        );
        set_readonly(&src, false); // TempDir の後始末用
        set_readonly(&dst, false);
    }

    #[test]
    fn copy_keeps_folder_attributes() {
        const HIDDEN: u32 = 0x2;
        let tmp = TempDir::new().unwrap();
        let src = tmp.path().join("d");
        fs::create_dir(&src).unwrap();
        let out = std::process::Command::new("attrib")
            .arg("+h")
            .arg(&src)
            .output()
            .unwrap();
        assert!(out.status.success());

        let dst = tmp.path().join("out");
        copy(&src, &dst).0.unwrap();
        assert_ne!(fs::metadata(&dst).unwrap().file_attributes() & HIDDEN, 0);
    }

    #[test]
    fn nested_junction_is_recreated_and_the_rest_is_copied() {
        let tmp = TempDir::new().unwrap();
        let src = tmp.path().join("src");
        let outside = tmp.path().join("outside");
        fs::create_dir_all(&src).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("o.txt"), b"o").unwrap();
        junction(&src.join("link"), &outside);
        fs::write(src.join("z.txt"), b"z").unwrap();

        let dst = tmp.path().join("dst");
        let (r, done) = copy(&src, &dst);
        r.unwrap();

        assert_eq!(fs::read(dst.join("z.txt")).unwrap(), b"z"); // リンクの後ろも続く
        assert!(is_dir_link(&dst.join("link")));
        assert_eq!(fs::read(dst.join("link").join("o.txt")).unwrap(), b"o");
        // Undo / 後始末の判定 (done == total) が成立すること
        assert_eq!(done["done_files"], done["total_files"]);
        assert_eq!(done["total_files"], 2);
    }

    #[test]
    fn junction_pointing_at_its_own_parent_does_not_recurse() {
        let tmp = TempDir::new().unwrap();
        let src = tmp.path().join("loop");
        fs::create_dir(&src).unwrap();
        junction(&src.join("back"), &src);
        fs::write(src.join("x.txt"), b"x").unwrap();

        let dst = tmp.path().join("dst");
        copy(&src, &dst).0.unwrap();
        assert!(is_dir_link(&dst.join("back")));
        assert!(dst.join("x.txt").exists());
    }

    #[test]
    fn selected_junction_itself_copies_its_contents() {
        // 一覧でリンクを直接選んでコピーしたときは中身を実体にする (エクスプローラ準拠)
        let tmp = TempDir::new().unwrap();
        let real = tmp.path().join("real");
        fs::create_dir(&real).unwrap();
        fs::write(real.join("f.txt"), b"f").unwrap();
        let link = tmp.path().join("link");
        junction(&link, &real);

        let dst = tmp.path().join("dst");
        let (r, done) = copy(&link, &dst);
        r.unwrap();
        assert!(!is_dir_link(&dst));
        assert_eq!(fs::read(dst.join("f.txt")).unwrap(), b"f");
        assert_eq!(done["done_files"], done["total_files"]);
    }

    #[test]
    fn overwrite_replaces_a_readonly_destination() {
        let tmp = TempDir::new().unwrap();
        let (src, dst) = (tmp.path().join("a.txt"), tmp.path().join("b.txt"));
        fs::write(&src, b"new").unwrap();
        fs::write(&dst, b"old").unwrap();
        set_readonly(&dst, true);

        copy(&src, &dst).0.unwrap();
        assert_eq!(fs::read(&dst).unwrap(), b"new");
    }

    #[test]
    fn copy_or_move_into_own_subtree_is_refused() {
        let tmp = TempDir::new().unwrap();
        let src = tmp.path().join("a");
        fs::create_dir_all(src.join("sub")).unwrap();
        fs::write(src.join("f.txt"), b"f").unwrap();
        let dst = src.join("sub").join("a");

        assert!(copy(&src, &dst).0.is_err());
        assert!(!dst.exists(), "途中まで作られている");
        let r = JobRegistry::default().run_move(&DoneSink::default(), 2, vec![item(&src, &dst)]);
        assert!(r.is_err());
        assert!(!dst.exists());
        assert!(src.join("f.txt").exists());
    }

    #[test]
    fn copies_paths_longer_than_max_path() {
        let tmp = TempDir::new().unwrap();
        let mut src = tmp.path().join("deep");
        for i in 0..8 {
            src = src.join(format!("{i}_{}", "x".repeat(40)));
        }
        fs::create_dir_all(&src).unwrap();
        fs::write(src.join("leaf.txt"), b"leaf").unwrap();

        let dst = tmp.path().join("copied");
        copy(&tmp.path().join("deep"), &dst).0.unwrap();
        let rel = src.strip_prefix(tmp.path().join("deep")).unwrap();
        assert_eq!(fs::read(dst.join(rel).join("leaf.txt")).unwrap(), b"leaf");
    }

    #[test]
    fn a_failure_does_not_discard_the_files_chosen_before_it() {
        use std::os::windows::fs::OpenOptionsExt;
        let tmp = TempDir::new().unwrap();
        let (src, out) = (tmp.path().join("s"), tmp.path().join("out"));
        fs::create_dir(&src).unwrap();
        fs::write(src.join("a.txt"), b"a").unwrap();
        fs::write(src.join("big.bin"), vec![0u8; 2 * 1024 * 1024]).unwrap();
        // ほかのアプリが掴んでいて読めない
        let _locked = fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(src.join("big.bin"))
            .unwrap();
        let items = ["a.txt", "big.bin"].map(|n| item(&src.join(n), &out.join(n)));
        let reg = JobRegistry::default();
        assert!(reg.run_copy(&DoneSink::default(), 1, items.into()).is_err());
        assert_eq!(fs::read(out.join("a.txt")).unwrap(), b"a");
        // フォルダの中で失敗したときも同じ
        let folder = item(&src, &out.join("folder"));
        assert!(reg.run_copy(&DoneSink::default(), 2, vec![folder]).is_err());
        assert_eq!(fs::read(out.join("folder").join("a.txt")).unwrap(), b"a");
    }

    #[test]
    fn external_move_fails_when_a_link_would_break_after_deleting_the_source() {
        // 成功 (ok) を返すと、呼び出し側が元をごみ箱へ送ってリンクが切れる
        let tmp = TempDir::new().unwrap();
        let src = tmp.path().join("proj");
        fs::create_dir_all(src.join("store")).unwrap();
        junction(&src.join("link"), &src.join("store"));
        let reg = JobRegistry::default();
        let sink = DoneSink::default();
        let items = vec![item(&src, &tmp.path().join("moved"))];
        assert!(reg.run_external_move(&sink, 1, items).is_err());
        assert_eq!(sink.0.lock().take().unwrap()["ok"], false);
        assert!(src.join("link").exists());
    }

    #[test]
    fn external_move_carries_times_but_leaves_the_source() {
        let tmp = TempDir::new().unwrap();
        let src = tmp.path().join("s");
        fs::create_dir(&src).unwrap();
        fs::write(src.join("a.txt"), b"a").unwrap();
        let created = fs::metadata(&src).unwrap().created().unwrap();
        std::thread::sleep(Duration::from_millis(30));
        let dst = tmp.path().join("d");
        let items = vec![
            item(&src, &dst),
            item(&src.join("a.txt"), &tmp.path().join("b.txt")),
        ];
        let sink = DoneSink::default();
        JobRegistry::default()
            .run_external_move(&sink, 1, items)
            .unwrap();
        let done = sink.0.lock().take().unwrap();
        assert_eq!(
            (&done["done_files"], &done["total_files"]),
            (&2.into(), &2.into())
        );
        assert!(src.join("a.txt").exists(), "元を消すのは呼び出し側");
        assert!(dst.join("a.txt").exists() && tmp.path().join("b.txt").exists());
        assert_eq!(fs::metadata(&dst).unwrap().created().unwrap(), created);
    }

    /// 進捗も全部拾う sink。
    #[derive(Default)]
    struct AllSink(Mutex<Vec<serde_json::Value>>);
    impl EventSink for AllSink {
        fn emit_json(&self, _event: &str, payload: serde_json::Value) {
            self.0.lock().push(payload);
        }
    }

    #[test]
    fn the_job_is_announced_before_counting() {
        // 件数の多いフォルダでも、すぐフッタに出て中止できるようにするため
        let tmp = TempDir::new().unwrap();
        let src = tmp.path().join("s");
        fs::create_dir(&src).unwrap();
        for i in 0..5 {
            fs::write(src.join(format!("{i}.txt")), b"x").unwrap();
        }
        let reg = JobRegistry::default();
        let first_and_last = |run: &dyn Fn(&AllSink)| {
            let sink = AllSink::default();
            run(&sink);
            let all = sink.0.lock().clone();
            let (first, last) = (all.first().unwrap().clone(), all.last().unwrap().clone());
            assert_eq!(first["total_files"], 0, "{first}");
            assert_eq!(
                (&last["done_files"], &last["total_files"]),
                (&5.into(), &5.into())
            );
        };
        first_and_last(&|sink| {
            let items = vec![item(&src, &tmp.path().join("copy"))];
            reg.run_copy(sink, 1, items).unwrap();
        });
        first_and_last(&|sink| reg.run_delete(sink, 2, vec![s(&src)]).unwrap());
        assert!(!src.exists());
    }

    #[test]
    fn a_move_within_the_drive_does_not_count_the_contents() {
        let tmp = TempDir::new().unwrap();
        let (src, dst) = (tmp.path().join("s"), tmp.path().join("out").join("s"));
        let fill = || {
            fs::create_dir(&src).unwrap();
            for i in 0..3 {
                fs::write(src.join(format!("{i}.txt")), b"x").unwrap();
            }
        };
        let run = || {
            let sink = DoneSink::default();
            let r = JobRegistry::default().run_move(&sink, 1, vec![item(&src, &dst)]);
            r.unwrap();
            let done = sink.0.lock().take().unwrap();
            assert!(!src.exists());
            (done["done_files"].as_u64(), done["total_files"].as_u64())
        };
        fill();
        assert_eq!(
            run(),
            (Some(1), Some(1)),
            "フォルダごと名前の付け替えで済む"
        );
        // 宛先に同名フォルダがあると統合になり、1 件ずつ写す
        fill();
        assert_eq!(run(), (Some(3), Some(3)));
    }

    /// `p` をネットワーク経由で指すパス (管理共有)。使えない環境では None。
    fn over_network(p: &Path) -> Option<PathBuf> {
        let local = p.to_str()?;
        let unc = PathBuf::from(format!(r"\\localhost\{}${}", &local[..1], &local[2..]));
        let usable = unc.exists();
        if !usable {
            eprintln!("管理共有を使えないため、ネットワーク経由の確認を省略");
        }
        usable.then_some(unc)
    }

    /// 読み取り専用のファイルとフォルダ、`keep` へのリンクを含むフォルダ。
    fn stubborn_folder(dir: &Path, keep: &Path) {
        fs::create_dir_all(keep).unwrap();
        fs::write(keep.join("k.txt"), b"k").unwrap();
        fs::create_dir_all(dir.join("sub")).unwrap();
        fs::write(dir.join("sub").join("ro.txt"), b"x").unwrap();
        set_readonly(&dir.join("sub").join("ro.txt"), true);
        set_readonly(&dir.join("sub"), true);
        junction(&dir.join("link"), keep);
    }

    #[test]
    fn delete_removes_stubborn_files_but_not_what_links_point_to() {
        let tmp = TempDir::new().unwrap();
        for root in [Some(tmp.path().into()), over_network(tmp.path())] {
            let Some(root) = root else { continue };
            let (dir, keep) = (tmp.path().join("d"), tmp.path().join("keep"));
            stubborn_folder(&dir, &keep);
            // 選んだ項目そのものがリンクのときも
            let link = tmp.path().join("link");
            junction(&link, &keep);
            let paths = vec![s(&root.join("d")), s(&root.join("link"))];
            let r = JobRegistry::default().run_delete(&DoneSink::default(), 1, paths);
            r.unwrap_or_else(|e| panic!("{root:?}: {e}"));
            assert!(!dir.exists() && fs::symlink_metadata(&link).is_err());
            assert_eq!(fs::read(keep.join("k.txt")).unwrap(), b"k");
        }
    }

    #[test]
    fn one_undeletable_item_does_not_stop_the_rest() {
        use std::os::windows::fs::OpenOptionsExt;
        let tmp = TempDir::new().unwrap();
        let paths = ["1.txt", "2.txt", "3.txt"].map(|n| tmp.path().join(n));
        for p in &paths {
            fs::write(p, b"x").unwrap();
        }
        // ほかのアプリが掴んでいて消せない
        let _locked = fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&paths[0])
            .unwrap();
        let sink = DoneSink::default();
        let r = JobRegistry::default().run_delete(&sink, 1, paths.iter().map(|p| s(p)).collect());
        let message = r.unwrap_err().to_string();
        assert!(
            message.contains("1 項目") && message.contains("1.txt"),
            "{message}"
        );
        assert_eq!(paths.map(|p| p.exists()), [true, false, false]);
    }

    #[test]
    fn moving_off_the_network_removes_stubborn_sources() {
        let tmp = TempDir::new().unwrap();
        let Some(root) = over_network(tmp.path()) else {
            return;
        };
        let (dir, keep) = (tmp.path().join("d"), tmp.path().join("keep"));
        stubborn_folder(&dir, &keep);
        fs::remove_dir(dir.join("link")).unwrap(); // リンクの扱いは別のテストで見る
        let dst = tmp.path().join("out");
        let items = vec![item(&root.join("d"), &dst)];
        let r = JobRegistry::default().run_move(&DoneSink::default(), 1, items);
        r.unwrap();
        assert!(!dir.exists());
        assert_eq!(fs::read(dst.join("sub").join("ro.txt")).unwrap(), b"x");
    }
}

use fastfiler_domain::trash;
use std::path::PathBuf;
use tempfile::TempDir;

#[test]
fn network_and_local_items_are_told_apart() {
    // 1 件でもネットワークの項目が混ざると、OS はローカルの項目まで完全に消す
    let tmp = TempDir::new().unwrap();
    let local = [tmp.path().join("a.txt"), tmp.path().join("b.txt")];
    let remote = PathBuf::from(r"\\localhost\no-such-share\x.txt");
    let all = vec![local[0].clone(), remote.clone(), local[1].clone()];
    let (kept, forever) = trash::split_by_trash(all);
    assert_eq!(kept, local);
    assert_eq!(forever, [remote]);
}

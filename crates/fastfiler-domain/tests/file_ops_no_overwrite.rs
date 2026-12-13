//! `file_ops::rename_path_no_overwrite` / `move_path_no_overwrite` の動作確認。
//!
//! ADR 0008 S1: Undo 経路は宛先存在時に絶対に上書きしない。

use std::fs;
use std::path::PathBuf;

use fastfiler_domain::file_ops as fops;

fn td_path(td: &tempfile::TempDir, name: &str) -> PathBuf {
    td.path().join(name)
}

#[test]
fn rename_no_overwrite_succeeds_when_destination_missing() {
    let td = tempfile::tempdir().unwrap();
    let a = td_path(&td, "a.txt");
    let b = td_path(&td, "b.txt");
    fs::write(&a, b"hi").unwrap();
    fops::rename_path_no_overwrite(&a, &b).unwrap();
    assert!(!a.exists());
    assert!(b.exists());
}

#[test]
fn rename_no_overwrite_fails_when_destination_exists() {
    let td = tempfile::tempdir().unwrap();
    let a = td_path(&td, "a.txt");
    let b = td_path(&td, "b.txt");
    fs::write(&a, b"src").unwrap();
    fs::write(&b, b"dst").unwrap();
    let res = fops::rename_path_no_overwrite(&a, &b);
    assert!(res.is_err(), "should refuse to overwrite");
    // 上書きされていないこと
    assert_eq!(fs::read(&b).unwrap(), b"dst");
    assert!(a.exists());
}

/// フォルダに実際に記録されている名前 (大文字小文字はそのまま)。
fn names(td: &tempfile::TempDir) -> Vec<String> {
    let mut v: Vec<_> = fs::read_dir(td.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    v.sort();
    v
}

#[test]
fn rename_can_change_only_the_letter_case() {
    let td = tempfile::tempdir().unwrap();
    fs::write(td_path(&td, "a.txt"), b"hi").unwrap();
    fs::create_dir(td_path(&td, "dir")).unwrap();
    fops::rename_path_no_overwrite(&td_path(&td, "a.txt"), &td_path(&td, "A.txt")).unwrap();
    fops::rename_path_no_overwrite(&td_path(&td, "dir"), &td_path(&td, "Dir")).unwrap();
    assert_eq!(names(&td), ["A.txt", "Dir"]);
    assert_eq!(fs::read(td_path(&td, "A.txt")).unwrap(), b"hi");
    // Ctrl+Z (逆向き) も同じ
    fops::rename_path_no_overwrite(&td_path(&td, "A.txt"), &td_path(&td, "a.txt")).unwrap();
    assert_eq!(names(&td), ["Dir", "a.txt"]);
}

#[test]
fn rename_never_overwrites_another_file_differing_in_case() {
    let td = tempfile::tempdir().unwrap();
    fs::write(td_path(&td, "a.txt"), b"a").unwrap();
    fs::write(td_path(&td, "B.txt"), b"b").unwrap();
    let res = fops::rename_path_no_overwrite(&td_path(&td, "a.txt"), &td_path(&td, "b.txt"));
    assert!(res.is_err());
    // 名前が違えば、中身が同じもの (ハードリンク) でも上書きしない
    fs::hard_link(td_path(&td, "a.txt"), td_path(&td, "same.txt")).unwrap();
    let res = fops::rename_path_no_overwrite(&td_path(&td, "a.txt"), &td_path(&td, "same.txt"));
    assert!(res.is_err());
    assert_eq!(names(&td), ["B.txt", "a.txt", "same.txt"]);
}

#[test]
fn move_no_overwrite_creates_parent_and_moves() {
    let td = tempfile::tempdir().unwrap();
    let src = td_path(&td, "src.txt");
    fs::write(&src, b"x").unwrap();
    let dst = td.path().join("sub").join("dst.txt");
    fops::move_path_no_overwrite(&src, &dst).unwrap();
    assert!(!src.exists());
    assert!(dst.exists());
}

#[test]
fn move_no_overwrite_fails_when_destination_exists() {
    let td = tempfile::tempdir().unwrap();
    let src = td_path(&td, "s.txt");
    let dst = td_path(&td, "d.txt");
    fs::write(&src, b"src").unwrap();
    fs::write(&dst, b"dst").unwrap();
    let res = fops::move_path_no_overwrite(&src, &dst);
    assert!(res.is_err());
    assert_eq!(fs::read(&dst).unwrap(), b"dst");
    assert!(src.exists());
}

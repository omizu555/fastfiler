use fastfiler_domain::file_ops;
use tempfile::TempDir;

#[test]
fn create_dir_creates_directory() {
    let tmp = TempDir::new().unwrap();
    let target = tmp.path().join("new");
    file_ops::create_dir(&target).unwrap();
    assert!(target.is_dir());
}

#[test]
fn create_dir_recursive_for_nested() {
    let tmp = TempDir::new().unwrap();
    let nested = tmp.path().join("a").join("b").join("c");
    file_ops::create_dir(&nested).unwrap();
    assert!(nested.is_dir());
}

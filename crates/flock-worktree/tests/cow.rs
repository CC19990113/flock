use flock_worktree::{
    WorktreeCowBackend,
    cow::{clone_path, disk_usage},
};
use std::fs;

#[test]
fn clones_a_file_and_a_directory_without_overwriting() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("source");
    fs::create_dir(&src).unwrap();
    let file = src.join("data");
    fs::write(&file, vec![1; 16384]).unwrap();
    for (from, name) in [(&file, "nested/copy"), (&src, "tree")] {
        let to = tmp.path().join(name);
        let backend = clone_path(from, &to).unwrap();
        #[cfg(target_os = "macos")]
        assert_eq!(backend, WorktreeCowBackend::ApfsClonefile);
        #[cfg(not(target_os = "macos"))]
        assert!(matches!(
            backend,
            WorktreeCowBackend::LinuxReflink
                | WorktreeCowBackend::WindowsBlockClone
                | WorktreeCowBackend::FallbackCopy
        ));
        assert_eq!(disk_usage(&to).unwrap().logical_bytes, 16384);
        let copied = if to.is_dir() {
            to.join("data")
        } else {
            to.clone()
        };
        fs::write(&copied, "private").unwrap();
        assert!(clone_path(from, &to).is_err());
        assert_eq!(fs::read(&copied).unwrap(), b"private");
        assert_eq!(fs::read(&file).unwrap(), vec![1; 16384]);
    }
}

#[cfg(unix)]
#[test]
fn links_are_leaves_even_when_recursive_or_dangling() {
    use std::os::unix::fs::{MetadataExt, symlink};
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("src");
    let dst = tmp.path().join("dst");
    fs::create_dir(&src).unwrap();
    symlink(".", src.join("loop")).unwrap();
    symlink("../absent", src.join("dangling")).unwrap();
    let usage = disk_usage(&src).unwrap();
    assert_eq!(usage.logical_bytes, 10);
    assert_eq!(
        usage.physical_bytes,
        ["loop", "dangling"]
            .iter()
            .map(|p| src.join(p).symlink_metadata().unwrap().blocks() * 512)
            .sum::<u64>()
    );
    clone_path(&src, &dst).unwrap();
    assert_eq!(fs::read_link(dst.join("loop")).unwrap().to_str(), Some("."));
    assert_eq!(
        fs::read_link(dst.join("dangling")).unwrap().to_str(),
        Some("../absent")
    );
    assert!(clone_path(&src, &src.join("child")).is_err());
    assert!(clone_path(&src, &tmp.path().join("a\0b")).is_err());
}

#[cfg(windows)]
#[test]
fn windows_clone_preserves_unaligned_data_and_isolation() {
    let tmp = tempfile::tempdir().unwrap();
    for size in [0usize, 19, 65536, 131109] {
        let source = tmp.path().join(format!("src-{size}"));
        let copy = tmp.path().join(format!("dst-{size}"));
        let data: Vec<_> = (0..size).map(|i| (i % 251) as u8).collect();
        fs::write(&source, &data).unwrap();
        let backend = clone_path(&source, &copy).unwrap();
        if size >= 65536 && std::env::var_os("FLOCK_TEST_REQUIRE_REFS").is_some() {
            assert_eq!(backend, WorktreeCowBackend::WindowsBlockClone);
        }
        assert_eq!(fs::read(&copy).unwrap(), data);
        fs::write(&copy, b"private").unwrap();
        assert_eq!(fs::read(&source).unwrap(), data);
    }
}

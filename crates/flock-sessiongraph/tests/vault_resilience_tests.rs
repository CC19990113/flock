use flock_sessiongraph::vault::{
    self, INDEX_MAX_BYTES, INDEX_MAX_LINES, MemoryMetadata, MemoryScope, MemoryType, MemoryVault,
    VaultError,
};
use std::{fs, path::Path, sync::Barrier, thread, time::Duration};
use tempfile::tempdir;

const GLOBAL: MemoryScope = MemoryScope::Global;
const USER: MemoryType = MemoryType::User;

fn note(id: &str) -> MemoryMetadata {
    MemoryMetadata::new(id, id, GLOBAL, None::<String>, USER, 1)
}

fn no_temps(dir: &Path) {
    for entry in fs::read_dir(dir).unwrap() {
        let entry = entry.unwrap();
        assert!(!entry.file_name().to_string_lossy().contains(".tmp"));
        if entry.file_type().unwrap().is_dir() {
            no_temps(&entry.path());
        }
    }
}

#[test]
fn competing_save_and_delete_share_one_precondition() {
    let dir = tempdir().unwrap();
    let vault = MemoryVault::new(dir.path()).unwrap();
    let initial = vault.save(&note("garden"), "initial", None).unwrap();
    let gate = Barrier::new(8);
    let results = thread::scope(|threads| {
        let attempt = |i| {
            let other = MemoryVault::new(dir.path()).unwrap();
            let mut meta = note("garden");
            meta.title = format!("revision {i}");
            gate.wait();
            if i % 2 == 0 {
                other.save(&meta, "updated", Some(&initial.etag)).map(Some)
            } else {
                other
                    .delete(GLOBAL, None, USER, "garden", Some(&initial.etag))
                    .map(|_| None)
            }
        };
        (0..8)
            .map(|i| threads.spawn(move || attempt(i)))
            .collect::<Vec<_>>()
            .into_iter()
            .map(|job| job.join().unwrap())
            .collect::<Vec<_>>()
    });
    assert_eq!(results.iter().filter(|r| r.is_ok()).count(), 1);
    let winner = results.iter().find_map(|r| r.as_ref().ok()).unwrap();
    for err in results.iter().filter_map(|r| r.as_ref().err()) {
        assert_eq!(err.status_code(), 412);
        assert!(
            matches!(err, VaultError::Conflict {actual,..} if actual.as_ref() == winner.as_ref().map(|n| &n.etag))
        );
    }
    let index = fs::read_to_string(dir.path().join("global/MEMORY.md")).unwrap();
    if let Some(saved) = winner {
        assert_eq!(vault.load(GLOBAL, None, USER, "garden").unwrap(), *saved);
        assert_eq!(
            index,
            format!(
                "- garden | {} | user | user/garden.md\n",
                saved.metadata.title
            )
        );
    } else {
        assert!(!initial.path.exists());
        assert!(index.is_empty());
    }
    no_temps(dir.path());
}

#[test]
fn independent_processes_serialize_on_the_vault_lock() {
    use std::process::{Command, Stdio};
    const CHILD: &str = "FLOCK_VAULT_TEST_CHILD";
    if let Some(home) = std::env::var_os(CHILD) {
        let v = MemoryVault::new(&home).unwrap();
        let original = v.load(GLOBAL, None, USER, "garden").unwrap();
        let mut meta = original.metadata;
        meta.title = std::process::id().to_string();
        fs::write(Path::new(&home).join(&meta.title), []).unwrap();
        match v.save(&meta, &meta.title, Some(&original.etag)) {
            Ok(_) => println!("saved revision"),
            Err(err) => {
                assert_eq!(err.status_code(), 412);
                println!("stale revision");
            }
        }
        return;
    }
    let dir = tempdir().unwrap();
    let v = MemoryVault::new(dir.path()).unwrap();
    v.save(&note("garden"), "initial", None).unwrap();
    let lock = v.lock_writes().unwrap();
    let children: Vec<_> = (0..2)
        .map(|_| {
            Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "independent_processes_serialize_on_the_vault_lock",
                    "--nocapture",
                ])
                .env(CHILD, dir.path())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap()
        })
        .collect();
    let ready = || {
        children
            .iter()
            .all(|child| dir.path().join(child.id().to_string()).exists())
    };
    for _ in 0..1000 {
        if ready() {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    let both_ready = ready();
    drop(lock);
    let mut wins = 0;
    for child in children {
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success(), "{output:?}");
        wins += usize::from(String::from_utf8_lossy(&output.stdout).contains("saved revision"));
    }
    assert!(both_ready);
    assert_eq!(wins, 1);
    let saved = v.load(GLOBAL, None, USER, "garden").unwrap();
    assert_eq!(saved.metadata.title, saved.body);
    assert_eq!(
        fs::read_to_string(dir.path().join("global/MEMORY.md")).unwrap(),
        format!("- garden | {} | user | user/garden.md\n", saved.body)
    );
    no_temps(dir.path());
}

#[test]
fn portable_segments_round_trip_and_devices_never_create_notes() {
    let dir = tempdir().unwrap();
    let v = MemoryVault::new(dir.path()).unwrap();
    for id in ["中文 日本語.会議 v1.2", &"界".repeat(80), &"a".repeat(240)] {
        let meta = MemoryMetadata::new(
            id,
            "计划 🌍",
            MemoryScope::Workspace,
            Some("東京.项目 一"),
            USER,
            1,
        );
        let saved = v.save(&meta, "正文", None).unwrap();
        assert_eq!(
            v.load(meta.scope, meta.scope_key.as_deref(), USER, id)
                .unwrap(),
            saved
        );
    }
    for part in [
        "..",
        "a/../b",
        r"c:note",
        r"C:\x",
        r"\\host\dir",
        r"\\?\C:\x",
        r"\\.\NUL",
        "x.",
        "x ",
        "a/b/c",
        r"a\b",
        "con .text",
        "prn.md",
        "AUX",
        "NUL.tar.gz",
        "CoM².log",
        "LPT³",
        "CONIN$",
        "CONOUT$.txt",
        &"a".repeat(241),
        &"界".repeat(10000),
    ] {
        assert_eq!(
            v.save(&note(part), "body", None).unwrap_err().status_code(),
            400
        );
        assert!(v.scope_dir(MemoryScope::Agent, Some(part)).is_err());
    }
    for prefix in ["COM", "lpt"] {
        for digit in 1..=9 {
            for ext in ["", ".中文.md"] {
                assert!(
                    v.note_path(GLOBAL, None, USER, &format!("{prefix}{digit}{ext}"))
                        .is_err()
                );
            }
        }
    }
    assert!(!dir.path().join("global").exists());
    no_temps(dir.path());
}

#[test]
fn damaged_headers_and_body_do_not_block_healthy_notes_or_mask_overflow() {
    let dir = tempdir().unwrap();
    let v = MemoryVault::new(dir.path()).unwrap();
    let base = dir.path().join("global/user");
    fs::create_dir_all(&base).unwrap();
    for (name, bytes) in [
        ("a", b"---\nid: \"unfinished".as_slice()),
        ("b", b"no delimiter"),
        ("c", b"---\ninvalid: [\n---"),
        ("d", b"---\n\xff\n---"),
    ] {
        fs::write(base.join(format!("{name}.md")), bytes).unwrap();
        assert!(matches!(
            v.load(GLOBAL, None, USER, name),
            Err(VaultError::Frontmatter(_))
        ));
    }
    let saved = v.save(&note("green"), "plants", None).unwrap();
    assert_eq!(v.scan_memory_headers(GLOBAL, None).unwrap().len(), 1);
    let mut damaged = note("broken");
    damaged.title = saved.metadata.title.clone();
    let mut bytes = vault::encode_note(&damaged, "").unwrap().into_bytes();
    bytes.push(0xff);
    fs::write(base.join("broken.md"), &bytes).unwrap();
    assert_eq!(v.consolidate(GLOBAL, None, false).unwrap().removed, 0);
    assert_eq!(fs::read(base.join("broken.md")).unwrap(), bytes);
    for i in 2..INDEX_MAX_LINES {
        let meta = note(&format!("item{i}"));
        fs::write(
            base.join(format!("{}.md", meta.id)),
            vault::encode_note(&meta, "").unwrap(),
        )
        .unwrap();
    }
    let path = v.rebuild_index(GLOBAL, None, 1).unwrap();
    let original = fs::read_to_string(&path).unwrap();
    assert_eq!(original.lines().count(), 200);
    let err = v.save(&note("zzz"), "overflow", None).unwrap_err();
    assert!(matches!(err, VaultError::IndexLimit { lines: 201, .. }));
    assert_eq!(fs::read_to_string(&path).unwrap(), original);
    assert!(!base.join("zzz.md").exists());
    assert_eq!(v.load(GLOBAL, None, USER, "green").unwrap(), saved);
    no_temps(dir.path());
}

#[test]
fn utf8_exact_byte_limit_and_readonly_index_preserve_last_revision() {
    let dir = tempdir().unwrap();
    let v = MemoryVault::new(dir.path()).unwrap();
    let mut meta = note("garden");
    let index = dir.path().join("global/MEMORY.md");
    let space = INDEX_MAX_BYTES - "- garden |  | user | user/garden.md\n".len();
    meta.title = "文".repeat((space - 4) / 3) + &"a".repeat((space - 4) % 3) + "🌍";
    let saved = v.save(&meta, "plants", None).unwrap();
    let before = fs::read_to_string(&index).unwrap();
    assert_eq!(before.len(), 25000);
    assert!(before.contains(&meta.title));
    meta.title.push('a');
    let err = v.save(&meta, "changed", Some(&saved.etag)).unwrap_err();
    assert!(matches!(
        err,
        VaultError::IndexLimit {
            lines: 1,
            bytes: 25001
        }
    ));
    assert_eq!(fs::read_to_string(&index).unwrap(), before);
    let original = fs::metadata(&index).unwrap().permissions();
    let mut locked = original.clone();
    locked.set_readonly(true);
    fs::set_permissions(&index, locked).unwrap();
    assert!(
        v.save(&note("garden"), "changed", Some(&saved.etag))
            .is_err()
    );
    assert!(
        v.delete(GLOBAL, None, USER, "garden", Some(&saved.etag))
            .is_err()
    );
    fs::set_permissions(&index, original).unwrap();
    assert_eq!(v.load(GLOBAL, None, USER, "garden").unwrap(), saved);
    assert_eq!(fs::read_to_string(&index).unwrap(), before);
    fs::write(&index, [0xff]).unwrap();
    v.rebuild_index(GLOBAL, None, 1).unwrap();
    assert_eq!(fs::read_to_string(&index).unwrap(), before);
    no_temps(dir.path());
}

#[cfg(windows)]
#[test]
fn windows_replace_waits_for_readers_and_rolls_back_on_persistent_contention() {
    use std::os::windows::fs::OpenOptionsExt;
    let dir = tempdir().unwrap();
    let v = MemoryVault::new(dir.path()).unwrap();
    let mut meta = note("garden");
    let original = v.save(&meta, "first", None).unwrap();
    let deny_delete = |path: &Path| {
        fs::OpenOptions::new()
            .read(true)
            .share_mode(3)
            .open(path)
            .unwrap()
    };
    let held = deny_delete(&original.path);
    let reader = thread::spawn(move || {
        thread::sleep(Duration::from_millis(65));
        drop(held);
    });
    let updated = v.save(&meta, "second", Some(&original.etag)).unwrap();
    reader.join().unwrap();
    let index = dir.path().join("global/MEMORY.md");
    let before = fs::read(&index).unwrap();
    let held = deny_delete(&index);
    meta.title = "new title".into();
    let failure = v.save(&meta, "third", Some(&updated.etag)).unwrap_err();
    drop(held);
    assert_eq!(failure.status_code(), 409, "{failure:?}");
    assert_eq!(fs::read(&index).unwrap(), before);
    assert_eq!(v.load(GLOBAL, None, USER, "garden").unwrap(), updated);
    no_temps(dir.path());
}

#[test]
fn linked_type_directory_cannot_receive_notes() {
    let dir = tempdir().unwrap();
    let v = MemoryVault::new(dir.path().join("memory")).unwrap();
    fs::create_dir(v.root().join("global")).unwrap();
    let outside = dir.path().join("outside");
    fs::create_dir(&outside).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&outside, v.root().join("global/user")).unwrap();
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        assert!(
            std::process::Command::new("cmd.exe")
                .current_dir(dir.path())
                .args(["/D", "/C", "mklink", "/J", r"memory\global\user", "outside"])
                .creation_flags(0x08000000)
                .output()
                .unwrap()
                .status
                .success()
        );
    }
    assert!(matches!(
        v.save(&note("garden"), "body", None),
        Err(VaultError::InvalidPath(_))
    ));
    assert!(v.rebuild_index(GLOBAL, None, 1).is_err());
    assert_eq!(fs::read_dir(&outside).unwrap().count(), 0);
}

#[test]
fn consolidation_keeps_published_and_draft_copies_separate() {
    let dir = tempdir().unwrap();
    let v = MemoryVault::new(dir.path()).unwrap();
    let mut meta = note("garden");
    let published = v.save(&meta, "plants", None).unwrap();
    meta.id = "new".into();
    meta.updated_at_ms += 1;
    meta.draft = true;
    let draft = v.save(&meta, "plants", None).unwrap();
    for dry_run in [true, false] {
        let report = v.consolidate(GLOBAL, None, dry_run).unwrap();
        assert_eq!((report.duplicate_groups, report.removed), (0, 0));
        assert!(published.path.exists() && draft.path.exists());
    }
    no_temps(dir.path());
}

#[test]
fn malformed_notes_are_preserved_but_valid_misplaced_notes_are_rejected() {
    let dir = tempdir().unwrap();
    let v = MemoryVault::new(dir.path()).unwrap();
    let valid = v.save(&note("garden"), "original", None).unwrap();
    let index = dir.path().join("global/MEMORY.md");
    let original = fs::read(&index).unwrap();
    let path = valid.path.with_file_name("other.md");
    for raw in [b"---\nid: [".as_slice(), b"\xff"] {
        fs::write(&path, raw).unwrap();
        assert_eq!(v.scan_memory_headers(GLOBAL, None).unwrap().len(), 1);
        assert!(v.save(&note("other"), "blind edit", None).is_err());
        assert!(v.delete(GLOBAL, None, USER, "other", None).is_err());
        v.rebuild_index(GLOBAL, None, 1).unwrap();
        assert_eq!(fs::read(&path).unwrap(), raw);
    }
    let moved = fs::read(&valid.path).unwrap();
    fs::write(&path, &moved).unwrap();
    assert!(v.scan_memory_headers(GLOBAL, None).is_err());
    assert!(v.rebuild_index(GLOBAL, None, 1).is_err());
    assert!(v.consolidate(GLOBAL, None, false).is_err());
    assert!(
        v.delete(GLOBAL, None, USER, "other", Some(&valid.etag))
            .is_err()
    );
    assert!(
        v.save(&note("other"), "mismatch", Some(&valid.etag))
            .is_err()
    );
    assert_eq!(fs::read(&path).unwrap(), moved);
    assert_eq!(fs::read(index).unwrap(), original);
    no_temps(dir.path());
}

#[test]
fn portable_creation_limit_keeps_legacy_native_names_editable() {
    let dir = tempdir().unwrap();
    let v = MemoryVault::new(dir.path()).unwrap();
    let long = "文".repeat(81);
    let scope = MemoryScope::Workspace;
    let meta = MemoryMetadata::new(&long, "長い題名", scope, Some(&long), USER, 1);
    let err = v.save(&meta, "new", None).unwrap_err();
    assert!(err.to_string().contains("240 UTF-8 bytes"));
    let folder = dir.path().join("workspaces").join(&long).join("user");
    fs::create_dir_all(&folder).unwrap();
    fs::write(
        folder.join(format!("{long}.md")),
        vault::encode_note(&meta, "legacy").unwrap(),
    )
    .unwrap();
    let prior = v.load(scope, Some(&long), USER, &long).unwrap();
    assert_eq!(prior.body, "legacy");
    let updated = v.save(&meta, "updated", Some(&prior.etag)).unwrap();
    assert_eq!(v.load(scope, Some(&long), USER, &long).unwrap(), updated);
    assert_eq!(v.scan_memory_headers(scope, Some(&long)).unwrap().len(), 1);
}

#[test]
fn header_limit_counts_lf_bytes_and_preserves_crlf_imports() {
    let dir = tempdir().unwrap();
    let v = MemoryVault::new(dir.path()).unwrap();
    let mut meta = note("garden");
    meta.title = "中文".repeat(3000);
    meta.tags.push(String::new());
    let remaining = 1024 * 1024 - vault::encode_note(&meta, "").unwrap().len();
    meta.tags[0] = "界".repeat(remaining / 3) + &"x".repeat(remaining % 3);
    let saved = v.save(&meta, "body", None).unwrap();
    let raw = fs::read_to_string(&saved.path).unwrap();
    assert_eq!(raw.len(), 1024 * 1024 + 4);
    fs::write(&saved.path, raw.replace('\n', "\r\n")).unwrap();
    assert_eq!(v.scan_memory_headers(GLOBAL, None).unwrap().len(), 1);
    meta.tags[0].push('x');
    let err = v.save(&meta, "changed", Some(&saved.etag)).unwrap_err();
    assert!(err.to_string().contains("1 MiB"));
    assert_eq!(
        v.load(GLOBAL, None, USER, "garden").unwrap().etag,
        saved.etag
    );
}

#[cfg(windows)]
#[test]
fn windows_case_aliases_cannot_replace_or_delete_notes() {
    let dir = tempdir().unwrap();
    let v = MemoryVault::new(dir.path()).unwrap();
    let saved = v.save(&note("Foo"), "original", None).unwrap();
    let before = fs::read(dir.path().join("global/MEMORY.md")).unwrap();
    assert!(v.note_path(GLOBAL, None, USER, "foo").is_err());
    for expected in [None, Some(saved.etag.as_str())] {
        assert_eq!(
            v.save(&note("foo"), "other", expected)
                .unwrap_err()
                .status_code(),
            409
        );
        assert_eq!(
            v.delete(GLOBAL, None, USER, "foo", expected)
                .unwrap_err()
                .status_code(),
            409
        );
    }
    assert_eq!(
        fs::read(dir.path().join("global/MEMORY.md")).unwrap(),
        before
    );
    assert_eq!(v.load(GLOBAL, None, USER, "Foo").unwrap(), saved);
    let mut scoped = MemoryMetadata::new(
        "first",
        "title",
        MemoryScope::Workspace,
        Some("Repo"),
        USER,
        1,
    );
    v.save(&scoped, "original", None).unwrap();
    scoped.scope_key = Some("repo".into());
    scoped.id = "other".into();
    assert_eq!(
        v.save(&scoped, "alias", None).unwrap_err().status_code(),
        409
    );
    assert!(!dir.path().join("workspaces/Repo/user/other.md").exists());
    no_temps(dir.path());
}

#[cfg(windows)]
#[test]
fn denied_read_acl_is_not_a_sharing_conflict() {
    use std::os::windows::process::CommandExt;
    let dir = tempdir().unwrap();
    let v = MemoryVault::new(dir.path()).unwrap();
    let saved = v.save(&note("garden"), "original", None).unwrap();
    let path = dir.path().join("global/user/garden.md");
    // Deny only read-data on this disposable file. Its owner can still reset
    // the ACL, and no inherited permissions on the parent are modified.
    let acl = |args: &[&str]| {
        let system = std::env::var_os("SystemRoot").unwrap();
        let result = std::process::Command::new(Path::new(&system).join("System32/icacls.exe"))
            .arg(&path)
            .args(args)
            .creation_flags(0x08000000)
            .output()
            .unwrap();
        assert!(result.status.success(), "{result:?}");
    };
    acl(&["/deny", "*S-1-1-0:(RD)"]);
    let result = v.save(&note("garden"), "changed", Some(&saved.etag));
    acl(&["/reset"]);
    let err = result.unwrap_err();
    assert!(
        matches!(&err,VaultError::Io(e) if e.raw_os_error()==Some(5)),
        "{err:?}"
    );
    assert_eq!(err.status_code(), 500);
    assert_eq!(v.load(GLOBAL, None, USER, "garden").unwrap(), saved);
}

#[cfg(windows)]
#[test]
fn editor_replacement_during_backoff_is_preserved() {
    let dir = tempdir().unwrap();
    let v = MemoryVault::new(dir.path()).unwrap();
    let saved = v.save(&note("garden"), "original", None).unwrap();
    let prior = fs::read(&saved.path).unwrap();
    let replacement = saved.path.with_extension("staged");
    fs::write(
        &replacement,
        vault::encode_note(&saved.metadata, "editor").unwrap(),
    )
    .unwrap();
    let guard = v.lock_writes().unwrap();
    let mut attempts = 0;
    let err = vault::publish_change(v.root(), &saved.path, Some(&prior), || {
        attempts += 1;
        // Model a competing editor replacing the file as the first attempt
        // reports a sharing violation. A second attempt must check the bytes.
        fs::rename(&replacement, &saved.path)?;
        Err(std::io::Error::from_raw_os_error(32))
    })
    .unwrap_err();
    drop(guard);
    assert_eq!(attempts, 1);
    assert_eq!(err.status_code(), 409);
    assert_eq!(
        v.save(&saved.metadata, "stale", Some(&saved.etag))
            .unwrap_err()
            .status_code(),
        412
    );
    assert_eq!(v.load(GLOBAL, None, USER, "garden").unwrap().body, "editor");
}

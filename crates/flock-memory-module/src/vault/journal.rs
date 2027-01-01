//! Undo log for one publish under .vault.lock. Removing the log commits the batch.
use super::*;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Undo {
    path: PathBuf,
    before: Option<Vec<u8>>,
    after: Option<String>,
    staged: Option<String>,
}

fn digest(data: &[u8]) -> String {
    blake3::hash(data).to_hex().to_string()
}

pub(super) fn begin(root: &FsPath, changes: &[Change]) -> Result<()> {
    if changes.is_empty() {
        return Ok(());
    }
    let entries: Vec<_> = changes
        .iter()
        .map(|c| Undo {
            path: c
                .path
                .strip_prefix(root)
                .expect("validated vault path")
                .to_owned(),
            before: c.prior.clone(),
            after: c.replacement.as_deref().map(|s| digest(s.as_bytes())),
            staged: c
                .staged
                .as_ref()
                .map(|file| file.file_name().unwrap().to_string_lossy().into_owned()),
        })
        .collect();
    let path = root.join(vault::PUBLISH_JOURNAL);
    let raw = serde_json::to_vec(&entries).map_err(|e| MemoryError::internal(e.to_string()))?;
    let temp = stage(root, &path, &raw)?;
    temp.persist_noclobber(path).map_err(|e| e.error)?;
    Ok(())
}

pub(super) fn finish(root: &FsPath) -> Result<()> {
    let path = root.join(vault::PUBLISH_JOURNAL);
    check_path(root, &path)?;
    vault::retry_sharing(|| fs::remove_file(&path))?;
    Ok(())
}

fn valid_target(relative: &FsPath) -> bool {
    let Some(raw) = relative.to_str() else {
        return false;
    };
    let pieces = raw.split(std::path::MAIN_SEPARATOR).collect::<Vec<_>>();
    match pieces.as_slice() {
        [INDEX] => true,
        [name] => name
            .strip_prefix(".dismissed-")
            .and_then(|s| s.strip_suffix(".json"))
            .is_some_and(|key| key.len() == 64 && key.bytes().all(|b| b.is_ascii_hexdigit())),
        [".imports", name] => name
            .strip_suffix(".json")
            .is_some_and(|key| key.len() == 64 && key.bytes().all(|b| b.is_ascii_hexdigit())),
        [".archive", key, file] => {
            key.len() == 64
                && key.bytes().all(|b| b.is_ascii_hexdigit())
                && file
                    .strip_prefix(conflicts::ARCHIVE_PREFIX)
                    .and_then(|name| name.strip_suffix(".snapshot"))
                    .is_some_and(|hash| {
                        hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit())
                    })
        }
        ["global" | "shared" | "workspaces" | "agents", INDEX] => true,
        ["workspaces" | "agents", name, INDEX] => component(name, "scope").is_ok(),
        ["workspaces" | "agents", name, _, _] if component(name, "scope").is_err() => false,
        ["global" | "shared", kind, file] | ["workspaces" | "agents", _, kind, file] => {
            KINDS.contains(kind)
                && file
                    .strip_suffix(".md")
                    .is_some_and(|s| component(s, "id").is_ok())
        }
        _ => false,
    }
}

pub(super) fn recover(root: &FsPath) -> Result<bool> {
    let path = root.join(vault::PUBLISH_JOURNAL);
    if metadata(&path)?.is_none() {
        return Ok(false);
    }
    let entries: Vec<Undo> = serde_json::from_slice(&read_vault_file(root, &path)?)
        .map_err(|_| MemoryError::conflict("invalid vault undo log"))?;
    let mut restore = Vec::new();
    let mut cleanup = Vec::new();
    // Check the entire batch before changing anything. Never overwrite a human edit.
    for entry in entries.iter().rev() {
        if !valid_target(&entry.path) {
            return Err(MemoryError::conflict("unexpected recovery target"));
        }
        let target = root.join(&entry.path);
        check_path(root, &target)?;
        if let Some(temp) = &entry.staged {
            if !temp.starts_with(".flock-stage-") || temp.contains(['/', '\\', ':']) {
                return Err(MemoryError::conflict("unexpected staging file"));
            }
            let file = target.with_file_name(temp);
            check_path(root, &file)?;
            if let Some(bytes) = prior_bytes(&file)?
                && Some(digest(&bytes)) == entry.after
            {
                cleanup.push((file, bytes));
            }
        }
        let current = prior_bytes(&target)?;
        if current == entry.before {
            continue;
        }
        if current.as_deref().map(digest) != entry.after {
            return Err(MemoryError::conflict(
                "vault changed after interruption; preserve external edits and resolve the undo log",
            ));
        }
        restore.push((target, current, &entry.before));
    }
    for (path, current, before) in restore {
        let tmp = before
            .as_deref()
            .map(|s| stage(root, &path, s))
            .transpose()?;
        apply_file(root, &path, current.as_deref(), tmp)?;
    }
    for (file, bytes) in cleanup {
        apply_file(root, &file, Some(&bytes), None)?;
    }
    finish(root)?;
    Ok(true)
}

#[test]
fn interrupted_dismissal_restores_the_previous_fingerprints() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let path = root.join(format!(".dismissed-{}.json", blake3::hash(b"fixture")));
    let change = Change {
        path: path.clone(),
        prior: Some(b"[]".to_vec()),
        staged: None,
        replacement: Some("[1]".into()),
    };
    begin(root, &[change]).unwrap();
    fs::write(&path, "[1]").unwrap();
    assert!(VaultStore::new(root).recover().unwrap());
    assert_eq!(fs::read(path).unwrap(), b"[]");
}

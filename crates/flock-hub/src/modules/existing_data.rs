use flock_core::{ModuleId, is_iroh_url};
use flock_store::FlockStore;
use std::path::Path;

/// Summary of existing local user data for an optional module.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ExistingDataInfo {
    pub detected: bool,
    pub count: u64,
}

/// Detects existing local data that would benefit from installing/enabling `id`:
/// - `Memory`: Markdown notes under `$FLOCK_HOME/memory/` (excluding every derived `MEMORY.md`).
/// - `Worktree`: rows in `flock.db` `worktrees` table.
/// - `Iroh`: paired remote hubs referencing `iroh://` URLs.
pub fn detect_existing_data(
    id: ModuleId,
    flock_home: &Path,
    store: &FlockStore,
) -> ExistingDataInfo {
    let count = match id {
        ModuleId::Memory => count_memory_notes(&flock_home.join("memory")),
        ModuleId::Worktree => store
            .list_worktrees(None, None, None)
            .map(|rows| rows.len() as u64)
            .unwrap_or(0),
        ModuleId::Iroh => store
            .list_remote_hubs()
            .map(|hubs| {
                hubs.into_iter()
                    .filter(|h| {
                        is_iroh_url(&h.url) || h.fallback_urls.iter().any(|u| is_iroh_url(u))
                    })
                    .count() as u64
            })
            .unwrap_or(0),
    };
    ExistingDataInfo {
        detected: count > 0,
        count,
    }
}

fn count_memory_notes(memory_root: &Path) -> u64 {
    if !memory_root.is_dir() {
        return 0;
    }
    let mut total = 0u64;
    let mut stack = vec![(memory_root.to_path_buf(), 0usize)];
    while let Some((dir, depth)) = stack.pop() {
        if depth > 8 {
            continue;
        }
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            let name = entry.file_name();
            let name_str = name.to_string_lossy();
            if name_str.starts_with('.') {
                continue;
            }
            let path = entry.path();
            if ft.is_dir() {
                stack.push((path, depth + 1));
            } else if ft.is_file() {
                if name_str.eq_ignore_ascii_case("MEMORY.md") {
                    continue;
                }
                if path
                    .extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("md"))
                {
                    total = total.saturating_add(1);
                }
            }
        }
    }
    total
}

#[cfg(test)]
mod tests {
    use super::*;
    use flock_core::{RemoteHubRecord, WorktreeRecord};

    #[test]
    fn detects_memory_notes_excluding_nested_indexes_and_hidden_dirs() {
        let dir = tempfile::tempdir().unwrap();
        let store = FlockStore::open_in_memory().unwrap();
        let mem = dir.path().join("memory");
        std::fs::create_dir_all(mem.join("global")).unwrap();
        std::fs::create_dir_all(mem.join(".hidden")).unwrap();
        std::fs::write(mem.join("MEMORY.md"), "# index\n").unwrap();
        std::fs::write(mem.join("global/MEMORY.md"), "# derived\n").unwrap();
        assert!(!detect_existing_data(ModuleId::Memory, dir.path(), &store).detected);

        std::fs::write(mem.join("global").join("pref.md"), "prefer concise\n").unwrap();
        std::fs::write(mem.join(".hidden").join("ignored.md"), "skip\n").unwrap();
        let info = detect_existing_data(ModuleId::Memory, dir.path(), &store);
        assert!(info.detected);
        assert_eq!(info.count, 1);
    }

    #[test]
    fn detects_worktree_rows_and_iroh_hubs() {
        let dir = tempfile::tempdir().unwrap();
        let store = FlockStore::open_in_memory().unwrap();
        assert!(!detect_existing_data(ModuleId::Worktree, dir.path(), &store).detected);
        assert!(!detect_existing_data(ModuleId::Iroh, dir.path(), &store).detected);

        let wt = WorktreeRecord {
            id: "wt-1".into(),
            repo_root: "/tmp/repo".into(),
            name: "feat".into(),
            branch: "flock/feat".into(),
            base_ref: "main".into(),
            path: "/tmp/repo-wt".into(),
            cow_backend: flock_core::WorktreeCowBackend::FallbackCopy,
            artifacts: Vec::new(),
            room_id: None,
            goal_id: None,
            session_id: None,
            sparse_paths: Vec::new(),
            ttl_secs: None,
            created_at: 1,
            last_used_at: 1,
        };
        store.upsert_worktree(&wt).unwrap();
        let wt_info = detect_existing_data(ModuleId::Worktree, dir.path(), &store);
        assert!(wt_info.detected);
        assert_eq!(wt_info.count, 1);

        let hub = RemoteHubRecord {
            id: "hub-1".into(),
            remote_node_id: Some("node-1".into()),
            display_name: "Peer".into(),
            os: None,
            url: "iroh://deadbeef".into(),
            fallback_urls: Vec::new(),
            auth_token: "test-auth".into(),
            peer_prefix: "peer".into(),
            mode: flock_core::RemoteHubMode::default(),
            enabled: true,
            auto_sync_peers: true,
            exposed_remote_peers: None,
            last_seen_at: None,
            last_error: None,
            created_at: 1,
            updated_at: 1,
        };
        store.upsert_remote_hub(&hub).unwrap();
        let iroh_info = detect_existing_data(ModuleId::Iroh, dir.path(), &store);
        assert!(iroh_info.detected);
        assert_eq!(iroh_info.count, 1);
    }
}

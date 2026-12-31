//! Maps a remote checkout to a known local checkout without accessing the remote filesystem.
use crate::state::HubState;
use flock_core::local_workspace_dir;
use futures_util::{StreamExt, stream};
use std::{collections::BTreeMap, path::Path, sync::Arc};

fn normalize_git_remote(raw: &str) -> Option<String> {
    let raw = raw.trim();
    // Git also accepts SCP-style remotes. Parse them with the same URL rules as SSH URLs.
    let url = if raw.contains("://") {
        url::Url::parse(raw).ok()?
    } else {
        let (host, path) = raw.split_once(':')?;
        if host.contains('/') || !host.contains('@') && !host.contains('.') {
            return None;
        }
        url::Url::parse(&format!("ssh://{host}/{}", path.trim_start_matches('/'))).ok()?
    };
    if !matches!(url.scheme(), "http" | "https" | "ssh" | "git") {
        return None;
    }
    let host = url.host_str()?.to_ascii_lowercase();
    let path = url.path().trim_matches('/');
    // Keep the repository path case-sensitive and never transmit URL credentials or query data.
    let path = path.strip_suffix(".git").unwrap_or(path);
    if path.is_empty() {
        return None;
    }
    let authority = match url.port() {
        None | Some(22) if url.scheme() == "ssh" => host,
        None | Some(9418) if url.scheme() == "git" => host,
        None => host,
        Some(port) => format!("{host}:{port}"),
    };
    Some(format!("https://{authority}/{path}"))
}

pub(crate) async fn git_remote(cwd: &str) -> Option<String> {
    let cwd = local_workspace_dir(cwd)?;
    let mut cmd = tokio::process::Command::new("git");
    cmd.args(["-C", cwd, "config", "--local", "--get", "remote.origin.url"])
        .kill_on_drop(true);
    let out = tokio::time::timeout(std::time::Duration::from_secs(2), cmd.output())
        .await
        .ok()?
        .ok()?;
    out.status.success().then_some(())?;
    normalize_git_remote(std::str::from_utf8(&out.stdout).ok()?)
}

fn basename(path: &str) -> &str {
    path.trim_end_matches(['/', '\\'])
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or_default()
}

pub(crate) async fn resolve_inbound_workspace(
    state: &Arc<HubState>,
    peer_id: &str,
    path: Option<&str>,
    remote: Option<&str>,
) -> Option<String> {
    let path = path
        .map(str::trim)
        .filter(|p| !flock_core::is_scratch_workspace(p));
    let remote = match remote {
        Some(raw) => Some(normalize_git_remote(raw)?),
        None => None,
    };
    if let Some(local) = path.and_then(local_workspace_dir)
        && (remote.is_none() || git_remote(local).await == remote)
    {
        return Some(local.to_owned());
    }
    // Older hubs send only a path. Require an absolute path and corroborate its
    // last component with both the local directory and the origin repository name.
    let name = path.map(basename).unwrap_or_default();
    if remote.is_none() {
        let p = path?;
        if !(p.starts_with('/')
            || p.as_bytes()
                .get(1..3)
                .is_some_and(|b| b == b":\\" || b == b":/"))
            || matches!(name, "" | "." | "..")
        {
            return None;
        }
    }
    let mut candidates = state.store.workspace_candidates().ok()?;
    candidates.extend(
        state
            .list_known_workspaces_for_peer(peer_id, &[], 100)
            .await
            .into_iter()
            .filter_map(|v| v["workspace"].as_str().map(str::to_owned)),
    );
    candidates.sort();
    candidates.dedup();
    let mut matched = BTreeMap::new();
    let probes = stream::iter(
        candidates
            .into_iter()
            .filter(|cwd| remote.is_some() || basename(cwd).eq_ignore_ascii_case(name)),
    )
    .map(|cwd| async move {
        let local = local_workspace_dir(&cwd)?;
        if !Path::new(local).join(".git").exists() {
            return None;
        }
        let origin = git_remote(local).await?;
        Some((
            Path::new(local).canonicalize().ok()?,
            local.to_owned(),
            origin,
        ))
    })
    .buffer_unordered(4);
    tokio::pin!(probes);
    while let Some(result) = probes.next().await {
        let Some((canonical, cwd, origin)) = result else {
            continue;
        };
        let matches = match &remote {
            Some(repo) => repo == &origin,
            None => basename(&origin).eq_ignore_ascii_case(name),
        };
        if matches {
            matched.insert(canonical, cwd);
        }
    }
    if matched.len() == 1 {
        return matched.into_values().next();
    }
    let mut named = matched
        .into_values()
        .filter(|cwd| basename(cwd).eq_ignore_ascii_case(name));
    let only = named.next()?;
    named.next().is_none().then_some(only)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn legacy_paths_require_one_known_checkout_with_matching_origin_name() {
        let root = tempfile::tempdir().unwrap();
        let state = HubState::new(flock_store::FlockStore::open_in_memory().unwrap());
        let foreign = Some(r"C:\Users\cc\Desktop\stage2-demo");
        for index in 0..2 {
            let dir = root.path().join(index.to_string()).join("stage2-demo");
            std::fs::create_dir_all(&dir).unwrap();
            for args in [
                &["init", "--quiet"][..],
                &[
                    "remote",
                    "add",
                    "origin",
                    "ssh://git@example.org:22/tools/stage2-demo.git",
                ],
            ] {
                assert!(
                    std::process::Command::new("git")
                        .current_dir(&dir)
                        .args(args)
                        .status()
                        .unwrap()
                        .success()
                );
            }
            state
                .store
                .create_room(Some("Checkout"), &["chatgpt".into()], dir.to_str(), None)
                .unwrap();
            let resolved = resolve_inbound_workspace(&state, "chatgpt", foreign, None).await;
            assert_eq!(
                resolved.as_deref(),
                if index == 0 { dir.to_str() } else { None }
            );
        }
        assert_eq!(
            normalize_git_remote(
                "https://user:password@EXAMPLE.ORG/tools/stage2-demo.git/?token=secret"
            ),
            Some("https://example.org/tools/stage2-demo".into())
        );
    }
}

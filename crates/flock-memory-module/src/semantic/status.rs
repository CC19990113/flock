//! Common status snapshot. The CLI nests the settings, REST flattens them.
use super::*;

#[derive(Serialize)]
pub struct VaultStatus {
    pub running: bool,
    #[serde(flatten)]
    pub progress: VaultProgress,
}

#[derive(Serialize)]
pub struct RuntimeStatus {
    pub configured: bool,
    pub ready: bool,
    pub degraded: bool,
    pub degraded_reason: Option<String>,
    pub effective_provider: String,
    pub effective_model: String,
    pub has_api_key: bool,
    pub api_key_hint: Option<String>,
    pub download: embed::DownloadProgress,
    pub backfill_error: Option<String>,
    pub vault: VaultStatus,
    pub history: HistoryProgress,
}

/// Status checks never send a model query. In particular a paused model
/// should not load a large graph simply because the editor is open.
pub async fn runtime_status(
    home: &Path,
    store: VaultStore,
    manager: &embed::ModelManager,
    jobs: &BackfillJobs,
) -> Result<(EmbeddingConfig, RuntimeStatus), String> {
    // A cold graph load and a scan of both indexes can span a settings
    // update or a completed job. Never combine their different snapshots.
    for _ in 0..3 {
        let saved = Config::load(store.root())?;
        let before = jobs.status();
        let (config, mut status) = read_status(home, store.clone(), manager, saved.clone()).await?;
        let after = jobs.status();
        if before != after || Config::load(store.root())? != saved {
            continue;
        }
        status.vault.running = after.vault;
        status.history.running |= after.history;
        status.backfill_error = after.error;
        return Ok((config, status));
    }
    Err("Embedding settings or progress changed during the status check. Retry.".into())
}

async fn read_status(
    home: &Path,
    store: VaultStore,
    manager: &embed::ModelManager,
    saved: Option<Config>,
) -> Result<(EmbeddingConfig, RuntimeStatus), String> {
    let configured = saved.is_some();
    let config = saved.unwrap_or_default();
    let (has_api_key, api_key_hint) = embed::http::credential_status(home, &config).map_err(|e| e.to_string())?;
    let active = configured && config.enabled;
    let mut degraded_reason = None;
    let backend = if active {
        match EmbedProviderBackend::load(home, &config).await {
            Ok(backend) => {
                degraded_reason = backend.degraded_reason().map(str::to_owned);
                Some(backend)
            }
            Err(problem) => {degraded_reason = Some(problem); None}
        }
    } else { None };
    let (effective_provider, effective_model) = backend.as_ref().map_or_else(
        || ("none".to_owned(), String::new()),
        |b| (b.provider_name().to_owned(), b.model_id().to_owned()),
    );
    let snapshot = configured.then(|| config.clone());
    let progress = tokio::task::spawn_blocking(move || {
        progress_snapshot(&store, snapshot.as_ref(), backend.as_deref().map(|b| b as &dyn VectorBackend))
    }).await.map_err(|_| "could not read embedding progress")?;
    Ok((config, RuntimeStatus {
        configured,
        ready: active && degraded_reason.is_none(),
        degraded: degraded_reason.is_some(),
        degraded_reason,
        effective_provider, effective_model,
        has_api_key, api_key_hint,
        download: manager.progress(),
        backfill_error: None,
        vault: VaultStatus {running: false, progress: progress.vault},
        history: progress.history,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_retries_when_settings_change_during_progress_scan() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .max_blocking_threads(1)
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let home = tempfile::tempdir().unwrap();
            let store = VaultStore::from_home(home.path());
            let manager = embed::ModelManager::new(home.path());
            let jobs = BackfillJobs::default();
            let mut cfg = Config {
                history_workspaces: vec!["/previous".into()],
                ..Default::default()
            };
            embed::save_config(store.root(), &cfg).unwrap();
            // Prevent the first scan from completing until the new selection
            // has been published. Avoid timing assumptions about filesystem I/O.
            let (release, gate) = std::sync::mpsc::channel::<()>();
            let blocked = tokio::task::spawn_blocking(move || {
                gate.recv_timeout(Duration::from_secs(5)).unwrap();
            });
            let status = runtime_status(home.path(), store.clone(), &manager, &jobs);
            tokio::pin!(status);
            tokio::select! {
                biased;
                _ = &mut status => panic!("progress read bypassed the blocking pool"),
                _ = tokio::task::yield_now() => {}
            }
            cfg.enabled = false;
            cfg.history_workspaces = vec!["/current".into()];
            embed::save_config(store.root(), &cfg).unwrap();
            release.send(()).unwrap();
            blocked.await.unwrap();
            let (settings, status) = status.await.unwrap();
            assert_eq!(settings, cfg);
            assert_eq!(status.history.workspaces, cfg.history_workspaces);
            assert!(!status.ready);
            assert_eq!(status.effective_provider, "none");
        });
    }
}

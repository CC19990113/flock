//! A single backfill reservation per sidecar, shared by manual and periodic passes.
//! The cursor lives in SQLite, so restarting after failure resumes the same batch.
use super::*;
use crate::vault::MemoryState;
use std::sync::{Mutex, MutexGuard};
use tokio::sync::{Notify, oneshot};

#[derive(Clone, Default)]
pub struct BackfillJobs {
    status: Arc<Mutex<Control>>,
    changed: Arc<Notify>,
}

#[derive(Clone, Default, PartialEq, Eq)]
pub(crate) struct Status {
    pub vault: bool,
    pub history: bool,
    pub error: Option<String>,
    // Detect a pass that started and finished within a single status read.
    epoch: u64,
}

#[derive(Default)]
struct Control {
    progress: Status,
    cancel: Option<oneshot::Sender<()>>,
}

pub(crate) struct Reservation {
    jobs: BackfillJobs,
    cancel: Option<oneshot::Receiver<()>>,
}

impl Drop for Reservation {
    fn drop(&mut self) {
        let mut state = self.jobs.lock();
        state.progress.vault = false;
        state.progress.history = false;
        // A reconfiguration may have woken the worker while the previous
        // owner was still active. Recheck only after releasing the slot.
        if state.cancel.take().is_none() {
            self.jobs.changed.notify_one();
        }
    }
}

impl BackfillJobs {
    fn lock(&self) -> MutexGuard<'_, Control> {
        self.status.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(crate) fn status(&self) -> Status {
        self.lock().progress.clone()
    }

    pub(crate) fn wake(&self) {
        let mut state = self.lock();
        state.progress.epoch = state.progress.epoch.wrapping_add(1);
        state.progress.error = None;
        if let Some(cancel) = state.cancel.take() {
            let _ = cancel.send(());
        } else {
            self.changed.notify_one();
        }
    }

    pub(crate) fn reserve(&self, vault: bool, history: bool) -> Option<Reservation> {
        let mut state = self.lock();
        if state.progress.vault || state.progress.history || !(vault || history) {
            return None;
        }
        let (stop, cancel) = oneshot::channel();
        state.cancel = Some(stop);
        let epoch = state.progress.epoch.wrapping_add(1);
        state.progress = Status {vault, history, error: None, epoch};
        Some(Reservation {jobs: self.clone(), cancel: Some(cancel)})
    }
}

impl Reservation {
    pub(crate) async fn run(mut self, state: &MemoryState, cfg: Config) -> bool {
        let cancel = self.cancel.take().expect("a reservation runs once");
        let result = tokio::select! {
            biased;
            _ = cancel => return true,
            result = self.drain(state, cfg) => result,
        };
        if let Err(error) = result {
            let mut current = self.jobs.lock();
            if current.cancel.is_some() {
                tracing::warn!(%error, "Memory embedding pass deferred");
                current.progress.error = Some(error);
                return false;
            }
        }
        true
    }

    async fn drain(&self, state: &MemoryState, cfg: Config) -> Result<(), String> {
        let store = VaultStore::from_state(state);
        let backend = EmbedProviderBackend::load(&state.home, &cfg).await?;
        if let Some(reason) = backend.degraded_reason() {
            return Err(format!("Requested model unavailable: {reason}"));
        }
        let mut work = self.jobs.status();
        while work.vault || work.history {
            // Process at most one batch per layer per turn to avoid starving history.
            if work.vault {
                let pass = backfill_with_backend(store.clone(), false, backend.clone()).await?;
                work.vault = pass["pending"].as_u64().unwrap_or_default() > 0;
                if work.vault && pass["embedded"] == 0 {
                    return Err("Vault changed during backfill; retry pending notes".into());
                }
            }
            if work.history {
                let pass = backfill_with_backend(store.clone(), true, backend.clone()).await?;
                work.history = pass["more"] == true;
            }
            if work.vault || work.history {
                {
                    let mut state = self.jobs.lock();
                    state.progress.vault = work.vault;
                    state.progress.history = work.history;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }
        Ok(())
    }
}

pub(crate) async fn worker(state: Arc<MemoryState>) {
    let mut retry = 5;
    loop {
        let mut failed = false;
        if let Ok(Some(cfg)) = Config::load(&state.memory_dir)
            && cfg.enabled && cfg.background
            && let Some(job) = state.backfill.reserve(
                true,
                cfg.history_enabled() && state.sessiongraph_db.as_deref().is_some_and(Path::is_file),
            )
        {
            failed = !job.run(&state, cfg).await;
        }
        let delay = if failed {
            let delay = retry;
            retry = (retry * 2).min(300);
            delay
        } else {
            retry = 5;
            60
        };
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_secs(delay)) => {}
            _ = state.backfill.changed.notified() => {}
        }
    }
}

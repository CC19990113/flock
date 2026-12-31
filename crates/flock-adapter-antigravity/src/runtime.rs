//! [`AntigravityRuntimeAdapter`] implementing [`flock_core::HarnessRuntimeAdapter`].
//!
//! Owns all Antigravity runtime state:
//! - [`AntigravityRegistry`]: in-memory Language Server env endpoints (CSRF redacted, never
//!   written to disk) + live hook-reported session states (`SessionStart`/`PreInvocation`/`Stop`).
//! - [`AntigravityInbox`]: per-session `VecDeque<ChatMessage>` + `Notify` + waiter refcount +
//!   `try_drain_nonblocking` (for `Stop` hook fast drain) + `wait_for_messages` (shared by HTTP
//!   `GET /wait-inbox` and native MCP `flock_wait_inbox`).
//! - [`AntigravityTailManager`]: live `transcript.jsonl` tailer using the unified
//!   [`crate::transcript`] parser (supporting `("MODEL", "GENERIC")` tool results).
//! - Connect-JSON `product.v1.ConversationService` client (`list_conversations`,
//!   `get_conversation`, `create_conversation` resolving `projectId` from `cwd` via
//!   `$GEMINI_HOME/config/projects/*.json`, NEVER sending `model`).
//! - Reliable dual-mode `dispatch` respecting `DispatchPreference` (`AppFirst`/`AppOnly`/`CliOnly`)
//!   and NEVER falsely reporting `delivered: true` for an unlistened `Existing` session.

use crate::cli_stream::{AgyCliMode, DEFAULT_AGY_CLI_TIMEOUT, run_agy_cli};
use crate::layout::{
    ANTIGRAVITY_PEER_ID, AntigravityLayout, DaemonHubCandidate, validate_session_id,
};
use crate::routes::{
    AntigravityHookLsEnv, AntigravityHookPayload, AntigravityHookResponse,
    RegisterAntigravityEnvRequest, SidecarCommand, SidecarCommandResultRequest,
    SidecarNextCommandResponse, WaitInboxResponse,
};
use crate::summaries_db::{
    AntigravitySessionOrigin, SummaryCache, SummaryIndex, normalize_path_for_match,
    path_matches_or_contains, resolve_project_id_for_cwd,
};
use crate::transcript::{TranscriptEventKind, event_to_stream_deltas, parse_transcript_line};
use async_trait::async_trait;
use chrono::DateTime;
use flock_core::{
    AdapterCapabilities, AdapterDispatchOutcome, AdapterDispatchRequest, AdapterRoutingContext,
    ChatMessage, DispatchPreference, FlockError, HarnessKind, HarnessRuntimeAdapter, PeerProfile,
    Result, RunState, SessionFilter, SessionRef, SessionStrategy, WsUiEvent, now_unix_ms,
    now_unix_secs,
};
use flock_store::FlockStore;
use serde_json::{Value, json};
use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::{Duration, Instant};
use tokio::sync::{Mutex, Notify, RwLock, broadcast, mpsc, oneshot, watch};
use tokio::task::JoinSet;

const AGY_TAIL_POLL_INTERVAL: Duration = Duration::from_millis(350);
const AGY_TAIL_IDLE_TIMEOUT: Duration = Duration::from_secs(300);
const AGY_TAIL_MAX_DURATION: Duration = Duration::from_secs(600);
const AGY_TAIL_CHUNK_BYTES: usize = 1024 * 1024;
const AGY_TAIL_MAX_LINE_BYTES: usize = crate::transcript::MAX_LINE_BYTES;
const STALE_HOOK_LS_RECONCILE_GRACE_SECS: i64 = 15;
const DAEMON_DISCOVERY_COOLDOWN_MS: i64 = 15_000;
const DAEMON_DISCOVERY_MAX_CANDIDATES: usize = 8;
const DAEMON_PROBE_DISPATCH_TIMEOUT: Duration = Duration::from_millis(800);
const DAEMON_PROBE_STATUS_TIMEOUT: Duration = Duration::from_millis(500);
const DAEMON_PROBE_HOOK_TIMEOUT: Duration = Duration::from_millis(400);
const SIDECAR_RECONNECT_GRACE_MS: i64 = 10_000;
// After pickup the worker uses at most 15s + 3 x 5s HTTP + 250ms + 750ms backoff.
const SIDECAR_DISPATCH_TIMEOUT: Duration = Duration::from_secs(45);
pub use flock_core::antigravity::SIDECAR_DELIVERY_UNCERTAIN;

fn require_session_id(id: &str) -> Result<()> {
    if validate_session_id(id) {
        Ok(())
    } else {
        Err(FlockError::InvalidRequest(
            "Invalid Antigravity session ID".into(),
        ))
    }
}

/// Purely in-memory Language Server registration entry (never persisted or logged).
#[derive(Clone)]
pub struct AntigravityEnvEntry {
    pub conversation_id: String,
    pub ls_address: String,
    pub csrf_token: String,
    pub project_id: Option<String>,
    pub registered_at: i64,
}

impl fmt::Debug for AntigravityEnvEntry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AntigravityEnvEntry")
            .field("conversation_id", &self.conversation_id)
            .field("ls_address", &self.ls_address)
            .field("csrf_token", &"[REDACTED]")
            .field("project_id", &self.project_id)
            .field("registered_at", &self.registered_at)
            .finish()
    }
}

/// Live session state reported by Antigravity lifecycle hooks (`SessionStart`, `PreInvocation`, `Stop`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookSessionState {
    pub session_id: String,
    pub workspace_path: Option<String>,
    pub transcript_path: Option<PathBuf>,
    pub run_state: RunState,
    pub title: Option<String>,
    pub updated_at: i64,
    pub busy_since: Option<i64>,
    pub last_event: String,
}

/// In-memory registry holding Antigravity Language Server credentials AND hook-reported
/// live session states.
#[derive(Default)]
pub struct AntigravityRegistry {
    ls_entries: RwLock<HashMap<String, AntigravityEnvEntry>>,
    latest_ls_id: RwLock<Option<String>>,
    // Hook delivery always locks live_sessions before the inbox. Keep the
    // session guard through enqueue, Stop's drain, or LS reconciliation.
    live_sessions: RwLock<HashMap<String, HookSessionState>>,
    inbox: AntigravityInbox,
}

impl AntigravityRegistry {
    pub async fn register_ls(&self, req: RegisterAntigravityEnvRequest) {
        let entry = AntigravityEnvEntry {
            conversation_id: req.conversation_id.clone(),
            ls_address: req.ls_address,
            csrf_token: req.csrf_token,
            project_id: req.project_id,
            registered_at: now_unix_ms(),
        };
        let mut map = self.ls_entries.write().await;
        map.insert(req.conversation_id.clone(), entry);
        *self.latest_ls_id.write().await = Some(req.conversation_id);
    }

    pub async fn get_ls(&self, conversation_id: &str) -> Option<AntigravityEnvEntry> {
        self.ls_entries.read().await.get(conversation_id).cloned()
    }

    pub async fn any_ls_entry(&self) -> Option<AntigravityEnvEntry> {
        let latest = self.latest_ls_id.read().await.clone();
        let map = self.ls_entries.read().await;
        if let Some(id) = latest
            && let Some(entry) = map.get(&id)
        {
            return Some(entry.clone());
        }
        map.values().next().cloned()
    }

    pub async fn has_ls_entry(&self) -> bool {
        !self.ls_entries.read().await.is_empty()
    }

    pub async fn remove_ls(&self, conversation_id: &str) {
        let mut map = self.ls_entries.write().await;
        map.remove(conversation_id);
        let mut latest = self.latest_ls_id.write().await;
        if latest.as_deref() == Some(conversation_id) {
            *latest = map.keys().next().cloned();
        }
    }

    pub async fn upsert_live_session(
        &self,
        session_id: &str,
        workspace_path: Option<String>,
        transcript_path: Option<PathBuf>,
        run_state: RunState,
        title: Option<String>,
        event: &str,
    ) -> HookSessionState {
        let mut map = self.live_sessions.write().await;
        Self::upsert_locked(
            &mut map,
            session_id,
            workspace_path,
            transcript_path,
            run_state,
            title,
            event,
        )
    }

    fn upsert_locked(
        map: &mut HashMap<String, HookSessionState>,
        session_id: &str,
        workspace_path: Option<String>,
        transcript_path: Option<PathBuf>,
        run_state: RunState,
        title: Option<String>,
        event: &str,
    ) -> HookSessionState {
        let now = now_unix_secs();

        map.entry(session_id.to_string())
            .and_modify(|existing| {
                if workspace_path.is_some() {
                    existing.workspace_path = workspace_path.clone();
                }
                if transcript_path.is_some() {
                    existing.transcript_path = transcript_path.clone();
                }
                if title.is_some() {
                    existing.title = title.clone();
                }
                existing.run_state = run_state;
                if run_state == RunState::Busy {
                    if existing.busy_since.is_none() {
                        existing.busy_since = Some(now);
                    }
                } else {
                    existing.busy_since = None;
                }
                existing.updated_at = now;
                existing.last_event = event.to_string();
            })
            .or_insert_with(|| HookSessionState {
                session_id: session_id.to_string(),
                workspace_path,
                transcript_path,
                run_state,
                title,
                updated_at: now,
                busy_since: (run_state == RunState::Busy).then_some(now),
                last_event: event.to_string(),
            })
            .clone()
    }

    async fn enqueue_for_active_turn(&self, session_id: &str, messages: &[ChatMessage]) -> bool {
        let sessions = self.live_sessions.read().await;
        if !sessions
            .get(session_id)
            .is_some_and(|s| s.run_state == RunState::Busy)
        {
            return false;
        }
        self.inbox
            .push_messages(session_id, messages.to_vec())
            .await;
        true
    }

    async fn stop_hook_turn(
        &self,
        session_id: &str,
        workspace_path: Option<String>,
        transcript_path: Option<PathBuf>,
        fully_idle: bool,
        continuation_active: bool,
    ) -> Option<(HookSessionState, Vec<ChatMessage>)> {
        // An intermediate continuation can wait for the next Stop. A final
        // Stop must account for any messages accepted during that continuation.
        if continuation_active && !fully_idle {
            return None;
        }
        let mut sessions = self.live_sessions.write().await;
        let drained = self.inbox.try_drain_nonblocking(session_id).await;
        let (state, event) = if !drained.is_empty() {
            (RunState::Busy, "Stop:continue")
        } else if fully_idle {
            (RunState::Idle, "Stop")
        } else {
            return None;
        };
        let updated = Self::upsert_locked(
            &mut sessions,
            session_id,
            workspace_path,
            transcript_path,
            state,
            None,
            event,
        );
        Some((updated, drained))
    }

    /// Reconciles a hook-reported `Busy` session against live Language Server state.
    /// Returns `Some(updated_state)` when a stale `Busy` entry (e.g. missed `Stop` hook)
    /// is corrected back to the LS-reported state (`Idle` / `WaitingApproval`).
    pub async fn reconcile_with_ls(
        &self,
        session_id: &str,
        ls_state: RunState,
        ls_updated_at: i64,
    ) -> Option<HookSessionState> {
        if ls_state == RunState::Busy || ls_state == RunState::Offline {
            return None;
        }
        let now = now_unix_secs();
        let mut map = self.live_sessions.write().await;
        let existing = map.get_mut(session_id)?;
        if existing.run_state != RunState::Busy {
            return None;
        }
        let stale_enough = ls_updated_at >= existing.updated_at
            || now.saturating_sub(existing.updated_at) >= STALE_HOOK_LS_RECONCILE_GRACE_SECS;
        // LS has no channel to return a continuation. Leave accepted messages
        // for Stop or a waiter and allow reconciliation after consumption.
        if !stale_enough || self.inbox.pending_count(session_id).await != 0 {
            return None;
        }
        existing.run_state = ls_state;
        existing.busy_since = None;
        existing.updated_at = ls_updated_at.max(existing.updated_at);
        existing.last_event = "ls_reconciled".to_string();
        Some(existing.clone())
    }

    pub async fn busy_live_session_ids(&self) -> Vec<String> {
        self.live_sessions
            .read()
            .await
            .values()
            .filter(|s| s.run_state == RunState::Busy)
            .map(|s| s.session_id.clone())
            .collect()
    }

    pub async fn get_live_session(&self, session_id: &str) -> Option<HookSessionState> {
        self.live_sessions.read().await.get(session_id).cloned()
    }

    pub async fn all_live_sessions(&self) -> Vec<HookSessionState> {
        self.live_sessions.read().await.values().cloned().collect()
    }

    pub async fn has_live_sessions(&self) -> bool {
        !self.live_sessions.read().await.is_empty()
    }

    /// Returns `true` when `session_id` is currently inside an active hook-monitored turn
    /// (`RunState::Busy`), meaning its `Stop` hook is guaranteed to fire when the turn completes.
    pub async fn is_active_hook_turn(&self, session_id: &str) -> bool {
        self.live_sessions
            .read()
            .await
            .get(session_id)
            .is_some_and(|s| s.run_state == RunState::Busy)
    }
}

/// RAII guard that ensures `active_waiters` is ALWAYS decremented when `wait_for_messages`
/// returns or is cancelled/dropped mid-await (zero permanent waiter leak).
struct WaiterGuard {
    active_waiters: Arc<std::sync::Mutex<HashMap<String, usize>>>,
    session_id: String,
}

impl Drop for WaiterGuard {
    fn drop(&mut self) {
        let mut waiters = self
            .active_waiters
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(count) = waiters.get_mut(&self.session_id) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                waiters.remove(&self.session_id);
            }
        }
    }
}

/// Per-session inbox backing HTTP `GET /wait-inbox`, native MCP `flock_wait_inbox`, and
/// non-blocking `Stop` hook fast-drain.
#[derive(Default)]
pub struct AntigravityInbox {
    queues: Mutex<HashMap<String, VecDeque<ChatMessage>>>,
    notifiers: Mutex<HashMap<String, Arc<Notify>>>,
    active_waiters: Arc<std::sync::Mutex<HashMap<String, usize>>>,
}

impl AntigravityInbox {
    fn register_waiter(&self, session_id: &str) -> WaiterGuard {
        {
            let mut waiters = self
                .active_waiters
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            *waiters.entry(session_id.to_string()).or_insert(0) += 1;
        }
        WaiterGuard {
            active_waiters: Arc::clone(&self.active_waiters),
            session_id: session_id.to_string(),
        }
    }

    async fn notify_for(&self, session_id: &str) -> Arc<Notify> {
        let mut map = self.notifiers.lock().await;
        map.entry(session_id.to_string())
            .or_insert_with(|| Arc::new(Notify::new()))
            .clone()
    }

    pub async fn push_messages(&self, session_id: &str, messages: Vec<ChatMessage>) {
        if messages.is_empty() {
            return;
        }
        {
            let mut queues = self.queues.lock().await;
            let q = queues.entry(session_id.to_string()).or_default();
            for m in messages {
                q.push_back(m);
            }
        }
        let notify = self.notify_for(session_id).await;
        notify.notify_waiters();
    }

    pub async fn has_waiter(&self, session_id: &str) -> bool {
        self.active_waiters
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(session_id)
            .copied()
            .unwrap_or(0)
            > 0
    }

    pub async fn waiter_session_ids(&self) -> Vec<String> {
        self.active_waiters
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter(|&(_, v)| *v > 0)
            .map(|(k, _)| k.clone())
            .collect()
    }

    pub async fn pending_count(&self, session_id: &str) -> usize {
        self.queues
            .lock()
            .await
            .get(session_id)
            .map(VecDeque::len)
            .unwrap_or(0)
    }

    /// Removes specific message IDs from the in-memory inbox queue(s) once consumed via
    /// another channel (e.g. `flock_wait_inbox(room_id=...)`), preventing duplicate delivery on `Stop`.
    pub async fn remove_messages_by_id(&self, session_id: Option<&str>, message_ids: &[String]) {
        if message_ids.is_empty() {
            return;
        }
        let mut queues = self.queues.lock().await;
        match session_id.map(str::trim).filter(|s| !s.is_empty()) {
            Some(sid) => {
                if let Some(q) = queues.get_mut(sid) {
                    q.retain(|m| !message_ids.iter().any(|id| id == &m.id));
                }
            }
            None => {
                for q in queues.values_mut() {
                    q.retain(|m| !message_ids.iter().any(|id| id == &m.id));
                }
            }
        }
    }

    /// Immediately drains and returns all queued messages for `session_id` without waiting.
    /// Used by the synchronous `Stop` lifecycle hook (<200ms budget).
    pub async fn try_drain_nonblocking(&self, session_id: &str) -> Vec<ChatMessage> {
        let mut queues = self.queues.lock().await;
        queues
            .get_mut(session_id)
            .map(|q| q.drain(..).collect())
            .unwrap_or_default()
    }

    /// Long-polls until at least one message arrives for `session_id` or `timeout_secs` elapses.
    /// Shared by HTTP `GET /wait-inbox` and native MCP `flock_wait_inbox`.
    pub async fn wait_for_messages(
        &self,
        session_id: &str,
        timeout_secs: u64,
    ) -> WaitInboxResponse {
        self.wait_for_messages_with_hook(session_id, timeout_secs, || {})
            .await
    }

    /// Cancel-safe, lost-wakeup-free inbox waiter that runs `on_registered` *after* acquiring
    /// the RAII waiter guard and enabling `Notify::notified()`, before awaiting wakeups.
    pub(crate) async fn wait_for_messages_with_hook<F>(
        &self,
        session_id: &str,
        timeout_secs: u64,
        on_registered: F,
    ) -> WaitInboxResponse
    where
        F: FnOnce(),
    {
        let immediate = self.try_drain_nonblocking(session_id).await;
        if !immediate.is_empty() {
            return WaitInboxResponse {
                session_id: session_id.to_string(),
                messages: immediate,
                timed_out: false,
            };
        }

        let notify = self.notify_for(session_id).await;
        let _guard = self.register_waiter(session_id);
        let deadline = tokio::time::Instant::now() + Duration::from_secs(timeout_secs.max(1));
        let mut on_registered = Some(on_registered);

        loop {
            let notified = notify.notified();
            tokio::pin!(notified);
            // Register this future in `Notify`'s waiter list BEFORE re-checking the queue or
            // notifying the queue worker, eliminating the `notify_waiters()` lost-wakeup race.
            notified.as_mut().enable();

            if let Some(hook) = on_registered.take() {
                hook();
            }

            let messages = self.try_drain_nonblocking(session_id).await;
            if !messages.is_empty() {
                return WaitInboxResponse {
                    session_id: session_id.to_string(),
                    messages,
                    timed_out: false,
                };
            }

            if tokio::time::timeout_at(deadline, notified).await.is_err() {
                let messages = self.try_drain_nonblocking(session_id).await;
                let is_timed_out = messages.is_empty();
                return WaitInboxResponse {
                    session_id: session_id.to_string(),
                    messages,
                    timed_out: is_timed_out,
                };
            }
        }
    }
}

/// RAII guard tracking active long-pollers on the `flock-wake` plugin sidecar bridge.
struct SidecarPollerGuard {
    active_pollers: Arc<std::sync::Mutex<usize>>,
    last_seen_ms: Arc<AtomicI64>,
}

impl SidecarPollerGuard {
    fn acquire(active_pollers: Arc<std::sync::Mutex<usize>>, last_seen_ms: Arc<AtomicI64>) -> Self {
        {
            let mut count = active_pollers.lock().unwrap_or_else(|e| e.into_inner());
            *count += 1;
        }
        last_seen_ms.store(now_unix_ms(), Ordering::Release);
        Self {
            active_pollers,
            last_seen_ms,
        }
    }
}

impl Drop for SidecarPollerGuard {
    fn drop(&mut self) {
        let mut count = self
            .active_pollers
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        *count = count.saturating_sub(1);
        self.last_seen_ms.store(now_unix_ms(), Ordering::Release);
    }
}

#[derive(Default)]
struct SidecarQueue {
    pending: VecDeque<(SidecarCommand, oneshot::Sender<()>)>,
    inflight: HashMap<String, oneshot::Sender<SidecarCommandResultRequest>>,
}

// Remove pending commands on cancellation as well as timeout. Queue operations
// never hold the mutex across an await.
struct SidecarRegistration<'a> {
    bridge: &'a AntigravitySidecarBridge,
    id: &'a str,
}

impl Drop for SidecarRegistration<'_> {
    fn drop(&mut self) {
        let mut queue = self.bridge.queue();
        queue.inflight.remove(self.id);
        queue.pending.retain(|(cmd, _)| cmd.command_id != self.id);
    }
}

/// Long-poll command bridge between `flockd` and the Antigravity `flock-wake` plugin sidecar,
/// allowing Flock to wake idle existing Desktop conversations via `agentapi send-message`.
#[derive(Default)]
pub struct AntigravitySidecarBridge {
    queue: std::sync::Mutex<SidecarQueue>,
    notify: Notify,
    active_pollers: Arc<std::sync::Mutex<usize>>,
    last_seen_ms: Arc<AtomicI64>,
}

impl AntigravitySidecarBridge {
    fn queue(&self) -> std::sync::MutexGuard<'_, SidecarQueue> {
        self.queue.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn take_command(&self) -> Option<SidecarCommand> {
        let mut queue = self.queue();
        while let Some((cmd, pickup)) = queue.pending.pop_front() {
            if pickup.send(()).is_ok() {
                return Some(cmd);
            }
        }
        None
    }

    /// Returns `true` when the sidecar has an active long-poll connection or disconnected
    /// within the reconnect grace window.
    pub fn is_connected(&self) -> bool {
        let active = *self
            .active_pollers
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if active > 0 {
            return true;
        }
        let last = self.last_seen_ms.load(Ordering::Acquire);
        last > 0 && now_unix_ms().saturating_sub(last) <= SIDECAR_RECONNECT_GRACE_MS
    }

    /// Clears the reconnect grace timestamp when no pollers are active (useful for tests).
    pub fn disconnect(&self) {
        let active = *self
            .active_pollers
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if active == 0 {
            self.last_seen_ms.store(0, Ordering::Release);
        }
    }

    /// Cancel-safe, lost-wakeup-free long-poll for the next sidecar command.
    pub async fn poll_next_command<F>(
        &self,
        timeout_secs: u64,
        on_connected: F,
    ) -> SidecarNextCommandResponse
    where
        F: FnOnce(),
    {
        let _guard = SidecarPollerGuard::acquire(
            Arc::clone(&self.active_pollers),
            Arc::clone(&self.last_seen_ms),
        );
        let deadline = tokio::time::Instant::now() + Duration::from_secs(timeout_secs.max(1));
        let mut on_connected = Some(on_connected);

        loop {
            let notified = self.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();

            if let Some(hook) = on_connected.take() {
                hook();
            }

            if let Some(cmd) = self.take_command() {
                return SidecarNextCommandResponse {
                    command: Some(cmd),
                    timed_out: false,
                };
            }

            if tokio::time::timeout_at(deadline, notified).await.is_err() {
                let cmd = self.take_command();
                let timed_out = cmd.is_none();
                return SidecarNextCommandResponse {
                    command: cmd,
                    timed_out,
                };
            }
        }
    }

    /// Queueing and execution have separate deadlines so a late pickup still
    /// leaves the worker its entire execution and reporting budget.
    pub async fn send_message(
        &self,
        conversation_id: &str,
        prompt: &str,
        timeout: Duration,
    ) -> Result<()> {
        require_session_id(conversation_id)?;
        let command_id = format!("scmd-{}", uuid::Uuid::new_v4());
        let (tx, rx) = oneshot::channel();
        let (pickup, mut picked_up) = oneshot::channel();
        let _registration = SidecarRegistration {
            bridge: self,
            id: &command_id,
        };
        {
            let mut queue = self.queue();
            queue.inflight.insert(command_id.clone(), tx);
            queue.pending.push_back((
                SidecarCommand {
                    command_id: command_id.clone(),
                    kind: "send_message".to_string(),
                    conversation_id: conversation_id.to_string(),
                    prompt: prompt.to_string(),
                },
                pickup,
            ));
        }
        self.notify.notify_one();

        if !matches!(
            tokio::time::timeout(timeout, &mut picked_up).await,
            Ok(Ok(()))
        ) {
            // Serialize expiry with take_command. If pickup won the race the
            // prompt may already have been sent and we must await its result.
            let mut queue = self.queue();
            if let Some(pos) = queue
                .pending
                .iter()
                .position(|(c, _)| c.command_id == command_id)
            {
                queue.pending.remove(pos);
                return Err(FlockError::Internal(
                    "Sidecar command expired before pickup".into(),
                ));
            }
        }
        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(res)) if res.uncertain => {
                Err(FlockError::Internal(SIDECAR_DELIVERY_UNCERTAIN.into()))
            }
            Ok(Ok(res)) if res.ok => Ok(()),
            Ok(Ok(res)) => {
                let detail = res
                    .error
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .or_else(|| {
                        res.stderr
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                    })
                    .unwrap_or("agentapi send-message failed");
                Err(FlockError::Internal(detail.to_string()))
            }
            Ok(Err(_)) | Err(_) => Err(FlockError::Internal(SIDECAR_DELIVERY_UNCERTAIN.into())),
        }
    }

    /// A duplicate or late POST is acknowledged by HTTP but cannot complete a second send.
    pub async fn report_result(&self, res: SidecarCommandResultRequest) -> bool {
        self.queue()
            .inflight
            .remove(&res.command_id)
            .is_some_and(|tx| tx.send(res).is_ok())
    }
}

/// Near-real-time tailer for Antigravity `transcript.jsonl`, emitting `Thinking`, `ToolCall`,
/// `ToolResult` (including `("MODEL", "GENERIC")`), and `Text` deltas via the unified
/// Final assistant reply captured from an Antigravity GUI turn's `transcript.jsonl` on `Stop`.
///
/// Consumed by `flock-hub` as a fallback only when the agent did not already post a reply to the
/// room via `flock_send` during that turn.
pub use flock_core::antigravity::AntigravityTurnReply;

struct TailTurnState {
    peer_id: String,
    conversation_id: String,
    room_id: String,
    message_id: String,
    source_from_peer: String,
    source_hop_count: u32,
    dispatch_started_at: i64,
    path: PathBuf,
    cursor: TailCursor,
    stopped: bool,
    last_assistant_text: Option<String>,
    ui_tx: Option<broadcast::Sender<WsUiEvent>>,
}

struct ActiveTailEntry {
    stop_tx: watch::Sender<bool>,
    state: Arc<std::sync::Mutex<TailTurnState>>,
}

impl TailTurnState {
    // Serialize polls with Stop so the same bytes cannot be emitted twice. Stop drains
    // through the observed EOF, even if several 1 MiB chunks are still outstanding.
    fn process_tail_lines(&mut self, stopping: bool) -> bool {
        if self.stopped {
            return false;
        }
        self.stopped = stopping;
        self.cursor.read(&self.path, stopping, |seq, line| {
            let Some(event) = parse_transcript_line(line, seq, None) else {
                return;
            };
            if let TranscriptEventKind::PlannerResponse {
                content: Some(c), ..
            } = &event.kind
                && !c.trim().is_empty()
            {
                self.last_assistant_text = Some(c.trim().to_owned());
            }
            if let Some(tx) = &self.ui_tx {
                for delta in event_to_stream_deltas(
                    &event,
                    &self.peer_id,
                    &self.conversation_id,
                    Some(&self.room_id),
                    Some(&self.message_id),
                ) {
                    let _ = tx.send(WsUiEvent::StreamDelta(delta));
                }
            }
        })
    }
}

/// Manages per-conversation `transcript.jsonl` tailers using the unified
/// [`crate::transcript`] parser.
#[derive(Default)]
pub struct AntigravityTailManager {
    active: Mutex<HashMap<String, ActiveTailEntry>>,
}

impl AntigravityTailManager {
    #[allow(clippy::too_many_arguments)]
    pub async fn start_tail_at_path(
        &self,
        ui_tx: broadcast::Sender<WsUiEvent>,
        peer_id: String,
        conversation_id: String,
        room_id: String,
        message_id: String,
        path: PathBuf,
        from_start: bool,
    ) {
        self.start_tail_with_reply_tracking(
            Some(ui_tx),
            peer_id,
            conversation_id,
            room_id,
            message_id,
            String::new(),
            0,
            now_unix_ms(),
            path,
            from_start,
        )
        .await;
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn start_tail_with_reply_tracking(
        &self,
        ui_tx: Option<broadcast::Sender<WsUiEvent>>,
        peer_id: String,
        conversation_id: String,
        room_id: String,
        message_id: String,
        source_from_peer: String,
        source_hop_count: u32,
        dispatch_started_at: i64,
        path: PathBuf,
        from_start: bool,
    ) {
        let (tx, mut rx) = watch::channel(false);
        let initial_offset: u64 = if from_start {
            0
        } else {
            std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0)
        };
        let state = Arc::new(std::sync::Mutex::new(TailTurnState {
            peer_id,
            conversation_id: conversation_id.clone(),
            room_id,
            message_id,
            source_from_peer,
            source_hop_count,
            dispatch_started_at,
            path,
            cursor: TailCursor {
                offset: initial_offset,
                read_offset: initial_offset,
                ..Default::default()
            },
            stopped: false,
            last_assistant_text: None,
            ui_tx,
        }));
        {
            let mut map = self.active.lock().await;
            if let Some(prev) = map.insert(
                conversation_id.clone(),
                ActiveTailEntry {
                    stop_tx: tx,
                    state: Arc::clone(&state),
                },
            ) {
                let _ = prev.stop_tx.send(true);
            }
        }

        tokio::spawn(async move {
            let started_at = Instant::now();
            let mut last_activity = Instant::now();

            loop {
                if *rx.borrow() {
                    break;
                }
                if started_at.elapsed() >= AGY_TAIL_MAX_DURATION
                    || last_activity.elapsed() >= AGY_TAIL_IDLE_TIMEOUT
                {
                    break;
                }

                if state
                    .lock()
                    .is_ok_and(|mut turn| turn.process_tail_lines(false))
                {
                    last_activity = Instant::now();
                }

                tokio::select! {
                    changed = rx.changed() => {
                        if changed.is_err() || *rx.borrow() {
                            break;
                        }
                    }
                    _ = tokio::time::sleep(AGY_TAIL_POLL_INTERVAL) => {}
                }
            }
        });
    }

    /// Stops tailing `conversation_id`, synchronously flushes any newly appended complete
    /// transcript lines (eliminating poll-interval races with `Stop`), and returns the final
    /// assistant reply text if one was recorded for this Flock-dispatched turn.
    pub async fn stop_tail(&self, conversation_id: &str) -> Option<AntigravityTurnReply> {
        let entry = self.active.lock().await.remove(conversation_id)?;
        let _ = entry.stop_tx.send(true);
        let mut guard = entry.state.lock().ok()?;
        guard.process_tail_lines(true);
        let content = guard.last_assistant_text.as_deref()?.trim().to_string();
        if content.is_empty() {
            return None;
        }
        Some(AntigravityTurnReply {
            peer_id: guard.peer_id.clone(),
            session_id: guard.conversation_id.clone(),
            room_id: guard.room_id.clone(),
            reply_to: guard.message_id.clone(),
            source_from_peer: guard.source_from_peer.clone(),
            source_hop_count: guard.source_hop_count,
            dispatch_started_at: guard.dispatch_started_at,
            content,
        })
    }

    pub async fn is_tailing(&self, conversation_id: &str) -> bool {
        self.active.lock().await.contains_key(conversation_id)
    }
}

/// First-class Antigravity runtime adapter implementing [`HarnessRuntimeAdapter`].
pub struct AntigravityRuntimeAdapter {
    layout: AntigravityLayout,
    http_client: reqwest::Client,
    registry: AntigravityRegistry,
    sidecar: AntigravitySidecarBridge,
    tailer: AntigravityTailManager,
    store: Option<FlockStore>,
    ui_tx: Option<broadcast::Sender<WsUiEvent>>,
    turn_reply_tx: Option<mpsc::UnboundedSender<AntigravityTurnReply>>,
    queue_notify: Option<Arc<Notify>>,
    agy_bin_override: Option<PathBuf>,
    probe_system_agy: bool,
    cli_timeout: Duration,
    last_daemon_probe_ms: AtomicI64,
    summaries_cache: Arc<std::sync::Mutex<SummaryCache>>,
}

impl AntigravityRuntimeAdapter {
    /// Creates an adapter wired to the environment's Antigravity layout.
    pub fn new() -> Self {
        Self::with_layout(AntigravityLayout::from_env())
    }

    /// Creates an adapter pinned to an explicit [`AntigravityLayout`].
    pub fn with_layout(layout: AntigravityLayout) -> Self {
        // Antigravity LS always listens on loopback (`127.0.0.1` / `localhost`); bypass system
        // HTTP/SOCKS proxies (such as Clash/Mihomo) so local RPCs are never intercepted.
        let http_client = reqwest::Client::builder()
            .no_proxy()
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Self {
            layout,
            http_client,
            registry: AntigravityRegistry::default(),
            sidecar: AntigravitySidecarBridge::default(),
            tailer: AntigravityTailManager::default(),
            store: None,
            ui_tx: None,
            turn_reply_tx: None,
            queue_notify: None,
            agy_bin_override: None,
            probe_system_agy: true,
            cli_timeout: flock_core::resolve_cli_idle_timeout(DEFAULT_AGY_CLI_TIMEOUT),
            last_daemon_probe_ms: AtomicI64::new(0),
            summaries_cache: Arc::default(),
        }
    }

    pub fn with_store(mut self, store: FlockStore) -> Self {
        self.store = Some(store);
        self
    }

    pub fn with_ui_tx(mut self, ui_tx: broadcast::Sender<WsUiEvent>) -> Self {
        self.ui_tx = Some(ui_tx);
        self
    }

    pub fn with_turn_reply_tx(mut self, tx: mpsc::UnboundedSender<AntigravityTurnReply>) -> Self {
        self.turn_reply_tx = Some(tx);
        self
    }

    pub fn with_queue_notify(mut self, notify: Arc<Notify>) -> Self {
        self.queue_notify = Some(notify);
        self
    }

    pub fn with_http_client(mut self, client: reqwest::Client) -> Self {
        self.http_client = client;
        self
    }

    /// Pins a specific `agy` executable path (useful for deterministic CLI tests).
    pub fn with_agy_binary(mut self, path: PathBuf) -> Self {
        self.agy_bin_override = Some(path);
        self.probe_system_agy = false;
        self
    }

    /// Disables system `PATH` probing for `agy` (for hermetic App-only tests).
    pub fn without_system_agy_probe(mut self) -> Self {
        self.probe_system_agy = false;
        self
    }

    pub fn with_cli_timeout(mut self, timeout: Duration) -> Self {
        self.cli_timeout = timeout;
        self
    }

    pub fn layout(&self) -> &AntigravityLayout {
        &self.layout
    }

    pub fn registry(&self) -> &AntigravityRegistry {
        &self.registry
    }

    pub fn inbox(&self) -> &AntigravityInbox {
        &self.registry.inbox
    }

    pub fn sidecar(&self) -> &AntigravitySidecarBridge {
        &self.sidecar
    }

    /// Long-polls for the next command destined for the `flock-wake` plugin sidecar.
    pub async fn poll_sidecar_command(
        &self,
        timeout_secs: u64,
        agentapi_available: bool,
    ) -> SidecarNextCommandResponse {
        if !agentapi_available {
            return SidecarNextCommandResponse {
                command: None,
                timed_out: true,
            };
        }
        self.sidecar
            .poll_next_command(timeout_secs, || {
                self.notify_queue();
            })
            .await
    }

    /// Reports the completion status of a command executed by the `flock-wake` plugin sidecar.
    pub async fn report_sidecar_result(&self, res: SidecarCommandResultRequest) -> bool {
        self.sidecar.report_result(res).await
    }

    pub fn tailer(&self) -> &AntigravityTailManager {
        &self.tailer
    }

    /// Resolves the `agy` CLI executable if available.
    pub fn resolve_agy_binary(&self) -> Option<PathBuf> {
        if let Some(ref explicit) = self.agy_bin_override {
            return explicit.is_file().then(|| explicit.clone());
        }
        if !self.probe_system_agy {
            return None;
        }
        let path_env = std::env::var("PATH").ok();
        let extra = flock_core::paths::extra_cli_bin_dirs(&self.layout.home_dir);
        self.layout
            .find_agy_binary(path_env.as_deref(), &extra, true)
    }

    /// Registers an Antigravity Language Server endpoint in memory (never written to disk).
    pub async fn register_env(&self, req: RegisterAntigravityEnvRequest) -> Result<()> {
        require_session_id(&req.conversation_id)?;
        if req.ls_address.trim().is_empty() || req.csrf_token.trim().is_empty() {
            return Err(FlockError::InvalidRequest(
                "conversation_id, ls_address, and csrf_token are required".to_string(),
            ));
        }

        let conv_id = req.conversation_id.clone();
        self.registry.register_ls(req).await;

        let summary_ws = self
            .summary_index()
            .await
            .summaries
            .get(&conv_id)
            .and_then(|s| s.primary_workspace.clone());
        let session = SessionRef {
            peer_id: ANTIGRAVITY_PEER_ID.to_string(),
            session_id: conv_id.clone(),
            title: None,
            workspace_path: summary_ws,
            run_state: RunState::Idle,
            updated_at: now_unix_secs(),
            summary: None,
            stalled: false,
            busy_since: None,
        };
        self.persist_and_broadcast_session(&session);
        self.notify_queue();
        Ok(())
    }

    /// Shared inbox waiter invoked by BOTH HTTP `GET /wait-inbox` and native MCP `flock_wait_inbox`.
    pub async fn wait_inbox(
        &self,
        session_id: &str,
        timeout_secs: u64,
    ) -> Result<WaitInboxResponse> {
        require_session_id(session_id)?;
        let sid = session_id;

        // Ensure session is recorded as Idle in both live hook registry and store while waiting.
        let existing_store = self
            .store
            .as_ref()
            .and_then(|s| s.get_session(ANTIGRAVITY_PEER_ID, sid).ok().flatten());
        let existing_live = self.registry.get_live_session(sid).await;

        let live_needs_idle = existing_live
            .as_ref()
            .is_some_and(|live| live.run_state != RunState::Idle);
        let store_needs_idle = existing_store
            .as_ref()
            .is_none_or(|st| st.run_state != RunState::Idle);

        if live_needs_idle {
            self.registry
                .upsert_live_session(sid, None, None, RunState::Idle, None, "WaitInbox")
                .await;
        }

        if live_needs_idle || store_needs_idle {
            let sess = SessionRef {
                peer_id: ANTIGRAVITY_PEER_ID.to_string(),
                session_id: sid.to_string(),
                title: existing_live
                    .as_ref()
                    .and_then(|s| s.title.clone())
                    .or_else(|| existing_store.as_ref().and_then(|s| s.title.clone())),
                workspace_path: existing_live
                    .as_ref()
                    .and_then(|s| s.workspace_path.clone())
                    .or_else(|| {
                        existing_store
                            .as_ref()
                            .and_then(|s| s.workspace_path.clone())
                    }),
                run_state: RunState::Idle,
                updated_at: now_unix_secs(),
                summary: existing_store.and_then(|s| s.summary),
                stalled: false,
                busy_since: None,
            };
            self.persist_and_broadcast_session(&sess);
        }

        // Notify the delivery queue *after* the RAII waiter guard and `notified.enable()` are
        // registered, unconditionally on waiter attach (even when the session was already Idle).
        Ok(self
            .inbox()
            .wait_for_messages_with_hook(sid, timeout_secs.clamp(1, 3600), || {
                self.notify_queue();
            })
            .await)
    }

    fn compute_stalled_flag(
        &self,
        session_id: &str,
        run_state: RunState,
        updated_at: i64,
        busy_since: Option<i64>,
        transcript_override: Option<&Path>,
    ) -> (bool, Option<i64>) {
        if run_state != RunState::Busy {
            return (false, None);
        }
        let transcript_mtime = transcript_override
            .map(PathBuf::from)
            .or_else(|| self.layout.default_transcript_path(session_id))
            .and_then(|p| std::fs::metadata(p).ok())
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_secs() as i64);
        let last_activity = updated_at.max(transcript_mtime.unwrap_or(0));
        let threshold = flock_core::resolve_stalled_session_secs() as i64;
        let stalled = now_unix_secs().saturating_sub(last_activity) >= threshold;
        let since = busy_since.or(Some(updated_at));
        (stalled, since)
    }

    /// Reconciles all currently `Busy` Antigravity sessions against the live Language Server
    /// and updates `stalled` flags. Returns sessions whose `run_state`, `stalled`, or
    /// `busy_since` changed so the Hub can broadcast UI updates.
    pub async fn reconcile_busy_sessions(&self, peer: &PeerProfile) -> Vec<SessionRef> {
        let mut sids: std::collections::HashSet<String> = self
            .registry
            .busy_live_session_ids()
            .await
            .into_iter()
            .collect();
        if let Some(ref store) = self.store
            && let Ok(stored) = store.list_sessions(Some(&peer.id))
        {
            for s in stored {
                if s.run_state == RunState::Busy {
                    sids.insert(s.session_id);
                }
            }
        }
        if sids.is_empty() {
            return Vec::new();
        }
        let id_list: Vec<String> = sids.into_iter().collect();
        let Ok(refreshed) = self.refresh_session_states(peer, &id_list).await else {
            return Vec::new();
        };
        let mut changed = Vec::new();
        for sess in refreshed {
            let prev = self
                .store
                .as_ref()
                .and_then(|st| st.get_session(&peer.id, &sess.session_id).ok().flatten());
            let did_change = prev.as_ref().is_none_or(|p| {
                p.run_state != sess.run_state
                    || p.stalled != sess.stalled
                    || p.busy_since != sess.busy_since
            });
            if did_change {
                if let Some(ref store) = self.store {
                    let _ = store.upsert_session(&sess);
                }
                changed.push(sess);
            }
        }
        changed
    }

    /// Quick non-RPC check for whether any Antigravity session is currently recorded as `Busy`.
    pub async fn has_busy_sessions(&self, peer_id: &str) -> bool {
        if !self.registry.busy_live_session_ids().await.is_empty() {
            return true;
        }
        self.store
            .as_ref()
            .and_then(|st| st.list_sessions(Some(peer_id)).ok())
            .is_some_and(|list| list.iter().any(|s| s.run_state == RunState::Busy))
    }

    /// Processes Antigravity lifecycle hooks (`SessionStart`, `PreInvocation`, `Stop`) per
    /// the exact `hooks.json` contract.
    pub async fn handle_hook(
        &self,
        event: &str,
        payload: &AntigravityHookPayload,
        ls_env: Option<AntigravityHookLsEnv>,
    ) -> Result<AntigravityHookResponse> {
        let Some(conv_id) = payload.conversation_id.as_deref() else {
            return Ok(AntigravityHookResponse::empty());
        };
        require_session_id(conv_id)?;

        // Opportunistic in-memory LS registration if hook inherited ANTIGRAVITY_LS_ADDRESS/CSRF.
        let mut registered_from_hook = false;
        if let Some(env) = ls_env
            && !env.ls_address.trim().is_empty()
            && !env.csrf_token.trim().is_empty()
        {
            self.registry
                .register_ls(RegisterAntigravityEnvRequest {
                    conversation_id: conv_id.to_string(),
                    ls_address: env.ls_address,
                    csrf_token: env.csrf_token,
                    project_id: env.project_id,
                })
                .await;
            registered_from_hook = true;
        }
        // Antigravity command hooks do not receive ANTIGRAVITY_LS_ADDRESS/CSRF in process env;
        // opportunistically discover the live LS from `<app_data_dir>/daemon/hub_<port>.json`.
        if !registered_from_hook && !self.registry.has_ls_entry().await {
            let _ = self
                .discover_and_register_live_ls(false, DAEMON_PROBE_HOOK_TIMEOUT)
                .await;
        }

        let workspace_path = payload
            .cwd
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| {
                payload
                    .workspace_paths
                    .iter()
                    .map(String::as_str)
                    .map(str::trim)
                    .find(|s| !s.is_empty())
                    .map(str::to_string)
            });

        let transcript_path = payload
            .transcript_path
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from);

        let normalized_event = event.trim();
        match normalized_event {
            "SessionStart" | "session_start" => {
                let state = self
                    .registry
                    .upsert_live_session(
                        conv_id,
                        workspace_path,
                        transcript_path,
                        RunState::Idle,
                        None,
                        "SessionStart",
                    )
                    .await;
                self.persist_and_broadcast_session(&hook_state_to_session_ref(
                    ANTIGRAVITY_PEER_ID,
                    &state,
                ));
                self.notify_queue();
                Ok(AntigravityHookResponse::empty())
            }
            "PreInvocation" | "pre_invocation" => {
                let state = self
                    .registry
                    .upsert_live_session(
                        conv_id,
                        workspace_path,
                        transcript_path.clone(),
                        RunState::Busy,
                        None,
                        "PreInvocation",
                    )
                    .await;
                self.persist_and_broadcast_session(&hook_state_to_session_ref(
                    ANTIGRAVITY_PEER_ID,
                    &state,
                ));
                if payload.invocation_num == Some(0) {
                    let drained = self.inbox().try_drain_nonblocking(conv_id).await;
                    if !drained.is_empty() {
                        if let Some(last) = drained.last() {
                            self.maybe_start_tail(
                                ANTIGRAVITY_PEER_ID,
                                conv_id,
                                &last.room_id,
                                &last.id,
                                &last.from_peer,
                                last.hop_count,
                                now_unix_ms(),
                                transcript_path,
                                false,
                            )
                            .await;
                        }
                        return Ok(AntigravityHookResponse::inject_system_message(
                            format_hook_pre_invocation_notice(&drained),
                        ));
                    }
                }
                Ok(AntigravityHookResponse::empty())
            }
            "Stop" | "stop" => {
                let fully_idle = payload.fully_idle.unwrap_or(true);
                let continuation_active = payload.continuation_active.unwrap_or(false);

                let Some((state, drained)) = self
                    .registry
                    .stop_hook_turn(
                        conv_id,
                        workspace_path,
                        transcript_path.clone(),
                        fully_idle,
                        continuation_active,
                    )
                    .await
                else {
                    return Ok(AntigravityHookResponse::empty());
                };
                self.persist_and_broadcast_session(&hook_state_to_session_ref(
                    ANTIGRAVITY_PEER_ID,
                    &state,
                ));
                if let Some(reply) = self.tailer.stop_tail(conv_id).await {
                    self.emit_turn_reply(reply);
                }
                if let Some(last) = drained.last() {
                    self.maybe_start_tail(
                        ANTIGRAVITY_PEER_ID,
                        conv_id,
                        &last.room_id,
                        &last.id,
                        &last.from_peer,
                        last.hop_count,
                        now_unix_ms(),
                        transcript_path,
                        false,
                    )
                    .await;
                    return Ok(AntigravityHookResponse::continue_with_reason(
                        format_hook_continue_reason(&drained),
                    ));
                }
                self.notify_queue();

                Ok(AntigravityHookResponse::empty())
            }
            _ => Ok(AntigravityHookResponse::empty()),
        }
    }

    fn emit_turn_reply(&self, reply: AntigravityTurnReply) {
        if let Some(ref tx) = self.turn_reply_tx {
            let _ = tx.send(reply);
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn maybe_start_tail(
        &self,
        peer_id: &str,
        conversation_id: &str,
        room_id: &str,
        message_id: &str,
        source_from_peer: &str,
        source_hop_count: u32,
        dispatch_started_at: i64,
        explicit_transcript_path: Option<PathBuf>,
        from_start: bool,
    ) {
        if self.ui_tx.is_none() && self.turn_reply_tx.is_none() {
            return;
        }
        if !validate_session_id(conversation_id) {
            return;
        }
        let path = explicit_transcript_path
            .or_else(|| self.layout.locate_transcript(conversation_id))
            .or_else(|| self.layout.default_transcript_path(conversation_id));
        let Some(path) = path else {
            return;
        };
        self.tailer
            .start_tail_with_reply_tracking(
                self.ui_tx.clone(),
                peer_id.to_string(),
                conversation_id.to_string(),
                room_id.to_string(),
                message_id.to_string(),
                source_from_peer.to_string(),
                source_hop_count,
                dispatch_started_at,
                path,
                from_start,
            )
            .await;
    }

    fn persist_and_broadcast_session(&self, session: &SessionRef) {
        let mut effective = session.clone();
        if let Some(ref store) = self.store {
            let _ = store.upsert_session(session);
            if let Ok(Some(stored)) = store.get_session(&session.peer_id, &session.session_id) {
                effective = stored;
            }
        }
        if let Some(ref ui_tx) = self.ui_tx {
            let _ = ui_tx.send(WsUiEvent::SessionUpdated(effective));
        }
    }

    fn notify_queue(&self) {
        if let Some(ref notify) = self.queue_notify {
            notify.notify_one();
        }
    }

    async fn summary_index(&self) -> Arc<SummaryIndex> {
        let cache = self.summaries_cache.clone();
        let layout = self.layout.clone();
        tokio::task::spawn_blocking(move || {
            cache
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .load(&layout)
        })
        .await
        .unwrap_or_default()
    }

    /// Returns `true` when `session_id` belongs exclusively to the Desktop App/IDE (and NOT to
    /// `antigravity-cli`), meaning `agy --resume` cannot find or resume its trajectory.
    async fn is_app_only_session(&self, session_id: &str) -> bool {
        match self.summary_index().await.origin(session_id) {
            AntigravitySessionOrigin::CliResumable => return false,
            AntigravitySessionOrigin::AppOnly => return true,
            AntigravitySessionOrigin::Unknown => {}
        }
        if let Some(live) = self.registry.get_live_session(session_id).await
            && let Some(ref tp) = live.transcript_path
        {
            let norm = normalize_path_for_match(&tp.to_string_lossy());
            if norm.contains("/antigravity-cli/") {
                return false;
            }
            if norm.contains("/antigravity/") || norm.contains("/antigravity-ide/") {
                return true;
            }
        }
        false
    }

    fn new_session_title(&self, req: &AdapterDispatchRequest) -> String {
        let room = self
            .store
            .as_ref()
            .and_then(|store| store.get_room(&req.room_id).ok().flatten());
        flock_core::new_room_session_title(
            &req.strategy,
            &req.room_id,
            room.as_ref().map(|r| r.title.as_str()),
        )
    }

    async fn dispatch_via_cli(
        &self,
        req: &AdapterDispatchRequest,
        agy_bin: &Path,
        prompt: &str,
        model: Option<&str>,
    ) -> Result<AdapterDispatchOutcome> {
        let cwd = resolve_dispatch_cwd(req);
        let new_workspace = cwd.clone();
        let mode = if req.is_new_session {
            let project_id = cwd
                .as_deref()
                .and_then(|dir| resolve_project_id_for_cwd(&self.layout.projects_dir(), dir));
            AgyCliMode::New { cwd, project_id }
        } else {
            AgyCliMode::Resume {
                session_id: req.session_key.clone(),
                cwd,
            }
        };

        let effective_timeout = req
            .timeout_secs
            .map(Duration::from_secs)
            .unwrap_or(self.cli_timeout);
        let first_msg = req.messages.first();
        let outcome = run_agy_cli(
            agy_bin,
            &mode,
            prompt,
            &req.peer.id,
            &req.session_key,
            Some(req.room_id.clone()),
            first_msg.map(|m| m.id.clone()),
            self.ui_tx.as_ref(),
            effective_timeout,
            req.peer.permissions.skip_permissions,
            model,
        )
        .await?;

        let actual_session_id = outcome
            .conversation_id
            .clone()
            .unwrap_or_else(|| req.session_key.clone());

        if req.is_new_session && outcome.conversation_id.is_some() {
            self.persist_and_broadcast_session(&SessionRef {
                peer_id: req.peer.id.clone(),
                session_id: actual_session_id.clone(),
                title: Some(self.new_session_title(req)),
                workspace_path: new_workspace,
                run_state: RunState::Idle,
                updated_at: now_unix_secs(),
                summary: None,
                stalled: false,
                busy_since: None,
            });
        }

        Ok(AdapterDispatchOutcome {
            actual_session_id,
            channel: "cli".to_string(),
            delivered: true,
            defer_reason: None,
            direct_reply: outcome.reply_text,
            token_usage: outcome.usage.as_ref().and_then(flock_core::TokenUsage::from_provider_json),
        })
    }

    /// Discovers a live Antigravity Language Server from `<app_data_dir>/daemon/hub_*.json`
    /// via a read-only Connect-JSON `ListConversations(pageSize=1)` probe, registers it in memory
    /// (never written back to disk), and returns the entry.
    pub async fn discover_and_register_live_ls(
        &self,
        force: bool,
        probe_timeout: Duration,
    ) -> Option<AntigravityEnvEntry> {
        let now = now_unix_ms();
        if !force {
            let prev = self.last_daemon_probe_ms.load(Ordering::Relaxed);
            if prev > 0 && now.saturating_sub(prev) < DAEMON_DISCOVERY_COOLDOWN_MS {
                return None;
            }
        }
        self.last_daemon_probe_ms.store(now, Ordering::Relaxed);

        let mut candidates = self.layout.discover_daemon_hub_candidates();
        if candidates.is_empty() {
            return None;
        }
        candidates.truncate(DAEMON_DISCOVERY_MAX_CANDIDATES);

        // Fast path: probe the newest primary hub file first (usually 2-5ms when Antigravity is running).
        let first = candidates.remove(0);
        if let Some(entry) =
            probe_daemon_hub_candidate(&self.http_client, &first, probe_timeout).await
        {
            self.register_discovered_ls(&entry).await;
            return Some(entry);
        }

        if candidates.is_empty() {
            return None;
        }

        // Parallel fallback for remaining candidates so dead loopback ports on Windows
        // (which can take ~1-2s each for WSAECONNREFUSED) never multiply latency sequentially.
        let mut join_set = JoinSet::new();
        for cand in candidates {
            let client = self.http_client.clone();
            join_set.spawn(async move {
                probe_daemon_hub_candidate(&client, &cand, probe_timeout).await
            });
        }
        while let Some(res) = join_set.join_next().await {
            if let Ok(Some(entry)) = res {
                join_set.abort_all();
                self.register_discovered_ls(&entry).await;
                return Some(entry);
            }
        }
        None
    }

    async fn register_discovered_ls(&self, entry: &AntigravityEnvEntry) {
        self.registry
            .register_ls(RegisterAntigravityEnvRequest {
                conversation_id: entry.conversation_id.clone(),
                ls_address: entry.ls_address.clone(),
                csrf_token: entry.csrf_token.clone(),
                project_id: entry.project_id.clone(),
            })
            .await;
    }

    async fn resolve_or_discover_ls_entry(
        &self,
        force_probe: bool,
        probe_timeout: Duration,
    ) -> Option<AntigravityEnvEntry> {
        if let Some(entry) = self.registry.any_ls_entry().await {
            return Some(entry);
        }
        self.discover_and_register_live_ls(force_probe, probe_timeout)
            .await
    }

    async fn resolve_non_scratch_session_workspace(
        &self,
        peer_id: &str,
        session_id: &str,
    ) -> Option<String> {
        let filter_ws = |raw: Option<String>| -> Option<String> {
            let s = raw?;
            let t = s.trim();
            if flock_core::local_workspace_dir(t).is_none() {
                None
            } else {
                Some(t.to_string())
            }
        };
        if let Some(live) = self.registry.get_live_session(session_id).await
            && let Some(ws) = filter_ws(live.workspace_path)
        {
            return Some(ws);
        }
        if let Some(ref store) = self.store
            && let Ok(Some(stored)) = store.get_session(peer_id, session_id)
            && let Some(ws) = filter_ws(stored.workspace_path)
        {
            return Some(ws);
        }
        let summaries = &self.summary_index().await.summaries;
        summaries
            .get(session_id)
            .and_then(|s| filter_ws(s.primary_workspace.clone()))
    }

    async fn try_dispatch_app_new_conversation(
        &self,
        req: &AdapterDispatchRequest,
        prompt: &str,
    ) -> Result<Option<AdapterDispatchOutcome>> {
        let Some(entry) = self
            .resolve_or_discover_ls_entry(true, DAEMON_PROBE_DISPATCH_TIMEOUT)
            .await
        else {
            return Ok(None);
        };
        let mut cwd = resolve_dispatch_cwd(req);
        if cwd.is_none() && !req.is_new_session {
            cwd = self
                .resolve_non_scratch_session_workspace(&req.peer.id, &req.session_key)
                .await;
        }
        let resolved_project_id = cwd
            .as_deref()
            .and_then(|dir| resolve_project_id_for_cwd(&self.layout.projects_dir(), dir));

        let title = self.new_session_title(req);

        let conv_id = match create_conversation(
            &self.http_client,
            &entry,
            resolved_project_id.as_deref(),
            Some(&title),
            prompt,
        )
        .await
        {
            Ok(id) => id,
            Err(first_err) => {
                // Self-heal when Antigravity Desktop restarted on a new random LS port:
                // evict the stale in-memory entry and re-discover from daemon `hub_*.json`.
                self.registry.remove_ls(&entry.conversation_id).await;
                match self
                    .discover_and_register_live_ls(true, DAEMON_PROBE_DISPATCH_TIMEOUT)
                    .await
                {
                    Some(refreshed)
                        if refreshed.ls_address != entry.ls_address
                            || refreshed.csrf_token != entry.csrf_token =>
                    {
                        create_conversation(
                            &self.http_client,
                            &refreshed,
                            resolved_project_id.as_deref(),
                            Some(&title),
                            prompt,
                        )
                        .await?
                    }
                    Some(_) => {
                        // Same LS endpoint is alive; surface the real CreateConversation error.
                        return Err(first_err);
                    }
                    None => {
                        // Cached LS died and no live daemon hub remains -> allow `agy` CLI fallback.
                        tracing::debug!(
                            error = %first_err,
                            ls_address = %entry.ls_address,
                            "evicted dead Antigravity LS entry; no live daemon hub discovered"
                        );
                        return Ok(None);
                    }
                }
            }
        };

        if let Some(last) = req.messages.last() {
            self.maybe_start_tail(
                &req.peer.id,
                &conv_id,
                &req.room_id,
                &last.id,
                &last.from_peer,
                last.hop_count,
                now_unix_ms(),
                None,
                true,
            )
            .await;
        }

        Ok(Some(AdapterDispatchOutcome {
            actual_session_id: conv_id,
            channel: "app_ls".to_string(),
            delivered: true,
            defer_reason: None,
            direct_reply: None,
            token_usage: None,
        }))
    }
}

impl Default for AntigravityRuntimeAdapter {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl HarnessRuntimeAdapter for AntigravityRuntimeAdapter {
    fn kind(&self) -> HarnessKind {
        HarnessKind::Antigravity
    }

    fn capabilities(&self) -> AdapterCapabilities {
        AdapterCapabilities {
            supports_gui: true,
            supports_cli: true,
            supports_live_stream: true,
            supports_hooks: true,
            supports_native_wait_inbox: true,
            supports_pull_inbox: true,
        }
    }

    async fn is_online(&self, peer: &PeerProfile) -> bool {
        if peer.permissions.dispatch_preference == DispatchPreference::CliOnly {
            return self.resolve_agy_binary().is_some();
        }
        let has_ls = self.registry.has_ls_entry().await
            || self
                .discover_and_register_live_ls(false, DAEMON_PROBE_STATUS_TIMEOUT)
                .await
                .is_some();
        let app_live = has_ls
            || self.registry.has_live_sessions().await
            || !self.inbox().waiter_session_ids().await.is_empty()
            || self.sidecar.is_connected();
        let cli_ready = self.resolve_agy_binary().is_some();

        match peer.permissions.dispatch_preference {
            DispatchPreference::AppOnly => app_live,
            DispatchPreference::CliOnly => cli_ready,
            DispatchPreference::AppFirst => app_live || cli_ready,
        }
    }

    async fn can_push_inbound(&self, _peer: &PeerProfile) -> bool {
        // Antigravity supports active inbound push via GUI hooks/LS or `agy` CLI (never degrades to passive Pull-Inbox when temporarily offline).
        true
    }

    async fn list_sessions(
        &self,
        peer: &PeerProfile,
        filter: &SessionFilter,
    ) -> Result<Vec<SessionRef>> {
        let mut by_id: HashMap<String, SessionRef> = HashMap::new();

        // 4. Lowest priority: store fallback
        if let Some(ref store) = self.store
            && let Ok(stored) = store.list_sessions(Some(&peer.id))
        {
            for mut s in stored {
                s.peer_id = peer.id.clone();
                by_id.insert(s.session_id.clone(), s);
            }
        }

        // 3. Read-only `conversation_summaries.db` across all 3 `<app_data_dir>` roots (stamp-cached off-runtime)
        let summaries = &self.summary_index().await.summaries;
        for summary in summaries.values() {
            if summary.killed {
                continue;
            }
            let summary_ref = SessionRef {
                peer_id: peer.id.clone(),
                session_id: summary.conversation_id.clone(),
                title: summary.title.clone(),
                workspace_path: summary.primary_workspace.clone(),
                run_state: summary.run_state,
                updated_at: summary.last_modified_secs(),
                summary: summary.preview.clone(),
                stalled: false,
                busy_since: None,
            };
            merge_session_entry(&mut by_id, summary_ref, false);
        }

        // 2. Live Connect-JSON `ListConversations` when LS is registered or auto-discovered
        let mut ls_seen_ids = std::collections::HashSet::new();
        let active_ls_entry = self
            .resolve_or_discover_ls_entry(false, DAEMON_PROBE_STATUS_TIMEOUT)
            .await;
        if let Some(ref entry) = active_ls_entry {
            let ls_result = match list_conversations(&self.http_client, entry, &peer.id).await {
                Ok(sessions) => Ok(sessions),
                Err(err) => {
                    self.registry.remove_ls(&entry.conversation_id).await;
                    if let Some(refreshed) = self
                        .discover_and_register_live_ls(false, DAEMON_PROBE_STATUS_TIMEOUT)
                        .await
                    {
                        if refreshed.ls_address != entry.ls_address
                            || refreshed.csrf_token != entry.csrf_token
                        {
                            list_conversations(&self.http_client, &refreshed, &peer.id).await
                        } else {
                            Err(err)
                        }
                    } else {
                        Err(err)
                    }
                }
            };
            if let Ok(ls_sessions) = ls_result {
                for mut s in ls_sessions {
                    ls_seen_ids.insert(s.session_id.clone());
                    if let Some(reconciled) = self
                        .registry
                        .reconcile_with_ls(&s.session_id, s.run_state, s.updated_at)
                        .await
                    {
                        self.tailer.stop_tail(&s.session_id).await;
                        let rec_ref = hook_state_to_session_ref(&peer.id, &reconciled);
                        if let Some(ref store) = self.store {
                            let _ = store.upsert_session(&rec_ref);
                        }
                    }
                    // Enrich LS response with workspace_path / title from summaries_db if missing.
                    if let Some(sum) = summaries.get(&s.session_id) {
                        if s.workspace_path.is_none() {
                            s.workspace_path = sum.primary_workspace.clone();
                        }
                        if s.title.is_none() {
                            s.title = sum.title.clone();
                        }
                    }
                    merge_session_entry(&mut by_id, s, true);
                }
            }
        }

        // Also reconcile any live `Busy` sessions that weren't in the first LS page.
        if let Some(ref entry) = active_ls_entry {
            for live_id in self.registry.busy_live_session_ids().await {
                if ls_seen_ids.contains(&live_id) {
                    continue;
                }
                if let Ok(conv) =
                    get_conversation(&self.http_client, entry, &live_id, &peer.id).await
                {
                    if let Some(reconciled) = self
                        .registry
                        .reconcile_with_ls(&conv.session_id, conv.run_state, conv.updated_at)
                        .await
                    {
                        self.tailer.stop_tail(&conv.session_id).await;
                        let rec_ref = hook_state_to_session_ref(&peer.id, &reconciled);
                        if let Some(ref store) = self.store {
                            let _ = store.upsert_session(&rec_ref);
                        }
                    }
                    merge_session_entry(&mut by_id, conv, true);
                }
            }
        }

        // 1. Highest priority: live hook sessions and active wait-inbox waiters
        for live in self.registry.all_live_sessions().await {
            let mut s = hook_state_to_session_ref(&peer.id, &live);
            let (stalled, busy_since) = self.compute_stalled_flag(
                &live.session_id,
                live.run_state,
                live.updated_at,
                live.busy_since,
                live.transcript_path.as_deref(),
            );
            s.stalled = stalled;
            s.busy_since = busy_since;
            if let Some(sum) = summaries.get(&s.session_id) {
                if s.title.is_none() {
                    s.title = sum.title.clone();
                }
                if s.workspace_path.is_none() {
                    s.workspace_path = sum.primary_workspace.clone();
                }
                if s.summary.is_none() {
                    s.summary = sum.preview.clone();
                }
            }
            merge_session_entry(&mut by_id, s, true);
        }

        for waiter_id in self.inbox().waiter_session_ids().await {
            let now = now_unix_secs();
            let sum = summaries.get(&waiter_id);
            let waiter_ref = SessionRef {
                peer_id: peer.id.clone(),
                session_id: waiter_id.clone(),
                title: sum.and_then(|s| s.title.clone()),
                workspace_path: sum.and_then(|s| s.primary_workspace.clone()),
                run_state: RunState::Idle,
                updated_at: now,
                summary: sum.and_then(|s| s.preview.clone()),
                stalled: false,
                busy_since: None,
            };
            merge_session_entry(&mut by_id, waiter_ref, true);
        }

        // Compute stalled flag for any remaining `Busy` sessions from LS / store.
        let mut sessions: Vec<SessionRef> = by_id
            .into_values()
            .map(|mut s| {
                if s.run_state == RunState::Busy {
                    let (stalled, busy_since) = self.compute_stalled_flag(
                        &s.session_id,
                        s.run_state,
                        s.updated_at,
                        s.busy_since,
                        None,
                    );
                    s.stalled = stalled;
                    s.busy_since = busy_since;
                } else {
                    s.stalled = false;
                    s.busy_since = None;
                }
                s
            })
            .collect();
        apply_session_filter(&mut sessions, filter);
        Ok(sessions)
    }

    async fn resolve_auto_session(
        &self,
        peer: &PeerProfile,
        ctx: &AdapterRoutingContext,
    ) -> Result<Option<String>> {
        // The Hub resolves room and reply affinity before consulting the adapter.
        if peer.permissions.allow_new_session || !peer.permissions.allow_reuse_session {
            return Ok(None);
        }
        let available = |sid: &str| {
            self.store.as_ref().is_none_or(|store| {
                store
                    .other_active_rooms_for_session(&ctx.room_id, &peer.id, sid)
                    .is_ok_and(|rooms| rooms.is_empty())
            })
        };
        let mut waiters = self.inbox().waiter_session_ids().await;
        waiters.retain(|sid| available(sid));
        let mut live_sessions = self.registry.all_live_sessions().await;
        live_sessions.retain(|s| available(&s.session_id));

        // 1. Prefer an active wait-inbox / flock_wait_inbox waiter (matching workspace first).
        if !waiters.is_empty() {
            if let Some(ref target_ws) = ctx.caller_workspace {
                let summaries = &self.summary_index().await.summaries;
                if let Some(matched) = waiters.iter().find(|sid| {
                    let live_ws = live_sessions
                        .iter()
                        .find(|l| l.session_id == **sid)
                        .and_then(|l| l.workspace_path.as_deref());
                    let sum_ws = summaries
                        .get(*sid)
                        .and_then(|s| s.primary_workspace.as_deref());
                    live_ws
                        .or(sum_ws)
                        .is_some_and(|w| workspace_matches(w, target_ws))
                }) {
                    return Ok(Some(matched.clone()));
                }
            }
            return Ok(waiters.into_iter().next());
        }

        // 2. Prefer a live hook-reported session in the caller's workspace.
        if let Some(ref target_ws) = ctx.caller_workspace {
            let mut matching = live_sessions.iter().filter(|l| {
                l.workspace_path
                    .as_deref()
                    .is_some_and(|w| workspace_matches(w, target_ws))
            });
            let first = matching.next();
            let idle = live_sessions.iter().find(|l| {
                l.run_state == RunState::Idle
                    && l.workspace_path
                        .as_deref()
                        .is_some_and(|w| workspace_matches(w, target_ws))
            });
            if let Some(m) = idle.or(first) {
                return Ok(Some(m.session_id.clone()));
            }
        }

        if let Some(idle) = live_sessions.iter().find(|l| l.run_state == RunState::Idle) {
            return Ok(Some(idle.session_id.clone()));
        }

        // 3. Fall back to registered LS conversation ID.
        if let Some(entry) = self.registry.any_ls_entry().await
            && available(&entry.conversation_id)
        {
            return Ok(Some(entry.conversation_id));
        }

        Ok(None)
    }

    async fn refresh_session_states(
        &self,
        peer: &PeerProfile,
        session_ids: &[String],
    ) -> Result<Vec<SessionRef>> {
        let summaries = &self.summary_index().await.summaries;
        let ls_entry = self
            .resolve_or_discover_ls_entry(false, DAEMON_PROBE_STATUS_TIMEOUT)
            .await;
        let mut refreshed = Vec::new();

        for sid in session_ids {
            if let Some(live) = self.registry.get_live_session(sid).await {
                if live.run_state == RunState::Busy
                    && let Some(ref entry) = ls_entry
                    && let Ok(mut conv) =
                        get_conversation(&self.http_client, entry, sid, &peer.id).await
                    && let Some(reconciled) = self
                        .registry
                        .reconcile_with_ls(sid, conv.run_state, conv.updated_at)
                        .await
                {
                    self.tailer.stop_tail(sid).await;
                    conv.run_state = reconciled.run_state;
                    conv.stalled = false;
                    conv.busy_since = None;
                    conv.updated_at = reconciled.updated_at;
                    if let Some(sum) = summaries.get(sid) {
                        if conv.workspace_path.is_none() {
                            conv.workspace_path = sum.primary_workspace.clone();
                        }
                        if conv.title.is_none() {
                            conv.title = sum.title.clone();
                        }
                    }
                    refreshed.push(conv);
                    continue;
                }
                let mut s = hook_state_to_session_ref(&peer.id, &live);
                let (stalled, busy_since) = self.compute_stalled_flag(
                    sid,
                    live.run_state,
                    live.updated_at,
                    live.busy_since,
                    live.transcript_path.as_deref(),
                );
                s.stalled = stalled;
                s.busy_since = busy_since;
                if let Some(sum) = summaries.get(sid) {
                    if s.title.is_none() {
                        s.title = sum.title.clone();
                    }
                    if s.workspace_path.is_none() {
                        s.workspace_path = sum.primary_workspace.clone();
                    }
                }
                refreshed.push(s);
                continue;
            }

            let mut ls_not_found = false;
            if let Some(ref entry) = ls_entry {
                match get_conversation(&self.http_client, entry, sid, &peer.id).await {
                    Ok(mut conv) => {
                        let (stalled, busy_since) = self.compute_stalled_flag(
                            sid,
                            conv.run_state,
                            conv.updated_at,
                            conv.busy_since,
                            None,
                        );
                        conv.stalled = stalled;
                        conv.busy_since = busy_since;
                        if let Some(sum) = summaries.get(sid) {
                            if conv.workspace_path.is_none() {
                                conv.workspace_path = sum.primary_workspace.clone();
                            }
                            if conv.title.is_none() {
                                conv.title = sum.title.clone();
                            }
                        }
                        refreshed.push(conv);
                        continue;
                    }
                    Err(err) => {
                        if err.to_string().contains("returned HTTP 404") {
                            ls_not_found = true;
                        }
                    }
                }
            }

            if let Some(sum) = summaries.get(sid) {
                let (stalled, busy_since) = self.compute_stalled_flag(
                    sid,
                    sum.run_state,
                    sum.last_modified_secs(),
                    None,
                    None,
                );
                refreshed.push(SessionRef {
                    peer_id: peer.id.clone(),
                    session_id: sum.conversation_id.clone(),
                    title: sum.title.clone(),
                    workspace_path: sum.primary_workspace.clone(),
                    run_state: sum.run_state,
                    updated_at: sum.last_modified_secs(),
                    summary: sum.preview.clone(),
                    stalled,
                    busy_since,
                });
            } else if ls_not_found
                && let Some(stored) = self
                    .store
                    .as_ref()
                    .and_then(|st| st.get_session(&peer.id, sid).ok().flatten())
                && stored.run_state == RunState::Busy
                && now_unix_secs().saturating_sub(stored.updated_at)
                    >= STALE_HOOK_LS_RECONCILE_GRACE_SECS
            {
                refreshed.push(SessionRef {
                    peer_id: peer.id.clone(),
                    session_id: stored.session_id,
                    title: stored.title,
                    workspace_path: stored.workspace_path,
                    run_state: RunState::Idle,
                    updated_at: stored.updated_at,
                    summary: stored.summary,
                    stalled: false,
                    busy_since: None,
                });
            }
        }

        Ok(refreshed)
    }

    async fn is_session_idle(&self, peer: &PeerProfile, session_key: &str) -> Result<bool> {
        if self.inbox().has_waiter(session_key).await {
            return Ok(true);
        }
        // Desktop App-only sessions cannot be resumed via `agy --resume`; park deliveries in
        // `WaitingIdle` unless `flock_wait_inbox` or the `flock-wake` sidecar is active.
        if peer.permissions.dispatch_preference != DispatchPreference::CliOnly
            && !self.sidecar.is_connected()
            && self.is_app_only_session(session_key).await
        {
            return Ok(false);
        }
        if let Some(live) = self.registry.get_live_session(session_key).await {
            return Ok(live.run_state == RunState::Idle);
        }
        if let Some(ref store) = self.store
            && let Ok(Some(stored)) = store.get_session(&peer.id, session_key)
        {
            return Ok(stored.run_state == RunState::Idle);
        }
        let summaries = &self.summary_index().await.summaries;
        if let Some(sum) = summaries.get(session_key) {
            return Ok(sum.run_state == RunState::Idle);
        }
        Ok(true)
    }

    async fn session_wait_reason(&self, peer: &PeerProfile, session_key: &str) -> Option<String> {
        if !self.is_online(peer).await {
            return Some("peer_offline: Antigravity LS/CLI is offline".to_string());
        }
        if peer.permissions.dispatch_preference != DispatchPreference::CliOnly
            && !self.sidecar.is_connected()
            && !self.inbox().has_waiter(session_key).await
            && self.is_app_only_session(session_key).await
        {
            if self.registry.is_active_hook_turn(session_key).await {
                return Some(
                    "session_busy: Antigravity Desktop session is currently running a turn"
                        .to_string(),
                );
            }
            return Some(
                "app_only_no_waiter: Antigravity Desktop session is idle without flock_wait_inbox or active flock-wake sidecar (run `flock apply antigravity` + restart Antigravity App, or use auto/new or existing.fallback_to_new=true)"
                    .to_string(),
            );
        }
        if let Some(live) = self.registry.get_live_session(session_key).await {
            return match live.run_state {
                RunState::Busy => {
                    Some("session_busy: target Antigravity session is currently busy".to_string())
                }
                RunState::WaitingApproval => Some(
                    "waiting_approval: target Antigravity session is awaiting user approval"
                        .to_string(),
                ),
                _ => None,
            };
        }
        if let Some(ref store) = self.store
            && let Ok(Some(stored)) = store.get_session(&peer.id, session_key)
        {
            return match stored.run_state {
                RunState::Busy => {
                    Some("session_busy: target Antigravity session is currently busy".to_string())
                }
                RunState::WaitingApproval => Some(
                    "waiting_approval: target Antigravity session is awaiting user approval"
                        .to_string(),
                ),
                _ => None,
            };
        }
        None
    }

    async fn can_resume_session(&self, peer: &PeerProfile, session_key: &str) -> bool {
        if !validate_session_id(session_key) {
            return false;
        }
        if peer.permissions.dispatch_preference == DispatchPreference::CliOnly {
            return true;
        }
        if self.inbox().has_waiter(session_key).await
            || self.registry.is_active_hook_turn(session_key).await
            || self.sidecar.is_connected()
        {
            return true;
        }
        !self.is_app_only_session(session_key).await
    }

    async fn dispatch(&self, req: AdapterDispatchRequest) -> Result<AdapterDispatchOutcome> {
        if !req.is_new_session {
            require_session_id(&req.session_key)?;
        }
        if let SessionStrategy::Existing { session_id, .. } = &req.strategy {
            require_session_id(session_id)?;
        }
        let prompt = format_dispatch_prompt(&req);
        let pref = req.peer.permissions.dispatch_preference;
        let model = flock_core::validate_model_override(req.model.as_deref())?;

        if model.is_some() && pref == DispatchPreference::AppOnly {
            return Err(FlockError::InvalidRequest(
                "antigravity GUI/app_only mode does not support per-invocation model override; switch dispatch_preference to app_first or cli_only"
                    .to_string(),
            ));
        }

        // 1. CliOnly (or explicit per-invocation `model` override, which GUI LS RPC does not support).
        if pref == DispatchPreference::CliOnly || model.is_some() {
            let Some(agy_bin) = self.resolve_agy_binary() else {
                let reason = if model.is_some() {
                    "Antigravity CLI (`agy`) binary not found; per-invocation model override requires CLI mode"
                } else {
                    "Antigravity CLI (`agy`) binary not found while dispatch_preference=cli_only"
                };
                return Ok(AdapterDispatchOutcome {
                    actual_session_id: req.session_key,
                    channel: "cli".to_string(),
                    delivered: false,
                    defer_reason: Some(reason.to_string()),
                    direct_reply: None,
                    token_usage: None,
                });
            };
            return self
                .dispatch_via_cli(&req, &agy_bin, &prompt, model.as_deref())
                .await;
        }

        // 2. App channel attempt (`AppFirst` or `AppOnly`).
        if !req.is_new_session {
            // 2a. Active `wait-inbox` / native MCP `flock_wait_inbox` waiter -> immediate wake.
            if self.inbox().has_waiter(&req.session_key).await {
                self.inbox()
                    .push_messages(&req.session_key, req.messages.clone())
                    .await;
                if let Some(last) = req.messages.last() {
                    let transcript_override = self
                        .registry
                        .get_live_session(&req.session_key)
                        .await
                        .and_then(|s| s.transcript_path);
                    self.maybe_start_tail(
                        &req.peer.id,
                        &req.session_key,
                        &req.room_id,
                        &last.id,
                        &last.from_peer,
                        last.hop_count,
                        now_unix_ms(),
                        transcript_override,
                        false,
                    )
                    .await;
                }
                return Ok(AdapterDispatchOutcome {
                    actual_session_id: req.session_key,
                    channel: "app_inbox".to_string(),
                    delivered: true,
                    defer_reason: None,
                    direct_reply: None,
                    token_usage: None,
                });
            }

            // 2b. Active hook-monitored turn (`Busy`): queue for `Stop` hook fast-drain.
            if self
                .registry
                .enqueue_for_active_turn(&req.session_key, &req.messages)
                .await
            {
                return Ok(AdapterDispatchOutcome {
                    actual_session_id: req.session_key,
                    channel: "app_hook".to_string(),
                    delivered: true,
                    defer_reason: None,
                    direct_reply: None,
                    token_usage: None,
                });
            }

            // 2b-sidecar. Active `flock-wake` plugin sidecar -> wake idle Desktop conversation
            // directly via official `agentapi send-message <conversation_id> <prompt>`.
            if self.sidecar.is_connected() {
                let previous = self.registry.get_live_session(&req.session_key).await;
                let prev_run_state = previous.as_ref().map_or(RunState::Idle, |s| s.run_state);
                let transcript_override = previous.and_then(|s| s.transcript_path);
                if let Some(last) = req.messages.last() {
                    self.maybe_start_tail(
                        &req.peer.id,
                        &req.session_key,
                        &req.room_id,
                        &last.id,
                        &last.from_peer,
                        last.hop_count,
                        now_unix_ms(),
                        transcript_override.clone(),
                        false,
                    )
                    .await;
                }
                // Optimistically mark Busy BEFORE `send_message` so a fast turn whose `Stop`
                // hook fires before `agentapi` exits is never clobbered back to `Busy`.
                let busy_state = self
                    .registry
                    .upsert_live_session(
                        &req.session_key,
                        None,
                        transcript_override.clone(),
                        RunState::Busy,
                        None,
                        "SidecarDispatch",
                    )
                    .await;
                self.persist_and_broadcast_session(&hook_state_to_session_ref(
                    &req.peer.id,
                    &busy_state,
                ));

                match self
                    .sidecar
                    .send_message(&req.session_key, &prompt, SIDECAR_DISPATCH_TIMEOUT)
                    .await
                {
                    Ok(()) => {
                        return Ok(AdapterDispatchOutcome {
                            actual_session_id: req.session_key,
                            channel: "app_sidecar".to_string(),
                            delivered: true,
                            defer_reason: None,
                            direct_reply: None,
                            token_usage: None,
                        });
                    }
                    Err(FlockError::Internal(reason)) if reason == SIDECAR_DELIVERY_UNCERTAIN => {
                        // Leave reply tracking intact: Stop may still arrive after a lost ACK.
                        return Ok(AdapterDispatchOutcome {
                            actual_session_id: req.session_key,
                            channel: "app_sidecar".into(),
                            delivered: false,
                            defer_reason: Some(reason),
                            direct_reply: None,
                            token_usage: None,
                        });
                    }
                    Err(err) => {
                        self.tailer.stop_tail(&req.session_key).await;
                        // Roll back optimistic Busy only if no hook updated the session meanwhile.
                        if self
                            .registry
                            .get_live_session(&req.session_key)
                            .await
                            .is_some_and(|s| s.last_event == "SidecarDispatch")
                        {
                            let reverted = self
                                .registry
                                .upsert_live_session(
                                    &req.session_key,
                                    None,
                                    transcript_override,
                                    prev_run_state,
                                    None,
                                    "SidecarDispatchRollback",
                                )
                                .await;
                            self.persist_and_broadcast_session(&hook_state_to_session_ref(
                                &req.peer.id,
                                &reverted,
                            ));
                        }
                        tracing::warn!(
                            session_id = %req.session_key,
                            error = %err,
                            "Antigravity sidecar agentapi send-message failed"
                        );
                        let allows_new = matches!(
                            req.strategy,
                            SessionStrategy::Auto
                                | SessionStrategy::New { .. }
                                | SessionStrategy::Existing {
                                    fallback_to_new: true,
                                    ..
                                }
                        ) && req.peer.permissions.allow_new_session;
                        if !allows_new
                            && (pref != DispatchPreference::AppFirst
                                || self.is_app_only_session(&req.session_key).await)
                        {
                            return Ok(AdapterDispatchOutcome {
                                actual_session_id: req.session_key,
                                channel: "app_sidecar".to_string(),
                                delivered: false,
                                defer_reason: Some(format!(
                                    "Antigravity sidecar agentapi send-message failed: {err}"
                                )),
                                direct_reply: None,
                                token_usage: None,
                            });
                        }
                    }
                }
            }

            // 2c. For `Auto`, `New`, or `Existing { fallback_to_new: true }`, open a visible App conversation via LS RPC.
            if matches!(
                req.strategy,
                SessionStrategy::Auto
                    | SessionStrategy::New { .. }
                    | SessionStrategy::Existing {
                        fallback_to_new: true,
                        ..
                    }
            ) && req.peer.permissions.allow_new_session
                && let Some(outcome) = self
                    .try_dispatch_app_new_conversation(&req, &prompt)
                    .await?
            {
                return Ok(outcome);
            }

            // 2d. Unlistened `Existing` session (or Auto with no LS):
            // NEVER falsely mark as Delivered on App! Fall back to `agy` CLI only when the
            // session is not an App-only Desktop conversation (`agy` cannot resume App-only
            // trajectories and always fails with `trajectory not found`); otherwise defer cleanly.
            let app_only = self.is_app_only_session(&req.session_key).await;
            if pref == DispatchPreference::AppFirst
                && !app_only
                && let Some(agy_bin) = self.resolve_agy_binary()
            {
                return self.dispatch_via_cli(&req, &agy_bin, &prompt, None).await;
            }

            let defer_reason = if app_only {
                "Antigravity Desktop session is idle without an active flock_wait_inbox listener (agy CLI cannot resume Desktop App sessions); waiting for session to listen or run next turn"
            } else {
                "No active wait-inbox listener or running hook turn for this Antigravity session"
            };
            return Ok(AdapterDispatchOutcome {
                actual_session_id: req.session_key,
                channel: "app".to_string(),
                delivered: false,
                defer_reason: Some(defer_reason.to_string()),
                direct_reply: None,
                token_usage: None,
            });
        }

        // 3. New session dispatch (`req.is_new_session == true`):
        if let Some(outcome) = self
            .try_dispatch_app_new_conversation(&req, &prompt)
            .await?
        {
            return Ok(outcome);
        }

        if pref == DispatchPreference::AppFirst
            && let Some(agy_bin) = self.resolve_agy_binary()
        {
            return self.dispatch_via_cli(&req, &agy_bin, &prompt, None).await;
        }

        Ok(AdapterDispatchOutcome {
            actual_session_id: req.session_key,
            channel: "app".to_string(),
            delivered: false,
            defer_reason: Some(
                "No live Antigravity Language Server found (checked in-memory registry and daemon hub_*.json) and no `agy` CLI fallback available"
                    .to_string(),
            ),
            direct_reply: None,
            token_usage: None,
        })
    }

    async fn on_outbound_message(&self, _peer_id: &str, message: &ChatMessage) {
        if let Some(ref sid) = message.from_session {
            self.tailer.stop_tail(sid).await;
        }
    }
}

// ============================================================================
// Connect-JSON `product.v1.ConversationService` RPC helpers
// ============================================================================

fn ls_base_url(ls_address: &str) -> String {
    let trimmed = ls_address.trim().trim_end_matches('/');
    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        trimmed.to_string()
    } else {
        format!("http://{trimmed}")
    }
}

/// Read-only probe against a discovered `hub_<port>.json` candidate to confirm the
/// Antigravity `ConversationService` is alive on loopback and accepts its CSRF token.
async fn probe_daemon_hub_candidate(
    client: &reqwest::Client,
    cand: &DaemonHubCandidate,
    timeout: Duration,
) -> Option<AntigravityEnvEntry> {
    let ls_address = format!("127.0.0.1:{}", cand.http_port);
    let url = format!(
        "{}/product.v1.ConversationService/ListConversations",
        ls_base_url(&ls_address)
    );
    let resp = client
        .post(&url)
        .header("Content-Type", "application/json")
        .header("Connect-Protocol-Version", "1")
        .header("x-antigravity-csrf-token", &cand.csrf_token)
        .json(&json!({
            "pageSize": 1,
            "includeArchived": false
        }))
        .timeout(timeout)
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    Some(AntigravityEnvEntry {
        conversation_id: format!("__daemon_hub_{}__", cand.http_port),
        ls_address,
        csrf_token: cand.csrf_token.clone(),
        project_id: None,
        registered_at: now_unix_ms(),
    })
}

fn map_ls_run_state(raw: Option<&str>) -> RunState {
    match raw.unwrap_or("") {
        "RUN_STATE_RUNNING" | "RUN_STATE_CANCELLING" => RunState::Busy,
        "RUN_STATE_IDLE" => RunState::Idle,
        "RUN_STATE_WAITING_APPROVAL" => RunState::WaitingApproval,
        _ => RunState::Idle,
    }
}

fn parse_ls_conversation_to_session(conv: &Value, peer_id: &str) -> Option<SessionRef> {
    let id = conv
        .get("id")?
        .as_str()
        .filter(|id| validate_session_id(id))?
        .to_owned();
    let title = conv
        .pointer("/annotations/title")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let summary = conv
        .pointer("/state/summary")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let run_state = map_ls_run_state(conv.pointer("/state/runState").and_then(Value::as_str));
    let updated_at = conv
        .pointer("/state/updateTime")
        .and_then(Value::as_str)
        .and_then(|ts| DateTime::parse_from_rfc3339(ts).ok())
        .map(|dt| dt.timestamp())
        .unwrap_or_else(now_unix_secs);

    Some(SessionRef {
        peer_id: peer_id.to_string(),
        session_id: id,
        title: title.or_else(|| summary.clone()),
        workspace_path: None,
        run_state,
        updated_at,
        summary,
        stalled: false,
        busy_since: (run_state == RunState::Busy).then_some(updated_at),
    })
}

/// Calls `product.v1.ConversationService/ListConversations`.
pub async fn list_conversations(
    client: &reqwest::Client,
    entry: &AntigravityEnvEntry,
    peer_id: &str,
) -> Result<Vec<SessionRef>> {
    let url = format!(
        "{}/product.v1.ConversationService/ListConversations",
        ls_base_url(&entry.ls_address)
    );
    let resp = client
        .post(&url)
        .header("Content-Type", "application/json")
        .header("Connect-Protocol-Version", "1")
        .header("x-antigravity-csrf-token", &entry.csrf_token)
        .json(&json!({
            "pageSize": 50,
            "includeArchived": false
        }))
        .timeout(Duration::from_secs(5))
        .send()
        .await
        .map_err(|e| FlockError::Internal(format!("Antigravity ListConversations failed: {e}")))?;

    if !resp.status().is_success() {
        return Err(FlockError::Internal(format!(
            "Antigravity ListConversations returned HTTP {}",
            resp.status()
        )));
    }

    let body: Value = resp
        .json()
        .await
        .map_err(|e| FlockError::Internal(format!("invalid ListConversations JSON: {e}")))?;

    let sessions = body
        .get("conversations")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|c| parse_ls_conversation_to_session(c, peer_id))
                .collect()
        })
        .unwrap_or_default();
    Ok(sessions)
}

/// Calls `product.v1.ConversationService/GetConversation`.
pub async fn get_conversation(
    client: &reqwest::Client,
    entry: &AntigravityEnvEntry,
    conversation_id: &str,
    peer_id: &str,
) -> Result<SessionRef> {
    require_session_id(conversation_id)?;
    let url = format!(
        "{}/product.v1.ConversationService/GetConversation",
        ls_base_url(&entry.ls_address)
    );
    let resp = client
        .post(&url)
        .header("Content-Type", "application/json")
        .header("Connect-Protocol-Version", "1")
        .header("x-antigravity-csrf-token", &entry.csrf_token)
        .json(&json!({ "conversationId": conversation_id }))
        .timeout(Duration::from_secs(5))
        .send()
        .await
        .map_err(|e| FlockError::Internal(format!("Antigravity GetConversation failed: {e}")))?;

    if !resp.status().is_success() {
        return Err(FlockError::Internal(format!(
            "Antigravity GetConversation returned HTTP {}",
            resp.status()
        )));
    }

    let body: Value = resp
        .json()
        .await
        .map_err(|e| FlockError::Internal(format!("invalid GetConversation JSON: {e}")))?;

    let conv = body.get("conversation").unwrap_or(&body);
    parse_ls_conversation_to_session(conv, peer_id)
        .ok_or_else(|| FlockError::Internal("GetConversation response missing id".to_string()))
}

/// Calls `product.v1.ConversationService/CreateConversation`.
/// Zero-Interference: NEVER sets `model`.
pub async fn create_conversation(
    client: &reqwest::Client,
    entry: &AntigravityEnvEntry,
    project_id: Option<&str>,
    title: Option<&str>,
    prompt_text: &str,
) -> Result<String> {
    let url = format!(
        "{}/product.v1.ConversationService/CreateConversation",
        ls_base_url(&entry.ls_address)
    );
    let mut payload = serde_json::Map::new();
    // The discovered LS may belong to a different project.
    if let Some(pid) = project_id.filter(|s| !s.trim().is_empty()) {
        payload.insert("projectId".to_string(), json!(pid));
    }
    if let Some(t) = title.filter(|s| !s.trim().is_empty()) {
        payload.insert("title".to_string(), json!(t));
    }
    payload.insert("tags".to_string(), json!(["flock"]));
    payload.insert("prompt".to_string(), json!([{ "text": prompt_text }]));

    let resp = client
        .post(&url)
        .header("Content-Type", "application/json")
        .header("Connect-Protocol-Version", "1")
        .header("x-antigravity-csrf-token", &entry.csrf_token)
        .json(&Value::Object(payload))
        .timeout(Duration::from_secs(10))
        .send()
        .await
        .map_err(|e| FlockError::Internal(format!("Antigravity CreateConversation failed: {e}")))?;

    if !resp.status().is_success() {
        return Err(FlockError::Internal(format!(
            "Antigravity CreateConversation returned HTTP {}",
            resp.status()
        )));
    }

    let body: Value = resp
        .json()
        .await
        .map_err(|e| FlockError::Internal(format!("invalid CreateConversation JSON: {e}")))?;

    body.pointer("/conversation/id")
        .or_else(|| body.get("id"))
        .and_then(Value::as_str)
        .filter(|id| validate_session_id(id))
        .map(str::to_string)
        .ok_or_else(|| FlockError::Internal("CreateConversation response missing id".to_string()))
}

// ============================================================================
// Internal helpers
// ============================================================================

fn hook_state_to_session_ref(peer_id: &str, state: &HookSessionState) -> SessionRef {
    SessionRef {
        peer_id: peer_id.to_string(),
        session_id: state.session_id.clone(),
        title: state.title.clone(),
        workspace_path: state.workspace_path.clone(),
        run_state: state.run_state,
        updated_at: state.updated_at,
        summary: None,
        stalled: false,
        busy_since: state.busy_since,
    }
}

fn merge_session_entry(
    map: &mut HashMap<String, SessionRef>,
    incoming: SessionRef,
    override_state: bool,
) {
    match map.get_mut(&incoming.session_id) {
        Some(existing) => {
            if incoming.title.is_some() && (override_state || existing.title.is_none()) {
                existing.title = incoming.title;
            }
            if incoming.workspace_path.is_some()
                && (override_state || existing.workspace_path.is_none())
            {
                existing.workspace_path = incoming.workspace_path;
            }
            if incoming.summary.is_some() && (override_state || existing.summary.is_none()) {
                existing.summary = incoming.summary;
            }
            if override_state || incoming.updated_at >= existing.updated_at {
                existing.run_state = incoming.run_state;
                existing.stalled = incoming.stalled;
                existing.busy_since = incoming.busy_since;
            }
            if incoming.updated_at > existing.updated_at {
                existing.updated_at = incoming.updated_at;
            }
        }
        None => {
            map.insert(incoming.session_id.clone(), incoming);
        }
    }
}

fn apply_session_filter(sessions: &mut Vec<SessionRef>, filter: &SessionFilter) {
    if let Some(ref ws) = filter.workspace_path {
        let needle = ws.trim();
        if !needle.is_empty() {
            sessions.retain(|s| {
                s.workspace_path
                    .as_deref()
                    .is_some_and(|w| workspace_matches(w, needle))
            });
        }
    }
    if let Some(state) = filter.run_state {
        sessions.retain(|s| s.run_state == state);
    }
    if let Some(ref q) = filter.query {
        let needle = q.trim().to_ascii_lowercase();
        if !needle.is_empty() {
            sessions.retain(|s| {
                s.session_id.to_ascii_lowercase().contains(&needle)
                    || s.title
                        .as_deref()
                        .is_some_and(|t| t.to_ascii_lowercase().contains(&needle))
                    || s.workspace_path
                        .as_deref()
                        .is_some_and(|w| w.to_ascii_lowercase().contains(&needle))
                    || s.summary
                        .as_deref()
                        .is_some_and(|sum| sum.to_ascii_lowercase().contains(&needle))
            });
        }
    }
    sessions.sort_by(|a, b| {
        b.updated_at
            .cmp(&a.updated_at)
            .then_with(|| a.session_id.cmp(&b.session_id))
    });
    let offset = filter.offset.unwrap_or(0);
    if offset > 0 {
        if offset >= sessions.len() {
            sessions.clear();
        } else {
            sessions.drain(..offset);
        }
    }
    if let Some(limit) = filter.limit {
        sessions.truncate(limit);
    }
}

fn workspace_matches(actual: &str, filter: &str) -> bool {
    let a = normalize_path_for_match(actual);
    let f = normalize_path_for_match(filter);
    path_matches_or_contains(&a, &f) || path_matches_or_contains(&f, &a)
}

fn resolve_dispatch_cwd(req: &AdapterDispatchRequest) -> Option<String> {
    let explicit = match &req.strategy {
        SessionStrategy::New { cwd, .. } => cwd.as_deref(),
        _ => None,
    };
    explicit
        .and_then(flock_core::local_workspace_dir)
        .or_else(|| {
            req.caller_workspace
                .as_deref()
                .and_then(flock_core::local_workspace_dir)
        })
        .map(str::to_owned)
}

fn format_reply_instructions(room_id: &str, reply_to: &str, from_peer: &str) -> String {
    if flock_core::room_reply_target(from_peer) == "human" {
        format!(
            "[Flock reply instructions: You MUST post your final answer back to room {room_id} by calling flock_send with room_id=\"{room_id}\", reply_to=\"{reply_to}\", from_peer=\"antigravity\", from_session=\"<your conversationId>\", and targets=[{{\"peer_id\": \"human\"}}]. Plain chat output alone may not reach remote callers.]"
        )
    } else {
        format!(
            "[Flock reply instructions: Post your final answer back to room {room_id} by calling flock_send with room_id=\"{room_id}\", reply_to=\"{reply_to}\", from_peer=\"antigravity\", from_session=\"<your conversationId>\", and targets=[{{\"peer_id\": \"{from_peer}\"}}] (use {{\"peer_id\": \"human\"}} if the sender is not listed in flock_roster).]"
        )
    }
}

fn format_dispatch_prompt(req: &AdapterDispatchRequest) -> String {
    let mut lines = vec![format!("[Flock room {}]", req.room_id)];
    for msg in &req.messages {
        match msg
            .from_session
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(sid) => lines.push(format!(
                "From @{} (session: {sid}, message_id: {}): {}",
                msg.from_peer, msg.id, msg.content
            )),
            None => lines.push(format!(
                "From @{} (message_id: {}): {}",
                msg.from_peer, msg.id, msg.content
            )),
        }
    }
    if let Some(last) = req.messages.last() {
        lines.push(format_reply_instructions(
            &req.room_id,
            &last.id,
            &last.from_peer,
        ));
    }
    lines.join("\n")
}

fn format_hook_continue_reason(messages: &[ChatMessage]) -> String {
    format_hook_notice(
        "[Flock incoming message(s) drained via Stop hook — please read and reply via flock_send]",
        messages,
    )
}

fn format_hook_pre_invocation_notice(messages: &[ChatMessage]) -> String {
    format_hook_notice(
        "[Flock incoming message(s) delivered via PreInvocation hook — please read and reply via flock_send]",
        messages,
    )
}

fn format_hook_notice(header: &str, messages: &[ChatMessage]) -> String {
    let mut out = vec![header.to_string()];
    for msg in messages {
        out.push(format!(
            "[room={} from={} message_id={}] {}",
            msg.room_id, msg.from_peer, msg.id, msg.content
        ));
    }
    if let Some(last) = messages.last() {
        out.push(format_reply_instructions(
            &last.room_id,
            &last.id,
            &last.from_peer,
        ));
    }
    out.join("\n")
}

#[derive(Default)]
struct TailCursor {
    /// Commit only at LF. The read cursor can advance through an incomplete line.
    offset: u64,
    read_offset: u64,
    line_counter: usize,
    pending_line: Vec<u8>,
    discarding: bool,
}

impl TailCursor {
    fn read(&mut self, path: &Path, drain: bool, mut on_line: impl FnMut(usize, &str)) -> bool {
        let Ok(mut file) = std::fs::File::open(path) else {
            return false;
        };
        let Ok(meta) = file.metadata() else {
            return false;
        };
        let end = meta.len();
        if end < self.read_offset {
            *self = Self::default();
        }
        let start = self.read_offset;
        if start == end || file.seek(SeekFrom::Start(start)).is_err() {
            return false;
        }
        let mut chunk = vec![0; (end - start).min(AGY_TAIL_CHUNK_BYTES as u64) as usize];
        while self.read_offset < end {
            let remaining = (end - self.read_offset).min(chunk.len() as u64) as usize;
            let n = match file.read(&mut chunk[..remaining]) {
                Ok(0) => break,
                Ok(n) => n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            };
            // Scan each new byte once. Never append the excess to the line buffer.
            for part in chunk[..n].split_inclusive(|&b| b == b'\n') {
                self.read_offset += part.len() as u64;
                let complete = part.strip_suffix(b"\n");
                let data = complete.unwrap_or(part);
                if !self.discarding {
                    if data.len() > AGY_TAIL_MAX_LINE_BYTES - self.pending_line.len() {
                        self.discarding = true;
                        self.pending_line.clear();
                    } else {
                        self.pending_line.extend_from_slice(data);
                    }
                }
                if complete.is_some() {
                    self.offset = self.read_offset;
                    self.line_counter += 1;
                    if !self.discarding
                        && let Ok(line) = std::str::from_utf8(&self.pending_line)
                    {
                        on_line(self.line_counter, line.strip_suffix('\r').unwrap_or(line));
                    }
                    self.pending_line.clear();
                    self.discarding = false;
                }
            }
            if !drain {
                break;
            }
        }
        self.read_offset != start
    }
}

#[cfg(test)]
mod prompt_tests {
    use super::*;
    use std::io::Write;
    use tempfile::TempDir;

    fn mk_msg(id: &str, room_id: &str, from_peer: &str, content: &str) -> ChatMessage {
        ChatMessage {
            id: id.to_string(),
            room_id: room_id.to_string(),
            from_peer: from_peer.to_string(),
            from_session: None,
            content: content.to_string(),
            reply_to: None,
            hop_count: 0,
            attachments: Vec::new(),
            created_at: 1,
            token_usage: None,
        }
    }

    fn mk_req(msg: ChatMessage) -> AdapterDispatchRequest {
        AdapterDispatchRequest {
            peer: PeerProfile {
                id: "antigravity".to_string(),
                display_name: "Antigravity".to_string(),
                aliases: Vec::new(),
                harness_kind: HarnessKind::Antigravity,
                capabilities: vec!["coding".to_string()],
                description: "Antigravity".to_string(),
                endpoint: flock_core::PeerEndpoint::Local,
                permissions: flock_core::PeerPermissions::default(),
            },
            room_id: msg.room_id.clone(),
            session_key: "conv-1".to_string(),
            is_new_session: true,
            strategy: SessionStrategy::Auto,
            messages: vec![msg],
            caller_workspace: None,
            timeout_secs: Some(60),
            model: None,
        }
    }

    #[test]
    fn format_dispatch_prompt_includes_message_id_and_human_target_for_remote() {
        let req = mk_req(mk_msg("msg-42", "room-abc", "remote:muse:muse", "ping"));
        let prompt = format_dispatch_prompt(&req);
        assert!(prompt.contains("[Flock room room-abc]"));
        assert!(prompt.contains("message_id: msg-42"));
        assert!(prompt.contains("flock_send"));
        assert!(prompt.contains(r#"reply_to="msg-42""#));
        assert!(prompt.contains(r#"targets=[{"peer_id": "human"}]"#));
    }

    #[test]
    fn federated_human_reply_uses_room_target_in_prompt_and_hook() {
        let msg = mk_msg("msg-1", "room-1", "desktop-2:human", "ping");
        let prompt = format_dispatch_prompt(&mk_req(msg.clone()));
        let hook = format_hook_continue_reason(&[msg]);
        for text in [prompt, hook] {
            assert!(text.contains(r#"targets=[{"peer_id": "human"}]"#));
        }
    }

    #[test]
    fn format_dispatch_prompt_uses_peer_target_for_local_peer() {
        let mut msg = mk_msg("msg-99", "room-local", "claude", "review");
        msg.from_session = Some("sess-7".to_string());
        let prompt = format_dispatch_prompt(&mk_req(msg));
        assert!(prompt.contains("session: sess-7, message_id: msg-99"));
        assert!(prompt.contains(r#"targets=[{"peer_id": "claude"}]"#));
    }

    #[test]
    fn format_hook_continue_reason_includes_message_id_and_remote_target_hint() {
        let msgs = vec![mk_msg("msg-77", "room-x", "remote:muse:muse", "hello")];
        let reason = format_hook_continue_reason(&msgs);
        assert!(reason.contains("message_id=msg-77"));
        assert!(reason.contains(r#"reply_to="msg-77""#));
        assert!(reason.contains(r#"targets=[{"peer_id": "human"}]"#));
    }

    #[tokio::test]
    async fn auto_starts_fresh_even_when_the_workspace_has_idle_sessions() {
        let tmp = TempDir::new().unwrap();
        let adapter =
            AntigravityRuntimeAdapter::with_layout(AntigravityLayout::from_gemini_home(tmp.path()));
        let mut req = mk_req(mk_msg("msg", "new-room", "peer", "ping"));
        req.peer.permissions.allow_new_session = true;
        let cwd = tmp.path().to_str().unwrap().to_owned();
        adapter
            .registry()
            .upsert_live_session(
                "old-idle",
                Some(cwd.clone()),
                None,
                RunState::Idle,
                None,
                "SessionStart",
            )
            .await;
        let chosen = adapter
            .resolve_auto_session(
                &req.peer,
                &AdapterRoutingContext {
                    room_id: req.room_id,
                    caller_workspace: Some(cwd),
                    strategy: SessionStrategy::Auto,
                },
            )
            .await
            .unwrap();
        assert_eq!(chosen, None);
    }

    #[tokio::test]
    async fn app_auto_creates_a_conversation_named_after_the_room() {
        let tmp = TempDir::new().unwrap();
        let store = FlockStore::open_in_memory().unwrap();
        store
            .ensure_room(Some("room-title"), Some("Build Flock"))
            .unwrap();
        let mut req = mk_req(mk_msg("msg", "room-title", "human", "ping"));
        req.peer.permissions.dispatch_preference = DispatchPreference::AppOnly;
        req.caller_workspace = Some(tmp.path().display().to_string());
        let adapter =
            AntigravityRuntimeAdapter::with_layout(AntigravityLayout::from_gemini_home(tmp.path()))
                .with_store(store)
                .without_system_agy_probe();
        let mock = axum::Router::new().route(
            "/product.v1.ConversationService/CreateConversation",
            axum::routing::post(|axum::Json(body): axum::Json<Value>| async move {
                assert_eq!(body["title"], "[Flock] Build Flock");
                assert!(body.get("projectId").is_none());
                axum::Json(json!({"conversation": {"id": "created"}}))
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            axum::serve(listener, mock).await.unwrap();
        });
        adapter
            .registry()
            .register_ls(RegisterAntigravityEnvRequest {
                conversation_id: "server".into(),
                ls_address: addr.to_string(),
                csrf_token: "test".into(),
                project_id: Some("unrelated-project".into()),
            })
            .await;
        let result = adapter.dispatch(req).await.unwrap();
        assert_eq!(result.actual_session_id, "created");
        assert!(result.delivered);
        server.abort();
    }

    #[tokio::test]
    async fn connected_sidecar_uses_live_state_without_loading_summaries() {
        for ok in [true, false] {
            let tmp = TempDir::new().unwrap();
            let layout = AntigravityLayout::from_gemini_home(tmp.path());
            let adapter = AntigravityRuntimeAdapter::with_layout(layout).without_system_agy_probe();
            let mut req = mk_req(mk_msg("msg", "room", "peer", "ping"));
            req.peer.permissions.dispatch_preference = DispatchPreference::AppOnly;
            req.is_new_session = false;
            req.strategy = SessionStrategy::Existing {
                session_id: req.session_key.clone(),
                fallback_to_new: false,
            };
            let peer = req.peer.clone();
            let worker = async {
                let cmd = adapter.poll_sidecar_command(2, true).await.command.unwrap();
                assert_eq!(cmd.conversation_id, "conv-1");
                let result = SidecarCommandResultRequest {
                    command_id: cmd.command_id,
                    ok,
                    uncertain: false,
                    error: None,
                    stdout: None,
                    stderr: None,
                };
                assert!(adapter.report_sidecar_result(result).await);
            };
            let (_, dispatched) = tokio::join!(biased; worker, adapter.dispatch(req));
            let outcome = dispatched.unwrap();
            assert_eq!(outcome.channel, "app_sidecar");
            assert_eq!(outcome.delivered, ok);
            assert_eq!(adapter.is_session_idle(&peer, "conv-1").await.unwrap(), !ok);
            assert!(adapter.summaries_cache.lock().unwrap().is_empty());
        }
    }

    fn poll(cursor: &mut TailCursor, path: &Path) -> Vec<(usize, String)> {
        let mut lines = Vec::new();
        cursor.read(path, false, |seq, line| lines.push((seq, line.to_owned())));
        lines
    }

    fn append(path: &Path, bytes: &[u8]) {
        std::fs::OpenOptions::new()
            .append(true)
            .open(path)
            .unwrap()
            .write_all(bytes)
            .unwrap();
    }

    #[test]
    fn tail_buffer_reassembles_line_larger_than_one_megabyte_across_polls() {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("transcript.jsonl");
        let first = format!("{}😀中文", "x".repeat(AGY_TAIL_CHUNK_BYTES - 1));
        std::fs::write(&path, &first.as_bytes()[..AGY_TAIL_CHUNK_BYTES]).unwrap();
        let mut cursor = TailCursor::default();
        assert!(poll(&mut cursor, &path).is_empty());
        assert_eq!(cursor.offset, 0);
        assert_eq!(cursor.read_offset, AGY_TAIL_CHUNK_BYTES as u64);
        append(&path, &first.as_bytes()[AGY_TAIL_CHUNK_BYTES..]);
        append(&path, b"\r\nsecond\n");
        assert_eq!(poll(&mut cursor, &path), [(1, first), (2, "second".into())]);
        assert_eq!(cursor.offset, std::fs::metadata(&path).unwrap().len());
        assert!(poll(&mut cursor, &path).is_empty());
    }

    #[test]
    fn tail_buffer_commits_only_after_a_half_written_line_gets_newline() {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("transcript.jsonl");
        std::fs::write(&path, b"ok\npartial").unwrap();
        let mut cursor = TailCursor::default();
        assert_eq!(poll(&mut cursor, &path), [(1, "ok".into())]);
        assert!(poll(&mut cursor, &path).is_empty());
        assert_eq!(cursor.offset, 3);
        append(&path, b" line\n\xff\nnext\n");
        assert_eq!(
            poll(&mut cursor, &path),
            [(2, "partial line".into()), (4, "next".into())]
        );
        assert_eq!(cursor.offset, std::fs::metadata(&path).unwrap().len());
        std::fs::write(&path, b"new\n").unwrap();
        assert_eq!(poll(&mut cursor, &path), [(1, "new".into())]);
    }

    #[test]
    fn tail_buffer_discards_oversized_line_until_newline_and_resynchronizes() {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("transcript.jsonl");
        std::fs::write(&path, vec![b'z'; AGY_TAIL_MAX_LINE_BYTES + 1]).unwrap();
        let mut cursor = TailCursor::default();
        for _ in 0..5 {
            assert!(poll(&mut cursor, &path).is_empty());
            assert_eq!(cursor.offset, 0);
            assert!(cursor.pending_line.len() <= AGY_TAIL_MAX_LINE_BYTES);
        }
        assert!(cursor.discarding);
        assert!(cursor.pending_line.is_empty());
        append(&path, b"ignored\nvalid\n");
        assert_eq!(poll(&mut cursor, &path), [(2, "valid".into())]);
        assert_eq!(cursor.offset, std::fs::metadata(&path).unwrap().len());
        assert!(!cursor.discarding);
    }

    #[tokio::test]
    async fn stop_drains_unpolled_chunks_and_accepts_exactly_four_mib() {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("transcript.jsonl");
        let manager = AntigravityTailManager::default();
        manager
            .start_tail_with_reply_tracking(
                None,
                "peer".into(),
                "conv".into(),
                "room".into(),
                "msg".into(),
                "sender".into(),
                0,
                0,
                path.clone(),
                true,
            )
            .await;
        let reply = r#"{"type":"PLANNER_RESPONSE","source":"MODEL","content":"完成"}"#;
        std::fs::write(&path, vec![b' '; AGY_TAIL_MAX_LINE_BYTES - reply.len()]).unwrap();
        append(&path, reply.as_bytes());
        append(&path, b"\n");
        assert_eq!(manager.stop_tail("conv").await.unwrap().content, "完成");
    }
}

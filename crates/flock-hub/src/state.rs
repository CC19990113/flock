use crate::antigravity::{
    list_conversations, scan_transcript_sessions_fallback, AntigravityInbox, AntigravityRegistry,
};
use flock_core::{
    now_unix_secs, ApplyResult, DoctorReport, FlockError, HarnessDetection, HarnessKind,
    HarnessTarget, PeerProfile, PeerStatusSummary, Result, RunState, SessionRef, WsAdapterMessage,
    WsUiEvent,
};
use flock_store::FlockStore;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{broadcast, mpsc, oneshot, Mutex, Notify, RwLock};
use uuid::Uuid;

pub type RpcResult = std::result::Result<Value, String>;

#[derive(Clone)]
pub struct AdapterHandle {
    pub conn_id: Uuid,
    pub peer_id: String,
    pub tx: mpsc::Sender<WsAdapterMessage>,
    pub pending_rpcs: Arc<Mutex<HashMap<String, oneshot::Sender<RpcResult>>>>,
}

/// Abstraction over `flock-installer` so hub routes are testable and clean.
pub trait HarnessManager: Send + Sync {
    fn detect(&self) -> Result<Vec<HarnessDetection>>;
    fn apply(&self, target: HarnessTarget, dry_run: bool) -> Result<ApplyResult>;
    fn rollback(&self, target: HarnessTarget, dry_run: bool) -> Result<ApplyResult>;
    fn doctor(&self) -> Result<DoctorReport>;
}

pub struct LiveHarnessManager;

impl HarnessManager for LiveHarnessManager {
    fn detect(&self) -> Result<Vec<HarnessDetection>> {
        flock_installer::detect()
    }

    fn apply(&self, target: HarnessTarget, dry_run: bool) -> Result<ApplyResult> {
        flock_installer::apply(target, dry_run)
    }

    fn rollback(&self, target: HarnessTarget, dry_run: bool) -> Result<ApplyResult> {
        flock_installer::rollback(target, dry_run)
    }

    fn doctor(&self) -> Result<DoctorReport> {
        flock_installer::doctor()
    }
}

pub struct HubState {
    pub store: FlockStore,
    pub started_at: Instant,
    pub http_client: reqwest::Client,
    pub ui_tx: broadcast::Sender<WsUiEvent>,
    pub adapters: RwLock<HashMap<String, AdapterHandle>>,
    pub agy_registry: AntigravityRegistry,
    pub agy_inbox: AntigravityInbox,
    pub queue_notify: Arc<Notify>,
    pub harness_manager: Arc<dyn HarnessManager>,
}

impl HubState {
    pub fn new(store: FlockStore) -> Arc<Self> {
        Self::with_harness_manager(store, Arc::new(LiveHarnessManager))
    }

    pub fn with_harness_manager(
        store: FlockStore,
        harness_manager: Arc<dyn HarnessManager>,
    ) -> Arc<Self> {
        let (ui_tx, _) = broadcast::channel(512);
        Arc::new(Self {
            store,
            started_at: Instant::now(),
            http_client: reqwest::Client::new(),
            ui_tx,
            adapters: RwLock::new(HashMap::new()),
            agy_registry: AntigravityRegistry::default(),
            agy_inbox: AntigravityInbox::default(),
            queue_notify: Arc::new(Notify::new()),
            harness_manager,
        })
    }

    pub fn broadcast_ui(&self, event: WsUiEvent) {
        let _ = self.ui_tx.send(event);
    }

    pub async fn is_peer_online(&self, peer: &PeerProfile) -> bool {
        if self.adapters.read().await.contains_key(&peer.id) {
            return true;
        }
        match peer.harness_kind {
            HarnessKind::Antigravity => {
                if !self.agy_registry.is_empty().await {
                    return true;
                }
                if !self.agy_inbox.waiter_session_ids().await.is_empty() {
                    return true;
                }
                self.store
                    .list_sessions(Some(&peer.id))
                    .unwrap_or_default()
                    .iter()
                    .any(|s| s.run_state != RunState::Offline)
            }
            HarnessKind::Remote => true,
            _ => false,
        }
    }

    pub async fn build_peer_summaries(&self) -> Result<Vec<PeerStatusSummary>> {
        let peers = self.store.list_peers()?;
        let mut out = Vec::with_capacity(peers.len());
        for profile in peers {
            let online = self.is_peer_online(&profile).await;
            let sessions = self.store.list_sessions(Some(&profile.id))?;
            let active_sessions = sessions
                .iter()
                .filter(|s| s.run_state != RunState::Offline)
                .count();
            let queued_deliveries = self.store.count_queued_deliveries(Some(&profile.id))?;
            out.push(PeerStatusSummary {
                profile,
                online,
                active_sessions,
                queued_deliveries,
            });
        }
        Ok(out)
    }

    pub async fn broadcast_peer_update(&self, peer_id: &str) {
        if let Ok(Some(profile)) = self.store.get_peer(peer_id) {
            let online = self.is_peer_online(&profile).await;
            let sessions = self
                .store
                .list_sessions(Some(&profile.id))
                .unwrap_or_default();
            let active_sessions = sessions
                .iter()
                .filter(|s| s.run_state != RunState::Offline)
                .count();
            let queued_deliveries = self
                .store
                .count_queued_deliveries(Some(&profile.id))
                .unwrap_or(0);
            self.broadcast_ui(WsUiEvent::PeerUpdated(PeerStatusSummary {
                profile,
                online,
                active_sessions,
                queued_deliveries,
            }));
        }
    }

    pub async fn send_rpc(
        &self,
        peer_id: &str,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value> {
        let handle = self
            .adapters
            .read()
            .await
            .get(peer_id)
            .cloned()
            .ok_or_else(|| FlockError::NotFound(format!("peer '{peer_id}' is not connected")))?;

        let rpc_id = Uuid::new_v4().to_string();
        let (tx, rx) = oneshot::channel();
        {
            let mut pending = handle.pending_rpcs.lock().await;
            pending.insert(rpc_id.clone(), tx);
        }

        let msg = WsAdapterMessage::RpcRequest {
            id: rpc_id.clone(),
            method: method.to_string(),
            params,
        };

        if handle.tx.send(msg).await.is_err() {
            handle.pending_rpcs.lock().await.remove(&rpc_id);
            return Err(FlockError::Internal(format!(
                "adapter channel closed for peer '{peer_id}'"
            )));
        }

        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(Ok(val))) => Ok(val),
            Ok(Ok(Err(err))) => Err(FlockError::Internal(format!(
                "RPC {method} on peer '{peer_id}' failed: {err}"
            ))),
            Ok(Err(_)) => Err(FlockError::Internal(format!(
                "RPC {method} on peer '{peer_id}' cancelled"
            ))),
            Err(_) => {
                handle.pending_rpcs.lock().await.remove(&rpc_id);
                Err(FlockError::Internal(format!(
                    "RPC {method} on peer '{peer_id}' timed out"
                )))
            }
        }
    }

    /// Queries live sessions from WS adapter or Antigravity LS, falling back to cached DB/transcripts.
    pub async fn list_sessions_for_peer(&self, peer_id: &str) -> Result<Vec<SessionRef>> {
        let peer = self
            .store
            .get_peer(peer_id)?
            .ok_or_else(|| FlockError::NotFound(format!("unknown peer '{peer_id}'")))?;

        if self.adapters.read().await.contains_key(peer_id) {
            if let Ok(val) = self
                .send_rpc(peer_id, "list_sessions", json!({}), Duration::from_secs(3))
                .await
            {
                let parsed: Option<Vec<SessionRef>> = if val.is_array() {
                    serde_json::from_value(val).ok()
                } else if let Some(arr) = val.get("sessions") {
                    serde_json::from_value(arr.clone()).ok()
                } else {
                    None
                };
                if let Some(mut sessions) = parsed {
                    for s in &mut sessions {
                        s.peer_id = peer_id.to_string();
                    }
                    let _ = self.store.replace_peer_sessions(peer_id, &sessions);
                    return Ok(sessions);
                }
            }
        }

        if peer.harness_kind == HarnessKind::Antigravity {
            if let Some(entry) = self.agy_registry.any_entry().await {
                if let Ok(sessions) = list_conversations(&self.http_client, &entry).await {
                    for s in &sessions {
                        let _ = self.store.upsert_session(s);
                    }
                    return Ok(sessions);
                }
            }
            // Merge wait-inbox active sessions and transcript.jsonl fallback with stored sessions
            let mut merged = self.store.list_sessions(Some(peer_id))?;
            for waiter_sid in self.agy_inbox.waiter_session_ids().await {
                if !merged.iter().any(|s| s.session_id == waiter_sid) {
                    let s = SessionRef {
                        peer_id: peer_id.to_string(),
                        session_id: waiter_sid,
                        title: Some("Active Antigravity inbox".to_string()),
                        workspace_path: None,
                        run_state: RunState::Idle,
                        updated_at: now_unix_secs(),
                        summary: None,
                    };
                    let _ = self.store.upsert_session(&s);
                    merged.push(s);
                }
            }
            if merged.is_empty() {
                for s in scan_transcript_sessions_fallback() {
                    let _ = self.store.upsert_session(&s);
                    merged.push(s);
                }
            }
            return Ok(merged);
        }

        self.store.list_sessions(Some(peer_id))
    }
}

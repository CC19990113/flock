use flock_adapter_codex::{
    InteractiveApprovalCallback, InteractiveApprovalRequest, InteractiveApprovalResponse,
};
use flock_core::{
    ApprovalBlockedPayload, FlockError, Result, RoomApproval, RoomApprovalDecision,
    RoomApprovalKind, RoomApprovalScope, RoomApprovalSource, RoomApprovalStatus, WsUiEvent,
    now_unix_ms,
};
use flock_store::FlockStore;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{broadcast, oneshot};
use uuid::Uuid;

pub const DEFAULT_APPROVAL_TIMEOUT_SECS: u64 = 300;
pub const MAX_APPROVAL_TIMEOUT_SECS: u64 = 3600;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovalResolution {
    pub decision: RoomApprovalDecision,
    pub note: Option<String>,
    pub scope: RoomApprovalScope,
}

#[derive(Default)]
pub struct ApprovalBroker {
    waiters: Mutex<HashMap<String, oneshot::Sender<ApprovalResolution>>>,
}

impl ApprovalBroker {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(&self, id: &str) -> oneshot::Receiver<ApprovalResolution> {
        let (tx, rx) = oneshot::channel();
        let mut map = self.waiters.lock().unwrap_or_else(|e| e.into_inner());
        map.insert(id.to_string(), tx);
        rx
    }

    pub fn take_waiter(&self, id: &str) -> Option<oneshot::Sender<ApprovalResolution>> {
        let mut map = self.waiters.lock().unwrap_or_else(|e| e.into_inner());
        map.remove(id)
    }

    /// Persists a pending approval, registers an in-memory waiter before publication, and
    /// broadcasts `WsUiEvent::ApprovalRequested`.
    pub fn create_and_register(
        &self,
        store: &FlockStore,
        ui_tx: &broadcast::Sender<WsUiEvent>,
        approval: RoomApproval,
    ) -> Result<(RoomApproval, oneshot::Receiver<ApprovalResolution>)> {
        let rx = self.register(&approval.id);
        if let Err(err) = store.insert_room_approval(&approval) {
            let _ = self.take_waiter(&approval.id);
            return Err(err);
        }
        let _ = ui_tx.send(WsUiEvent::ApprovalRequested(approval.clone()));
        Ok((approval, rx))
    }

    /// Waits for a registered approval decision up to `timeout`. On timeout or cancelled waiter,
    /// atomically marks the approval `expired` in SQLite (if still `pending`) and broadcasts
    /// `WsUiEvent::ApprovalResolved`.
    pub async fn wait_for_resolution(
        &self,
        id: &str,
        rx: oneshot::Receiver<ApprovalResolution>,
        timeout: Duration,
        store: &FlockStore,
        ui_tx: &broadcast::Sender<WsUiEvent>,
    ) -> Option<ApprovalResolution> {
        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(resolution)) => Some(resolution),
            Ok(Err(_)) | Err(_) => {
                let _ = self.take_waiter(id);
                if let Ok(Some(expired)) = store.resolve_room_approval(
                    id,
                    RoomApprovalStatus::Expired,
                    Some("timed out"),
                    None,
                    now_unix_ms(),
                ) {
                    let _ = ui_tx.send(WsUiEvent::ApprovalResolved(expired));
                }
                None
            }
        }
    }

    /// Resolves a pending room approval, persists the terminal state, broadcasts
    /// `WsUiEvent::ApprovalResolved`, and wakes any awaiting RPC/MCP caller.
    pub fn resolve(
        &self,
        store: &FlockStore,
        ui_tx: &broadcast::Sender<WsUiEvent>,
        id: &str,
        decision: RoomApprovalDecision,
        note: Option<String>,
        scope: Option<RoomApprovalScope>,
    ) -> Result<RoomApproval> {
        let Some(existing) = store.get_room_approval(id)? else {
            return Err(FlockError::NotFound(format!(
                "room approval '{id}' not found"
            )));
        };
        if existing.status != RoomApprovalStatus::Pending {
            return Err(FlockError::InvalidRequest(format!(
                "room approval '{id}' is already {}",
                existing.status
            )));
        }
        let effective_scope = scope.unwrap_or(RoomApprovalScope::Once);
        let updated = store
            .resolve_room_approval(
                id,
                decision.to_status(),
                note.as_deref(),
                Some(effective_scope),
                now_unix_ms(),
            )?
            .ok_or_else(|| {
                FlockError::InvalidRequest(format!("room approval '{id}' is already resolved"))
            })?;
        let _ = ui_tx.send(WsUiEvent::ApprovalResolved(updated.clone()));
        if let Some(tx) = self.take_waiter(id) {
            let _ = tx.send(ApprovalResolution {
                decision,
                note: updated.decision_note.clone(),
                scope: effective_scope,
            });
        }
        Ok(updated)
    }

    /// Records a room-scoped `adapter_blocked` approval item when an adapter reports an
    /// out-of-band approval prompt over WebSocket so the room lights up its blue indicator.
    pub fn record_adapter_blocked(
        &self,
        store: &FlockStore,
        ui_tx: &broadcast::Sender<WsUiEvent>,
        payload: &ApprovalBlockedPayload,
    ) -> Result<Option<RoomApproval>> {
        let Some(room_id) = payload
            .room_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            return Ok(None);
        };
        let session_id = {
            let trimmed = payload.session_id.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_string())
        };
        let detail = {
            let trimmed = payload.reason.trim();
            if trimmed.is_empty() {
                format!("{} is waiting for approval in its host UI", payload.peer_id)
            } else {
                trimmed.to_string()
            }
        };
        let approval = RoomApproval {
            id: format!("appr-{}", Uuid::new_v4()),
            room_id: room_id.to_string(),
            peer_id: payload.peer_id.clone(),
            session_id,
            source: RoomApprovalSource::AdapterBlocked,
            kind: RoomApprovalKind::Custom,
            title: format!("{} approval required", payload.peer_id),
            detail,
            payload_json: serde_json::to_string(payload).ok(),
            status: RoomApprovalStatus::Pending,
            decision_note: None,
            scope: None,
            created_at: now_unix_ms(),
            resolved_at: None,
        };
        store.insert_room_approval(&approval)?;
        let _ = ui_tx.send(WsUiEvent::ApprovalRequested(approval.clone()));
        Ok(Some(approval))
    }
}

/// Builds the async Codex `app-server` callback routing bidirectional approval RPCs through
/// [`ApprovalBroker`] and room-level UI events.
pub fn build_codex_interactive_callback(
    broker: Arc<ApprovalBroker>,
    store: FlockStore,
    ui_tx: broadcast::Sender<WsUiEvent>,
) -> InteractiveApprovalCallback {
    Arc::new(move |req: InteractiveApprovalRequest| {
        let broker = Arc::clone(&broker);
        let store = store.clone();
        let ui_tx = ui_tx.clone();
        Box::pin(async move {
            let room_id = req.ctx.room_id.as_deref().map(str::trim).filter(|s| !s.is_empty())?;
            let session_id = {
                let s = req.ctx.session_id.trim();
                (!s.is_empty()).then(|| s.to_string())
            };
            let approval = RoomApproval {
                id: format!("appr-{}", Uuid::new_v4()),
                room_id: room_id.to_string(),
                peer_id: req.ctx.peer_id.clone(),
                session_id,
                source: RoomApprovalSource::CodexRpc,
                kind: req.kind,
                title: req.title,
                detail: req.detail,
                payload_json: serde_json::to_string(&serde_json::json!({
                    "rpc_id": req.rpc_id,
                    "method": req.method,
                    "params": req.payload,
                }))
                .ok(),
                status: RoomApprovalStatus::Pending,
                decision_note: None,
                scope: None,
                created_at: now_unix_ms(),
                resolved_at: None,
            };
            let (stored, rx) = broker.create_and_register(&store, &ui_tx, approval).ok()?;
            let res = broker
                .wait_for_resolution(
                    &stored.id,
                    rx,
                    Duration::from_secs(DEFAULT_APPROVAL_TIMEOUT_SECS),
                    &store,
                    &ui_tx,
                )
                .await?;
            Some(InteractiveApprovalResponse {
                decision: res.decision,
                note: res.note,
                scope: res.scope,
            })
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn new_pending(id: &str, room_id: &str) -> RoomApproval {
        RoomApproval {
            id: id.to_string(),
            room_id: room_id.to_string(),
            peer_id: "chatgpt".to_string(),
            session_id: Some("sess-1".to_string()),
            source: RoomApprovalSource::Mcp,
            kind: RoomApprovalKind::Command,
            title: "Run command".to_string(),
            detail: "cargo check".to_string(),
            payload_json: None,
            status: RoomApprovalStatus::Pending,
            decision_note: None,
            scope: None,
            created_at: now_unix_ms(),
            resolved_at: None,
        }
    }

    #[tokio::test]
    async fn broker_resolve_wakes_waiter_and_broadcasts_events() {
        let store = FlockStore::open_in_memory().unwrap();
        let (ui_tx, mut rx_ui) = broadcast::channel::<WsUiEvent>(16);
        let broker = Arc::new(ApprovalBroker::new());

        let (stored, waiter) = broker
            .create_and_register(&store, &ui_tx, new_pending("appr-ok", "room-1"))
            .unwrap();
        assert_eq!(stored.status, RoomApprovalStatus::Pending);

        let b2 = Arc::clone(&broker);
        let s2 = store.clone();
        let tx2 = ui_tx.clone();
        let handle = tokio::spawn(async move {
            b2.wait_for_resolution("appr-ok", waiter, Duration::from_secs(5), &s2, &tx2)
                .await
        });

        tokio::task::yield_now().await;
        let resolved = broker
            .resolve(
                &store,
                &ui_tx,
                "appr-ok",
                RoomApprovalDecision::Approve,
                Some("go ahead".into()),
                Some(RoomApprovalScope::Session),
            )
            .unwrap();
        assert_eq!(resolved.status, RoomApprovalStatus::Approved);
        assert_eq!(resolved.scope, Some(RoomApprovalScope::Session));

        let res = handle.await.unwrap().expect("waiter should receive decision");
        assert_eq!(res.decision, RoomApprovalDecision::Approve);
        assert_eq!(res.note.as_deref(), Some("go ahead"));
        assert_eq!(res.scope, RoomApprovalScope::Session);

        assert!(matches!(rx_ui.recv().await.unwrap(), WsUiEvent::ApprovalRequested(a) if a.id == "appr-ok"));
        assert!(matches!(rx_ui.recv().await.unwrap(), WsUiEvent::ApprovalResolved(a) if a.id == "appr-ok" && a.status == RoomApprovalStatus::Approved));
    }

    #[tokio::test]
    async fn broker_timeout_marks_expired_and_adapter_blocked_records_room_approval() {
        let store = FlockStore::open_in_memory().unwrap();
        let (ui_tx, mut rx_ui) = broadcast::channel::<WsUiEvent>(16);
        let broker = ApprovalBroker::new();

        let (_, waiter) = broker
            .create_and_register(&store, &ui_tx, new_pending("appr-exp", "room-1"))
            .unwrap();
        let out = broker
            .wait_for_resolution("appr-exp", waiter, Duration::from_millis(25), &store, &ui_tx)
            .await;
        assert!(out.is_none());
        let saved = store.get_room_approval("appr-exp").unwrap().unwrap();
        assert_eq!(saved.status, RoomApprovalStatus::Expired);
        assert!(matches!(rx_ui.recv().await.unwrap(), WsUiEvent::ApprovalRequested(_)));
        assert!(matches!(rx_ui.recv().await.unwrap(), WsUiEvent::ApprovalResolved(a) if a.status == RoomApprovalStatus::Expired));

        // adapter_blocked without room_id is skipped.
        let skipped = broker
            .record_adapter_blocked(
                &store,
                &ui_tx,
                &ApprovalBlockedPayload {
                    peer_id: "claude".into(),
                    session_id: "s1".into(),
                    room_id: None,
                    reason: "needs confirm".into(),
                    request_id: None,
                },
            )
            .unwrap();
        assert!(skipped.is_none());

        // adapter_blocked with room_id persists pending approval and broadcasts.
        let recorded = broker
            .record_adapter_blocked(
                &store,
                &ui_tx,
                &ApprovalBlockedPayload {
                    peer_id: "claude".into(),
                    session_id: "s1".into(),
                    room_id: Some("room-2".into()),
                    reason: "Allow bash tool?".into(),
                    request_id: Some("req-9".into()),
                },
            )
            .unwrap()
            .expect("should record");
        assert_eq!(recorded.source, RoomApprovalSource::AdapterBlocked);
        assert_eq!(recorded.status, RoomApprovalStatus::Pending);
        assert_eq!(recorded.room_id, "room-2");
        assert!(matches!(rx_ui.recv().await.unwrap(), WsUiEvent::ApprovalRequested(a) if a.id == recorded.id));
    }
}

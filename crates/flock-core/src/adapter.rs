use crate::types::{
    ChatMessage, HarnessKind, PeerProfile, SessionFilter, SessionRef, SessionStrategy, TokenUsage,
};
use crate::wire::WsAdapterMessage;
use crate::Result;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::time::Duration;

/// Lightweight WebSocket adapter transport boundary between Flock Hub's `/ws/adapter/:peer_id`
/// bus and WS-driven runtime adapters (e.g. `flock-adapter-dsh`).
///
/// Intentionally free of HTTP/WS server framework types (`axum`, `tokio-tungstenite`, etc.)
/// so `flock-core` and adapter crates remain completely decoupled from the hub transport layer.
#[async_trait]
pub trait WsAdapterTransport: Send + Sync {
    /// Returns `true` when `peer_id` currently has an active adapter WebSocket connection.
    async fn is_connected(&self, peer_id: &str) -> bool;

    /// Sends a correlated JSON-RPC request over the adapter WebSocket and awaits its response
    /// up to `timeout`.
    async fn send_rpc(
        &self,
        peer_id: &str,
        method: &str,
        params: serde_json::Value,
        timeout: Duration,
    ) -> Result<serde_json::Value>;

    /// Sends a raw [`WsAdapterMessage`] frame to the connected `peer_id` adapter.
    async fn send_message(&self, peer_id: &str, msg: WsAdapterMessage) -> Result<()>;
}

/// Effective inbound delivery transport advertised for a peer in `flock_roster`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InboundMode {
    /// Delivered directly into a live GUI session via hooks or WebSocket RPC (e.g. Antigravity / DSH).
    PushGui,
    /// Delivered by invoking a local CLI session sharing the peer's config dir (e.g. Claude / Codex / Grok / CodeBuddy CN).
    #[default]
    PushCli,
    /// Outbound-capable GUI peer without usable CLI/hook push; receives replies via `flock_wait_inbox` / `flock_room_history`.
    PullInbox,
}

/// Declarative runtime capability flags exposed by a [`HarnessRuntimeAdapter`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct AdapterCapabilities {
    pub supports_gui: bool,
    pub supports_cli: bool,
    pub supports_live_stream: bool,
    pub supports_hooks: bool,
    pub supports_native_wait_inbox: bool,
    #[serde(default)]
    pub supports_pull_inbox: bool,
}

/// Context passed when asking an adapter to resolve an `Auto` session target.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdapterRoutingContext {
    pub room_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caller_workspace: Option<String>,
    #[serde(default)]
    pub strategy: SessionStrategy,
}

/// Request handed to [`HarnessRuntimeAdapter::dispatch`] to deliver a batch of room messages.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdapterDispatchRequest {
    pub peer: PeerProfile,
    pub room_id: String,
    pub session_key: String,
    pub strategy: SessionStrategy,
    pub messages: Vec<ChatMessage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caller_workspace: Option<String>,
    pub is_new_session: bool,
    /// Optional per-dispatch CLI idle timeout override in seconds (e.g. Goal `lease_timeout_secs`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_secs: Option<u64>,
    /// Optional per-invocation model override passed to the harness CLI/RPC without
    /// modifying any local config file. `None` keeps the harness default behavior.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

/// Internal routing placeholders must never be used as native session IDs.
pub fn is_new_session_key(key: &str) -> bool {
    let key = key.trim();
    key == "__new__" || key.starts_with("__new__:")
}

/// Default display title for a conversation created for a room.
pub fn new_room_session_title(
    strategy: &SessionStrategy,
    room_id: &str,
    room_title: Option<&str>,
) -> String {
    if let SessionStrategy::New {
        title: Some(title), ..
    } = strategy
        && !title.trim().is_empty()
    {
        return title.trim().to_owned();
    }
    let title = room_title.unwrap_or_default().trim();
    let title = title.strip_prefix("[Remote] ").unwrap_or(title).trim();
    let room_suffix = title
        .strip_prefix("Room ")
        .or_else(|| title.strip_prefix("Flock: "))
        .unwrap_or(title);
    let machine_id = room_suffix.strip_prefix("room-").is_some_and(|suffix| {
        !suffix.is_empty() && suffix.chars().all(|c| c.is_ascii_hexdigit() || c == '-')
    });
    let placeholder = title.is_empty()
        || title == "Room"
        || title == "[Remote]"
        || room_suffix == room_id
        || machine_id
        || uuid::Uuid::parse_str(room_suffix).is_ok()
        || title == format!("Room {}", room_id.chars().take(12).collect::<String>());
    if placeholder {
        "[Flock] Conversation".to_owned()
    } else if title.starts_with("[Flock] ") {
        title.to_owned()
    } else {
        format!("[Flock] {title}")
    }
}

/// Resolves the default headless CLI idle timeout from `FLOCK_CLI_TIMEOUT_SECS` (clamped `60..=86_400`),
/// falling back to `default` when unset or invalid.
pub fn resolve_cli_idle_timeout(default: std::time::Duration) -> std::time::Duration {
    if let Ok(raw) = std::env::var("FLOCK_CLI_TIMEOUT_SECS")
        && let Ok(secs) = raw.trim().parse::<u64>()
    {
        return std::time::Duration::from_secs(secs.clamp(60, 86_400));
    }
    default
}

/// Default threshold (seconds) after which a `Busy` session with no new hook or transcript
/// activity is marked `stalled`.
pub const DEFAULT_STALLED_SESSION_SECS: u64 = 300;

/// Resolves the stalled-session threshold from `FLOCK_STALLED_SESSION_SECS` (clamped `30..=86_400`),
/// falling back to [`DEFAULT_STALLED_SESSION_SECS`] when unset or invalid.
pub fn resolve_stalled_session_secs() -> u64 {
    if let Ok(raw) = std::env::var("FLOCK_STALLED_SESSION_SECS")
        && let Ok(secs) = raw.trim().parse::<u64>()
    {
        return secs.clamp(30, 86_400);
    }
    DEFAULT_STALLED_SESSION_SECS
}

/// Computes the overall safety wall-clock ceiling (`idle_timeout * 6`) for active streaming CLI turns.
pub fn cli_wall_cap(idle_timeout: std::time::Duration) -> std::time::Duration {
    idle_timeout.saturating_mul(6)
}

/// Outcome returned by [`HarnessRuntimeAdapter::dispatch`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdapterDispatchOutcome {
    pub actual_session_id: String,
    pub channel: String,
    pub delivered: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub defer_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub direct_reply: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_usage: Option<TokenUsage>,
}

/// Clean runtime boundary between Flock Hub Core and a harness-specific runtime adapter.
///
/// Implementations live in dedicated adapter crates (e.g. `flock-adapter-antigravity`)
/// so Flock Hub Core stays free of harness-specific protocol, RPC, or CLI details.
#[async_trait]
pub trait HarnessRuntimeAdapter: Send + Sync {
    /// Harness kind handled by this adapter.
    fn kind(&self) -> HarnessKind;

    /// Runtime capabilities supported by this adapter.
    fn capabilities(&self) -> AdapterCapabilities;

    /// Returns `true` when the peer is currently reachable (GUI live, CLI binary ready, etc.).
    async fn is_online(&self, peer: &PeerProfile) -> bool;

    /// Returns `true` when `dispatch()` can actively push inbound turns right now
    /// (returns `false` for outbound-capable GUI peers lacking usable CLI or GUI push hooks).
    async fn can_push_inbound(&self, _peer: &PeerProfile) -> bool {
        true
    }

    /// Lists known sessions for `peer`, filtered according to `filter`.
    async fn list_sessions(
        &self,
        peer: &PeerProfile,
        filter: &SessionFilter,
    ) -> Result<Vec<SessionRef>>;

    /// Picks the best existing session ID for `SessionStrategy::Auto`, or `None` if a new
    /// session should be created.
    async fn resolve_auto_session(
        &self,
        peer: &PeerProfile,
        ctx: &AdapterRoutingContext,
    ) -> Result<Option<String>>;

    /// Refreshes live run-state snapshots for the given `session_ids`.
    async fn refresh_session_states(
        &self,
        peer: &PeerProfile,
        session_ids: &[String],
    ) -> Result<Vec<SessionRef>>;

    /// Returns `true` when `session_key` is idle and safe to receive a new prompt batch.
    async fn is_session_idle(&self, peer: &PeerProfile, session_key: &str) -> Result<bool>;

    /// Returns a human-readable explanation when `session_key` cannot accept a delivery right now.
    async fn session_wait_reason(&self, _peer: &PeerProfile, _session_key: &str) -> Option<String> {
        None
    }

    /// Returns `true` when `session_key` can be woken/resumed directly without waiting for a
    /// manual user turn or active `flock_wait_inbox` listener. Returns `false` for Desktop
    /// App-only sessions that cannot be resumed via CLI, allowing `SessionStrategy::Auto` to
    /// fall back to creating a new conversation when `allow_new_session` is enabled.
    async fn can_resume_session(&self, _peer: &PeerProfile, _session_key: &str) -> bool {
        true
    }

    /// Dispatches one debounced batch of room messages to the harness.
    async fn dispatch(&self, req: AdapterDispatchRequest) -> Result<AdapterDispatchOutcome>;

    /// Best-effort cancellation of an active session/turn (e.g. WS `cancel_session` RPC).
    async fn cancel_session(&self, _peer: &PeerProfile, _session_id: &str) -> Result<()> {
        Ok(())
    }

    /// Hook notified whenever `peer_id` emits an outbound message (e.g. to stop a live tailer).
    async fn on_outbound_message(&self, _peer_id: &str, _message: &ChatMessage) {}

    /// Optional hook notified when the hub receives an inbound [`WsAdapterMessage`] for `peer_id`
    /// (e.g. adapter-specific `TurnCompleted` post-processing).
    async fn on_ws_message(
        &self,
        _peer_id: &str,
        _message: &WsAdapterMessage,
    ) -> Result<()> {
        Ok(())
    }
}

use crate::{RoomApprovalDecision, RoomApprovalKind, RoomApprovalScope};
use serde_json::Value;
use std::{future::Future, pin::Pin, sync::Arc};

/// Flock routing context attached to an active `codex app-server` turn.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct ElicitationRequestContext {
    pub peer_id: String,
    pub session_id: String,
    pub room_id: Option<String>,
    pub message_id: Option<String>,
    pub request_id: Option<String>,
}

impl ElicitationRequestContext {
    pub fn new(
        peer_id: impl Into<String>,
        session_id: impl Into<String>,
        room_id: Option<String>,
        message_id: Option<String>,
    ) -> Self {
        Self {
            peer_id: peer_id.into(),
            session_id: session_id.into(),
            room_id,
            message_id,
            request_id: None,
        }
    }

    pub fn with_request_id(mut self, request_id: impl Into<String>) -> Self {
        let id = request_id.into();
        let trimmed = id.trim();
        if !trimmed.is_empty() {
            self.request_id = Some(trimmed.to_string());
        }
        self
    }
}

/// Request payload forwarded to an [`InteractiveApprovalCallback`] when a Codex `app-server`
/// approval RPC cannot be auto-resolved by policy or `skip_permissions`.
#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct InteractiveApprovalRequest {
    pub rpc_id: String,
    pub method: String,
    pub kind: RoomApprovalKind,
    pub title: String,
    pub detail: String,
    pub payload: Value,
    pub ctx: ElicitationRequestContext,
}

/// User decision returned by an [`InteractiveApprovalCallback`].
#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct InteractiveApprovalResponse {
    pub decision: RoomApprovalDecision,
    pub note: Option<String>,
    pub scope: RoomApprovalScope,
}

/// Optional async callback suspending a `codex app-server` approval RPC until the room user
/// approves, denies, or the approval request times out (`None` -> safe decline).
pub type InteractiveApprovalCallback = Arc<
    dyn Fn(
            InteractiveApprovalRequest,
        ) -> Pin<Box<dyn Future<Output = Option<InteractiveApprovalResponse>> + Send>>
        + Send
        + Sync,
>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adapter_dto_serde_roundtrip() {
        let caps = AdapterCapabilities {
            supports_gui: true,
            supports_cli: true,
            supports_live_stream: true,
            supports_hooks: true,
            supports_native_wait_inbox: true,
            supports_pull_inbox: true,
        };
        let encoded = serde_json::to_string(&caps).unwrap();
        let decoded: AdapterCapabilities = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded, caps);

        let outcome = AdapterDispatchOutcome {
            actual_session_id: "conv-123".to_string(),
            channel: "app".to_string(),
            delivered: true,
            defer_reason: None,
            direct_reply: None,
            token_usage: None,
        };
        let encoded_out = serde_json::to_string(&outcome).unwrap();
        let decoded_out: AdapterDispatchOutcome = serde_json::from_str(&encoded_out).unwrap();
        assert_eq!(decoded_out, outcome);
    }

    #[test]
    fn ws_adapter_transport_and_runtime_adapter_are_object_safe() {
        fn _assert_transport_obj_safe(_: &dyn WsAdapterTransport) {}
        fn _assert_runtime_obj_safe(_: &dyn HarnessRuntimeAdapter) {}
    }

    #[test]
    fn new_session_title_uses_the_room_title_and_falls_back_for_placeholders() {
        let auto = SessionStrategy::Auto;
        for (title, expected) in [
            (Some("Build Flock"), "[Flock] Build Flock"),
            (Some("Flock: room-1234567890"), "[Flock] Conversation"),
            (Some("Room cleanup"), "[Flock] Room cleanup"),
            (Some("[Remote] Room room-1234567"), "[Flock] Conversation"),
            (Some("[Remote] Build Flock"), "[Flock] Build Flock"),
            (Some("Room room-1234567"), "[Flock] Conversation"),
            (Some("room-1234567890"), "[Flock] Conversation"),
            (Some(" "), "[Flock] Conversation"),
            (None, "[Flock] Conversation"),
        ] {
            assert_eq!(
                new_room_session_title(&auto, "room-1234567890", title),
                expected
            );
        }
        let explicit = SessionStrategy::New {
            title: Some("Custom title".into()),
            cwd: None,
        };
        assert_eq!(
            new_room_session_title(&explicit, "room-1234567890", Some("Build Flock")),
            "Custom title"
        );
    }
}

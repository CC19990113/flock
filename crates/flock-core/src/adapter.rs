use crate::types::{
    ChatMessage, HarnessKind, PeerProfile, SessionFilter, SessionRef, SessionStrategy,
};
use crate::Result;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};

/// Declarative runtime capability flags exposed by a [`HarnessRuntimeAdapter`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct AdapterCapabilities {
    pub supports_gui: bool,
    pub supports_cli: bool,
    pub supports_live_stream: bool,
    pub supports_hooks: bool,
    pub supports_native_wait_inbox: bool,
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

    /// Dispatches one debounced batch of room messages to the harness.
    async fn dispatch(&self, req: AdapterDispatchRequest) -> Result<AdapterDispatchOutcome>;

    /// Hook notified whenever `peer_id` emits an outbound message (e.g. to stop a live tailer).
    async fn on_outbound_message(&self, _peer_id: &str, _message: &ChatMessage) {}
}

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
        };
        let encoded_out = serde_json::to_string(&outcome).unwrap();
        let decoded_out: AdapterDispatchOutcome = serde_json::from_str(&encoded_out).unwrap();
        assert_eq!(decoded_out, outcome);
    }
}

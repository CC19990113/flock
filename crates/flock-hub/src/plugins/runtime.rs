use super::process::Client;
use async_trait::async_trait;
use flock_core::*;
use flock_plugin::Op;
use std::sync::Arc;

pub(super) struct Runtime {
    pub client: Arc<Client>,
    pub caps: AdapterCapabilities,
}

#[async_trait]
impl HarnessRuntimeAdapter for Runtime {
    fn kind(&self) -> HarnessKind {
        self.client.spec().kind
    }
    fn capabilities(&self) -> AdapterCapabilities {
        self.caps
    }
    async fn is_online(&self, peer: &PeerProfile) -> bool {
        self.client
            .call(Op::Online(peer.clone()))
            .await
            .unwrap_or(false)
    }
    async fn can_push_inbound(&self, peer: &PeerProfile) -> bool {
        self.client
            .call(Op::CanPush(peer.clone()))
            .await
            .unwrap_or(false)
    }
    async fn list_sessions(
        &self,
        peer: &PeerProfile,
        filter: &SessionFilter,
    ) -> Result<Vec<SessionRef>> {
        self.client
            .call(Op::Sessions(peer.clone(), filter.clone()))
            .await
    }
    async fn resolve_auto_session(
        &self,
        peer: &PeerProfile,
        ctx: &AdapterRoutingContext,
    ) -> Result<Option<String>> {
        self.client
            .call(Op::Resolve(peer.clone(), ctx.clone()))
            .await
    }
    async fn refresh_session_states(
        &self,
        peer: &PeerProfile,
        ids: &[String],
    ) -> Result<Vec<SessionRef>> {
        self.client
            .call(Op::Refresh(peer.clone(), ids.to_vec()))
            .await
    }
    async fn is_session_idle(&self, peer: &PeerProfile, key: &str) -> Result<bool> {
        self.client.call(Op::Idle(peer.clone(), key.into())).await
    }
    async fn session_wait_reason(&self, peer: &PeerProfile, key: &str) -> Option<String> {
        self.client
            .call(Op::WaitReason(peer.clone(), key.into()))
            .await
            .unwrap_or_else(|err| Some(err.to_string()))
    }
    async fn can_resume_session(&self, peer: &PeerProfile, key: &str) -> bool {
        self.client
            .call(Op::Resume(peer.clone(), key.into()))
            .await
            .unwrap_or(false)
    }
    async fn dispatch(&self, req: AdapterDispatchRequest) -> Result<AdapterDispatchOutcome> {
        self.client.call(Op::Dispatch(Box::new(req))).await
    }
    async fn cancel_session(&self, peer: &PeerProfile, key: &str) -> Result<()> {
        self.client.call(Op::Cancel(peer.clone(), key.into())).await
    }
    async fn on_outbound_message(&self, peer: &str, message: &ChatMessage) {
        let _ = self
            .client
            .call::<()>(Op::Outbound(peer.into(), message.clone()))
            .await;
    }
    async fn on_ws_message(&self, peer: &str, msg: &WsAdapterMessage) -> Result<()> {
        self.client.call(Op::Ws(peer.into(), msg.clone())).await
    }
}

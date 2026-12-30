//! Versioned, private stdio protocol. No listening port or shared credentials.
use flock_assets::McpTransport;
use flock_core::*;
use flock_installer::InstallerPaths;
use flock_sessiongraph::{
    DiscoveredSession, ParseLimits, SessionGraphConfig, WorkRecordRequest, write::ExistingIndex,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::PathBuf;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWrite, AsyncWriteExt};

mod worker;
pub use worker::{Components, Context, Extension, serve};

pub const PROTOCOL: u32 = 1;
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
const MAX_FRAME: u64 = 64 * 1024 * 1024;

#[derive(Serialize, Deserialize)]
pub struct Init {
    pub protocol: u32,
    pub paths: InstallerPaths,
    pub attach_store: bool,
}

#[derive(Serialize, Deserialize)]
pub struct Hello {
    pub protocol: u32,
    pub version: String,
    pub kind: HarnessKind,
    pub installer: String,
    pub peer: String,
    pub source: String,
    pub capabilities: AdapterCapabilities,
}

#[derive(Serialize, Deserialize)]
pub enum Op {
    Detect,
    Apply(bool, Option<PathBuf>),
    Rollback(bool, Option<PathBuf>),
    Doctor,
    McpTargets,
    SkillTargets,
    SkillDir,
    HostBound(McpTransport, Option<Value>),
    Root(SessionGraphConfig),
    Scan(SessionGraphConfig, Option<ExistingIndex>),
    Workspaces(SessionGraphConfig),
    Parse(DiscoveredSession, ParseLimits),
    Locate(SessionGraphConfig, String),
    WorkRecord(PathBuf, WorkRecordRequest),
    Raw(PathBuf, i64),
    Online(PeerProfile),
    CanPush(PeerProfile),
    Sessions(PeerProfile, SessionFilter),
    Resolve(PeerProfile, AdapterRoutingContext),
    Refresh(PeerProfile, Vec<String>),
    Idle(PeerProfile, String),
    WaitReason(PeerProfile, String),
    Resume(PeerProfile, String),
    Dispatch(Box<AdapterDispatchRequest>),
    Cancel(PeerProfile, String),
    Outbound(String, ChatMessage),
    Ws(String, WsAdapterMessage),
    Extension(String, Value),
}

#[derive(Serialize, Deserialize)]
pub enum Callback {
    Connected(String),
    Rpc(String, String, Value, std::time::Duration),
    Message(String, WsAdapterMessage),
    Approval(InteractiveApprovalRequest),
}

#[derive(Serialize, Deserialize)]
pub enum Input {
    Request(u64, Box<Op>),
    Abort(u64),
    Callback(u64, Reply),
}

#[derive(Serialize, Deserialize)]
pub enum Output {
    Reply(u64, Reply),
    Callback(u64, Box<Callback>),
    Event(Box<WsUiEvent>),
    Wake,
    Turn(antigravity::AntigravityTurnReply),
}

pub type Reply = std::result::Result<Value, Failure>;

#[derive(Serialize, Deserialize, Debug)]
pub enum Failure {
    Invalid(String),
    Missing(String),
    Denied(String),
    Internal(String),
}

impl From<FlockError> for Failure {
    fn from(err: FlockError) -> Self {
        match err {
            FlockError::InvalidRequest(s) => Self::Invalid(s),
            FlockError::NotFound(s) => Self::Missing(s),
            FlockError::PermissionDenied(s) => Self::Denied(s),
            FlockError::Internal(s) => Self::Internal(s),
            other => Self::Internal(other.to_string()),
        }
    }
}

impl From<Failure> for FlockError {
    fn from(err: Failure) -> Self {
        match err {
            Failure::Invalid(s) => Self::InvalidRequest(s),
            Failure::Missing(s) => Self::NotFound(s),
            Failure::Denied(s) => Self::PermissionDenied(s),
            Failure::Internal(s) => Self::Internal(s),
        }
    }
}

pub async fn send<W: AsyncWrite + Unpin, T: Serialize>(out: &mut W, msg: &T) -> Result<()> {
    let mut bytes = serde_json::to_vec(msg)?;
    bytes.push(b'\n');
    if bytes.len() as u64 > MAX_FRAME {
        return Err(FlockError::Internal("adapter frame too large".into()));
    }
    out.write_all(&bytes).await?;
    out.flush().await?;
    Ok(())
}

pub async fn read<R: AsyncBufRead + Unpin, T: serde::de::DeserializeOwned>(
    input: &mut R,
) -> Result<T> {
    let mut line = Vec::new();
    input.take(MAX_FRAME).read_until(b'\n', &mut line).await?;
    if line.last() != Some(&b'\n') {
        return Err(FlockError::Internal(
            "adapter exited or frame exceeded limit".into(),
        ));
    }
    Ok(serde_json::from_slice(&line)?)
}

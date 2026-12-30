//! Public wire contract for the Antigravity hook and inbox endpoints.
use crate::ChatMessage;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::fmt;

/// Request body for `POST /register-env` (in-memory ONLY, never written to disk or logs).
#[derive(Clone, Serialize, Deserialize)]
pub struct RegisterAntigravityEnvRequest {
    pub conversation_id: String,
    pub ls_address: String,
    pub csrf_token: String,
    #[serde(default)]
    pub project_id: Option<String>,
}

impl fmt::Debug for RegisterAntigravityEnvRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RegisterAntigravityEnvRequest")
            .field("conversation_id", &self.conversation_id)
            .field("ls_address", &self.ls_address)
            .field("csrf_token", &"[REDACTED]")
            .field("project_id", &self.project_id)
            .finish()
    }
}

/// Query parameters for `GET /wait-inbox`.
#[derive(Debug, Clone, Deserialize)]
pub struct WaitInboxQuery {
    pub session: String,
    #[serde(default = "default_wait_timeout")]
    pub timeout_secs: u64,
}

fn default_wait_timeout() -> u64 {
    300
}

/// Response payload for `GET /wait-inbox` and native MCP `flock_wait_inbox`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WaitInboxResponse {
    pub session_id: String,
    pub messages: Vec<ChatMessage>,
    pub timed_out: bool,
}

/// Optional Language Server environment variables forwarded by `flock agy hook` when
/// `ANTIGRAVITY_LS_ADDRESS` & `ANTIGRAVITY_CSRF_TOKEN` are present in the hook environment.
#[derive(Clone, Serialize, Deserialize)]
pub struct AntigravityHookLsEnv {
    pub ls_address: String,
    pub csrf_token: String,
    #[serde(default)]
    pub project_id: Option<String>,
}

impl fmt::Debug for AntigravityHookLsEnv {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AntigravityHookLsEnv")
            .field("ls_address", &self.ls_address)
            .field("csrf_token", &"[REDACTED]")
            .field("project_id", &self.project_id)
            .finish()
    }
}

/// Antigravity camelCase lifecycle hook payload forwarded verbatim from `hooks.json` stdin.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AntigravityHookPayload {
    #[serde(default)]
    pub hook_event_name: Option<String>,
    #[serde(default)]
    pub conversation_id: Option<String>,
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default)]
    pub workspace_paths: Vec<String>,
    #[serde(default)]
    pub transcript_path: Option<String>,
    #[serde(default)]
    pub artifact_directory_path: Option<String>,
    #[serde(default)]
    pub model_name: Option<String>,
    #[serde(default)]
    pub last_user_input: Option<String>,
    #[serde(default)]
    pub invocation_num: Option<i64>,
    #[serde(default)]
    pub initial_num_steps: Option<i64>,
    #[serde(default)]
    pub execution_num: Option<i64>,
    #[serde(default)]
    pub termination_reason: Option<String>,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub fully_idle: Option<bool>,
    #[serde(default)]
    pub continuation_active: Option<bool>,
}

/// Request body for `POST /hook` (sent by `flock agy hook --event <Event>`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AntigravityHookRequest {
    #[serde(default)]
    pub event: String,
    #[serde(default)]
    pub payload: AntigravityHookPayload,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ls_env: Option<AntigravityHookLsEnv>,
}

/// Query parameters for `GET /sidecar/next-command`.
#[derive(Debug, Clone, Deserialize)]
pub struct SidecarNextCommandQuery {
    #[serde(default = "default_sidecar_timeout")]
    pub timeout_secs: u64,
    #[serde(default = "default_true")]
    pub agentapi_available: bool,
}

fn default_sidecar_timeout() -> u64 {
    60
}

fn default_true() -> bool {
    true
}

/// Command pushed from `flockd` to the Antigravity `flock-wake` plugin sidecar.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SidecarCommand {
    pub command_id: String,
    pub kind: String,
    pub conversation_id: String,
    pub prompt: String,
}

/// Response payload for `GET /sidecar/next-command`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SidecarNextCommandResponse {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<SidecarCommand>,
    pub timed_out: bool,
}

/// Result reported back by the Antigravity `flock-wake` sidecar via `POST /sidecar/result`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SidecarCommandResultRequest {
    pub command_id: String,
    pub ok: bool,
    /// The process may have delivered the prompt before its status was lost.
    #[serde(default)]
    pub uncertain: bool,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub stdout: Option<String>,
    #[serde(default)]
    pub stderr: Option<String>,
}

/// Response body returned by `POST /hook` — directly emitted on stdout by `flock agy hook`
/// and consumed by Antigravity's `hooks.json` runner.
///
/// Serializes to `{}` when no fields are set.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AntigravityHookResponse {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "injectSteps"
    )]
    pub inject_steps: Option<Vec<Value>>,
}

impl AntigravityHookResponse {
    pub fn empty() -> Self {
        Self::default()
    }

    pub fn continue_with_reason(reason: String) -> Self {
        Self {
            decision: Some("continue".to_string()),
            reason: Some(reason),
            inject_steps: None,
        }
    }

    /// Returns a strict `PreInvocationHookResult` payload injecting a single `systemMessage` step.
    pub fn inject_system_message(text: String) -> Self {
        Self {
            decision: None,
            reason: None,
            inject_steps: Some(vec![json!({
                "systemMessage": {
                    "systemMessage": text
                }
            })]),
        }
    }
}

pub const SIDECAR_DELIVERY_UNCERTAIN: &str =
    "app_sidecar_uncertain: delivery could not be confirmed. Check the transcript before retrying.";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AntigravityTurnReply {
    pub peer_id: String,
    pub session_id: String,
    pub room_id: String,
    pub reply_to: String,
    pub source_from_peer: String,
    pub source_hop_count: u32,
    pub dispatch_started_at: i64,
    pub content: String,
}

pub fn validate_session_id(id: &str) -> bool {
    (1..=128).contains(&id.len())
        && id != "."
        && !id.contains("..")
        && id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b':' | b'-'))
}

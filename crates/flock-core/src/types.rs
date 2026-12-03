use crate::paths::{DEFAULT_DEBOUNCE_MS, DEFAULT_MAX_AUTONOMOUS_HOPS};
use serde::{Deserialize, Deserializer, Serialize};
use std::fmt;

fn default_true() -> bool {
    true
}

fn default_max_autonomous_hops() -> u32 {
    DEFAULT_MAX_AUTONOMOUS_HOPS
}

fn default_debounce_ms() -> u64 {
    DEFAULT_DEBOUNCE_MS
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HarnessKind {
    #[serde(alias = "Antigravity")]
    Antigravity,
    #[serde(alias = "DshDesktop", alias = "dsh")]
    DshDesktop,
    #[serde(alias = "ClaudeCode", alias = "claude")]
    ClaudeCode,
    #[serde(alias = "Codex")]
    Codex,
    #[serde(alias = "OpenCode", alias = "opencode")]
    OpenCode,
    #[serde(alias = "GeminiCli", alias = "gemini")]
    GeminiCli,
    #[serde(alias = "Remote")]
    Remote,
}

impl fmt::Display for HarnessKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = match self {
            Self::Antigravity => "antigravity",
            Self::DshDesktop => "dsh_desktop",
            Self::ClaudeCode => "claude_code",
            Self::Codex => "codex",
            Self::OpenCode => "open_code",
            Self::GeminiCli => "gemini_cli",
            Self::Remote => "remote",
        };
        f.write_str(s)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PeerEndpoint {
    #[default]
    Local,
    Remote {
        url: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        auth_ref: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerPermissions {
    #[serde(default = "default_true")]
    pub can_be_called: bool,
    #[serde(default = "default_true")]
    pub can_initiate: bool,
    #[serde(default = "default_true")]
    pub allow_new_session: bool,
    #[serde(default = "default_true")]
    pub allow_reuse_session: bool,
    #[serde(default)]
    pub allowed_callers: Option<Vec<String>>,
    #[serde(default = "default_max_autonomous_hops")]
    pub max_autonomous_hops: u32,
    #[serde(default = "default_debounce_ms")]
    pub debounce_ms: u64,
}

impl Default for PeerPermissions {
    fn default() -> Self {
        Self {
            can_be_called: true,
            can_initiate: true,
            allow_new_session: true,
            allow_reuse_session: true,
            allowed_callers: None,
            max_autonomous_hops: DEFAULT_MAX_AUTONOMOUS_HOPS,
            debounce_ms: DEFAULT_DEBOUNCE_MS,
        }
    }
}

/// Communication-only peer profile.
/// Zero-Interference Invariant: never contains model, provider, API key, or preset fields.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerProfile {
    pub id: String,
    pub display_name: String,
    pub harness_kind: HarnessKind,
    #[serde(default)]
    pub capabilities: Vec<String>,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub endpoint: PeerEndpoint,
    #[serde(default)]
    pub permissions: PeerPermissions,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PeersConfig {
    #[serde(default)]
    pub peers: Vec<PeerProfile>,
}

pub fn default_peers() -> Vec<PeerProfile> {
    vec![
        PeerProfile {
            id: "antigravity".to_string(),
            display_name: "Antigravity".to_string(),
            harness_kind: HarnessKind::Antigravity,
            capabilities: vec![
                "coding".to_string(),
                "ide".to_string(),
                "terminal".to_string(),
                "subagents".to_string(),
            ],
            description: "Antigravity IDE agent peer".to_string(),
            endpoint: PeerEndpoint::Local,
            permissions: PeerPermissions::default(),
        },
        PeerProfile {
            id: "dsh".to_string(),
            display_name: "DSH Desktop".to_string(),
            harness_kind: HarnessKind::DshDesktop,
            capabilities: vec![
                "coding".to_string(),
                "workspace".to_string(),
                "sessions".to_string(),
                "tools".to_string(),
            ],
            description: "DeepSeek Harness Desktop agent peer".to_string(),
            endpoint: PeerEndpoint::Local,
            permissions: PeerPermissions::default(),
        },
    ]
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum RunState {
    #[serde(alias = "Idle", alias = "IDLE")]
    Idle,
    #[serde(alias = "Busy", alias = "BUSY")]
    Busy,
    #[serde(alias = "WaitingApproval", alias = "WAITING_APPROVAL")]
    WaitingApproval,
    #[default]
    #[serde(alias = "Offline", alias = "OFFLINE")]
    Offline,
}

impl fmt::Display for RunState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = match self {
            Self::Idle => "idle",
            Self::Busy => "busy",
            Self::WaitingApproval => "waiting_approval",
            Self::Offline => "offline",
        };
        f.write_str(s)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionRef {
    pub peer_id: String,
    pub session_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_path: Option<String>,
    #[serde(default)]
    pub run_state: RunState,
    #[serde(default)]
    pub updated_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Default)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SessionStrategy {
    #[default]
    Auto,
    New {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cwd: Option<String>,
    },
    Existing {
        session_id: String,
    },
}

impl<'de> Deserialize<'de> for SessionStrategy {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let val = serde_json::Value::deserialize(deserializer)?;
        match &val {
            serde_json::Value::Null => Ok(Self::Auto),
            serde_json::Value::String(s) if s.eq_ignore_ascii_case("auto") => Ok(Self::Auto),
            serde_json::Value::String(s) if s.eq_ignore_ascii_case("new") => Ok(Self::New {
                title: None,
                cwd: None,
            }),
            serde_json::Value::Object(map) => {
                // Support {"kind": "..."}, {"type": "..."}, or externally tagged {"Auto": ...}, {"New": ...}, {"Existing": ...}
                if let Some(kind) = map
                    .get("kind")
                    .or_else(|| map.get("type"))
                    .and_then(|v| v.as_str())
                {
                    match kind.to_ascii_lowercase().as_str() {
                        "auto" => return Ok(Self::Auto),
                        "new" => {
                            let title = map
                                .get("title")
                                .and_then(|v| v.as_str())
                                .map(str::to_string);
                            let cwd = map
                                .get("cwd")
                                .and_then(|v| v.as_str())
                                .map(str::to_string);
                            return Ok(Self::New { title, cwd });
                        }
                        "existing" => {
                            let session_id = map
                                .get("session_id")
                                .and_then(|v| v.as_str())
                                .ok_or_else(|| {
                                    serde::de::Error::missing_field("session_id")
                                })?
                                .to_string();
                            return Ok(Self::Existing { session_id });
                        }
                        other => {
                            return Err(serde::de::Error::custom(format!(
                                "unknown session_strategy kind: {other}"
                            )));
                        }
                    }
                }
                if map.contains_key("Auto") || map.contains_key("auto") {
                    return Ok(Self::Auto);
                }
                if let Some(inner) = map.get("New").or_else(|| map.get("new")) {
                    let title = inner
                        .get("title")
                        .and_then(|v| v.as_str())
                        .map(str::to_string);
                    let cwd = inner
                        .get("cwd")
                        .and_then(|v| v.as_str())
                        .map(str::to_string);
                    return Ok(Self::New { title, cwd });
                }
                if let Some(inner) = map.get("Existing").or_else(|| map.get("existing")) {
                    let session_id = inner
                        .get("session_id")
                        .and_then(|v| v.as_str())
                        .ok_or_else(|| serde::de::Error::missing_field("session_id"))?
                        .to_string();
                    return Ok(Self::Existing { session_id });
                }
                if let Some(session_id) = map.get("session_id").and_then(|v| v.as_str()) {
                    return Ok(Self::Existing {
                        session_id: session_id.to_string(),
                    });
                }
                Err(serde::de::Error::custom(
                    "invalid session_strategy object",
                ))
            }
            _ => Err(serde::de::Error::custom("invalid session_strategy value")),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TargetRoute {
    pub peer_id: String,
    #[serde(default)]
    pub session_strategy: SessionStrategy,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryStatus {
    #[serde(alias = "Queued")]
    Queued,
    #[serde(alias = "WaitingIdle")]
    WaitingIdle,
    #[serde(alias = "Debouncing")]
    Debouncing,
    #[serde(alias = "Dispatched")]
    Dispatched,
    #[serde(alias = "Delivered")]
    Delivered,
    #[serde(alias = "Failed")]
    Failed,
    #[serde(alias = "Cancelled")]
    Cancelled,
}

impl DeliveryStatus {
    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Delivered | Self::Failed | Self::Cancelled)
    }

    pub fn is_pending(self) -> bool {
        matches!(self, Self::Queued | Self::WaitingIdle | Self::Debouncing)
    }
}

impl fmt::Display for DeliveryStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = match self {
            Self::Queued => "queued",
            Self::WaitingIdle => "waiting_idle",
            Self::Debouncing => "debouncing",
            Self::Dispatched => "dispatched",
            Self::Delivered => "delivered",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        };
        f.write_str(s)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attachment {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mime_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uri: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Room {
    pub id: String,
    pub title: String,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatMessage {
    pub id: String,
    pub room_id: String,
    pub from_peer: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_session: Option<String>,
    pub content: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to: Option<String>,
    #[serde(default)]
    pub hop_count: u32,
    #[serde(default)]
    pub attachments: Vec<Attachment>,
    pub created_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeliveryRecord {
    pub id: String,
    pub message_id: String,
    pub room_id: String,
    pub from_peer: String,
    pub target_peer: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_session: Option<String>,
    #[serde(default)]
    pub session_strategy: SessionStrategy,
    pub status: DeliveryStatus,
    #[serde(default)]
    pub attempts: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub debounce_until: Option<i64>,
    pub created_at: i64,
    pub updated_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivered_at: Option<i64>,
}

// --- Shared Harness / Installer Types ---

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HarnessTarget {
    #[serde(alias = "All")]
    All,
    #[serde(alias = "Antigravity")]
    Antigravity,
    #[serde(alias = "DshDesktop", alias = "dsh")]
    DshDesktop,
}

impl fmt::Display for HarnessTarget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::All => f.write_str("all"),
            Self::Antigravity => f.write_str("antigravity"),
            Self::DshDesktop => f.write_str("dsh_desktop"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HarnessDetection {
    pub id: String,
    pub name: String,
    pub installed: bool,
    pub applied: bool,
    pub running: bool,
    pub details: String,
    pub phase2: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApplyResult {
    pub target: HarnessTarget,
    pub dry_run: bool,
    pub changed: bool,
    pub diff_preview: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backup_path: Option<String>,
    pub needs_restart: bool,
    pub message: String,
}

pub type ApplyPlan = ApplyResult;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DoctorCheck {
    pub name: String,
    pub ok: bool,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct DoctorReport {
    pub checks: Vec<DoctorCheck>,
}

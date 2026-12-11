use crate::paths::{
    DEFAULT_DEBOUNCE_MS, DEFAULT_MAX_AUTONOMOUS_HOPS, DEFAULT_MAX_RETRIES,
    DEFAULT_RETRY_BACKOFF_MS,
};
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

fn default_max_retries() -> u32 {
    DEFAULT_MAX_RETRIES
}

fn default_retry_backoff_ms() -> u64 {
    DEFAULT_RETRY_BACKOFF_MS
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HarnessKind {
    #[serde(alias = "Antigravity")]
    Antigravity,
    #[serde(alias = "DshDesktop", alias = "dsh")]
    DshDesktop,
    #[serde(
        rename = "chatgpt",
        alias = "ChatGpt",
        alias = "ChatGPT",
        alias = "codex",
        alias = "Codex"
    )]
    ChatGpt,
    #[serde(
        rename = "claude",
        alias = "Claude",
        alias = "claude_code",
        alias = "claude-code",
        alias = "ClaudeCode",
        alias = "claude_desktop",
        alias = "claude-desktop",
        alias = "ClaudeDesktop"
    )]
    Claude,
    #[serde(
        rename = "grok",
        alias = "Grok",
        alias = "grok_build",
        alias = "grok-build",
        alias = "grokbuild",
        alias = "GrokBuild",
        alias = "cursor",
        alias = "Cursor",
        alias = "cursor_agent",
        alias = "cursor-agent",
        alias = "CursorAgent",
        alias = "agent",
        alias = "Agent"
    )]
    Grok,
    #[serde(
        rename = "workbuddy",
        alias = "WorkBuddy",
        alias = "Workbuddy",
        alias = "work_buddy",
        alias = "work-buddy",
        alias = "workbuddy_app",
        alias = "workbuddy-app"
    )]
    WorkBuddy,
    #[serde(
        rename = "workbuddy_cli",
        alias = "WorkBuddyCli",
        alias = "WorkbuddyCli",
        alias = "work_buddy_cli",
        alias = "workbuddy-cli",
        alias = "work-buddy-cli",
        alias = "wb_cli",
        alias = "wb-cli"
    )]
    WorkBuddyCli,
    #[serde(
        rename = "workbuddy_ai",
        alias = "WorkBuddyAi",
        alias = "WorkBuddyAI",
        alias = "WorkbuddyAi",
        alias = "WorkbuddyAI",
        alias = "work_buddy_ai",
        alias = "workbuddy-ai",
        alias = "work-buddy-ai",
        alias = "workbuddy_ai_app",
        alias = "workbuddy-ai-app"
    )]
    WorkBuddyAi,
    #[serde(
        rename = "workbuddy_ai_cli",
        alias = "WorkBuddyAiCli",
        alias = "WorkBuddyAICli",
        alias = "WorkBuddyAICLI",
        alias = "work_buddy_ai_cli",
        alias = "workbuddy-ai-cli",
        alias = "work-buddy-ai-cli",
        alias = "wb_ai_cli",
        alias = "wb-ai-cli"
    )]
    WorkBuddyAiCli,
    #[serde(
        rename = "codebuddy_cn",
        alias = "CodeBuddyCn",
        alias = "CodeBuddyCN",
        alias = "CodebuddyCn",
        alias = "CodebuddyCN",
        alias = "code_buddy_cn",
        alias = "codebuddy-cn",
        alias = "code-buddy-cn",
        alias = "codebuddycn",
        alias = "CodeBuddyCNApp",
        alias = "codebuddy_cn_app",
        alias = "codebuddy-cn-app"
    )]
    CodeBuddyCn,
    #[serde(
        rename = "codebuddy_cn_cli",
        alias = "CodeBuddyCnCli",
        alias = "CodeBuddyCNCli",
        alias = "CodeBuddyCNCLI",
        alias = "code_buddy_cn_cli",
        alias = "codebuddy-cn-cli",
        alias = "code-buddy-cn-cli",
        alias = "codebuddycn_cli",
        alias = "codebuddycn-cli",
        alias = "buddycn",
        alias = "BuddyCn",
        alias = "BuddyCN",
        alias = "buddy_cn",
        alias = "buddy-cn"
    )]
    CodeBuddyCnCli,
    #[serde(
        rename = "codebuddy",
        alias = "CodeBuddy",
        alias = "Codebuddy",
        alias = "code_buddy",
        alias = "code-buddy",
        alias = "codebuddy_app",
        alias = "codebuddy-app"
    )]
    CodeBuddy,
    #[serde(
        rename = "codebuddy_cli",
        alias = "CodeBuddyCli",
        alias = "CodebuddyCli",
        alias = "CodeBuddyCLI",
        alias = "code_buddy_cli",
        alias = "codebuddy-cli",
        alias = "code-buddy-cli",
        alias = "buddy",
        alias = "Buddy",
        alias = "cbc",
        alias = "CBC"
    )]
    CodeBuddyCli,
    #[serde(alias = "Remote")]
    Remote,
}

impl fmt::Display for HarnessKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = match self {
            Self::Antigravity => "antigravity",
            Self::DshDesktop => "dsh_desktop",
            Self::ChatGpt => "chatgpt",
            Self::Claude => "claude",
            Self::Grok => "grok",
            Self::WorkBuddy => "workbuddy",
            Self::WorkBuddyCli => "workbuddy_cli",
            Self::WorkBuddyAi => "workbuddy_ai",
            Self::WorkBuddyAiCli => "workbuddy_ai_cli",
            Self::CodeBuddyCn => "codebuddy_cn",
            Self::CodeBuddyCnCli => "codebuddy_cn_cli",
            Self::CodeBuddy => "codebuddy",
            Self::CodeBuddyCli => "codebuddy_cli",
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DispatchPreference {
    #[default]
    AppFirst,
    AppOnly,
    CliOnly,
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
    #[serde(default = "default_max_retries")]
    pub max_retries: u32,
    #[serde(default = "default_retry_backoff_ms")]
    pub retry_backoff_ms: u64,
    #[serde(default)]
    pub dispatch_preference: DispatchPreference,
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
            max_retries: DEFAULT_MAX_RETRIES,
            retry_backoff_ms: DEFAULT_RETRY_BACKOFF_MS,
            dispatch_preference: DispatchPreference::AppFirst,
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
        PeerProfile {
            id: "chatgpt".to_string(),
            display_name: "ChatGPT".to_string(),
            harness_kind: HarnessKind::ChatGpt,
            capabilities: vec![
                "coding".to_string(),
                "terminal".to_string(),
                "workspace".to_string(),
                "sessions".to_string(),
            ],
            description: "ChatGPT (Codex CLI) agent peer".to_string(),
            endpoint: PeerEndpoint::Local,
            permissions: PeerPermissions::default(),
        },
        PeerProfile {
            id: "claude".to_string(),
            display_name: "Claude".to_string(),
            harness_kind: HarnessKind::Claude,
            capabilities: vec![
                "coding".to_string(),
                "terminal".to_string(),
                "workspace".to_string(),
                "sessions".to_string(),
            ],
            description: "Claude (Claude.app & Claude Code CLI) agent peer".to_string(),
            endpoint: PeerEndpoint::Local,
            permissions: PeerPermissions::default(),
        },
        PeerProfile {
            id: "grok".to_string(),
            display_name: "Grok Build".to_string(),
            harness_kind: HarnessKind::Grok,
            capabilities: vec![
                "coding".to_string(),
                "ide".to_string(),
                "terminal".to_string(),
                "workspace".to_string(),
                "sessions".to_string(),
            ],
            description: "Grok Build (Cursor IDE & Agent CLI) agent peer".to_string(),
            endpoint: PeerEndpoint::Local,
            permissions: PeerPermissions::default(),
        },
        PeerProfile {
            id: "workbuddy".to_string(),
            display_name: "WorkBuddy".to_string(),
            harness_kind: HarnessKind::WorkBuddy,
            capabilities: vec![
                "coding".to_string(),
                "workspace".to_string(),
                "sessions".to_string(),
                "tools".to_string(),
            ],
            description: "WorkBuddy Desktop agent peer".to_string(),
            endpoint: PeerEndpoint::Local,
            permissions: PeerPermissions::default(),
        },
        PeerProfile {
            id: "workbuddy_cli".to_string(),
            display_name: "WorkBuddy CLI".to_string(),
            harness_kind: HarnessKind::WorkBuddyCli,
            capabilities: vec![
                "coding".to_string(),
                "terminal".to_string(),
                "workspace".to_string(),
                "sessions".to_string(),
            ],
            description: "WorkBuddy CLI agent peer".to_string(),
            endpoint: PeerEndpoint::Local,
            permissions: PeerPermissions::default(),
        },
        PeerProfile {
            id: "workbuddy_ai".to_string(),
            display_name: "WorkBuddy AI".to_string(),
            harness_kind: HarnessKind::WorkBuddyAi,
            capabilities: vec![
                "coding".to_string(),
                "workspace".to_string(),
                "sessions".to_string(),
                "tools".to_string(),
            ],
            description: "WorkBuddy AI Desktop agent peer".to_string(),
            endpoint: PeerEndpoint::Local,
            permissions: PeerPermissions::default(),
        },
        PeerProfile {
            id: "workbuddy_ai_cli".to_string(),
            display_name: "WorkBuddy AI CLI".to_string(),
            harness_kind: HarnessKind::WorkBuddyAiCli,
            capabilities: vec![
                "coding".to_string(),
                "terminal".to_string(),
                "workspace".to_string(),
                "sessions".to_string(),
            ],
            description: "WorkBuddy AI CLI agent peer".to_string(),
            endpoint: PeerEndpoint::Local,
            permissions: PeerPermissions::default(),
        },
        PeerProfile {
            id: "codebuddy_cn".to_string(),
            display_name: "CodeBuddy CN".to_string(),
            harness_kind: HarnessKind::CodeBuddyCn,
            capabilities: vec![
                "coding".to_string(),
                "ide".to_string(),
                "workspace".to_string(),
                "sessions".to_string(),
            ],
            description: "CodeBuddy CN Desktop IDE agent peer".to_string(),
            endpoint: PeerEndpoint::Local,
            permissions: PeerPermissions::default(),
        },
        PeerProfile {
            id: "codebuddy_cn_cli".to_string(),
            display_name: "CodeBuddy CN CLI".to_string(),
            harness_kind: HarnessKind::CodeBuddyCnCli,
            capabilities: vec![
                "coding".to_string(),
                "terminal".to_string(),
                "workspace".to_string(),
                "sessions".to_string(),
            ],
            description: "CodeBuddy CN CLI (buddycn) agent peer".to_string(),
            endpoint: PeerEndpoint::Local,
            permissions: PeerPermissions::default(),
        },
        PeerProfile {
            id: "codebuddy".to_string(),
            display_name: "CodeBuddy".to_string(),
            harness_kind: HarnessKind::CodeBuddy,
            capabilities: vec![
                "coding".to_string(),
                "ide".to_string(),
                "workspace".to_string(),
                "sessions".to_string(),
            ],
            description: "CodeBuddy Desktop IDE agent peer".to_string(),
            endpoint: PeerEndpoint::Local,
            permissions: PeerPermissions::default(),
        },
        PeerProfile {
            id: "codebuddy_cli".to_string(),
            display_name: "CodeBuddy CLI".to_string(),
            harness_kind: HarnessKind::CodeBuddyCli,
            capabilities: vec![
                "coding".to_string(),
                "terminal".to_string(),
                "workspace".to_string(),
                "sessions".to_string(),
            ],
            description: "CodeBuddy CLI (buddy) agent peer".to_string(),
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct SessionFilter {
    #[serde(default)]
    pub workspace_path: Option<String>,
    #[serde(default)]
    pub query: Option<String>,
    #[serde(default)]
    pub run_state: Option<RunState>,
    #[serde(default)]
    pub limit: Option<usize>,
    #[serde(default)]
    pub offset: Option<usize>,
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
    #[serde(default)]
    pub archived: bool,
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
pub struct MessageSearchHit {
    pub message: ChatMessage,
    pub snippet: String,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_retry_at: Option<i64>,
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
    #[serde(
        rename = "chatgpt",
        alias = "ChatGpt",
        alias = "ChatGPT",
        alias = "codex",
        alias = "Codex"
    )]
    ChatGpt,
    #[serde(
        rename = "claude",
        alias = "Claude",
        alias = "claude_code",
        alias = "claude-code",
        alias = "ClaudeCode",
        alias = "claude_desktop",
        alias = "claude-desktop",
        alias = "ClaudeDesktop"
    )]
    Claude,
    #[serde(
        rename = "grok",
        alias = "Grok",
        alias = "grok_build",
        alias = "grok-build",
        alias = "grokbuild",
        alias = "GrokBuild",
        alias = "cursor",
        alias = "Cursor",
        alias = "cursor_agent",
        alias = "cursor-agent",
        alias = "CursorAgent",
        alias = "agent",
        alias = "Agent"
    )]
    Grok,
    #[serde(
        rename = "workbuddy",
        alias = "WorkBuddy",
        alias = "Workbuddy",
        alias = "work_buddy",
        alias = "work-buddy",
        alias = "workbuddy_app",
        alias = "workbuddy-app"
    )]
    WorkBuddy,
    #[serde(
        rename = "workbuddy_cli",
        alias = "WorkBuddyCli",
        alias = "WorkbuddyCli",
        alias = "work_buddy_cli",
        alias = "workbuddy-cli",
        alias = "work-buddy-cli",
        alias = "wb_cli",
        alias = "wb-cli"
    )]
    WorkBuddyCli,
    #[serde(
        rename = "workbuddy_ai",
        alias = "WorkBuddyAi",
        alias = "WorkBuddyAI",
        alias = "WorkbuddyAi",
        alias = "WorkbuddyAI",
        alias = "work_buddy_ai",
        alias = "workbuddy-ai",
        alias = "work-buddy-ai",
        alias = "workbuddy_ai_app",
        alias = "workbuddy-ai-app"
    )]
    WorkBuddyAi,
    #[serde(
        rename = "workbuddy_ai_cli",
        alias = "WorkBuddyAiCli",
        alias = "WorkBuddyAICli",
        alias = "WorkBuddyAICLI",
        alias = "work_buddy_ai_cli",
        alias = "workbuddy-ai-cli",
        alias = "work-buddy-ai-cli",
        alias = "wb_ai_cli",
        alias = "wb-ai-cli"
    )]
    WorkBuddyAiCli,
    #[serde(
        rename = "codebuddy_cn",
        alias = "CodeBuddyCn",
        alias = "CodeBuddyCN",
        alias = "CodebuddyCn",
        alias = "CodebuddyCN",
        alias = "code_buddy_cn",
        alias = "codebuddy-cn",
        alias = "code-buddy-cn",
        alias = "codebuddycn",
        alias = "CodeBuddyCNApp",
        alias = "codebuddy_cn_app",
        alias = "codebuddy-cn-app"
    )]
    CodeBuddyCn,
    #[serde(
        rename = "codebuddy_cn_cli",
        alias = "CodeBuddyCnCli",
        alias = "CodeBuddyCNCli",
        alias = "CodeBuddyCNCLI",
        alias = "code_buddy_cn_cli",
        alias = "codebuddy-cn-cli",
        alias = "code-buddy-cn-cli",
        alias = "codebuddycn_cli",
        alias = "codebuddycn-cli",
        alias = "buddycn",
        alias = "BuddyCn",
        alias = "BuddyCN",
        alias = "buddy_cn",
        alias = "buddy-cn"
    )]
    CodeBuddyCnCli,
    #[serde(
        rename = "codebuddy",
        alias = "CodeBuddy",
        alias = "Codebuddy",
        alias = "code_buddy",
        alias = "code-buddy",
        alias = "codebuddy_app",
        alias = "codebuddy-app"
    )]
    CodeBuddy,
    #[serde(
        rename = "codebuddy_cli",
        alias = "CodeBuddyCli",
        alias = "CodebuddyCli",
        alias = "CodeBuddyCLI",
        alias = "code_buddy_cli",
        alias = "codebuddy-cli",
        alias = "code-buddy-cli",
        alias = "buddy",
        alias = "Buddy",
        alias = "cbc",
        alias = "CBC"
    )]
    CodeBuddyCli,
}

impl fmt::Display for HarnessTarget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::All => f.write_str("all"),
            Self::Antigravity => f.write_str("antigravity"),
            Self::DshDesktop => f.write_str("dsh_desktop"),
            Self::ChatGpt => f.write_str("chatgpt"),
            Self::Claude => f.write_str("claude"),
            Self::Grok => f.write_str("grok"),
            Self::WorkBuddy => f.write_str("workbuddy"),
            Self::WorkBuddyCli => f.write_str("workbuddy_cli"),
            Self::WorkBuddyAi => f.write_str("workbuddy_ai"),
            Self::WorkBuddyAiCli => f.write_str("workbuddy_ai_cli"),
            Self::CodeBuddyCn => f.write_str("codebuddy_cn"),
            Self::CodeBuddyCnCli => f.write_str("codebuddy_cn_cli"),
            Self::CodeBuddy => f.write_str("codebuddy"),
            Self::CodeBuddyCli => f.write_str("codebuddy_cli"),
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
    #[serde(default)]
    pub running_gui: bool,
    #[serde(default)]
    pub running_cli: bool,
    #[serde(default)]
    pub supports_gui: bool,
    #[serde(default)]
    pub supports_cli: bool,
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct SessionGraphUserConfig {
    #[serde(default)]
    pub initialized: bool,
    #[serde(default)]
    pub enabled_sources: Vec<String>,
    #[serde(default)]
    pub updated_at: i64,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire::{RoomDeletedPayload, SessionsBatchPayload, UpdateRoomRequest, WsUiEvent};

    #[test]
    fn test_serde_defaults_and_new_types() {
        let perms: PeerPermissions = serde_json::from_str("{}").unwrap();
        assert_eq!(perms.max_retries, 3);
        assert_eq!(perms.retry_backoff_ms, 3000);

        let room: Room =
            serde_json::from_str(r#"{"id":"r1","title":"Main","created_at":1,"updated_at":2}"#)
                .unwrap();
        assert!(!room.archived);

        let del: DeliveryRecord = serde_json::from_str(
            r#"{
                "id":"d1","message_id":"m1","room_id":"r1","from_peer":"a","target_peer":"b",
                "status":"queued","created_at":1,"updated_at":2
            }"#,
        )
        .unwrap();
        assert_eq!(del.next_retry_at, None);

        let req: UpdateRoomRequest =
            serde_json::from_str(r#"{"title":"Renamed","archived":true}"#).unwrap();
        assert_eq!(req.title.as_deref(), Some("Renamed"));
        assert_eq!(req.archived, Some(true));

        let ev_batch = WsUiEvent::SessionsBatch(SessionsBatchPayload {
            peer_id: "dsh".to_string(),
            sessions: vec![],
        });
        let batch_json = serde_json::to_string(&ev_batch).unwrap();
        assert!(batch_json.contains("\"type\":\"sessions_batch\""));

        let ev_room_upd = WsUiEvent::RoomUpdated(room.clone());
        assert!(serde_json::to_string(&ev_room_upd)
            .unwrap()
            .contains("\"type\":\"room_updated\""));

        let ev_room_del = WsUiEvent::RoomDeleted(RoomDeletedPayload {
            id: "r1".to_string(),
        });
        assert!(serde_json::to_string(&ev_room_del)
            .unwrap()
            .contains("\"type\":\"room_deleted\""));

        let cfg = SessionGraphUserConfig::default();
        assert!(!cfg.initialized);
        assert!(cfg.enabled_sources.is_empty());
        assert_eq!(cfg.updated_at, 0);

        let sync_req: crate::wire::SessionGraphSyncRequest =
            serde_json::from_str(r#"{"sources":["dsh","antigravity"]}"#).unwrap();
        assert_eq!(sync_req.sources, vec!["dsh", "antigravity"]);
        assert!(!sync_req.force);
        assert!(sync_req.save_setup);

        let progress = crate::wire::SessionGraphProgressPayload {
            run_id: "run-1".to_string(),
            phase: "parsing".to_string(),
            phase_progress: None,
            current_source: Some("dsh".to_string()),
            current_workspace: Some("flock".to_string()),
            current_session_id: Some("s-1".to_string()),
            total_sessions: 10,
            processed_sessions: 4,
            entries_indexed: 42,
            elapsed_ms: 120,
            per_source: vec![crate::wire::SessionGraphSourceProgress {
                source: "dsh".to_string(),
                discovered: 10,
                processed: 4,
                entries: 42,
                status: "parsing".to_string(),
            }],
            recent_items: vec!["[dsh] flock · s-1".to_string()],
            report: None,
            error: None,
        };
        let setup_resp = crate::wire::SessionGraphSetupResponse {
            initialized: true,
            enabled_sources: vec!["dsh".to_string()],
            updated_at: 123,
            syncing: true,
            progress: Some(progress.clone()),
        };
        let setup_json = serde_json::to_string(&setup_resp).unwrap();
        let setup_back: crate::wire::SessionGraphSetupResponse =
            serde_json::from_str(&setup_json).unwrap();
        assert_eq!(setup_back, setup_resp);

        let discovery = crate::wire::SessionGraphSourceDiscovery {
            source: "dsh".to_string(),
            display_name: "DSH Desktop".to_string(),
            root_path: "/tmp/dsh".to_string(),
            available: true,
            session_count: 5,
            total_bytes: 1024,
            workspaces_sample: vec!["flock".to_string()],
        };
        let disc_json = serde_json::to_string(&discovery).unwrap();
        assert!(disc_json.contains("\"DSH Desktop\""));

        let ev_sg = WsUiEvent::SessionGraphProgress(progress);
        assert!(serde_json::to_string(&ev_sg)
            .unwrap()
            .contains("\"type\":\"session_graph_progress\""));

        // HarnessTarget aliases & serialization
        assert_eq!(
            serde_json::from_str::<HarnessTarget>("\"all\"").unwrap(),
            HarnessTarget::All
        );
        assert_eq!(
            serde_json::from_str::<HarnessTarget>("\"antigravity\"").unwrap(),
            HarnessTarget::Antigravity
        );
        assert_eq!(
            serde_json::from_str::<HarnessTarget>("\"dsh\"").unwrap(),
            HarnessTarget::DshDesktop
        );
        assert_eq!(
            serde_json::from_str::<HarnessTarget>("\"dsh_desktop\"").unwrap(),
            HarnessTarget::DshDesktop
        );
        for alias in ["\"chatgpt\"", "\"ChatGPT\"", "\"codex\"", "\"Codex\""] {
            assert_eq!(
                serde_json::from_str::<HarnessTarget>(alias).unwrap(),
                HarnessTarget::ChatGpt
            );
            assert_eq!(
                serde_json::from_str::<HarnessKind>(alias).unwrap(),
                HarnessKind::ChatGpt
            );
        }
        assert_eq!(serde_json::to_string(&HarnessTarget::ChatGpt).unwrap(), "\"chatgpt\"");
        assert_eq!(serde_json::to_string(&HarnessKind::ChatGpt).unwrap(), "\"chatgpt\"");
        for alias in [
            "\"claude\"",
            "\"Claude\"",
            "\"claude_code\"",
            "\"claude-code\"",
            "\"ClaudeCode\"",
            "\"claude_desktop\"",
            "\"claude-desktop\"",
            "\"ClaudeDesktop\"",
        ] {
            assert_eq!(
                serde_json::from_str::<HarnessTarget>(alias).unwrap(),
                HarnessTarget::Claude
            );
            assert_eq!(
                serde_json::from_str::<HarnessKind>(alias).unwrap(),
                HarnessKind::Claude
            );
        }
        assert_eq!(serde_json::to_string(&HarnessTarget::Claude).unwrap(), "\"claude\"");
        assert_eq!(serde_json::to_string(&HarnessKind::Claude).unwrap(), "\"claude\"");
        for alias in [
            "\"grok\"",
            "\"Grok\"",
            "\"grok_build\"",
            "\"grok-build\"",
            "\"grokbuild\"",
            "\"GrokBuild\"",
            "\"cursor\"",
            "\"Cursor\"",
            "\"cursor_agent\"",
            "\"cursor-agent\"",
            "\"CursorAgent\"",
            "\"agent\"",
            "\"Agent\"",
        ] {
            assert_eq!(
                serde_json::from_str::<HarnessTarget>(alias).unwrap(),
                HarnessTarget::Grok
            );
            assert_eq!(
                serde_json::from_str::<HarnessKind>(alias).unwrap(),
                HarnessKind::Grok
            );
        }
        assert_eq!(serde_json::to_string(&HarnessTarget::Grok).unwrap(), "\"grok\"");
        assert_eq!(serde_json::to_string(&HarnessKind::Grok).unwrap(), "\"grok\"");

        // WorkBuddy / WorkBuddy AI / CodeBuddy CN / CodeBuddy aliases & serialization
        let buddy_cases: &[(&[&str], HarnessTarget, HarnessKind, &str)] = &[
            (
                &["\"workbuddy\"", "\"WorkBuddy\"", "\"work_buddy\"", "\"work-buddy\""],
                HarnessTarget::WorkBuddy,
                HarnessKind::WorkBuddy,
                "workbuddy",
            ),
            (
                &["\"workbuddy_cli\"", "\"WorkBuddyCli\"", "\"workbuddy-cli\"", "\"wb-cli\""],
                HarnessTarget::WorkBuddyCli,
                HarnessKind::WorkBuddyCli,
                "workbuddy_cli",
            ),
            (
                &["\"workbuddy_ai\"", "\"WorkBuddyAi\"", "\"WorkBuddyAI\"", "\"workbuddy-ai\""],
                HarnessTarget::WorkBuddyAi,
                HarnessKind::WorkBuddyAi,
                "workbuddy_ai",
            ),
            (
                &["\"workbuddy_ai_cli\"", "\"WorkBuddyAICli\"", "\"workbuddy-ai-cli\"", "\"wb-ai-cli\""],
                HarnessTarget::WorkBuddyAiCli,
                HarnessKind::WorkBuddyAiCli,
                "workbuddy_ai_cli",
            ),
            (
                &["\"codebuddy_cn\"", "\"CodeBuddyCN\"", "\"codebuddy-cn\"", "\"codebuddycn\""],
                HarnessTarget::CodeBuddyCn,
                HarnessKind::CodeBuddyCn,
                "codebuddy_cn",
            ),
            (
                &["\"codebuddy_cn_cli\"", "\"CodeBuddyCNCli\"", "\"codebuddy-cn-cli\"", "\"buddycn\"", "\"BuddyCN\""],
                HarnessTarget::CodeBuddyCnCli,
                HarnessKind::CodeBuddyCnCli,
                "codebuddy_cn_cli",
            ),
            (
                &["\"codebuddy\"", "\"CodeBuddy\"", "\"code_buddy\"", "\"code-buddy\""],
                HarnessTarget::CodeBuddy,
                HarnessKind::CodeBuddy,
                "codebuddy",
            ),
            (
                &["\"codebuddy_cli\"", "\"CodeBuddyCli\"", "\"codebuddy-cli\"", "\"buddy\"", "\"cbc\""],
                HarnessTarget::CodeBuddyCli,
                HarnessKind::CodeBuddyCli,
                "codebuddy_cli",
            ),
        ];
        for (aliases, expected_target, expected_kind, canonical) in buddy_cases {
            for alias in *aliases {
                assert_eq!(
                    serde_json::from_str::<HarnessTarget>(alias).unwrap(),
                    *expected_target,
                    "target alias {alias}"
                );
                assert_eq!(
                    serde_json::from_str::<HarnessKind>(alias).unwrap(),
                    *expected_kind,
                    "kind alias {alias}"
                );
            }
            assert_eq!(
                serde_json::to_string(expected_target).unwrap(),
                format!("\"{canonical}\"")
            );
            assert_eq!(
                serde_json::to_string(expected_kind).unwrap(),
                format!("\"{canonical}\"")
            );
            assert_eq!(expected_target.to_string(), *canonical);
            assert_eq!(expected_kind.to_string(), *canonical);
        }

        let peers = default_peers();
        assert_eq!(peers.len(), 13);
        assert_eq!(
            peers.iter().map(|p| p.id.as_str()).collect::<Vec<_>>(),
            vec![
                "antigravity",
                "dsh",
                "chatgpt",
                "claude",
                "grok",
                "workbuddy",
                "workbuddy_cli",
                "workbuddy_ai",
                "workbuddy_ai_cli",
                "codebuddy_cn",
                "codebuddy_cn_cli",
                "codebuddy",
                "codebuddy_cli",
            ]
        );
        let chatgpt = peers.iter().find(|p| p.id == "chatgpt").unwrap();
        assert_eq!(chatgpt.display_name, "ChatGPT");
        assert_eq!(chatgpt.harness_kind, HarnessKind::ChatGpt);
        assert_eq!(chatgpt.permissions.dispatch_preference, DispatchPreference::AppFirst);
        let claude = peers.iter().find(|p| p.id == "claude").unwrap();
        assert_eq!(claude.display_name, "Claude");
        assert_eq!(claude.harness_kind, HarnessKind::Claude);
        assert_eq!(claude.permissions.dispatch_preference, DispatchPreference::AppFirst);
        let grok = peers.iter().find(|p| p.id == "grok").unwrap();
        assert_eq!(grok.display_name, "Grok Build");
        assert_eq!(grok.harness_kind, HarnessKind::Grok);
        assert_eq!(grok.permissions.dispatch_preference, DispatchPreference::AppFirst);
        assert_eq!(
            grok.capabilities,
            vec!["coding", "ide", "terminal", "workspace", "sessions"]
        );
        for (id, display, kind) in [
            ("workbuddy", "WorkBuddy", HarnessKind::WorkBuddy),
            ("workbuddy_cli", "WorkBuddy CLI", HarnessKind::WorkBuddyCli),
            ("workbuddy_ai", "WorkBuddy AI", HarnessKind::WorkBuddyAi),
            ("workbuddy_ai_cli", "WorkBuddy AI CLI", HarnessKind::WorkBuddyAiCli),
            ("codebuddy_cn", "CodeBuddy CN", HarnessKind::CodeBuddyCn),
            ("codebuddy_cn_cli", "CodeBuddy CN CLI", HarnessKind::CodeBuddyCnCli),
            ("codebuddy", "CodeBuddy", HarnessKind::CodeBuddy),
            ("codebuddy_cli", "CodeBuddy CLI", HarnessKind::CodeBuddyCli),
        ] {
            let peer = peers.iter().find(|p| p.id == id).unwrap();
            assert_eq!(peer.display_name, display);
            assert_eq!(peer.harness_kind, kind);
            assert_eq!(peer.permissions.dispatch_preference, DispatchPreference::AppFirst);
        }
    }
}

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
        alias = "codebuddy-cn-app",
        alias = "codebuddy_cn_cli",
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
    CodeBuddyCn,
    #[serde(
        rename = "zcode",
        alias = "ZCode",
        alias = "Zcode",
        alias = "z-code",
        alias = "z_code",
        alias = "zcode_cli",
        alias = "zcode-cli",
        alias = "zc"
    )]
    ZCode,
    #[serde(
        rename = "qoder",
        alias = "Qoder",
        alias = "qodercli",
        alias = "QoderCli",
        alias = "QoderCLI",
        alias = "qoder_cli",
        alias = "qoder-cli",
        alias = "qoderclicn",
        alias = "qoder_cn",
        alias = "qoder-cn"
    )]
    Qoder,
    #[serde(
        rename = "kimi",
        alias = "Kimi",
        alias = "kimi_code",
        alias = "kimi-code",
        alias = "KimiCode",
        alias = "kimi_cli",
        alias = "kimi-cli",
        alias = "KimiCli",
        alias = "KimiCLI",
        alias = "moonshot",
        alias = "Moonshot"
    )]
    Kimi,
    #[serde(
        rename = "pi",
        alias = "Pi",
        alias = "pi-code",
        alias = "pi_code",
        alias = "pi-agent",
        alias = "pi_agent",
        alias = "pi-coding-agent",
        alias = "pi_coding_agent"
    )]
    Pi,
    #[serde(alias = "Remote")]
    Remote,
    #[serde(rename = "cloud", alias = "cloud_pull", alias = "Cloud", alias = "CloudPull")]
    Cloud,
}

impl HarnessKind {
    /// Returns `true` when this harness supports CLI tool-approval bypass flags via `PeerPermissions::skip_permissions`.
    ///
    /// Note: `HarnessKind::Kimi` intentionally returns `false`: in `MoonshotAI/kimi-code`,
    /// `--prompt` (`-p`) and `--yolo`/`--auto` are mutually exclusive (combining them errors out),
    /// and non-interactive `-p` mode already auto-approves tool execution natively.
    /// `HarnessKind::Pi` also returns `false`: Pi headless `-p` mode does not emit
    /// tool-approval bypass flags under Zero-Interference.
    pub fn supports_cli_skip_permissions(self) -> bool {
        matches!(
            self,
            Self::Antigravity
                | Self::ChatGpt
                | Self::Claude
                | Self::Grok
                | Self::CodeBuddyCn
                | Self::ZCode
                | Self::Qoder
        )
    }

    /// Returns `true` when this harness supports explicit per-invocation `model` override
    /// via CLI flag or RPC request parameter without modifying any local config files.
    ///
    /// Note:
    /// - `HarnessKind::Antigravity` supports `--model` in CLI mode (`agy -p=... --model <m>`),
    ///   but NOT via GUI LS RPC (`CreateConversation`).
    /// - `HarnessKind::DshDesktop` returns `false`: WS plugin RPC intentionally omits `selectModel`.
    /// - `HarnessKind::ZCode` returns `false`: `zcode 0.18.4` CLI has no `--model` flag.
    pub fn supports_cli_model_override(self) -> bool {
        matches!(
            self,
            Self::Antigravity
                | Self::ChatGpt
                | Self::Claude
                | Self::Grok
                | Self::CodeBuddyCn
                | Self::Qoder
                | Self::Kimi
                | Self::Pi
        )
    }
}

/// Normalizes and validates an optional per-invocation `model` override.
///
/// - `None` or whitespace-only strings normalize to `Ok(None)` (keep harness default).
/// - Values starting with `-` or containing control characters are rejected to prevent
///   CLI flag injection or malformed argument passing.
pub fn validate_model_override(raw: Option<&str>) -> crate::Result<Option<String>> {
    let Some(trimmed) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    if trimmed.starts_with('-') {
        return Err(crate::FlockError::InvalidRequest(format!(
            "invalid model override '{trimmed}': model cannot start with '-'"
        )));
    }
    if trimmed.chars().any(|c| c.is_control()) {
        return Err(crate::FlockError::InvalidRequest(
            "invalid model override: model cannot contain control characters".to_string(),
        ));
    }
    Ok(Some(trimmed.to_string()))
}

impl fmt::Display for HarnessKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = match self {
            Self::Antigravity => "antigravity",
            Self::DshDesktop => "dsh_desktop",
            Self::ChatGpt => "chatgpt",
            Self::Claude => "claude",
            Self::Grok => "grok",
            Self::CodeBuddyCn => "codebuddy_cn",
            Self::ZCode => "zcode",
            Self::Qoder => "qoder",
            Self::Kimi => "kimi",
            Self::Pi => "pi",
            Self::Remote => "remote",
            Self::Cloud => "cloud",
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
        #[serde(default, skip_serializing_if = "Option::is_none")]
        remote_hub_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        remote_peer_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        remote_harness_kind: Option<HarnessKind>,
    },
    /// External cloud peer polled via `GET /api/v1/federation/inbox` (`inbound_mode = pull_inbox`).
    /// Zero-Interference: stores communication identity only (never model/provider/key/proxy/preset).
    CloudPull {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        node_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        token_id: Option<String>,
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ElicitationPolicy {
    #[default]
    #[serde(alias = "ApproveComputerUse", alias = "approve-computer-use")]
    ApproveComputerUse,
    #[serde(alias = "ApproveAll", alias = "approve-all")]
    ApproveAll,
    #[serde(alias = "DenyAll", alias = "deny-all")]
    DenyAll,
}

impl fmt::Display for ElicitationPolicy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = match self {
            Self::ApproveComputerUse => "approve_computer_use",
            Self::ApproveAll => "approve_all",
            Self::DenyAll => "deny_all",
        };
        f.write_str(s)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CodexPermissionMode {
    #[default]
    Default,
    Never,
    #[serde(alias = "approve-for-me", alias = "ApproveForMe")]
    ApproveForMe,
    #[serde(
        alias = "dangerously-bypass-approvals-and-sandbox",
        alias = "dangerously_bypass_approvals_and_sandbox",
        alias = "DangerouslyBypass"
    )]
    DangerouslyBypass,
}

impl From<bool> for CodexPermissionMode {
    fn from(skip_permissions: bool) -> Self {
        if skip_permissions {
            Self::DangerouslyBypass
        } else {
            Self::Default
        }
    }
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
    #[serde(default)]
    pub elicitation_policy: ElicitationPolicy,
    #[serde(default)]
    pub skip_permissions: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub codex_permission_mode: Option<CodexPermissionMode>,
}

impl PeerPermissions {
    pub fn effective_codex_permission_mode(&self) -> CodexPermissionMode {
        self.codex_permission_mode
            .unwrap_or_else(|| self.skip_permissions.into())
    }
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
            elicitation_policy: ElicitationPolicy::ApproveComputerUse,
            skip_permissions: false,
            codex_permission_mode: None,
        }
    }
}

/// Communication-only peer profile.
/// Zero-Interference Invariant: never contains model, provider, API key, or preset fields.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerProfile {
    pub id: String,
    pub display_name: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub aliases: Vec<String>,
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

/// Normalizes a single peer ID or alias lookup token by trimming whitespace,
/// stripping any leading `@` signs, and lowercasing ASCII characters.
pub fn normalize_peer_alias(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_start_matches('@').trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_ascii_lowercase())
    }
}

/// Translate a sender label into a target for an in-room reply. Federation
/// mirrors replies to humans via the room link. Named agents remain addressable.
pub fn room_reply_target(sender: &str) -> &str {
    let label = sender.trim();
    if label.eq_ignore_ascii_case("human")
        || label.split_once(':').is_some_and(|(hub, peer)| {
            hub.eq_ignore_ascii_case("remote")
                || (!hub.is_empty() && peer.eq_ignore_ascii_case("human"))
        })
    {
        "human"
    } else {
        sender
    }
}

/// Normalizes and validates a peer's alias list against reserved words and existing peers.
pub fn validate_peer_aliases(
    peer_id: &str,
    raw_aliases: &[String],
    existing_peers: &[PeerProfile],
) -> crate::Result<Vec<String>> {
    let norm_self = normalize_peer_alias(peer_id).ok_or_else(|| {
        crate::FlockError::InvalidRequest("peer id cannot be empty".to_string())
    })?;
    if norm_self == "human" || norm_self == "all" {
        return Err(crate::FlockError::InvalidRequest(format!(
            "peer id '{peer_id}' uses reserved name"
        )));
    }
    for other in existing_peers {
        if other.id == peer_id {
            continue;
        }
        if other
            .aliases
            .iter()
            .any(|a| normalize_peer_alias(a).as_deref() == Some(norm_self.as_str()))
        {
            return Err(crate::FlockError::InvalidRequest(format!(
                "peer id '{peer_id}' conflicts with an existing alias of peer '{}'",
                other.id
            )));
        }
    }

    let mut out: Vec<String> = Vec::new();
    for raw in raw_aliases {
        let Some(alias) = normalize_peer_alias(raw) else {
            continue;
        };
        if alias.chars().any(|c| c.is_whitespace() || c.is_control()) {
            return Err(crate::FlockError::InvalidRequest(format!(
                "peer alias '{alias}' cannot contain whitespace or control characters"
            )));
        }
        if alias == "human" || alias == "all" {
            return Err(crate::FlockError::InvalidRequest(format!(
                "peer alias '{alias}' is reserved and cannot be used"
            )));
        }
        if alias == norm_self {
            continue;
        }
        for other in existing_peers {
            if other.id == peer_id {
                continue;
            }
            if other.id.eq_ignore_ascii_case(&alias) {
                return Err(crate::FlockError::InvalidRequest(format!(
                    "alias '{alias}' conflicts with existing peer ID '{}'",
                    other.id
                )));
            }
            if other
                .aliases
                .iter()
                .any(|a| normalize_peer_alias(a).as_deref() == Some(alias.as_str()))
            {
                return Err(crate::FlockError::InvalidRequest(format!(
                    "alias '{alias}' is already used by peer '{}'",
                    other.id
                )));
            }
        }
        if !out.contains(&alias) {
            out.push(alias);
        }
    }
    Ok(out)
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
            aliases: Vec::new(),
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
            aliases: Vec::new(),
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
            aliases: vec!["codex".to_string()],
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
            aliases: vec!["cc".to_string()],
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
            aliases: Vec::new(),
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
            id: "codebuddy_cn".to_string(),
            display_name: "CodeBuddy CN".to_string(),
            aliases: Vec::new(),
            harness_kind: HarnessKind::CodeBuddyCn,
            capabilities: vec![
                "coding".to_string(),
                "ide".to_string(),
                "terminal".to_string(),
                "workspace".to_string(),
                "sessions".to_string(),
            ],
            description: "CodeBuddy CN (Desktop IDE & buddycn CLI) agent peer".to_string(),
            endpoint: PeerEndpoint::Local,
            permissions: PeerPermissions::default(),
        },
        PeerProfile {
            id: "zcode".to_string(),
            display_name: "ZCode".to_string(),
            aliases: vec!["zc".to_string()],
            harness_kind: HarnessKind::ZCode,
            capabilities: vec![
                "coding".to_string(),
                "ide".to_string(),
                "terminal".to_string(),
                "workspace".to_string(),
                "sessions".to_string(),
            ],
            description: "ZCode (ZCode.app & built-in zcode CLI) agent peer".to_string(),
            endpoint: PeerEndpoint::Local,
            permissions: PeerPermissions::default(),
        },
        PeerProfile {
            id: "qoder".to_string(),
            display_name: "Qoder".to_string(),
            aliases: vec!["qodercli".to_string()],
            harness_kind: HarnessKind::Qoder,
            capabilities: vec![
                "coding".to_string(),
                "ide".to_string(),
                "terminal".to_string(),
                "workspace".to_string(),
                "sessions".to_string(),
            ],
            description: "Qoder (Qoder Desktop & qoder CLI) agent peer".to_string(),
            endpoint: PeerEndpoint::Local,
            permissions: PeerPermissions::default(),
        },
        PeerProfile {
            id: "kimi".to_string(),
            display_name: "Kimi Code".to_string(),
            aliases: vec!["kimi-code".to_string()],
            harness_kind: HarnessKind::Kimi,
            capabilities: vec![
                "coding".to_string(),
                "terminal".to_string(),
                "workspace".to_string(),
                "sessions".to_string(),
            ],
            description: "Kimi Code CLI agent peer".to_string(),
            endpoint: PeerEndpoint::Local,
            permissions: PeerPermissions::default(),
        },
        PeerProfile {
            id: "pi".to_string(),
            display_name: "Pi".to_string(),
            aliases: vec![
                "pi-code".to_string(),
                "pi-agent".to_string(),
                "pi-coding-agent".to_string(),
            ],
            harness_kind: HarnessKind::Pi,
            capabilities: vec![
                "coding".to_string(),
                "terminal".to_string(),
                "workspace".to_string(),
                "sessions".to_string(),
            ],
            description: "Pi coding agent CLI peer".to_string(),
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
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub stalled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub busy_since: Option<i64>,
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
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        fallback_to_new: bool,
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
                            let fallback_to_new = map
                                .get("fallback_to_new")
                                .and_then(|v| v.as_bool())
                                .unwrap_or(false);
                            return Ok(Self::Existing {
                                session_id,
                                fallback_to_new,
                            });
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
                    let fallback_to_new = inner
                        .get("fallback_to_new")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false);
                    return Ok(Self::Existing {
                        session_id,
                        fallback_to_new,
                    });
                }
                if let Some(session_id) = map.get("session_id").and_then(|v| v.as_str()) {
                    let fallback_to_new = map
                        .get("fallback_to_new")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false);
                    return Ok(Self::Existing {
                        session_id: session_id.to_string(),
                        fallback_to_new,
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
    /// Optional per-invocation model override passed to the harness CLI/RPC without
    /// modifying any local config file. `None` keeps the harness default behavior.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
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
    #[serde(alias = "RemoteWaiting")]
    RemoteWaiting,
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
            Self::RemoteWaiting => "remote_waiting",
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

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenUsage {
    #[serde(default)]
    pub input_tokens: u64,
    #[serde(default)]
    pub output_tokens: u64,
    #[serde(default)]
    pub cache_read_tokens: u64,
    #[serde(default)]
    pub cache_write_tokens: u64,
    #[serde(default)]
    pub total_tokens: u64,
    #[serde(default)]
    pub estimated: bool,
}

impl TokenUsage {
    pub fn is_zero(&self) -> bool {
        self.input_tokens == 0
            && self.output_tokens == 0
            && self.cache_read_tokens == 0
            && self.cache_write_tokens == 0
            && self.total_tokens == 0
    }

    pub fn from_provider_json(val: &serde_json::Value) -> Option<Self> {
        let obj = val.as_object()?;
        let read_u64 = |keys: &[&str]| -> u64 {
            for key in keys {
                if let Some(v) = obj.get(*key) {
                    if let Some(n) = v.as_u64() {
                        return n;
                    }
                    if let Some(f) = v.as_f64()
                        && f.is_finite()
                        && f >= 0.0
                    {
                        return f.round() as u64;
                    }
                }
            }
            0
        };
        let input_tokens = read_u64(&["input_tokens", "prompt_tokens", "input"]);
        let output_tokens = read_u64(&["output_tokens", "completion_tokens", "output"]);
        let cache_read_tokens = read_u64(&[
            "cache_read_input_tokens",
            "cache_read_tokens",
            "cached_tokens",
            "cacheRead",
        ]);
        let cache_write_tokens = read_u64(&[
            "cache_creation_input_tokens",
            "cache_write_tokens",
            "cacheWrite",
        ]);
        let explicit_total = read_u64(&["total_tokens", "total"]);
        let computed_total = input_tokens
            .saturating_add(output_tokens)
            .saturating_add(cache_read_tokens)
            .saturating_add(cache_write_tokens);
        let total_tokens = if explicit_total > 0 {
            explicit_total
        } else {
            computed_total
        };
        let usage = Self {
            input_tokens,
            output_tokens,
            cache_read_tokens,
            cache_write_tokens,
            total_tokens,
            estimated: false,
        };
        (!usage.is_zero()).then_some(usage)
    }

    pub fn estimate_from_text(input: &str, output: &str) -> Self {
        let estimate_tokens = |text: &str| -> u64 {
            let chars = text.chars().count() as u64;
            if chars == 0 {
                0
            } else {
                chars.div_ceil(4)
            }
        };
        let input_tokens = estimate_tokens(input);
        let output_tokens = estimate_tokens(output);
        Self {
            input_tokens,
            output_tokens,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            total_tokens: input_tokens.saturating_add(output_tokens),
            estimated: true,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoomTokenUsageSummary {
    pub room_id: String,
    pub message_count: usize,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub total_tokens: u64,
    pub estimated_count: usize,
    #[serde(default)]
    pub by_peer: std::collections::BTreeMap<String, TokenUsage>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Room {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub archived: bool,
    pub created_at: i64,
    pub updated_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal_id: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cloud_opt_in_peers: Vec<String>,
    #[serde(default)]
    pub members: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_cwd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_id: Option<String>,
    #[serde(default, skip_serializing_if = "std::collections::HashMap::is_empty")]
    pub peer_sessions: std::collections::HashMap<String, String>,
    #[serde(default, skip_serializing_if = "std::collections::HashMap::is_empty")]
    pub peer_models: std::collections::HashMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateRoomRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default)]
    pub members: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_cwd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub create_worktree: Option<CreateWorktreeRequest>,
    #[serde(default, skip_serializing_if = "std::collections::HashMap::is_empty")]
    pub peer_models: std::collections::HashMap<String, String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorktreeCowBackend {
    ApfsClonefile,
    LinuxReflink,
    WindowsBlockClone,
    FallbackCopy,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorktreeArtifactMode {
    Cow,
    Symlink,
    Shared,
    Skip,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorktreeArtifactRecord {
    pub rel_path: String,
    pub mode: WorktreeArtifactMode,
    pub logical_bytes: u64,
    pub physical_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorktreeRecord {
    pub id: String,
    pub repo_root: String,
    pub name: String,
    pub path: String,
    pub branch: String,
    pub base_ref: String,
    pub cow_backend: WorktreeCowBackend,
    #[serde(default)]
    pub sparse_paths: Vec<String>,
    #[serde(default)]
    pub artifacts: Vec<WorktreeArtifactRecord>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub room_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttl_secs: Option<u64>,
    pub created_at: i64,
    pub last_used_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorktreeDiskUsage {
    pub logical_bytes: u64,
    pub physical_bytes: u64,
    pub estimated_saved_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorktreeStatusView {
    pub record: WorktreeRecord,
    pub exists: bool,
    pub dirty: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head_oid: Option<String>,
    pub is_merged: bool,
    pub disk: WorktreeDiskUsage,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateWorktreeRequest {
    pub repo_root: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default)]
    pub sparse_paths: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artifact_mode: Option<WorktreeArtifactMode>,
    #[serde(default)]
    pub no_artifacts: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttl_secs: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub room_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorktreeMergeRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub into_branch: Option<String>,
    #[serde(default)]
    pub ff_only: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorktreeMergeResult {
    pub id: String,
    pub merged: bool,
    pub into_branch: String,
    pub head_oid: String,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorktreeGcRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo_root: Option<String>,
    #[serde(default)]
    pub dry_run: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttl_secs: Option<u64>,
    #[serde(default)]
    pub merged_only: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorktreeGcSkipped {
    pub id: String,
    pub path: String,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorktreeGcResult {
    pub dry_run: bool,
    #[serde(default)]
    pub removed: Vec<String>,
    #[serde(default)]
    pub skipped: Vec<WorktreeGcSkipped>,
    pub pruned_git_entries: bool,
    pub freed_estimated_bytes: u64,
}

/// The unpartitioned room stream is never identified by a participant set.
pub const MAIN_CHANNEL_ID: &str = "main";

/// Stable node identity and peer identity on that node (not a local federation alias).
pub type ChannelParticipant = (String, String);

pub fn canonical_channel_key(participants: &[ChannelParticipant]) -> crate::Result<String> {
    // Match the canonical identity contract: never persist aliases, routed
    // `node:peer` labels, or broadcast tokens in place of a canonical peer.
    let mut peers = Vec::new();
    for (node, peer) in participants {
        if [node, peer].iter().any(|id| {
            id.is_empty()
                || id.contains('\u{feff}')
                || id.chars().any(|c| c.is_whitespace() || c.is_control())
        }) || peer.starts_with('@')
            || peer.contains(':')
            || peer.eq_ignore_ascii_case("all")
        {
            return Err(crate::FlockError::InvalidRequest(
                "channel_peers requires stable node and canonical peer identities".into(),
            ));
        }
        if !peer.eq_ignore_ascii_case("human") {
            peers.push((node, peer));
        }
    }
    if peers.is_empty() {
        return Err(crate::FlockError::InvalidRequest(
            "a subset channel requires at least one participant".into(),
        ));
    }
    // Tuple order is lexicographic UTF-8 byte order. JSON keeps both components
    // unambiguous even when one contains punctuation or non-ASCII characters.
    peers.sort_unstable();
    peers.dedup();
    Ok(serde_json::to_string(&peers)?)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoomChannel {
    pub room_id: String,
    pub channel_id: String,
    pub canonical_key_json: String,
    pub display_label: String,
    pub created_by: String,
    pub created_at: i64,
    pub message_count: u64,
    pub last_at: Option<i64>,
}

/// Channel-aware history without changing the adapter and federation v1 payload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChannelMessage {
    #[serde(flatten)]
    pub message: ChatMessage,
    #[serde(default = "default_channel_id")]
    pub channel_id: String,
}

fn default_channel_id() -> String {
    MAIN_CHANNEL_ID.to_owned()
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_usage: Option<TokenUsage>,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lease_until: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_delivery_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_status: Option<DeliveryStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_wait_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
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
        alias = "codebuddy-cn-app",
        alias = "codebuddy_cn_cli",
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
    CodeBuddyCn,
    #[serde(
        rename = "zcode",
        alias = "ZCode",
        alias = "Zcode",
        alias = "z-code",
        alias = "z_code",
        alias = "zcode_cli",
        alias = "zcode-cli",
        alias = "zc"
    )]
    ZCode,
    #[serde(
        rename = "qoder",
        alias = "Qoder",
        alias = "qodercli",
        alias = "QoderCli",
        alias = "QoderCLI",
        alias = "qoder_cli",
        alias = "qoder-cli",
        alias = "qoderclicn",
        alias = "qoder_cn",
        alias = "qoder-cn"
    )]
    Qoder,
    #[serde(
        rename = "kimi",
        alias = "Kimi",
        alias = "kimi_code",
        alias = "kimi-code",
        alias = "KimiCode",
        alias = "kimi_cli",
        alias = "kimi-cli",
        alias = "KimiCli",
        alias = "KimiCLI",
        alias = "moonshot",
        alias = "Moonshot"
    )]
    Kimi,
    #[serde(
        rename = "pi",
        alias = "Pi",
        alias = "pi-code",
        alias = "pi_code",
        alias = "pi-agent",
        alias = "pi_agent",
        alias = "pi-coding-agent",
        alias = "pi_coding_agent"
    )]
    Pi,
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
            Self::CodeBuddyCn => f.write_str("codebuddy_cn"),
            Self::ZCode => f.write_str("zcode"),
            Self::Qoder => f.write_str("qoder"),
            Self::Kimi => f.write_str("kimi"),
            Self::Pi => f.write_str("pi"),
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

pub const DEFAULT_GOAL_LEASE_SECS: u64 = 900;

fn default_goal_lease_secs() -> u64 {
    DEFAULT_GOAL_LEASE_SECS
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GoalStatus {
    PendingApproval,
    #[default]
    Active,
    Paused,
    NeedsAttention,
    Completed,
    Failed,
    Cancelled,
}

impl GoalStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::PendingApproval => "pending_approval",
            Self::Active => "active",
            Self::Paused => "paused",
            Self::NeedsAttention => "needs_attention",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }

    pub fn parse_str(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "pending_approval" => Some(Self::PendingApproval),
            "active" => Some(Self::Active),
            "paused" => Some(Self::Paused),
            "needs_attention" => Some(Self::NeedsAttention),
            "completed" => Some(Self::Completed),
            "failed" => Some(Self::Failed),
            "cancelled" | "canceled" => Some(Self::Cancelled),
            _ => None,
        }
    }

    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Failed | Self::Cancelled)
    }
}

impl fmt::Display for GoalStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GoalTaskStatus {
    /// Report-only action. Never persisted as a task status.
    Continue,
    #[default]
    Pending,
    Running,
    NeedsInput,
    NeedsReview,
    Done,
    Failed,
    Cancelled,
}

impl GoalTaskStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Continue => "continue",
            Self::Pending => "pending",
            Self::Running => "running",
            Self::NeedsInput => "needs_input",
            Self::NeedsReview => "needs_review",
            Self::Done => "done",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }

    pub fn parse_str(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "continue" => Some(Self::Continue),
            "pending" => Some(Self::Pending),
            "running" => Some(Self::Running),
            "needs_input" => Some(Self::NeedsInput),
            "needs_review" => Some(Self::NeedsReview),
            "done" => Some(Self::Done),
            "failed" => Some(Self::Failed),
            "cancelled" | "canceled" => Some(Self::Cancelled),
            _ => None,
        }
    }

    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Done | Self::Failed | Self::Cancelled)
    }
}

impl fmt::Display for GoalTaskStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GoalCallbackMode {
    #[default]
    Notify,
    Inject,
}

impl GoalCallbackMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Notify => "notify",
            Self::Inject => "inject",
        }
    }

    pub fn parse_str(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "notify" => Some(Self::Notify),
            "inject" => Some(Self::Inject),
            _ => None,
        }
    }
}

impl fmt::Display for GoalCallbackMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Goal {
    pub id: String,
    pub title: String,
    pub description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acceptance: Option<String>,
    pub workspace_path: String,
    pub canonical_workspace: String,
    pub origin_peer: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin_session: Option<String>,
    pub room_id: String,
    pub status: GoalStatus,
    #[serde(default)]
    pub callback_mode: GoalCallbackMode,
    #[serde(default = "default_goal_lease_secs")]
    pub lease_timeout_secs: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_goal_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_task_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root_goal_id: Option<String>,
    #[serde(default)]
    pub depth: u32,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GoalLoopSlot {
    pub peer: String,
    #[serde(default)]
    pub role: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct GoalLoopConfig {
    pub enabled: bool,
    pub max_rounds: u32,
    pub fresh_session: bool,
    pub max_handoff_chars: usize,
    pub max_duration_secs: u64,
    pub max_stagnant_rounds: u32,
    pub stop_file: Option<String>,
    pub rotation: Vec<GoalLoopSlot>,
}

impl Default for GoalLoopConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            max_rounds: 20,
            fresh_session: true,
            max_handoff_chars: 16384,
            max_duration_secs: 7200,
            max_stagnant_rounds: 3,
            stop_file: None,
            rotation: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GoalLoopPhase {
    #[default]
    Executing,
    Settling,
    AwaitingWorker,
    Verifying,
    Stopped,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct GoalLoopState {
    #[serde(flatten)]
    pub config: GoalLoopConfig,
    pub phase: GoalLoopPhase,
    pub completed_rounds: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guidance: Option<String>,
    #[serde(default)]
    pub extra_rounds: u32,
    #[serde(default)]
    pub extra_seconds: u64,
    pub started_at: Option<i64>,
    pub deadline: Option<i64>,
    pub handoff: Option<String>,
    pub trajectory: Vec<String>,
    pub stagnant_cycles: u32,
    #[serde(default)]
    pub cycle_samples: Vec<String>,
    pub fingerprints: Vec<String>,
    pub stop_reason: Option<String>,
    pub report: Option<GoalTaskReportRequest>,
    pub reported_at: Option<i64>,
}

impl GoalLoopState {
    pub fn round_limit(&self) -> u32 {
        self.config.max_rounds.saturating_add(self.extra_rounds)
    }

    pub fn slot(&self) -> Option<&GoalLoopSlot> {
        let slots = &self.config.rotation;
        slots.get(self.completed_rounds as usize % slots.len().max(1))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GoalTask {
    #[serde(default, rename = "loop", skip_serializing_if = "Option::is_none")]
    pub loop_state: Option<GoalLoopState>,
    pub id: String,
    pub goal_id: String,
    pub key: String,
    pub title: String,
    pub instruction: String,
    pub assignee_peer: String,
    #[serde(default)]
    pub blocked_by: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub projection: Option<crate::projection::ProjectionRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lock_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocked_by_lock_holder: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verify_cmd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    pub status: GoalTaskStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completion_source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approved_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub question: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_answer: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verify_output: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worker_session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dispatch_message_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery_id: Option<String>,
    #[serde(default)]
    pub attempt: u32,
    #[serde(default)]
    pub retry_count: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lease_expires_at: Option<i64>,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GoalEvent {
    pub id: String,
    pub goal_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    pub kind: String,
    pub detail: String,
    pub created_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GoalDetail {
    pub goal: Goal,
    pub tasks: Vec<GoalTask>,
    #[serde(default)]
    pub recent_events: Vec<GoalEvent>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GoalEventsPage {
    pub goal_id: String,
    pub events: Vec<GoalEvent>,
    pub total: usize,
    pub limit: usize,
    pub offset: usize,
    pub has_more: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GoalTaskInput {
    #[serde(default, rename = "loop", skip_serializing_if = "Option::is_none")]
    pub loop_config: Option<GoalLoopConfig>,
    pub key: String,
    #[serde(default)]
    pub title: String,
    pub instruction: String,
    pub assignee_peer: String,
    #[serde(default)]
    pub blocked_by: Vec<String>,
    #[serde(default)]
    pub workspace_path: Option<String>,
    #[serde(default)]
    pub projection: Option<crate::projection::ProjectionRef>,
    #[serde(default)]
    pub lock_key: Option<String>,
    #[serde(default)]
    pub verify_cmd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateGoalRequest {
    pub title: String,
    pub description: String,
    #[serde(default)]
    pub acceptance: Option<String>,
    pub workspace_path: String,
    #[serde(default)]
    pub from_peer: Option<String>,
    #[serde(default)]
    pub from_session: Option<String>,
    #[serde(default)]
    pub callback_mode: Option<GoalCallbackMode>,
    #[serde(default)]
    pub lease_timeout_secs: Option<u64>,
    #[serde(default)]
    pub parent_goal_id: Option<String>,
    #[serde(default)]
    pub parent_task_id: Option<String>,
    pub tasks: Vec<GoalTaskInput>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GoalControlRequest {
    pub action: String,
    #[serde(default)]
    pub task_id: Option<String>,
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub from_peer: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GoalTaskReportRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handoff: Option<String>,
    pub status: GoalTaskStatus,
    #[serde(default)]
    pub summary: Option<String>,
    #[serde(default)]
    pub question: Option<String>,
    #[serde(default)]
    pub session_id: Option<String>,
    #[serde(default)]
    pub from_peer: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RoomApprovalStatus {
    #[default]
    Pending,
    Approved,
    Denied,
    Expired,
}

impl RoomApprovalStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Approved => "approved",
            Self::Denied => "denied",
            Self::Expired => "expired",
        }
    }

    pub fn parse_str(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "pending" => Some(Self::Pending),
            "approved" => Some(Self::Approved),
            "denied" => Some(Self::Denied),
            "expired" => Some(Self::Expired),
            _ => None,
        }
    }

    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Approved | Self::Denied | Self::Expired)
    }
}

impl fmt::Display for RoomApprovalStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RoomApprovalSource {
    #[default]
    Mcp,
    CodexRpc,
    Goal,
    AdapterBlocked,
}

impl RoomApprovalSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Mcp => "mcp",
            Self::CodexRpc => "codex_rpc",
            Self::Goal => "goal",
            Self::AdapterBlocked => "adapter_blocked",
        }
    }

    pub fn parse_str(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "mcp" => Some(Self::Mcp),
            "codex_rpc" => Some(Self::CodexRpc),
            "goal" => Some(Self::Goal),
            "adapter_blocked" => Some(Self::AdapterBlocked),
            _ => None,
        }
    }
}

impl fmt::Display for RoomApprovalSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RoomApprovalKind {
    Command,
    FileChange,
    Permissions,
    Elicitation,
    #[default]
    Custom,
}

impl RoomApprovalKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Command => "command",
            Self::FileChange => "file_change",
            Self::Permissions => "permissions",
            Self::Elicitation => "elicitation",
            Self::Custom => "custom",
        }
    }

    pub fn parse_str(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "command" => Some(Self::Command),
            "file_change" => Some(Self::FileChange),
            "permissions" => Some(Self::Permissions),
            "elicitation" => Some(Self::Elicitation),
            "custom" => Some(Self::Custom),
            _ => None,
        }
    }
}

impl fmt::Display for RoomApprovalKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RoomApprovalDecision {
    Approve,
    Deny,
}

impl RoomApprovalDecision {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Approve => "approve",
            Self::Deny => "deny",
        }
    }

    pub fn parse_str(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "approve" => Some(Self::Approve),
            "deny" => Some(Self::Deny),
            _ => None,
        }
    }

    pub fn to_status(self) -> RoomApprovalStatus {
        match self {
            Self::Approve => RoomApprovalStatus::Approved,
            Self::Deny => RoomApprovalStatus::Denied,
        }
    }
}

impl fmt::Display for RoomApprovalDecision {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RoomApprovalScope {
    #[default]
    Once,
    Session,
}

impl RoomApprovalScope {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Once => "once",
            Self::Session => "session",
        }
    }

    pub fn parse_str(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "once" => Some(Self::Once),
            "session" => Some(Self::Session),
            _ => None,
        }
    }
}

impl fmt::Display for RoomApprovalScope {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoomApproval {
    pub id: String,
    pub room_id: String,
    pub peer_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    pub source: RoomApprovalSource,
    pub kind: RoomApprovalKind,
    pub title: String,
    pub detail: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payload_json: Option<String>,
    pub status: RoomApprovalStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision_note: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<RoomApprovalScope>,
    pub created_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_at: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolveRoomApprovalRequest {
    pub decision: RoomApprovalDecision,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<RoomApprovalScope>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire::{RoomDeletedPayload, SessionsBatchPayload, UpdateRoomRequest, WsUiEvent};

    #[test]
    fn room_reply_target_preserves_addressable_peers() {
        for sender in [
            "human",
            "desktop-2:human",
            " Desktop-2:HUMAN ",
            "remote:hub:agent",
        ] {
            assert_eq!(room_reply_target(sender), "human");
        }
        for sender in [
            "agent",
            "desktop-2:agent",
            "desktop-2:human-helper",
            ":human",
        ] {
            assert_eq!(room_reply_target(sender), sender);
        }
    }

    #[test]
    fn room_approval_serde_roundtrip() {
        let approval = RoomApproval {
            id: "appr-1".to_string(),
            room_id: "room-1".to_string(),
            peer_id: "chatgpt".to_string(),
            session_id: Some("sess-1".to_string()),
            source: RoomApprovalSource::CodexRpc,
            kind: RoomApprovalKind::Command,
            title: "Run command".to_string(),
            detail: "cargo test".to_string(),
            payload_json: Some("{\"command\":\"cargo test\"}".to_string()),
            status: RoomApprovalStatus::Pending,
            decision_note: None,
            scope: None,
            created_at: 1000,
            resolved_at: None,
        };
        let encoded = serde_json::to_string(&approval).unwrap();
        let decoded: RoomApproval = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded, approval);
        assert_eq!(RoomApprovalStatus::parse_str("approved"), Some(RoomApprovalStatus::Approved));
        assert_eq!(RoomApprovalSource::parse_str("adapter_blocked"), Some(RoomApprovalSource::AdapterBlocked));
        assert_eq!(RoomApprovalKind::parse_str("file_change"), Some(RoomApprovalKind::FileChange));
        assert_eq!(RoomApprovalDecision::Approve.to_status(), RoomApprovalStatus::Approved);
        assert_eq!(RoomApprovalDecision::Deny.to_status(), RoomApprovalStatus::Denied);
        assert_eq!(RoomApprovalScope::parse_str("session"), Some(RoomApprovalScope::Session));
        assert!(!RoomApprovalStatus::Pending.is_terminal());
        assert!(RoomApprovalStatus::Expired.is_terminal());
    }

    #[test]
    fn codex_permission_mode_preserves_legacy_settings_and_explicit_overrides() {
        use CodexPermissionMode::*;

        let mut p: PeerPermissions = serde_json::from_str("{}").unwrap();
        assert_eq!(p.effective_codex_permission_mode(), Default);
        assert!(
            serde_json::to_value(&p)
                .unwrap()
                .get("codex_permission_mode")
                .is_none()
        );
        p.skip_permissions = true;
        assert_eq!(p.effective_codex_permission_mode(), DangerouslyBypass);

        for (name, mode, canonical) in [
            ("default", Default, "default"),
            ("never", Never, "never"),
            ("approve-for-me", ApproveForMe, "approve_for_me"),
            ("ApproveForMe", ApproveForMe, "approve_for_me"),
            (
                "dangerously-bypass-approvals-and-sandbox",
                DangerouslyBypass,
                "dangerously_bypass",
            ),
            (
                "dangerously_bypass_approvals_and_sandbox",
                DangerouslyBypass,
                "dangerously_bypass",
            ),
            ("DangerouslyBypass", DangerouslyBypass, "dangerously_bypass"),
        ] {
            let p: PeerPermissions = toml::from_str(&format!(
                "skip_permissions = true\ncodex_permission_mode = '{name}'"
            ))
            .unwrap();
            assert_eq!(p.effective_codex_permission_mode(), mode);
            let json = serde_json::to_value(&p).unwrap();
            assert_eq!(json["codex_permission_mode"], canonical);
            assert_eq!(serde_json::from_value::<PeerPermissions>(json).unwrap(), p);
        }
    }

    #[test]
    fn test_serde_defaults_and_new_types() {
        let perms: PeerPermissions = serde_json::from_str("{}").unwrap();
        assert_eq!(perms.max_retries, 3);
        assert_eq!(perms.retry_backoff_ms, 3000);
        assert_eq!(
            perms.elicitation_policy,
            ElicitationPolicy::ApproveComputerUse
        );

        for (policy, canonical) in [
            (ElicitationPolicy::ApproveComputerUse, "approve_computer_use"),
            (ElicitationPolicy::ApproveAll, "approve_all"),
            (ElicitationPolicy::DenyAll, "deny_all"),
        ] {
            let encoded = serde_json::to_string(&policy).unwrap();
            assert_eq!(encoded, format!("\"{canonical}\""));
            assert_eq!(policy.to_string(), canonical);
            let decoded: ElicitationPolicy = serde_json::from_str(&encoded).unwrap();
            assert_eq!(decoded, policy);
        }

        // Backward-compatible TOML deserialization when `elicitation_policy` is omitted
        let legacy_toml = r#"
[[peers]]
id = "chatgpt"
display_name = "ChatGPT"
harness_kind = "chatgpt"

[peers.permissions]
can_be_called = true
dispatch_preference = "app_first"
"#;
        let parsed_toml: PeersConfig = toml::from_str(legacy_toml).unwrap();
        assert_eq!(parsed_toml.peers.len(), 1);
        assert_eq!(
            parsed_toml.peers[0].permissions.elicitation_policy,
            ElicitationPolicy::ApproveComputerUse
        );

        let explicit_toml = r#"
[[peers]]
id = "chatgpt"
display_name = "ChatGPT"
harness_kind = "chatgpt"

[peers.permissions]
elicitation_policy = "deny_all"
"#;
        let parsed_explicit: PeersConfig = toml::from_str(explicit_toml).unwrap();
        assert_eq!(
            parsed_explicit.peers[0].permissions.elicitation_policy,
            ElicitationPolicy::DenyAll
        );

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

        // CodeBuddy CN unified dual-mode aliases & serialization
        let buddy_cases: &[(&[&str], HarnessTarget, HarnessKind, &str)] = &[
            (
                &[
                    "\"codebuddy_cn\"",
                    "\"CodeBuddyCN\"",
                    "\"codebuddy-cn\"",
                    "\"codebuddycn\"",
                    "\"codebuddy_cn_cli\"",
                    "\"CodeBuddyCNCli\"",
                    "\"codebuddy-cn-cli\"",
                    "\"buddycn\"",
                    "\"BuddyCN\"",
                ],
                HarnessTarget::CodeBuddyCn,
                HarnessKind::CodeBuddyCn,
                "codebuddy_cn",
            ),
            (
                &[
                    "\"zcode\"",
                    "\"ZCode\"",
                    "\"Zcode\"",
                    "\"z-code\"",
                    "\"z_code\"",
                    "\"zcode_cli\"",
                    "\"zcode-cli\"",
                    "\"zc\"",
                ],
                HarnessTarget::ZCode,
                HarnessKind::ZCode,
                "zcode",
            ),
            (
                &[
                    "\"qoder\"",
                    "\"Qoder\"",
                    "\"qodercli\"",
                    "\"QoderCli\"",
                    "\"QoderCLI\"",
                    "\"qoder_cli\"",
                    "\"qoder-cli\"",
                    "\"qoderclicn\"",
                    "\"qoder_cn\"",
                    "\"qoder-cn\"",
                ],
                HarnessTarget::Qoder,
                HarnessKind::Qoder,
                "qoder",
            ),
            (
                &[
                    "\"kimi\"",
                    "\"Kimi\"",
                    "\"kimi_code\"",
                    "\"kimi-code\"",
                    "\"KimiCode\"",
                    "\"kimi_cli\"",
                    "\"kimi-cli\"",
                    "\"KimiCli\"",
                    "\"KimiCLI\"",
                    "\"moonshot\"",
                    "\"Moonshot\"",
                ],
                HarnessTarget::Kimi,
                HarnessKind::Kimi,
                "kimi",
            ),
            (
                &[
                    "\"pi\"",
                    "\"Pi\"",
                    "\"pi-code\"",
                    "\"pi_code\"",
                    "\"pi-agent\"",
                    "\"pi_agent\"",
                    "\"pi-coding-agent\"",
                    "\"pi_coding_agent\"",
                ],
                HarnessTarget::Pi,
                HarnessKind::Pi,
                "pi",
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

        // CLI skip_permissions support matrix
        assert!(HarnessKind::Qoder.supports_cli_skip_permissions());
        assert!(!HarnessKind::Kimi.supports_cli_skip_permissions());
        assert!(!HarnessKind::Pi.supports_cli_skip_permissions());
        assert!(!HarnessKind::DshDesktop.supports_cli_skip_permissions());
        assert!(!HarnessKind::Remote.supports_cli_skip_permissions());

        let peers = default_peers();
        assert_eq!(peers.len(), 10);
        assert_eq!(
            peers.iter().map(|p| p.id.as_str()).collect::<Vec<_>>(),
            vec![
                "antigravity",
                "dsh",
                "chatgpt",
                "claude",
                "grok",
                "codebuddy_cn",
                "zcode",
                "qoder",
                "kimi",
                "pi",
            ]
        );
        let chatgpt = peers.iter().find(|p| p.id == "chatgpt").unwrap();
        assert_eq!(chatgpt.display_name, "ChatGPT");
        assert_eq!(chatgpt.harness_kind, HarnessKind::ChatGpt);
        assert_eq!(chatgpt.permissions.dispatch_preference, DispatchPreference::AppFirst);
        let claude = peers.iter().find(|p| p.id == "claude").unwrap();
        assert_eq!(claude.display_name, "Claude");
        assert_eq!(claude.aliases, vec!["cc".to_string()]);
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
        let cbcn = peers.iter().find(|p| p.id == "codebuddy_cn").unwrap();
        assert_eq!(cbcn.display_name, "CodeBuddy CN");
        assert_eq!(cbcn.harness_kind, HarnessKind::CodeBuddyCn);
        assert_eq!(cbcn.permissions.dispatch_preference, DispatchPreference::AppFirst);
        assert_eq!(
            cbcn.capabilities,
            vec!["coding", "ide", "terminal", "workspace", "sessions"]
        );
        let zcode = peers.iter().find(|p| p.id == "zcode").unwrap();
        assert_eq!(zcode.display_name, "ZCode");
        assert_eq!(zcode.aliases, vec!["zc".to_string()]);
        assert_eq!(zcode.harness_kind, HarnessKind::ZCode);
        assert_eq!(zcode.permissions.dispatch_preference, DispatchPreference::AppFirst);
        let qoder = peers.iter().find(|p| p.id == "qoder").unwrap();
        assert_eq!(qoder.display_name, "Qoder");
        assert_eq!(qoder.aliases, vec!["qodercli".to_string()]);
        assert_eq!(qoder.harness_kind, HarnessKind::Qoder);
        assert_eq!(qoder.permissions.dispatch_preference, DispatchPreference::AppFirst);
        assert_eq!(
            qoder.capabilities,
            vec!["coding", "ide", "terminal", "workspace", "sessions"]
        );
        let kimi = peers.iter().find(|p| p.id == "kimi").unwrap();
        assert_eq!(kimi.display_name, "Kimi Code");
        assert_eq!(kimi.aliases, vec!["kimi-code".to_string()]);
        assert_eq!(kimi.harness_kind, HarnessKind::Kimi);
        assert_eq!(kimi.permissions.dispatch_preference, DispatchPreference::AppFirst);
        assert_eq!(
            kimi.capabilities,
            vec!["coding", "terminal", "workspace", "sessions"]
        );
        let pi = peers.iter().find(|p| p.id == "pi").unwrap();
        assert_eq!(pi.display_name, "Pi");
        assert_eq!(
            pi.aliases,
            vec![
                "pi-code".to_string(),
                "pi-agent".to_string(),
                "pi-coding-agent".to_string(),
            ]
        );
        assert_eq!(pi.harness_kind, HarnessKind::Pi);
        assert_eq!(pi.permissions.dispatch_preference, DispatchPreference::AppFirst);
        assert_eq!(
            pi.capabilities,
            vec!["coding", "terminal", "workspace", "sessions"]
        );
        assert_eq!(
            zcode.capabilities,
            vec!["coding", "ide", "terminal", "workspace", "sessions"]
        );
    }

    #[test]
    fn peer_alias_normalization_and_validation_work() {
        let peers = default_peers();
        let normalized = validate_peer_aliases(
            "claude",
            &[
                " @CC ".to_string(),
                "ClaudeCode".to_string(),
                "claude".to_string(),
                "cc".to_string(),
                "  ".to_string(),
            ],
            &peers,
        )
        .unwrap();
        assert_eq!(normalized, vec!["cc".to_string(), "claudecode".to_string()]);

        // Conflicts with another peer's ID
        assert!(
            validate_peer_aliases("claude", &["dsh".to_string()], &peers).is_err()
        );
        // Conflicts with another peer's alias
        assert!(
            validate_peer_aliases("grok", &["cc".to_string()], &peers).is_err()
        );
        // Reserved words rejected
        assert!(
            validate_peer_aliases("grok", &["human".to_string()], &peers).is_err()
        );
        assert!(
            validate_peer_aliases("grok", &["all".to_string()], &peers).is_err()
        );
        // Whitespace inside alias rejected
        assert!(
            validate_peer_aliases("grok", &["my grok".to_string()], &peers).is_err()
        );

        // Backward-compatible JSON deserialization when `aliases` is omitted
        let legacy_json = r#"{
            "id": "custom",
            "display_name": "Custom",
            "harness_kind": "remote"
        }"#;
        let parsed: PeerProfile = serde_json::from_str(legacy_json).unwrap();
        assert!(parsed.aliases.is_empty());
    }

    #[test]
    fn delivery_status_remote_waiting_and_session_strategy_fallback_compat() {
        let legacy_existing: SessionStrategy =
            serde_json::from_str(r#"{"kind":"existing","session_id":"s-1"}"#).unwrap();
        assert_eq!(
            legacy_existing,
            SessionStrategy::Existing {
                session_id: "s-1".to_string(),
                fallback_to_new: false,
            }
        );

        let fallback_existing: SessionStrategy = serde_json::from_str(
            r#"{"kind":"existing","session_id":"s-1","fallback_to_new":true}"#,
        )
        .unwrap();
        assert_eq!(
            fallback_existing,
            SessionStrategy::Existing {
                session_id: "s-1".to_string(),
                fallback_to_new: true,
            }
        );

        assert!(!DeliveryStatus::RemoteWaiting.is_pending());
        assert!(!DeliveryStatus::RemoteWaiting.is_terminal());
        assert_eq!(DeliveryStatus::RemoteWaiting.to_string(), "remote_waiting");
        assert_eq!(
            serde_json::from_str::<DeliveryStatus>("\"remote_waiting\"").unwrap(),
            DeliveryStatus::RemoteWaiting
        );
        assert_eq!(
            serde_json::from_str::<DeliveryStatus>("\"RemoteWaiting\"").unwrap(),
            DeliveryStatus::RemoteWaiting
        );

        let legacy_delivery: DeliveryRecord = serde_json::from_str(
            r#"{
                "id":"d1","message_id":"m1","room_id":"r1","from_peer":"dsh",
                "target_peer":"antigravity","status":"waiting_idle",
                "created_at":1,"updated_at":2
            }"#,
        )
        .unwrap();
        assert_eq!(legacy_delivery.wait_reason, None);
        assert_eq!(legacy_delivery.remote_delivery_id, None);
        assert_eq!(legacy_delivery.remote_status, None);
        assert_eq!(legacy_delivery.remote_wait_reason, None);

        let legacy_session: SessionRef =
            serde_json::from_str(r#"{"peer_id":"antigravity","session_id":"s1"}"#).unwrap();
        assert!(!legacy_session.stalled);
        assert_eq!(legacy_session.busy_since, None);
    }

    #[test]
    fn model_override_capability_matrix_and_validation() {
        for kind in [
            HarnessKind::Antigravity,
            HarnessKind::ChatGpt,
            HarnessKind::Claude,
            HarnessKind::Grok,
            HarnessKind::CodeBuddyCn,
            HarnessKind::Qoder,
            HarnessKind::Kimi,
            HarnessKind::Pi,
        ] {
            assert!(
                kind.supports_cli_model_override(),
                "{kind} should support CLI model override"
            );
        }
        for kind in [
            HarnessKind::DshDesktop,
            HarnessKind::ZCode,
            HarnessKind::Remote,
            HarnessKind::Cloud,
        ] {
            assert!(
                !kind.supports_cli_model_override(),
                "{kind} should not report CLI model override support"
            );
        }

        assert_eq!(validate_model_override(None).unwrap(), None);
        assert_eq!(validate_model_override(Some("")).unwrap(), None);
        assert_eq!(validate_model_override(Some("   \t ")).unwrap(), None);
        assert_eq!(
            validate_model_override(Some("  openai/gpt-5  ")).unwrap(),
            Some("openai/gpt-5".to_string())
        );
        assert!(validate_model_override(Some("-x")).is_err());
        assert!(validate_model_override(Some("--bad")).is_err());
        assert!(validate_model_override(Some("foo\nbar")).is_err());

        let legacy_route: TargetRoute =
            serde_json::from_str(r#"{"peer_id":"pi","session_strategy":"auto"}"#).unwrap();
        assert_eq!(legacy_route.model, None);
        assert!(!serde_json::to_string(&legacy_route).unwrap().contains("model"));

        let route_with_model = TargetRoute {
            peer_id: "pi".to_string(),
            session_strategy: SessionStrategy::Auto,
            model: Some("openai/gpt-5".to_string()),
        };
        let encoded = serde_json::to_string(&route_with_model).unwrap();
        assert!(encoded.contains("\"model\":\"openai/gpt-5\""));
        let decoded: TargetRoute = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded, route_with_model);
    }

    #[test]
    fn token_usage_provider_json_and_estimation() {
        assert!(TokenUsage::default().is_zero());
        assert_eq!(TokenUsage::from_provider_json(&serde_json::json!({})), None);
        assert_eq!(
            TokenUsage::from_provider_json(&serde_json::json!({ "input_tokens": 0, "output_tokens": 0 })),
            None
        );
        assert_eq!(TokenUsage::from_provider_json(&serde_json::json!("bad")), None);

        // Anthropic / Pi / standard snake_case keys
        let u1 = TokenUsage::from_provider_json(&serde_json::json!({
            "input_tokens": 120,
            "output_tokens": 45,
            "cache_read_input_tokens": 30,
            "cache_creation_input_tokens": 15,
        }))
        .unwrap();
        assert_eq!(u1.input_tokens, 120);
        assert_eq!(u1.output_tokens, 45);
        assert_eq!(u1.cache_read_tokens, 30);
        assert_eq!(u1.cache_write_tokens, 15);
        assert_eq!(u1.total_tokens, 210);
        assert!(!u1.estimated);
        assert!(!u1.is_zero());

        // OpenAI / camelCase aliases with explicit total
        let u2 = TokenUsage::from_provider_json(&serde_json::json!({
            "prompt_tokens": 50,
            "completion_tokens": 25,
            "cached_tokens": 10,
            "cacheWrite": 5,
            "total": 99
        }))
        .unwrap();
        assert_eq!(u2.input_tokens, 50);
        assert_eq!(u2.output_tokens, 25);
        assert_eq!(u2.cache_read_tokens, 10);
        assert_eq!(u2.cache_write_tokens, 5);
        assert_eq!(u2.total_tokens, 99);
        assert!(!u2.estimated);

        // Short aliases input/output/cacheRead/total_tokens
        let u3 = TokenUsage::from_provider_json(&serde_json::json!({
            "input": 10,
            "output": 20,
            "cacheRead": 5,
            "total_tokens": 35
        }))
        .unwrap();
        assert_eq!(u3.input_tokens, 10);
        assert_eq!(u3.output_tokens, 20);
        assert_eq!(u3.cache_read_tokens, 5);
        assert_eq!(u3.cache_write_tokens, 0);
        assert_eq!(u3.total_tokens, 35);

        // Estimation from UTF-8 text (chars / 4 rounded up)
        let est = TokenUsage::estimate_from_text("你好世界!", "abcd1234");
        assert!(est.estimated);
        assert_eq!(est.input_tokens, 2);
        assert_eq!(est.output_tokens, 2);
        assert_eq!(est.total_tokens, 4);
        assert_eq!(est.cache_read_tokens, 0);
        assert_eq!(est.cache_write_tokens, 0);

        let empty_est = TokenUsage::estimate_from_text("", "");
        assert!(empty_est.is_zero());
        assert!(empty_est.estimated);
    }
}

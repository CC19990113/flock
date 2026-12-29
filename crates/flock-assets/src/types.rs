use flock_core::{FlockError, Result};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

pub const ALL_ASSET_PEERS: [&str; 10] = [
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
];

pub const OBSOLETE_ASSET_PEERS: [&str; 9] = [
    "workbuddy",
    "workbuddy_ai",
    "workbuddy_cli",
    "workbuddy_ai_cli",
    "codebuddy",
    "codebuddy_cn_cli",
    "codebuddy_cli",
    "trae",
    "trae_cn",
];

pub fn is_obsolete_asset_peer(peer: &str) -> bool {
    let lower = peer.trim().to_ascii_lowercase();
    OBSOLETE_ASSET_PEERS.contains(&lower.as_str())
}

pub const MASKED_SECRET: &str = "••••••••";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum AssetScope {
    #[default]
    Global,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum McpTransport {
    Stdio {
        command: String,
        #[serde(default)]
        args: Vec<String>,
        #[serde(default)]
        env: BTreeMap<String, String>,
        #[serde(default)]
        cwd: Option<String>,
    },
    Http {
        url: String,
        #[serde(default)]
        headers: BTreeMap<String, String>,
    },
    Sse {
        url: String,
        #[serde(default)]
        headers: BTreeMap<String, String>,
    },
}

impl McpTransport {
    pub fn kind_label(&self) -> &'static str {
        match self {
            McpTransport::Stdio { .. } => "stdio",
            McpTransport::Http { .. } => "http",
            McpTransport::Sse { .. } => "sse",
        }
    }

    pub fn summary(&self) -> String {
        match self {
            McpTransport::Stdio { command, args, .. } => {
                if args.is_empty() {
                    command.clone()
                } else {
                    format!("{command} {}", args.join(" "))
                }
            }
            McpTransport::Http { url, .. } | McpTransport::Sse { url, .. } => url.clone(),
        }
    }

    pub fn masked(&self) -> Self {
        match self {
            McpTransport::Stdio {
                command,
                args,
                env,
                cwd,
            } => McpTransport::Stdio {
                command: command.clone(),
                args: args.clone(),
                env: mask_map(env),
                cwd: cwd.clone(),
            },
            McpTransport::Http { url, headers } => McpTransport::Http {
                url: mask_url_secrets(url),
                headers: mask_map(headers),
            },
            McpTransport::Sse { url, headers } => McpTransport::Sse {
                url: mask_url_secrets(url),
                headers: mask_map(headers),
            },
        }
    }

    pub fn merge_masked_secrets(&self, existing: Option<&Self>) -> Self {
        match (self, existing) {
            (
                McpTransport::Stdio {
                    command,
                    args,
                    env,
                    cwd,
                },
                Some(McpTransport::Stdio {
                    env: existing_env, ..
                }),
            ) => McpTransport::Stdio {
                command: command.clone(),
                args: args.clone(),
                env: merge_masked_map(env, Some(existing_env)),
                cwd: cwd.clone(),
            },
            (
                McpTransport::Http { url, headers },
                Some(McpTransport::Http {
                    url: existing_url,
                    headers: existing_headers,
                }),
            ) => McpTransport::Http {
                url: if url == &mask_url_secrets(existing_url) {
                    existing_url.clone()
                } else {
                    url.clone()
                },
                headers: merge_masked_map(headers, Some(existing_headers)),
            },
            (
                McpTransport::Sse { url, headers },
                Some(McpTransport::Sse {
                    url: existing_url,
                    headers: existing_headers,
                }),
            ) => McpTransport::Sse {
                url: if url == &mask_url_secrets(existing_url) {
                    existing_url.clone()
                } else {
                    url.clone()
                },
                headers: merge_masked_map(headers, Some(existing_headers)),
            },
            _ => self.clone(),
        }
    }
}

fn default_idle_timeout_secs() -> u64 {
    600
}

fn default_call_timeout_secs() -> u64 {
    60
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ManagedMcpServer {
    pub id: String,
    #[serde(default)]
    pub scope: AssetScope,
    #[serde(default)]
    pub description: Option<String>,
    pub transport: McpTransport,
    #[serde(default)]
    pub enabled_peers: BTreeSet<String>,
    #[serde(default)]
    pub keep_alive: bool,
    #[serde(default = "default_idle_timeout_secs")]
    pub idle_timeout_secs: u64,
    #[serde(default = "default_call_timeout_secs")]
    pub call_timeout_secs: u64,
    #[serde(default)]
    pub created_at: i64,
    #[serde(default)]
    pub updated_at: i64,
}

impl ManagedMcpServer {
    pub fn masked(&self) -> Self {
        let mut cloned = self.clone();
        cloned.transport = self.transport.masked();
        cloned
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct McpLibraryFile {
    #[serde(default = "default_version")]
    pub version: u32,
    #[serde(default)]
    pub servers: BTreeMap<String, ManagedMcpServer>,
}

fn default_version() -> u32 {
    1
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CachedMcpTool {
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub input_schema: serde_json::Value,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct CachedMcpServerTools {
    #[serde(default)]
    pub updated_at: i64,
    #[serde(default)]
    pub last_error: Option<String>,
    #[serde(default)]
    pub tools: Vec<CachedMcpTool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct McpCacheFile {
    #[serde(default = "default_version")]
    pub version: u32,
    #[serde(default)]
    pub servers: BTreeMap<String, CachedMcpServerTools>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct McpServerRuntimeState {
    pub status: String,
    pub last_used_at: Option<i64>,
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpServerView {
    pub server: ManagedMcpServer,
    pub tool_count: usize,
    pub tools_updated_at: Option<i64>,
    pub runtime_status: String,
    pub last_used_at: Option<i64>,
    pub last_error: Option<String>,
    pub stashed_harnesses: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiscoveredMcpInstance {
    pub harness: String,
    pub config_path: String,
    pub transport: McpTransport,
    pub takeover_supported: bool,
    pub locked: bool,
    pub lock_reason: Option<String>,
    pub raw_summary: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiscoveredMcpGroup {
    pub id: String,
    pub instances: Vec<DiscoveredMcpInstance>,
    pub has_conflict: bool,
    pub diff_summary: Vec<String>,
    pub locked: bool,
    pub lock_reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ManagedSkill {
    pub id: String,
    #[serde(default)]
    pub scope: AssetScope,
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub enabled_peers: BTreeSet<String>,
    #[serde(default)]
    pub file_count: usize,
    #[serde(default)]
    pub source_origin: Option<String>,
    #[serde(default)]
    pub stashed_harnesses: Vec<String>,
    #[serde(default)]
    pub updated_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct SkillLibraryFile {
    #[serde(default = "default_version")]
    pub version: u32,
    #[serde(default)]
    pub skills: BTreeMap<String, ManagedSkill>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiscoveredSkillInstance {
    pub harness: String,
    pub path: String,
    pub is_symlink: bool,
    pub symlink_target: Option<String>,
    pub takeover_supported: bool,
    pub description: String,
    pub file_count: usize,
    pub content_hash: String,
    pub locked: bool,
    pub lock_reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiscoveredSkillGroup {
    pub id: String,
    pub instances: Vec<DiscoveredSkillInstance>,
    pub has_conflict: bool,
    pub diff_summary: Vec<String>,
    pub locked: bool,
    pub lock_reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "format", rename_all = "snake_case")]
pub enum StashedMcpPayload {
    Json {
        key_path: Vec<String>,
        value: serde_json::Value,
    },
    JsonArrayItem {
        array_key: String,
        match_field: String,
        match_value: String,
        index: usize,
        value: serde_json::Value,
    },
    Toml {
        table_path: Vec<String>,
        fragment: String,
    },
    YamlBlock {
        raw_block: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpStashEntry {
    pub server_id: String,
    pub harness: String,
    pub config_path: String,
    pub payload: StashedMcpPayload,
    pub stashed_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum OriginalSkillState {
    PhysicalDir { backup_path: String },
    ExternalSymlink { original_target: String },
    DidNotExist,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SkillStashEntry {
    pub skill_id: String,
    pub harness: String,
    pub target_path: String,
    pub original_state: OriginalSkillState,
    pub stashed_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct AssetsStashFile {
    #[serde(default = "default_version")]
    pub version: u32,
    #[serde(default)]
    pub mcp: Vec<McpStashEntry>,
    #[serde(default)]
    pub skills: Vec<SkillStashEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AssetActionPreview {
    pub action: String,
    pub harness: String,
    pub path: String,
    pub summary: String,
    #[serde(default)]
    pub diff_preview: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AdoptMcpRequest {
    pub server_id: String,
    pub source_harness: String,
    #[serde(default)]
    pub source_config_path: Option<String>,
    #[serde(default)]
    pub enabled_peers: BTreeSet<String>,
    #[serde(default)]
    pub take_over_harnesses: Vec<String>,
    #[serde(default)]
    pub dry_run: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct RollbackMcpRequest {
    #[serde(default)]
    pub server_id: Option<String>,
    #[serde(default)]
    pub harness: Option<String>,
    #[serde(default)]
    pub source_config_path: Option<String>,
    #[serde(default)]
    pub dry_run: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AdoptSkillRequest {
    pub skill_id: String,
    pub source_harness: String,
    #[serde(default)]
    pub source_target_path: Option<String>,
    #[serde(default)]
    pub enabled_peers: BTreeSet<String>,
    #[serde(default)]
    pub take_over_harnesses: Vec<String>,
    #[serde(default)]
    pub dry_run: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct RollbackSkillRequest {
    #[serde(default)]
    pub skill_id: Option<String>,
    #[serde(default)]
    pub harness: Option<String>,
    #[serde(default)]
    pub source_target_path: Option<String>,
    #[serde(default)]
    pub dry_run: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AssetMutationResult {
    pub dry_run: bool,
    pub actions: Vec<AssetActionPreview>,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CustomAssetSource {
    pub id: String,
    pub label: String,
    pub path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct AssetSourcesFile {
    #[serde(default = "default_version")]
    pub version: u32,
    #[serde(default)]
    pub mcp_sources: Vec<CustomAssetSource>,
    #[serde(default)]
    pub skill_sources: Vec<CustomAssetSource>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExternalSourceInfo {
    pub id: String,
    pub label: String,
    pub kind: String,
    pub path: String,
    pub custom: bool,
    pub exists: bool,
}

pub fn is_secret_key(key: &str) -> bool {
    let upper = key.to_ascii_uppercase();
    [
        "KEY",
        "TOKEN",
        "SECRET",
        "PASSWORD",
        "AUTH",
        "COOKIE",
        "CREDENTIAL",
    ]
    .iter()
    .any(|kw| upper.contains(kw))
}

pub fn mask_url_secrets(url: &str) -> String {
    let Some((base, query_and_frag)) = url.split_once('?') else {
        return url.to_string();
    };
    let (query, fragment) = match query_and_frag.split_once('#') {
        Some((q, f)) => (q, Some(f)),
        None => (query_and_frag, None),
    };
    let masked_query: Vec<String> = query
        .split('&')
        .map(|pair| {
            if let Some((k, v)) = pair.split_once('=') {
                if is_secret_key(k) && !v.is_empty() {
                    format!("{k}={MASKED_SECRET}")
                } else {
                    pair.to_string()
                }
            } else {
                pair.to_string()
            }
        })
        .collect();
    let mut out = format!("{base}?{}", masked_query.join("&"));
    if let Some(frag) = fragment {
        out.push('#');
        out.push_str(frag);
    }
    out
}

pub fn mask_map(map: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    map.iter()
        .map(|(k, v)| {
            if is_secret_key(k) && !v.is_empty() {
                (k.clone(), MASKED_SECRET.to_string())
            } else {
                (k.clone(), v.clone())
            }
        })
        .collect()
}

pub fn merge_masked_map(
    incoming: &BTreeMap<String, String>,
    existing: Option<&BTreeMap<String, String>>,
) -> BTreeMap<String, String> {
    incoming
        .iter()
        .map(|(k, v)| {
            if v == MASKED_SECRET
                && let Some(prev) = existing.and_then(|m| m.get(k))
            {
                return (k.clone(), prev.clone());
            }
            (k.clone(), v.clone())
        })
        .collect()
}

pub fn is_locked_asset_id(id: &str) -> Option<&'static str> {
    let trimmed = id.trim();
    if trimmed == "flock" || trimmed == "dsh-plugin-flock" {
        return Some("Flock built-in core integration is locked against self-management");
    }
    if trimmed.starts_with('.') {
        return Some("Hidden/system dot-prefixed entries are locked");
    }
    None
}

pub fn validate_asset_id(id: &str) -> Result<String> {
    let trimmed = id.trim();
    if trimmed.is_empty() {
        return Err(FlockError::InvalidRequest(
            "asset id must not be empty".to_string(),
        ));
    }
    if trimmed.len() > 96 {
        return Err(FlockError::InvalidRequest(
            "asset id must be at most 96 characters".to_string(),
        ));
    }
    if trimmed == "." || trimmed == ".." || trimmed.contains('/') || trimmed.contains('\\') {
        return Err(FlockError::InvalidRequest(format!(
            "invalid asset id `{trimmed}`"
        )));
    }
    if !trimmed
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    {
        return Err(FlockError::InvalidRequest(format!(
            "asset id `{trimmed}` contains unsupported characters (allowed: a-zA-Z0-9, -, _, .)"
        )));
    }
    Ok(trimmed.to_string())
}

pub fn normalize_peer_set(peers: &BTreeSet<String>) -> Result<BTreeSet<String>> {
    let mut out = BTreeSet::new();
    for p in peers {
        let lower = p.trim().to_ascii_lowercase();
        if OBSOLETE_ASSET_PEERS.contains(&lower.as_str()) {
            continue;
        }
        if !ALL_ASSET_PEERS.contains(&lower.as_str()) {
            return Err(FlockError::InvalidRequest(format!(
                "unsupported peer `{p}`; expected one of {}",
                ALL_ASSET_PEERS.join(", ")
            )));
        }
        out.insert(lower);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secret_masking_and_preservation() {
        let mut orig = BTreeMap::new();
        orig.insert("API_TOKEN".to_string(), "sample-val-1".to_string());
        orig.insert("PORT".to_string(), "8080".to_string());

        let masked = mask_map(&orig);
        assert_eq!(masked.get("API_TOKEN").unwrap(), MASKED_SECRET);
        assert_eq!(masked.get("PORT").unwrap(), "8080");

        let mut incoming = BTreeMap::new();
        incoming.insert("API_TOKEN".to_string(), MASKED_SECRET.to_string());
        incoming.insert("PORT".to_string(), "9090".to_string());
        let merged = merge_masked_map(&incoming, Some(&orig));
        assert_eq!(merged.get("API_TOKEN").unwrap(), "sample-val-1");
        assert_eq!(merged.get("PORT").unwrap(), "9090");

        let real_url = "http://example.invalid/mcp?peer=antigravity&token=sample-a&api_key=sample-b#frag";
        let masked_url = mask_url_secrets(real_url);
        assert_eq!(
            masked_url,
            format!("http://example.invalid/mcp?peer=antigravity&token={MASKED_SECRET}&api_key={MASKED_SECRET}#frag")
        );
        let existing_http = McpTransport::Http {
            url: real_url.to_string(),
            headers: BTreeMap::new(),
        };
        let submitted_http = McpTransport::Http {
            url: masked_url,
            headers: BTreeMap::new(),
        };
        assert_eq!(
            submitted_http.merge_masked_secrets(Some(&existing_http)),
            existing_http
        );
    }

    #[test]
    fn validate_id_rejects_traversal_and_allows_safe_ids() {
        assert!(validate_asset_id("../evil").is_err());
        assert!(validate_asset_id("a/b").is_err());
        assert!(validate_asset_id("").is_err());
        assert_eq!(validate_asset_id("chrome-devtools").unwrap(), "chrome-devtools");
    }

    #[test]
    fn normalize_peer_set_accepts_all_10_canonical_peers_and_ignores_obsolete() {
        assert_eq!(ALL_ASSET_PEERS.len(), 10);
        let input: BTreeSet<String> = [
            " Antigravity ",
            "DSH",
            "chatgpt",
            "claude",
            "grok",
            "WorkBuddy",
            "workbuddy_cli",
            "workbuddy_ai",
            "workbuddy_ai_cli",
            "codebuddy_cn",
            "codebuddy_cn_cli",
            "codebuddy",
            "codebuddy_cli",
            "trae",
            "trae_cn",
            "zcode",
            "Qoder",
            "KIMI",
            "PI",
        ]
        .into_iter()
        .map(str::to_string)
        .collect();
        let norm = normalize_peer_set(&input).unwrap();
        assert_eq!(norm.len(), 10);
        for peer in ALL_ASSET_PEERS {
            assert!(norm.contains(peer), "missing peer {peer}");
        }
        for obsolete in OBSOLETE_ASSET_PEERS {
            assert!(!norm.contains(obsolete), "obsolete peer {obsolete} should be ignored");
        }

        let bad: BTreeSet<String> = ["buddycn".to_string()].into_iter().collect();
        assert!(normalize_peer_set(&bad).is_err());
    }
}

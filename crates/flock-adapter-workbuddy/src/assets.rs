//! [`WorkBuddyAssetProvider`] implementing [`flock_assets::HarnessAssetProvider`]
//! for all 4 WorkBuddy peers (`workbuddy`, `workbuddy_cli`, `workbuddy_ai`, `workbuddy_ai_cli`).
//!
//! Zero-Interference & Deduplication guarantees:
//! - Domestic (`workbuddy`, `workbuddy_cli`) share `~/.workbuddy/{mcp.json, skills/}`;
//!   International (`workbuddy_ai`, `workbuddy_ai_cli`) share `~/.workbuddy-ai/{mcp.json, skills/}`.
//! - When both App and CLI providers are registered for a variant, `mcp_targets` and
//!   `skill_targets` yield a single canonical target owned by the App peer so `mcp scan` /
//!   `skill scan` never emit false duplicate conflicts for the same file/directory, while
//!   `canonical_skill_dir` still returns the shared `skills/` directory for all 4 peers.
//! - Filters hidden dot-prefixed directories and directories lacking `SKILL.md`.
//! - Host-bound MCP filter excludes `.app/Contents/` bundle paths, relative-path stdio
//!   commands/args/cwd, internal `weixinpay` / `sheetagent` MCPs, and OAuth-bound entries
//!   lacking an explicit `Authorization` header.

use crate::layout::{
    WORKBUDDY_AI_MACOS_BUNDLE_ID, WORKBUDDY_MACOS_BUNDLE_ID, WorkBuddyLayout, WorkBuddyMode,
    WorkBuddyPeer,
};
use flock_assets::paths::McpConfigFormat;
use flock_assets::{AssetPaths, HarnessAssetProvider, McpScanTarget, McpTransport, SkillScanTarget};
use serde_json::Value as JsonValue;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Parameterized WorkBuddy / WorkBuddy AI asset discovery & host-bound filtering provider.
#[derive(Debug, Clone)]
pub struct WorkBuddyAssetProvider {
    peer: WorkBuddyPeer,
    layout: Option<WorkBuddyLayout>,
}

impl WorkBuddyAssetProvider {
    pub const fn new(peer: WorkBuddyPeer) -> Self {
        Self { peer, layout: None }
    }

    pub const fn for_peer(peer: WorkBuddyPeer) -> Self {
        Self::new(peer)
    }

    pub const fn workbuddy() -> Self {
        Self::new(WorkBuddyPeer::WorkBuddy)
    }

    pub const fn workbuddy_cli() -> Self {
        Self::new(WorkBuddyPeer::WorkBuddyCli)
    }

    pub const fn workbuddy_ai() -> Self {
        Self::new(WorkBuddyPeer::WorkBuddyAi)
    }

    pub const fn workbuddy_ai_cli() -> Self {
        Self::new(WorkBuddyPeer::WorkBuddyAiCli)
    }

    pub fn all() -> [Self; 4] {
        [
            Self::workbuddy(),
            Self::workbuddy_cli(),
            Self::workbuddy_ai(),
            Self::workbuddy_ai_cli(),
        ]
    }

    pub fn all_arcs() -> Vec<Arc<dyn HarnessAssetProvider>> {
        Self::all()
            .into_iter()
            .map(|p| Arc::new(p) as Arc<dyn HarnessAssetProvider>)
            .collect()
    }

    pub fn with_layout(peer: WorkBuddyPeer, layout: WorkBuddyLayout) -> Self {
        Self {
            peer,
            layout: Some(layout),
        }
    }

    pub const fn peer(&self) -> WorkBuddyPeer {
        self.peer
    }

    fn resolve_layout(&self, paths: &AssetPaths) -> WorkBuddyLayout {
        self.layout.clone().unwrap_or_else(|| {
            WorkBuddyLayout::from_installer_paths(self.peer.variant(), &paths.installer)
        })
    }

    fn sibling_app_registered(&self, paths: &AssetPaths) -> bool {
        self.peer.mode() == WorkBuddyMode::Cli
            && paths
                .provider_for(self.peer.sibling_app().peer_id())
                .is_some()
    }
}

impl HarnessAssetProvider for WorkBuddyAssetProvider {
    fn peer_id(&self) -> &'static str {
        self.peer.peer_id()
    }

    fn mcp_targets(&self, paths: &AssetPaths) -> Vec<McpScanTarget> {
        if self.sibling_app_registered(paths) {
            return Vec::new();
        }
        let layout = self.resolve_layout(paths);
        let mcp_path = layout.mcp_json_path();
        if layout.is_forbidden_path(&mcp_path) {
            return Vec::new();
        }
        vec![McpScanTarget {
            harness: self.peer.peer_id().to_string(),
            config_path: mcp_path,
            format: McpConfigFormat::JsonMcpServers,
            root_key: "mcpServers".to_string(),
            takeover_supported: true,
            source_note: Some(format!(
                "{} (~/{}/mcp.json)",
                self.peer.variant().display_name(),
                self.peer.variant().home_dir_name()
            )),
        }]
    }

    fn skill_targets(&self, paths: &AssetPaths) -> Vec<SkillScanTarget> {
        if self.sibling_app_registered(paths) {
            return Vec::new();
        }
        let layout = self.resolve_layout(paths);
        let skills_dir = layout.skills_dir();
        if layout.is_forbidden_path(&skills_dir) {
            return Vec::new();
        }
        vec![SkillScanTarget {
            harness: self.peer.peer_id().to_string(),
            skills_dir,
            takeover_supported: true,
            source_note: None,
        }]
    }

    fn canonical_skill_dir(&self, paths: &AssetPaths) -> Option<PathBuf> {
        let layout = self.resolve_layout(paths);
        let skills_dir = layout.skills_dir();
        (!layout.is_forbidden_path(&skills_dir)).then_some(skills_dir)
    }

    fn is_host_bound_mcp(
        &self,
        transport: &McpTransport,
        raw_json: Option<&JsonValue>,
    ) -> bool {
        let transport_has_auth_header = match transport {
            McpTransport::Http { headers, .. } | McpTransport::Sse { headers, .. } => headers
                .keys()
                .any(|k| k.eq_ignore_ascii_case("authorization")),
            McpTransport::Stdio { .. } => false,
        };

        if let Some(raw) = raw_json
            && json_is_workbuddy_host_bound(raw, transport_has_auth_header)
        {
            return true;
        }
        transport_is_workbuddy_host_bound(transport)
    }
}

/// Lists valid non-hidden skill directories containing `SKILL.md` inside `skills_dir`.
pub fn scan_valid_skill_dirs(skills_dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(skills_dir) else {
        return Vec::new();
    };
    let mut dirs: Vec<PathBuf> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') {
                return None;
            }
            let path = entry.path();
            if !path.is_dir() || !path.join("SKILL.md").is_file() {
                return None;
            }
            Some(path)
        })
        .collect();
    dirs.sort();
    dirs
}

fn is_relative_path_ref(s: &str) -> bool {
    let trimmed = s.trim();
    trimmed.starts_with("./")
        || trimmed.starts_with("../")
        || trimmed.starts_with(".\\")
        || trimmed.starts_with("..\\")
}

fn contains_workbuddy_host_marker(s: &str) -> bool {
    let norm = s.replace('\\', "/").to_ascii_lowercase();
    norm.contains(".app/contents/")
        || norm.contains(WORKBUDDY_MACOS_BUNDLE_ID)
        || norm.contains(WORKBUDDY_AI_MACOS_BUNDLE_ID)
        || norm.contains("weixinpay")
        || norm.contains("sheetagent")
}

fn json_is_workbuddy_host_bound(raw: &JsonValue, transport_has_auth_header: bool) -> bool {
    let Some(obj) = raw.as_object() else {
        return false;
    };

    for key in ["authProviderType", "authProvider"] {
        if obj
            .get(key)
            .and_then(JsonValue::as_str)
            .is_some_and(|s| !s.trim().is_empty())
        {
            return true;
        }
    }

    let has_auth_header = transport_has_auth_header
        || obj
            .get("headers")
            .and_then(JsonValue::as_object)
            .is_some_and(|h| h.keys().any(|k| k.eq_ignore_ascii_case("authorization")));

    if obj
        .get("oauthProvider")
        .and_then(JsonValue::as_str)
        .is_some_and(|s| !s.trim().is_empty())
        && !has_auth_header
    {
        return true;
    }

    for oauth_key in ["oauth", "auth"] {
        if let Some(oauth) = obj.get(oauth_key) {
            let oauth_enabled = match oauth {
                JsonValue::Bool(true) => true,
                JsonValue::Object(m) => !m.is_empty(),
                JsonValue::String(s) => !s.trim().is_empty(),
                _ => false,
            };
            if oauth_enabled && !has_auth_header {
                return true;
            }
        }
    }

    json_contains_workbuddy_marker(raw)
}

fn json_contains_workbuddy_marker(val: &JsonValue) -> bool {
    match val {
        JsonValue::String(s) => contains_workbuddy_host_marker(s),
        JsonValue::Array(arr) => arr.iter().any(json_contains_workbuddy_marker),
        JsonValue::Object(map) => map
            .iter()
            .any(|(k, v)| contains_workbuddy_host_marker(k) || json_contains_workbuddy_marker(v)),
        _ => false,
    }
}

fn transport_is_workbuddy_host_bound(transport: &McpTransport) -> bool {
    match transport {
        McpTransport::Stdio {
            command,
            args,
            env,
            cwd,
        } => {
            if is_relative_path_ref(command) || contains_workbuddy_host_marker(command) {
                return true;
            }
            if args
                .iter()
                .any(|a| is_relative_path_ref(a) || contains_workbuddy_host_marker(a))
            {
                return true;
            }
            if cwd
                .as_deref()
                .is_some_and(|c| is_relative_path_ref(c) || contains_workbuddy_host_marker(c))
            {
                return true;
            }
            env.iter()
                .any(|(k, v)| contains_workbuddy_host_marker(k) || contains_workbuddy_host_marker(v))
        }
        McpTransport::Http { url, headers } | McpTransport::Sse { url, headers } => {
            if contains_workbuddy_host_marker(url) {
                return true;
            }
            headers
                .iter()
                .any(|(k, v)| contains_workbuddy_host_marker(k) || contains_workbuddy_host_marker(v))
        }
    }
}

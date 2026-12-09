//! [`CodexAssetProvider`] implementing [`flock_assets::HarnessAssetProvider`].
//!
//! Zero-Interference guarantees:
//! - MCP target: `<codex_home>/config.toml` (`McpConfigFormat::TomlMcpServers`, `root_key = "mcp_servers"`,
//!   `takeover_supported: true`), mutated ONLY via `toml_edit` (`DocumentMut`) leaving `model`,
//!   `model_provider`, `model_providers`, `auth`, comments, and key order untouched.
//! - Skill target & canonical skill dir: `<codex_home>/skills` (`takeover_supported: true`).
//!   `flock-assets` automatically skips `.system` (dot-prefixed) and invalid dirs lacking `SKILL.md`.
//! - Host-bound MCP filter: excludes host-only Codex desktop/CUA/REPL servers (`computer-use`,
//!   `Codex Computer Use.app`, `skycomputeruseclient`, `chatgpt.app/contents/`, `node_repl`,
//!   `SKY_CUA_SERVICE_PATH`, `BROWSER_USE_CODEX_APP_VERSION`, `CODEX_APP_BUILD_FLAVOR`,
//!   `NODE_REPL_TRUSTED_SERVICES`), relative-path commands (`./`, `../`, `.\\`, `..\\`),
//!   and OAuth-bound entries without an explicit `Authorization` header.

use crate::layout::{CHATGPT_PEER_ID, CodexLayout};
use flock_assets::paths::McpConfigFormat;
use flock_assets::{AssetPaths, HarnessAssetProvider, McpScanTarget, McpTransport, SkillScanTarget};
use serde_json::Value as JsonValue;
use std::path::PathBuf;

/// OpenAI Codex asset discovery & host-bound filtering provider for `flock-assets`.
#[derive(Debug, Default, Clone)]
pub struct CodexAssetProvider {
    layout: Option<CodexLayout>,
}

impl CodexAssetProvider {
    pub const fn new() -> Self {
        Self { layout: None }
    }

    pub fn with_layout(layout: CodexLayout) -> Self {
        Self {
            layout: Some(layout),
        }
    }

    fn resolve_layout(&self, paths: &AssetPaths) -> CodexLayout {
        self.layout
            .clone()
            .unwrap_or_else(|| CodexLayout::from_installer_paths(&paths.installer))
    }
}

impl HarnessAssetProvider for CodexAssetProvider {
    fn peer_id(&self) -> &'static str {
        CHATGPT_PEER_ID
    }

    fn mcp_targets(&self, paths: &AssetPaths) -> Vec<McpScanTarget> {
        let layout = self.resolve_layout(paths);
        vec![McpScanTarget {
            harness: CHATGPT_PEER_ID.to_string(),
            config_path: layout.config_path(),
            format: McpConfigFormat::TomlMcpServers,
            root_key: "mcp_servers".to_string(),
            takeover_supported: true,
            source_note: Some("ChatGPT (~/.codex/config.toml)".to_string()),
        }]
    }

    fn skill_targets(&self, paths: &AssetPaths) -> Vec<SkillScanTarget> {
        let layout = self.resolve_layout(paths);
        vec![SkillScanTarget {
            harness: CHATGPT_PEER_ID.to_string(),
            skills_dir: layout.skills_dir(),
            takeover_supported: true,
            source_note: None,
        }]
    }

    fn canonical_skill_dir(&self, paths: &AssetPaths) -> Option<PathBuf> {
        Some(self.resolve_layout(paths).skills_dir())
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
            && json_is_codex_host_bound(raw, transport_has_auth_header)
        {
            return true;
        }
        transport_is_codex_host_bound(transport)
    }
}

fn is_relative_path_ref(s: &str) -> bool {
    let trimmed = s.trim();
    trimmed.starts_with("./")
        || trimmed.starts_with("../")
        || trimmed.starts_with(".\\")
        || trimmed.starts_with("..\\")
}

fn contains_token(haystack: &str, needle: &str) -> bool {
    let mut start = 0;
    while let Some(rel) = haystack[start..].find(needle) {
        let pos = start + rel;
        let end = pos + needle.len();
        let before_ok = haystack[..pos]
            .chars()
            .next_back()
            .is_none_or(|c| !(c.is_ascii_alphanumeric() || c == '_'));
        let after_ok = haystack[end..]
            .chars()
            .next()
            .is_none_or(|c| !(c.is_ascii_alphanumeric() || c == '_'));
        if before_ok && after_ok {
            return true;
        }
        start = end;
    }
    false
}

fn contains_codex_host_marker(s: &str) -> bool {
    let norm = s.replace('\\', "/").to_ascii_lowercase();
    norm.contains("codex computer use.app")
        || norm.contains("chatgpt.app/contents/")
        || norm.contains("skycomputeruseclient")
        || norm.contains("computer-use")
        || contains_token(&norm, "computer_use")
        || contains_token(&norm, "node_repl")
        || norm.contains("node-repl")
}

fn json_is_codex_host_bound(raw: &JsonValue, transport_has_auth_header: bool) -> bool {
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

    if let Some(oauth) = obj.get("oauth") {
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

    json_contains_codex_marker(raw)
}

fn json_contains_codex_marker(val: &JsonValue) -> bool {
    match val {
        JsonValue::String(s) => contains_codex_host_marker(s),
        JsonValue::Array(arr) => arr.iter().any(json_contains_codex_marker),
        JsonValue::Object(map) => map.values().any(json_contains_codex_marker),
        _ => false,
    }
}

fn transport_is_codex_host_bound(transport: &McpTransport) -> bool {
    const HOST_ENV_KEYS: [&str; 4] = [
        "SKY_CUA_SERVICE_PATH",
        "BROWSER_USE_CODEX_APP_VERSION",
        "CODEX_APP_BUILD_FLAVOR",
        "NODE_REPL_TRUSTED_SERVICES",
    ];

    match transport {
        McpTransport::Stdio {
            command,
            args,
            env,
            cwd,
        } => {
            if is_relative_path_ref(command) || contains_codex_host_marker(command) {
                return true;
            }
            if args
                .iter()
                .any(|a| is_relative_path_ref(a) || contains_codex_host_marker(a))
            {
                return true;
            }
            if cwd
                .as_deref()
                .is_some_and(|c| is_relative_path_ref(c) || contains_codex_host_marker(c))
            {
                return true;
            }
            if HOST_ENV_KEYS.iter().any(|k| env.contains_key(*k)) {
                return true;
            }
            env.values().any(|v| contains_codex_host_marker(v))
        }
        McpTransport::Http { url, headers } | McpTransport::Sse { url, headers } => {
            if contains_codex_host_marker(url) {
                return true;
            }
            headers.values().any(|v| contains_codex_host_marker(v))
        }
    }
}

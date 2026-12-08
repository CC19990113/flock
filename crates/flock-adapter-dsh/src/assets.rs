//! [`DshAssetProvider`] implementing [`flock_assets::HarnessAssetProvider`].
//!
//! Zero-Interference guarantees:
//! - MCP targets: `$DSH_HOME/mcp.json`, `$DSH_HOME/profiles/desktop/mcp.json`, and
//!   `$DSH_HOME/profiles/desktop/cordis.patch.yml` (`McpConfigFormat::DshCordisPatch`), ONLY when
//!   present on disk (`takeover_supported: true`). `DshCordisPatch` ONLY parses/removes/restores
//!   `@deepseek-ai/dsh-mcp-client` items byte-exactly outside `# >>> flock-managed >>>`, never
//!   re-serializing YAML and never touching model, provider, preset, or Flock fence lines.
//! - Skill targets & canonical skill dir: `$DSH_HOME/skills` (`takeover_supported: true`).
//!   NEVER writes symlinks into `~/.agents/skills/`.
//! - Host-bound MCP filter: rejects relative paths (`./`, `../`), `DeepSeek Harness.app/Contents/`,
//!   `DeepSeek Harness.exe`, `$DSH_HOME/profiles/*/node_modules/`, `dsh_cua` / `@deepseek-ai/dsh-*`
//!   internal Cordis markers, and host-auth fields (`authProviderType`, `oauth`/`oauthProvider`
//!   without an explicit `Authorization` header).

use crate::layout::{DSH_PEER_ID, DshLayout};
use flock_assets::paths::McpConfigFormat;
use flock_assets::{AssetPaths, HarnessAssetProvider, McpScanTarget, McpTransport, SkillScanTarget};
use serde_json::Value as JsonValue;
use std::path::PathBuf;

/// DeepSeek Harness Desktop asset discovery & host-bound filtering provider for `flock-assets`.
#[derive(Debug, Default, Clone, Copy)]
pub struct DshAssetProvider;

impl DshAssetProvider {
    pub const fn new() -> Self {
        Self
    }
}

impl HarnessAssetProvider for DshAssetProvider {
    fn peer_id(&self) -> &'static str {
        DSH_PEER_ID
    }

    fn mcp_targets(&self, paths: &AssetPaths) -> Vec<McpScanTarget> {
        let layout = DshLayout::from_installer_paths(&paths.installer);
        let mut targets = Vec::new();

        let global_mcp = layout.global_mcp_path();
        if global_mcp.is_file() {
            targets.push(McpScanTarget {
                harness: DSH_PEER_ID.to_string(),
                config_path: global_mcp,
                format: McpConfigFormat::JsonMcpServers,
                root_key: "mcpServers".to_string(),
                takeover_supported: true,
                source_note: Some("DSH global mcp.json".to_string()),
            });
        }

        let profile_mcp = layout.profile_mcp_path();
        if profile_mcp.is_file() {
            targets.push(McpScanTarget {
                harness: DSH_PEER_ID.to_string(),
                config_path: profile_mcp,
                format: McpConfigFormat::JsonMcpServers,
                root_key: "mcpServers".to_string(),
                takeover_supported: true,
                source_note: Some("DSH desktop profile mcp.json".to_string()),
            });
        }

        let cordis_patch = layout.cordis_patch_path();
        if cordis_patch.is_file() {
            targets.push(McpScanTarget {
                harness: DSH_PEER_ID.to_string(),
                config_path: cordis_patch,
                format: McpConfigFormat::DshCordisPatch,
                root_key: "insert".to_string(),
                takeover_supported: true,
                source_note: Some("DSH cordis.patch.yml".to_string()),
            });
        }
        targets
    }

    fn skill_targets(&self, paths: &AssetPaths) -> Vec<SkillScanTarget> {
        let layout = DshLayout::from_installer_paths(&paths.installer);
        vec![SkillScanTarget {
            harness: DSH_PEER_ID.to_string(),
            skills_dir: layout.canonical_skills_dir(),
            takeover_supported: true,
            source_note: None,
        }]
    }

    fn canonical_skill_dir(&self, paths: &AssetPaths) -> Option<PathBuf> {
        let layout = DshLayout::from_installer_paths(&paths.installer);
        Some(layout.canonical_skills_dir())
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

        if let Some(raw) = raw_json {
            if json_is_dsh_host_bound(raw, transport_has_auth_header) {
                return true;
            }
        }
        transport_is_dsh_host_bound(transport)
    }
}

fn is_relative_path_ref(s: &str) -> bool {
    let trimmed = s.trim();
    trimmed.starts_with("./")
        || trimmed.starts_with("../")
        || trimmed.starts_with(".\\")
        || trimmed.starts_with("..\\")
}

fn contains_dsh_host_marker(s: &str) -> bool {
    let norm = s.replace('\\', "/").to_ascii_lowercase();
    if norm.contains("deepseek harness.app/contents/")
        || norm.contains("deepseek harness.exe")
        || norm.contains("@deepseek-ai/dsh-")
        || contains_token(&norm, "dsh_cua")
    {
        return true;
    }

    // Detect `$DSH_HOME/profiles/<profile>/node_modules/` (or any `/profiles/<profile>/node_modules/`
    // inside a `.dsh` or DSH profile directory).
    if let Some(idx) = norm.find("/profiles/") {
        let after_profiles = &norm[idx + "/profiles/".len()..];
        if let Some((profile, rest)) = after_profiles.split_once('/') {
            if !profile.is_empty()
                && (rest == "node_modules" || rest.starts_with("node_modules/"))
            {
                return true;
            }
        }
    }
    if norm.contains("$dsh_home/profiles/") && norm.contains("/node_modules") {
        return true;
    }

    false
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

fn json_is_dsh_host_bound(raw: &JsonValue, transport_has_auth_header: bool) -> bool {
    let Some(obj) = raw.as_object() else {
        return false;
    };

    // Host-managed auth providers.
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

    // `oauthProvider` or `oauth` without an explicit Authorization header.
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

    json_contains_dsh_marker(raw)
}

fn json_contains_dsh_marker(val: &JsonValue) -> bool {
    match val {
        JsonValue::String(s) => contains_dsh_host_marker(s),
        JsonValue::Array(arr) => arr.iter().any(json_contains_dsh_marker),
        JsonValue::Object(map) => map.values().any(json_contains_dsh_marker),
        _ => false,
    }
}

fn transport_is_dsh_host_bound(transport: &McpTransport) -> bool {
    match transport {
        McpTransport::Stdio {
            command,
            args,
            env,
            cwd,
        } => {
            if is_relative_path_ref(command) || contains_dsh_host_marker(command) {
                return true;
            }
            if args
                .iter()
                .any(|a| is_relative_path_ref(a) || contains_dsh_host_marker(a))
            {
                return true;
            }
            if cwd
                .as_deref()
                .is_some_and(|c| is_relative_path_ref(c) || contains_dsh_host_marker(c))
            {
                return true;
            }
            env.values().any(|v| contains_dsh_host_marker(v))
        }
        McpTransport::Http { url, headers } | McpTransport::Sse { url, headers } => {
            if contains_dsh_host_marker(url) {
                return true;
            }
            headers.values().any(|v| contains_dsh_host_marker(v))
        }
    }
}

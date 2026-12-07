use crate::paths::InstallerPaths;
use flock_core::paths::DEFAULT_FLOCK_ADDR;
use flock_core::HarnessTarget;
use serde_json::{Map, Value};
use std::path::PathBuf;

/// Declarative description of how Flock integrates with a given AI harness.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HarnessIntegrationKind {
    /// Antigravity native plugin directory (`~/.gemini/config/plugins/flock`).
    AntigravityPlugin,
    /// DeepSeek Harness Desktop symlink + fenced `cordis.patch.yml` block.
    DshDesktopCordis,
    /// JSON configuration file with a dedicated Flock MCP server entry.
    JsonMcpConfig {
        /// Key path to Flock's entry (e.g. `&["mcpServers", "flock"]` or `&["mcp", "flock"]`).
        key_path: &'static [&'static str],
        /// JSON field name for the MCP endpoint URL (`"url"` or `"httpUrl"`).
        url_field: &'static str,
        /// Optional `"type"` field (e.g. `Some("http")` for Claude Code, `Some("remote")` for OpenCode).
        transport_type: Option<&'static str>,
        /// Whether to emit `"enabled": true` (OpenCode remote MCP schema).
        emit_enabled: bool,
    },
    /// TOML configuration file with a dedicated `[mcp_servers.flock]` table (`toml_edit`).
    TomlMcpConfig {
        /// Table path to Flock's entry (e.g. `&["mcp_servers", "flock"]`).
        table_path: &'static [&'static str],
        /// Field name for the MCP endpoint URL (`"url"`).
        url_field: &'static str,
    },
}

/// Static declarative metadata for a supported Flock harness.
#[derive(Debug, Clone, Copy)]
pub struct HarnessDescriptor {
    pub id: &'static str,
    pub peer_id: &'static str,
    pub name: &'static str,
    pub target: HarnessTarget,
    pub cli_binary: Option<&'static str>,
    pub cli_binary_aliases: &'static [&'static str],
    pub supports_gui: bool,
    pub supports_cli: bool,
    pub integration: HarnessIntegrationKind,
}

/// Canonical registry of all 6 harnesses supported by Flock.
pub const HARNESS_REGISTRY: &[HarnessDescriptor] = &[
    HarnessDescriptor {
        id: "antigravity",
        peer_id: "antigravity",
        name: "Antigravity",
        target: HarnessTarget::Antigravity,
        cli_binary: Some("agy"),
        cli_binary_aliases: &["agy"],
        supports_gui: true,
        supports_cli: true,
        integration: HarnessIntegrationKind::AntigravityPlugin,
    },
    HarnessDescriptor {
        id: "dsh_desktop",
        peer_id: "dsh",
        name: "DeepSeek Harness Desktop",
        target: HarnessTarget::DshDesktop,
        cli_binary: None,
        cli_binary_aliases: &[],
        supports_gui: true,
        supports_cli: false,
        integration: HarnessIntegrationKind::DshDesktopCordis,
    },
    HarnessDescriptor {
        id: "claude",
        peer_id: "claude",
        name: "Claude Code",
        target: HarnessTarget::ClaudeCode,
        cli_binary: Some("claude"),
        cli_binary_aliases: &["claude"],
        supports_gui: false,
        supports_cli: true,
        integration: HarnessIntegrationKind::JsonMcpConfig {
            key_path: &["mcpServers", "flock"],
            url_field: "url",
            transport_type: Some("http"),
            emit_enabled: false,
        },
    },
    HarnessDescriptor {
        id: "codex",
        peer_id: "codex",
        name: "Codex",
        target: HarnessTarget::Codex,
        cli_binary: Some("codex"),
        cli_binary_aliases: &["codex"],
        supports_gui: false,
        supports_cli: true,
        integration: HarnessIntegrationKind::TomlMcpConfig {
            table_path: &["mcp_servers", "flock"],
            url_field: "url",
        },
    },
    HarnessDescriptor {
        id: "opencode",
        peer_id: "opencode",
        name: "OpenCode",
        target: HarnessTarget::OpenCode,
        cli_binary: Some("opencode"),
        cli_binary_aliases: &["opencode", "opencode-cli"],
        supports_gui: false,
        supports_cli: true,
        integration: HarnessIntegrationKind::JsonMcpConfig {
            key_path: &["mcp", "flock"],
            url_field: "url",
            transport_type: Some("remote"),
            emit_enabled: true,
        },
    },
    HarnessDescriptor {
        id: "gemini",
        peer_id: "gemini",
        name: "Gemini CLI",
        target: HarnessTarget::GeminiCli,
        cli_binary: Some("gemini"),
        cli_binary_aliases: &["gemini"],
        supports_gui: false,
        supports_cli: true,
        integration: HarnessIntegrationKind::JsonMcpConfig {
            key_path: &["mcpServers", "flock"],
            url_field: "httpUrl",
            transport_type: None,
            emit_enabled: false,
        },
    },
];

impl HarnessDescriptor {
    /// Looks up a harness descriptor by [`HarnessTarget`] (returns `None` for [`HarnessTarget::All`]).
    pub fn find_by_target(target: HarnessTarget) -> Option<&'static Self> {
        HARNESS_REGISTRY.iter().find(|d| d.target == target)
    }

    /// Looks up a harness descriptor by canonical harness ID (`antigravity`, `dsh_desktop`, `claude`, `codex`, `opencode`, `gemini`).
    pub fn find_by_id(id: &str) -> Option<&'static Self> {
        HARNESS_REGISTRY.iter().find(|d| d.id == id)
    }

    /// Builds the Flock Hub Streamable HTTP MCP URL for this peer with auth token wired in.
    pub fn mcp_url(&self, token: &str) -> String {
        format!(
            "http://{DEFAULT_FLOCK_ADDR}/mcp?peer={}&token={token}",
            self.peer_id
        )
    }

    /// Resolves the target config file path for JSON/TOML config-based harnesses.
    pub fn config_path(&self, paths: &InstallerPaths) -> Option<PathBuf> {
        match self.target {
            HarnessTarget::ClaudeCode => Some(paths.claude_config_path()),
            HarnessTarget::Codex => Some(paths.codex_config_path()),
            HarnessTarget::OpenCode => Some(paths.opencode_config_path()),
            HarnessTarget::GeminiCli => Some(paths.gemini_settings_path()),
            HarnessTarget::Antigravity | HarnessTarget::DshDesktop | HarnessTarget::All => None,
        }
    }

    /// Builds the canonical JSON value inserted at `key_path` for JSON-configured harnesses.
    pub fn build_json_entry(&self, token: &str) -> Option<Value> {
        let HarnessIntegrationKind::JsonMcpConfig {
            url_field,
            transport_type,
            emit_enabled,
            ..
        } = self.integration
        else {
            return None;
        };
        let mut obj = Map::new();
        if let Some(t) = transport_type {
            obj.insert("type".to_string(), Value::String(t.to_string()));
        }
        obj.insert(url_field.to_string(), Value::String(self.mcp_url(token)));
        if emit_enabled {
            obj.insert("enabled".to_string(), Value::Bool(true));
        }
        Some(Value::Object(obj))
    }

    /// Builds the canonical key-value pairs inserted at `table_path` for TOML-configured harnesses.
    pub fn build_toml_entries(&self, token: &str) -> Option<Vec<(&'static str, String)>> {
        let HarnessIntegrationKind::TomlMcpConfig { url_field, .. } = self.integration else {
            return None;
        };
        Some(vec![(url_field, self.mcp_url(token))])
    }
}

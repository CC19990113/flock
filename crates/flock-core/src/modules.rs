use crate::fs_util::atomic_write_bytes;
use crate::{FlockError, Result};
use serde::{Deserialize, Serialize};
use std::fmt;
use std::path::Path;
use std::str::FromStr;

fn default_true() -> bool {
    true
}

/// Optional standalone modules managed by Flock.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModuleId {
    Worktree,
    Memory,
    Iroh,
}

impl ModuleId {
    pub const ALL: [ModuleId; 3] = [ModuleId::Worktree, ModuleId::Memory, ModuleId::Iroh];

    pub fn as_str(self) -> &'static str {
        match self {
            ModuleId::Worktree => "worktree",
            ModuleId::Memory => "memory",
            ModuleId::Iroh => "iroh",
        }
    }

    pub fn env_override_var(self) -> &'static str {
        match self {
            ModuleId::Worktree => "FLOCK_MODULE_WORKTREE_BIN",
            ModuleId::Memory => "FLOCK_MODULE_MEMORY_BIN",
            ModuleId::Iroh => "FLOCK_MODULE_IROH_BIN",
        }
    }

    pub fn binary_filename(self) -> &'static str {
        module_binary_filename(self)
    }

    pub fn descriptor(self) -> ModuleDescriptor {
        match self {
            ModuleId::Worktree => ModuleDescriptor {
                id: ModuleId::Worktree,
                display_name: "Git Worktree".to_string(),
                description:
                    "Isolated Git worktree management with artifact CoW/symlink support and standalone wt CLI."
                        .to_string(),
                npm_package: "@flock-hub/worktree".to_string(),
                binary_name: "flock-worktree".to_string(),
                cli_aliases: vec!["wt".to_string()],
                standalone_capable: true,
                dependencies: Vec::new(),
                mcp_tools: vec!["flock_worktree".to_string()],
            },
            ModuleId::Memory => ModuleDescriptor {
                id: ModuleId::Memory,
                display_name: "Memory v2".to_string(),
                description:
                    "Markdown Memory Vault (global/shared/workspaces/agents), derived MEMORY.md index, ETag concurrency, and Auto-Dream consolidation."
                        .to_string(),
                npm_package: "@flock-hub/memory".to_string(),
                binary_name: "flock-memory".to_string(),
                cli_aliases: Vec::new(),
                standalone_capable: true,
                dependencies: vec!["sessiongraph (optional: Vault works standalone)".to_string()],
                mcp_tools: vec!["flock_memory".to_string()],
            },
            ModuleId::Iroh => ModuleDescriptor {
                id: ModuleId::Iroh,
                display_name: "Iroh P2P Gateway".to_string(),
                description:
                    "QUIC-based NAT traversal and relay gateway for cross-network Flock federation links."
                        .to_string(),
                npm_package: "@flock-hub/iroh-gateway".to_string(),
                binary_name: "flock-iroh-gateway".to_string(),
                cli_aliases: Vec::new(),
                standalone_capable: false,
                dependencies: vec!["federation".to_string()],
                mcp_tools: Vec::new(),
            },
        }
    }

    pub fn install_hint(self) -> String {
        let desc = self.descriptor();
        format!(
            "flock module install {} (or npm i -g {})",
            self.as_str(),
            desc.npm_package
        )
    }
}

/// Platform-appropriate executable filename for a module binary.
pub fn module_binary_filename(id: ModuleId) -> &'static str {
    match (id, cfg!(windows)) {
        (ModuleId::Worktree, true) => "flock-worktree.exe",
        (ModuleId::Worktree, false) => "flock-worktree",
        (ModuleId::Memory, true) => "flock-memory.exe",
        (ModuleId::Memory, false) => "flock-memory",
        (ModuleId::Iroh, true) => "flock-iroh-gateway.exe",
        (ModuleId::Iroh, false) => "flock-iroh-gateway",
    }
}

impl fmt::Display for ModuleId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for ModuleId {
    type Err = FlockError;

    fn from_str(s: &str) -> Result<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "worktree" | "wt" => Ok(ModuleId::Worktree),
            "memory" | "memory-v2" | "memory_v2" => Ok(ModuleId::Memory),
            "iroh" | "iroh-gateway" | "iroh_gateway" => Ok(ModuleId::Iroh),
            other => Err(FlockError::InvalidRequest(format!(
                "unknown module '{other}' (expected: worktree, memory, iroh)"
            ))),
        }
    }
}

/// Source from which a module binary was installed or discovered.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModuleInstallSource {
    Npm,
    Release,
    Path,
    Custom,
}

impl ModuleInstallSource {
    pub fn as_str(self) -> &'static str {
        match self {
            ModuleInstallSource::Npm => "npm",
            ModuleInstallSource::Release => "release",
            ModuleInstallSource::Path => "path",
            ModuleInstallSource::Custom => "custom",
        }
    }
}

impl fmt::Display for ModuleInstallSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for ModuleInstallSource {
    type Err = FlockError;

    fn from_str(s: &str) -> Result<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "npm" => Ok(ModuleInstallSource::Npm),
            "release" => Ok(ModuleInstallSource::Release),
            "path" => Ok(ModuleInstallSource::Path),
            "custom" => Ok(ModuleInstallSource::Custom),
            other => Err(FlockError::InvalidRequest(format!(
                "unknown module install source '{other}' (expected: npm, release, path, custom)"
            ))),
        }
    }
}

/// Static metadata describing a Flock optional module.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModuleDescriptor {
    pub id: ModuleId,
    pub display_name: String,
    pub description: String,
    pub npm_package: String,
    pub binary_name: String,
    #[serde(default)]
    pub cli_aliases: Vec<String>,
    pub standalone_capable: bool,
    #[serde(default)]
    pub dependencies: Vec<String>,
    #[serde(default)]
    pub mcp_tools: Vec<String>,
}

/// Per-module entry inside `$FLOCK_HOME/modules.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModuleEntryConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_true")]
    pub auto_start: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub install_source: Option<ModuleInstallSource>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binary_path: Option<String>,
}

impl Default for ModuleEntryConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            auto_start: true,
            install_source: None,
            binary_path: None,
        }
    }
}

/// `[modules.*]` table serialized in `$FLOCK_HOME/modules.toml`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModulesTable {
    #[serde(default)]
    pub worktree: ModuleEntryConfig,
    #[serde(default)]
    pub memory: ModuleEntryConfig,
    #[serde(default)]
    pub iroh: ModuleEntryConfig,
}

/// Root configuration document stored at `$FLOCK_HOME/modules.toml`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModulesConfig {
    #[serde(default)]
    pub modules: ModulesTable,
}

impl ModulesConfig {
    pub fn entry(&self, id: ModuleId) -> &ModuleEntryConfig {
        match id {
            ModuleId::Worktree => &self.modules.worktree,
            ModuleId::Memory => &self.modules.memory,
            ModuleId::Iroh => &self.modules.iroh,
        }
    }

    pub fn entry_mut(&mut self, id: ModuleId) -> &mut ModuleEntryConfig {
        match id {
            ModuleId::Worktree => &mut self.modules.worktree,
            ModuleId::Memory => &mut self.modules.memory,
            ModuleId::Iroh => &mut self.modules.iroh,
        }
    }
}

/// Loads `$FLOCK_HOME/modules.toml`. Missing files return [`ModulesConfig::default()`].
pub fn load_modules_config(path: &Path) -> Result<ModulesConfig> {
    match std::fs::read_to_string(path) {
        Ok(raw) => {
            if raw.trim().is_empty() {
                return Ok(ModulesConfig::default());
            }
            toml::from_str::<ModulesConfig>(&raw).map_err(|e| {
                FlockError::InvalidRequest(format!(
                    "failed to parse modules config at {}: {e}",
                    path.display()
                ))
            })
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(ModulesConfig::default()),
        Err(err) => Err(err.into()),
    }
}

/// Atomically persists [`ModulesConfig`] to `$FLOCK_HOME/modules.toml`.
pub fn save_modules_config(path: &Path, cfg: &ModulesConfig) -> Result<()> {
    let serialized = toml::to_string_pretty(cfg)
        .map_err(|e| FlockError::Internal(format!("failed to serialize modules config: {e}")))?;
    atomic_write_bytes(path, serialized.as_bytes(), None, false)
}

/// Live status snapshot of an optional module exposed by `/api/v1/modules`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModuleStatusSnapshot {
    pub id: ModuleId,
    pub descriptor: ModuleDescriptor,
    pub installed: bool,
    pub enabled: bool,
    pub running: bool,
    #[serde(default)]
    pub install_source: Option<ModuleInstallSource>,
    #[serde(default)]
    pub binary_path: Option<String>,
    #[serde(default)]
    pub version: Option<String>,
    #[serde(default)]
    pub latest_version: Option<String>,
    pub update_available: bool,
    pub installing: bool,
    #[serde(default)]
    pub install_progress: Option<u8>,
    #[serde(default)]
    pub last_error: Option<String>,
    pub existing_data_detected: bool,
    #[serde(default)]
    pub existing_data_count: Option<u64>,
    #[serde(default)]
    pub port: Option<u16>,
}

/// Optional JSON body accepted by `POST /api/v1/modules/{id}/install` and `/update`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModuleActionRequest {
    #[serde(default)]
    pub source: Option<ModuleInstallSource>,
    #[serde(default)]
    pub version: Option<String>,
}

/// Response returned by module install/update/uninstall actions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModuleActionResponse {
    pub id: ModuleId,
    pub installed: bool,
    pub enabled: bool,
    pub running: bool,
    pub installing: bool,
    #[serde(default)]
    pub install_source: Option<ModuleInstallSource>,
    #[serde(default)]
    pub binary_path: Option<String>,
    #[serde(default)]
    pub version: Option<String>,
    pub message: String,
}

/// Structured HTTP 503 payload returned when a route requires an uninstalled or disabled module.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModuleRequiredPayload {
    pub error: String,
    pub module: String,
    pub message: String,
    pub install_hint: String,
}

impl ModuleRequiredPayload {
    pub fn new(module: ModuleId, message: impl Into<String>) -> Self {
        Self {
            error: "module_required".to_string(),
            module: module.as_str().to_string(),
            message: message.into(),
            install_hint: module.install_hint(),
        }
    }

    pub fn into_error(self) -> FlockError {
        FlockError::ModuleRequired {
            module: self.module,
            message: self.message,
            install_hint: self.install_hint,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn module_id_descriptors_and_parsing() {
        assert_eq!(
            ModuleId::ALL,
            [ModuleId::Worktree, ModuleId::Memory, ModuleId::Iroh]
        );
        for id in ModuleId::ALL {
            assert_eq!(id.to_string().parse::<ModuleId>().unwrap(), id);
            assert_eq!(id.descriptor().id, id);
        }
        assert_eq!("wt".parse::<ModuleId>().unwrap(), ModuleId::Worktree);
        assert_eq!(
            ModuleId::Worktree.descriptor().npm_package,
            "@flock-hub/worktree"
        );
        assert_eq!(
            ModuleId::Worktree.descriptor().binary_name,
            "flock-worktree"
        );
        assert_eq!(
            ModuleId::Worktree.descriptor().cli_aliases,
            vec!["wt".to_string()]
        );
        assert!(ModuleId::Worktree.descriptor().standalone_capable);
        assert_eq!(
            ModuleId::Worktree.descriptor().mcp_tools,
            vec!["flock_worktree".to_string()]
        );

        assert_eq!(
            ModuleId::Memory.descriptor().npm_package,
            "@flock-hub/memory"
        );
        assert_eq!(ModuleId::Memory.descriptor().binary_name, "flock-memory");
        assert!(ModuleId::Memory.descriptor().standalone_capable);
        assert_eq!(
            ModuleId::Memory.descriptor().dependencies,
            vec!["sessiongraph (optional: Vault works standalone)".to_string()]
        );
        assert_eq!(
            ModuleId::Memory.descriptor().mcp_tools,
            vec!["flock_memory".to_string()]
        );

        assert_eq!(
            ModuleId::Iroh.descriptor().npm_package,
            "@flock-hub/iroh-gateway"
        );
        assert_eq!(
            ModuleId::Iroh.descriptor().binary_name,
            "flock-iroh-gateway"
        );
        assert!(!ModuleId::Iroh.descriptor().standalone_capable);
        assert_eq!(
            ModuleId::Iroh.descriptor().dependencies,
            vec!["federation".to_string()]
        );
        assert!(ModuleId::Iroh.descriptor().mcp_tools.is_empty());
        assert!("unknown".parse::<ModuleId>().is_err());
    }

    #[test]
    fn modules_config_roundtrip_and_missing_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("modules.toml");

        let default_cfg = load_modules_config(&path).unwrap();
        assert!(!default_cfg.modules.worktree.enabled);
        assert!(default_cfg.modules.worktree.auto_start);
        assert!(!default_cfg.modules.memory.enabled);
        assert!(!default_cfg.modules.iroh.enabled);

        let mut cfg = default_cfg;
        cfg.modules.worktree.enabled = true;
        cfg.modules.worktree.install_source = Some(ModuleInstallSource::Npm);
        cfg.modules.memory.enabled = true;
        cfg.modules.memory.auto_start = false;
        cfg.modules.memory.install_source = Some(ModuleInstallSource::Custom);
        cfg.modules.memory.binary_path = Some("/opt/bin/flock-memory".to_string());
        cfg.modules.iroh.install_source = Some(ModuleInstallSource::Release);

        save_modules_config(&path, &cfg).unwrap();
        let raw = std::fs::read_to_string(&path).unwrap();
        assert!(raw.contains("[modules.worktree]"));
        assert!(raw.contains("[modules.memory]"));
        assert!(raw.contains("[modules.iroh]"));
        assert!(raw.contains("install_source = \"npm\""));

        let loaded = load_modules_config(&path).unwrap();
        assert_eq!(loaded, cfg);

        std::fs::write(&path, "not valid = [toml").unwrap();
        assert!(load_modules_config(&path).is_err());
    }

    #[test]
    fn module_required_payload_contract() {
        let payload = ModuleRequiredPayload::new(ModuleId::Worktree, "worktree module disabled");
        let val = serde_json::to_value(&payload).unwrap();
        assert_eq!(val["error"], "module_required");
        assert_eq!(val["module"], "worktree");
        assert_eq!(val["message"], "worktree module disabled");
        assert_eq!(
            val["install_hint"],
            "flock module install worktree (or npm i -g @flock-hub/worktree)"
        );
    }
}

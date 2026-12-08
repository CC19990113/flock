use crate::mcp_store::{load_json_or_default, save_json_atomic};
use crate::provider::HarnessAssetProvider;
use crate::types::{
    AssetSourcesFile, CustomAssetSource, ExternalSourceInfo, McpTransport, validate_asset_id,
};
use flock_core::{FlockError, Result};
use flock_installer::InstallerPaths;
use serde_json::Value as JsonValue;
use std::collections::BTreeSet;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum McpConfigFormat {
    JsonMcpServers,
    JsonOpenCodeMcp,
    TomlMcpServers,
    AutoJson,
}

#[derive(Debug, Clone)]
pub struct McpScanTarget {
    pub harness: String,
    pub config_path: PathBuf,
    pub format: McpConfigFormat,
    pub root_key: String,
    pub takeover_supported: bool,
    pub source_note: Option<String>,
}

#[derive(Debug, Clone)]
pub struct SkillScanTarget {
    pub harness: String,
    pub skills_dir: PathBuf,
    pub takeover_supported: bool,
    pub source_note: Option<String>,
}

#[derive(Clone)]
pub struct AssetPaths {
    pub installer: InstallerPaths,
    providers: Vec<Arc<dyn HarnessAssetProvider>>,
}

impl fmt::Debug for AssetPaths {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let provider_ids: Vec<&str> = self.providers.iter().map(|p| p.peer_id()).collect();
        f.debug_struct("AssetPaths")
            .field("installer", &self.installer)
            .field("providers", &provider_ids)
            .finish()
    }
}

impl AssetPaths {
    pub fn from_env() -> Self {
        Self {
            installer: InstallerPaths::from_env(),
            providers: Vec::new(),
        }
    }

    pub fn for_sandbox(
        home_dir: PathBuf,
        flock_home: PathBuf,
        dsh_home: PathBuf,
        gemini_home: PathBuf,
        repo_root: PathBuf,
    ) -> Self {
        Self {
            installer: InstallerPaths::for_sandbox(
                home_dir,
                flock_home,
                dsh_home,
                gemini_home,
                repo_root,
            ),
            providers: Vec::new(),
        }
    }

    /// Registers or replaces a pluggable [`HarnessAssetProvider`] matching `provider.peer_id()`.
    pub fn register_provider(&mut self, provider: Arc<dyn HarnessAssetProvider>) {
        let peer_id = provider.peer_id();
        if let Some(slot) = self.providers.iter_mut().find(|p| p.peer_id() == peer_id) {
            *slot = provider;
        } else {
            self.providers.push(provider);
        }
    }

    /// Builder-style helper to register a [`HarnessAssetProvider`].
    pub fn with_provider(mut self, provider: Arc<dyn HarnessAssetProvider>) -> Self {
        self.register_provider(provider);
        self
    }

    /// Returns a registered provider for `peer_id`, if any.
    pub fn provider_for(&self, peer_id: &str) -> Option<&dyn HarnessAssetProvider> {
        self.providers
            .iter()
            .find(|p| p.peer_id() == peer_id)
            .map(Arc::as_ref)
    }

    /// Checks whether a registered provider marks this MCP entry as host-bound / non-portable.
    pub fn is_provider_host_bound_mcp(
        &self,
        harness: &str,
        transport: &McpTransport,
        raw_json: Option<&JsonValue>,
    ) -> bool {
        self.provider_for(harness)
            .is_some_and(|p| p.is_host_bound_mcp(transport, raw_json))
    }

    pub fn flock_home(&self) -> &PathBuf {
        &self.installer.flock_home
    }

    pub fn mcp_library_path(&self) -> PathBuf {
        self.installer.flock_home.join("mcp-library.json")
    }

    pub fn mcp_cache_path(&self) -> PathBuf {
        self.installer.flock_home.join("mcp-cache.json")
    }

    pub fn skill_library_path(&self) -> PathBuf {
        self.installer.flock_home.join("skill-library.json")
    }

    pub fn skills_dir(&self) -> PathBuf {
        self.installer.flock_home.join("skills")
    }

    pub fn assets_stash_path(&self) -> PathBuf {
        self.installer.flock_home.join("assets-stash.json")
    }

    pub fn skill_backups_dir(&self) -> PathBuf {
        self.installer.flock_home.join("skill-backups")
    }

    pub fn asset_sources_path(&self) -> PathBuf {
        self.installer.flock_home.join("asset-sources.json")
    }

    fn builtin_external_mcp_probes(&self) -> Vec<(&'static str, &'static str, PathBuf)> {
        let home = &self.installer.home_dir;
        let mut probes = vec![
            (
                "external:cursor",
                "Cursor",
                home.join(".cursor").join("mcp.json"),
            ),
            (
                "external:windsurf",
                "Windsurf",
                home.join(".codeium").join("windsurf").join("mcp_config.json"),
            ),
            (
                "external:magpie",
                "Magpie",
                home.join(".config").join("magpie").join("library.json"),
            ),
        ];

        #[cfg(target_os = "macos")]
        {
            probes.push((
                "external:claude-desktop",
                "Claude Desktop",
                home.join("Library")
                    .join("Application Support")
                    .join("Claude")
                    .join("claude_desktop_config.json"),
            ));
            probes.push((
                "external:vscode",
                "VS Code",
                home.join("Library")
                    .join("Application Support")
                    .join("Code")
                    .join("User")
                    .join("mcp.json"),
            ));
        }

        #[cfg(target_os = "windows")]
        {
            if let Some(appdata) = std::env::var_os("APPDATA").filter(|v| !v.is_empty()) {
                let appdata_dir = PathBuf::from(appdata);
                probes.push((
                    "external:claude-desktop",
                    "Claude Desktop",
                    appdata_dir
                        .join("Claude")
                        .join("claude_desktop_config.json"),
                ));
                probes.push((
                    "external:vscode",
                    "VS Code",
                    appdata_dir.join("Code").join("User").join("mcp.json"),
                ));
            }
        }

        probes
    }

    fn builtin_external_skill_probes(&self) -> Vec<(&'static str, &'static str, PathBuf)> {
        let home = &self.installer.home_dir;
        vec![
            (
                "external:agents",
                "~/.agents/skills",
                home.join(".agents").join("skills"),
            ),
            (
                "external:xdg-agents",
                "~/.config/agents/skills",
                home.join(".config").join("agents").join("skills"),
            ),
            (
                "external:cursor",
                "Cursor",
                home.join(".cursor").join("skills"),
            ),
            (
                "external:windsurf",
                "Windsurf",
                home.join(".windsurf").join("skills"),
            ),
            (
                "external:claude-disabled",
                "Claude (Disabled)",
                self.installer.claude_dir().join("skills_disabled"),
            ),
        ]
    }

    /// Returns all MCP config files to scan across the 6 harnesses and external tools.
    /// Zero-Interference Redline: NEVER reads or writes `~/.gemini/config/config.json`
    /// and NEVER mutates user-written `cordis.patch.yml` or any external tool's files.
    pub fn mcp_scan_targets(&self) -> Vec<McpScanTarget> {
        let mut targets = vec![
            McpScanTarget {
                harness: "claude".to_string(),
                config_path: self.installer.claude_config_path(),
                format: McpConfigFormat::JsonMcpServers,
                root_key: "mcpServers".to_string(),
                takeover_supported: true,
                source_note: None,
            },
            McpScanTarget {
                harness: "codex".to_string(),
                config_path: self.installer.codex_config_path(),
                format: McpConfigFormat::TomlMcpServers,
                root_key: "mcp_servers".to_string(),
                takeover_supported: true,
                source_note: None,
            },
            McpScanTarget {
                harness: "opencode".to_string(),
                config_path: self.installer.opencode_config_path(),
                format: McpConfigFormat::JsonOpenCodeMcp,
                root_key: "mcp".to_string(),
                takeover_supported: true,
                source_note: None,
            },
            McpScanTarget {
                harness: "gemini".to_string(),
                config_path: self.installer.gemini_settings_path(),
                format: McpConfigFormat::JsonMcpServers,
                root_key: "mcpServers".to_string(),
                takeover_supported: true,
                source_note: None,
            },
            McpScanTarget {
                harness: "antigravity".to_string(),
                config_path: self
                    .installer
                    .gemini_home
                    .join("antigravity")
                    .join("mcp_config.json"),
                format: McpConfigFormat::JsonMcpServers,
                root_key: "mcpServers".to_string(),
                takeover_supported: true,
                source_note: None,
            },
            McpScanTarget {
                harness: "antigravity".to_string(),
                config_path: self
                    .installer
                    .gemini_home
                    .join("config")
                    .join("plugins")
                    .join("migrated-settings")
                    .join("mcp_config.json"),
                format: McpConfigFormat::JsonMcpServers,
                root_key: "mcpServers".to_string(),
                takeover_supported: true,
                source_note: Some("migrated-settings plugin".to_string()),
            },
        ];

        // Scan additional Antigravity plugin mcp_config.json files read-only (excluding flock & migrated-settings)
        let plugins_dir = self.installer.gemini_home.join("config").join("plugins");
        if let Ok(entries) = fs::read_dir(&plugins_dir) {
            let mut extra_paths: Vec<(String, PathBuf)> = entries
                .flatten()
                .filter_map(|entry| {
                    let path = entry.path();
                    if !path.is_dir() {
                        return None;
                    }
                    let name = entry.file_name().to_string_lossy().to_string();
                    if name == "flock" || name == "migrated-settings" || name.starts_with('.') {
                        return None;
                    }
                    let cfg = path.join("mcp_config.json");
                    cfg.is_file().then_some((name, cfg))
                })
                .collect();
            extra_paths.sort_by(|a, b| a.0.cmp(&b.0));
            for (plugin_name, cfg) in extra_paths {
                targets.push(McpScanTarget {
                    harness: "antigravity".to_string(),
                    config_path: cfg,
                    format: McpConfigFormat::JsonMcpServers,
                    root_key: "mcpServers".to_string(),
                    takeover_supported: false,
                    source_note: Some(format!("plugin:{plugin_name} (read-only)")),
                });
            }
        }

        // Scan DSH mcp.json files if present (reversible takeover supported)
        for dsh_mcp in [
            self.installer.dsh_home.join("mcp.json"),
            self.installer.dsh_profile_dir().join("mcp.json"),
        ] {
            if dsh_mcp.is_file() {
                targets.push(McpScanTarget {
                    harness: "dsh".to_string(),
                    config_path: dsh_mcp,
                    format: McpConfigFormat::JsonMcpServers,
                    root_key: "mcpServers".to_string(),
                    takeover_supported: true,
                    source_note: Some("DSH mcp.json".to_string()),
                });
            }
        }

        // Apply pluggable HarnessAssetProvider overrides (replaces built-in targets for that peer_id)
        if !self.providers.is_empty() {
            for provider in &self.providers {
                let peer_id = provider.peer_id();
                targets.retain(|t| t.harness != peer_id);
                targets.extend(provider.mcp_targets(self));
            }
        }

        let mut seen_paths: BTreeSet<PathBuf> = targets
            .iter()
            .map(|t| fs::canonicalize(&t.config_path).unwrap_or_else(|_| t.config_path.clone()))
            .collect();

        // External MCP config probes (reversible takeover & exact rollback)
        for (harness_id, label, path) in self.builtin_external_mcp_probes() {
            if !path.is_file() {
                continue;
            }
            let canon = fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
            if !seen_paths.insert(canon) {
                continue;
            }
            targets.push(McpScanTarget {
                harness: harness_id.to_string(),
                config_path: path,
                format: McpConfigFormat::AutoJson,
                root_key: String::new(),
                takeover_supported: true,
                source_note: Some(label.to_string()),
            });
        }

        // User-added custom MCP scan sources (reversible takeover & exact rollback)
        if let Ok(sources) = load_asset_sources(self) {
            for src in sources.mcp_sources {
                let path = PathBuf::from(&src.path);
                if !path.is_file() {
                    continue;
                }
                let canon = fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
                if !seen_paths.insert(canon) {
                    continue;
                }
                let is_toml = path
                    .extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| e.eq_ignore_ascii_case("toml"));
                targets.push(McpScanTarget {
                    harness: format!("custom:{}", src.id),
                    config_path: path,
                    format: if is_toml {
                        McpConfigFormat::TomlMcpServers
                    } else {
                        McpConfigFormat::AutoJson
                    },
                    root_key: if is_toml {
                        "mcp_servers".to_string()
                    } else {
                        String::new()
                    },
                    takeover_supported: true,
                    source_note: Some(format!("{} (custom)", src.label)),
                });
            }
        }

        targets
    }

    /// Canonical writable skill directory per harness (NEVER `~/.agents/skills/`).
    pub fn canonical_skill_dir(&self, harness: &str) -> Option<PathBuf> {
        if let Some(provider) = self.provider_for(harness) {
            return provider.canonical_skill_dir(self);
        }
        match harness {
            "claude" => Some(self.installer.claude_dir().join("skills")),
            "codex" => Some(self.installer.codex_dir().join("skills")),
            "dsh" => Some(self.installer.dsh_home.join("skills")),
            "opencode" => Some(self.installer.opencode_dir().join("skills")),
            "gemini" => Some(self.installer.gemini_home.join("skills")),
            "antigravity" => Some(self.installer.gemini_home.join("config").join("skills")),
            _ => None,
        }
    }

    /// Returns all skill directories to scan across the 6 harnesses and external managers.
    pub fn skill_scan_targets(&self) -> Vec<SkillScanTarget> {
        let mut targets = vec![
            SkillScanTarget {
                harness: "claude".to_string(),
                skills_dir: self.installer.claude_dir().join("skills"),
                takeover_supported: true,
                source_note: None,
            },
            SkillScanTarget {
                harness: "codex".to_string(),
                skills_dir: self.installer.codex_dir().join("skills"),
                takeover_supported: true,
                source_note: None,
            },
            SkillScanTarget {
                harness: "dsh".to_string(),
                skills_dir: self.installer.dsh_home.join("skills"),
                takeover_supported: true,
                source_note: None,
            },
            SkillScanTarget {
                harness: "opencode".to_string(),
                skills_dir: self.installer.opencode_dir().join("skills"),
                takeover_supported: true,
                source_note: None,
            },
            SkillScanTarget {
                harness: "gemini".to_string(),
                skills_dir: self.installer.gemini_home.join("skills"),
                takeover_supported: true,
                source_note: None,
            },
            SkillScanTarget {
                harness: "antigravity".to_string(),
                skills_dir: self.installer.gemini_home.join("config").join("skills"),
                takeover_supported: true,
                source_note: None,
            },
        ];

        // Scan Antigravity migrated-settings skills (supports takeover & exact rollback)
        let migrated_skills = self
            .installer
            .gemini_home
            .join("config")
            .join("plugins")
            .join("migrated-settings")
            .join("skills");
        if migrated_skills.is_dir() {
            targets.push(SkillScanTarget {
                harness: "antigravity".to_string(),
                skills_dir: migrated_skills,
                takeover_supported: true,
                source_note: Some("migrated-settings plugin".to_string()),
            });
        }

        // Apply pluggable HarnessAssetProvider overrides (replaces built-in skill targets for that peer_id)
        if !self.providers.is_empty() {
            for provider in &self.providers {
                let peer_id = provider.peer_id();
                targets.retain(|t| t.harness != peer_id);
                targets.extend(provider.skill_targets(self));
            }
        }

        let mut seen_dirs: BTreeSet<PathBuf> = targets
            .iter()
            .map(|t| fs::canonicalize(&t.skills_dir).unwrap_or_else(|_| t.skills_dir.clone()))
            .collect();
        let flock_skills_canon =
            fs::canonicalize(self.skills_dir()).unwrap_or_else(|_| self.skills_dir());
        seen_dirs.insert(flock_skills_canon.clone());

        // Built-in external skill locations (reversible takeover & exact rollback; Flock never writes symlinks into these dirs)
        for (harness_id, label, dir) in self.builtin_external_skill_probes() {
            if !dir.is_dir() {
                continue;
            }
            let canon = fs::canonicalize(&dir).unwrap_or_else(|_| dir.clone());
            if !seen_dirs.insert(canon) {
                continue;
            }
            targets.push(SkillScanTarget {
                harness: harness_id.to_string(),
                skills_dir: dir,
                takeover_supported: true,
                source_note: Some(label.to_string()),
            });
        }

        // Vendor-agnostic external library inference: follow existing symlinks in the 6 native
        // skill directories and include their parent directory (if outside Flock and native dirs)
        // so sibling unlinked skills managed by any external tool are also discovered.
        let native_dirs: Vec<PathBuf> = targets
            .iter()
            .filter(|t| t.takeover_supported)
            .map(|t| t.skills_dir.clone())
            .collect();
        let mut inferred_parents: Vec<PathBuf> = Vec::new();
        for dir in &native_dirs {
            let Ok(entries) = fs::read_dir(dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let p = entry.path();
                let Ok(meta) = fs::symlink_metadata(&p) else {
                    continue;
                };
                if !flock_core::fs_util::is_link_or_junction(&meta) {
                    continue;
                }
                let Ok(target) = fs::read_link(&p) else {
                    continue;
                };
                let resolved = if target.is_absolute() {
                    target
                } else {
                    dir.join(target)
                };
                let Ok(canon_target) = fs::canonicalize(&resolved) else {
                    continue;
                };
                if !canon_target.is_dir() {
                    continue;
                }
                let Some(parent) = canon_target.parent() else {
                    continue;
                };
                // Only treat parent as a shared skill library if it actually looks like a
                // skill library (not home/workspace root or a standalone repo symlink).
                if !looks_like_skill_library_dir(parent, &self.installer.home_dir) {
                    continue;
                }
                let canon_parent = parent.to_path_buf();
                if canon_parent.starts_with(&flock_skills_canon) {
                    continue;
                }
                if seen_dirs.insert(canon_parent.clone()) {
                    inferred_parents.push(canon_parent);
                }
            }
        }
        inferred_parents.sort();
        for parent in inferred_parents {
            let display = parent.display().to_string();
            targets.push(SkillScanTarget {
                harness: "external:linked-lib".to_string(),
                skills_dir: parent,
                takeover_supported: true,
                source_note: Some(display),
            });
        }

        // User-added custom skill scan directories (reversible takeover & exact rollback)
        if let Ok(sources) = load_asset_sources(self) {
            for src in sources.skill_sources {
                let dir = PathBuf::from(&src.path);
                if !dir.is_dir() {
                    continue;
                }
                let canon = fs::canonicalize(&dir).unwrap_or_else(|_| dir.clone());
                if !seen_dirs.insert(canon) {
                    continue;
                }
                targets.push(SkillScanTarget {
                    harness: format!("custom:{}", src.id),
                    skills_dir: dir,
                    takeover_supported: true,
                    source_note: Some(format!("{} (custom)", src.label)),
                });
            }
        }

        targets
    }
}

pub fn load_asset_sources(paths: &AssetPaths) -> Result<AssetSourcesFile> {
    load_json_or_default(&paths.asset_sources_path())
}

pub fn save_asset_sources(paths: &AssetPaths, file: &AssetSourcesFile) -> Result<()> {
    save_json_atomic(&paths.asset_sources_path(), file, false)
}

fn looks_like_skill_library_dir(parent: &Path, home_dir: &Path) -> bool {
    let canon_home = fs::canonicalize(home_dir).unwrap_or_else(|_| home_dir.to_path_buf());
    if parent == canon_home
        || parent == home_dir
        || parent.parent().is_none()
        || parent.join("SKILL.md").is_file()
    {
        return false;
    }

    let Ok(entries) = fs::read_dir(parent) else {
        return false;
    };
    let mut total_dirs = 0usize;
    let mut skill_dirs = 0usize;
    for entry in entries.flatten() {
        if entry.file_name().to_string_lossy().starts_with('.') {
            continue;
        }
        let sub = entry.path();
        if !sub.is_dir() {
            continue;
        }
        total_dirs += 1;
        if sub.join("SKILL.md").is_file() {
            skill_dirs += 1;
        }
        if total_dirs >= 200 {
            break;
        }
    }
    skill_dirs >= 2 && skill_dirs * 2 >= total_dirs
}

fn expand_tilde_path(raw: &str, home: &Path) -> PathBuf {
    let trimmed = raw.trim();
    if trimmed == "~" {
        return home.to_path_buf();
    }
    if let Some(rest) = trimmed
        .strip_prefix("~/")
        .or_else(|| trimmed.strip_prefix("~\\"))
    {
        return home.join(rest);
    }
    PathBuf::from(trimmed)
}

fn slugify_source_id(label: &str) -> String {
    let mut slug = String::new();
    let mut last_dash = false;
    for ch in label.trim().chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
            last_dash = false;
        } else if !last_dash && !slug.is_empty() {
            slug.push('-');
            last_dash = true;
        }
    }
    let trimmed = slug.trim_matches('-').to_string();
    if trimmed.is_empty() {
        format!("source-{}", std::process::id())
    } else {
        trimmed
    }
}

fn is_forbidden_cordis_source_path(path: &Path) -> bool {
    let matches_cordis_name = |p: &Path| {
        p.file_name().and_then(|n| n.to_str()).is_some_and(|name| {
            name.eq_ignore_ascii_case("cordis.patch.yml")
                || name.eq_ignore_ascii_case("cordis.yml")
        })
    };
    if matches_cordis_name(path) {
        return true;
    }
    if fs::canonicalize(path).is_ok_and(|canon| matches_cordis_name(&canon)) {
        return true;
    }
    fs::read_link(path).is_ok_and(|target| matches_cordis_name(&target))
}

pub fn add_custom_source(
    paths: &AssetPaths,
    kind: &str,
    label: &str,
    raw_path: &str,
) -> Result<CustomAssetSource> {
    let kind_norm = kind.trim().to_ascii_lowercase();
    if kind_norm != "mcp" && kind_norm != "skill" {
        return Err(FlockError::InvalidRequest(
            "source kind must be `mcp` or `skill`".to_string(),
        ));
    }
    let label_trimmed = label.trim();
    if label_trimmed.is_empty() {
        return Err(FlockError::InvalidRequest(
            "source label must not be empty".to_string(),
        ));
    }
    let resolved = expand_tilde_path(raw_path, &paths.installer.home_dir);
    if flock_core::paths::is_forbidden_write_path(&resolved)
        || flock_core::paths::is_forbidden_write_path_with_roots(
            &resolved,
            &paths.installer.home_dir,
            &paths.installer.gemini_home,
            &paths.installer.dsh_home,
        )
        || is_forbidden_cordis_source_path(&resolved)
    {
        return Err(FlockError::InvalidRequest(format!(
            "refusing to add forbidden config path `{}` (Zero-Interference redline)",
            resolved.display()
        )));
    }
    if kind_norm == "mcp" && !resolved.is_file() {
        return Err(FlockError::NotFound(format!(
            "MCP config file not found: {}",
            resolved.display()
        )));
    }
    if kind_norm == "skill" && !resolved.is_dir() {
        return Err(FlockError::NotFound(format!(
            "Skill directory not found: {}",
            resolved.display()
        )));
    }

    let mut file = load_asset_sources(paths)?;
    let list = if kind_norm == "mcp" {
        &mut file.mcp_sources
    } else {
        &mut file.skill_sources
    };
    let mut id = slugify_source_id(label_trimmed);
    id = validate_asset_id(&id)?;
    let mut suffix = 2usize;
    let base_id = id.clone();
    while list.iter().any(|s| s.id == id && s.path != resolved.display().to_string()) {
        id = format!("{base_id}-{suffix}");
        suffix += 1;
    }

    let entry = CustomAssetSource {
        id: id.clone(),
        label: label_trimmed.to_string(),
        path: resolved.display().to_string(),
    };
    list.retain(|s| s.id != id);
    list.push(entry.clone());
    save_asset_sources(paths, &file)?;
    Ok(entry)
}

pub fn remove_custom_source(paths: &AssetPaths, kind: &str, id: &str) -> Result<bool> {
    let kind_norm = kind.trim().to_ascii_lowercase();
    let id_norm = validate_asset_id(id)?;
    let mut file = load_asset_sources(paths)?;
    let list = if kind_norm == "mcp" {
        &mut file.mcp_sources
    } else if kind_norm == "skill" {
        &mut file.skill_sources
    } else {
        return Err(FlockError::InvalidRequest(
            "source kind must be `mcp` or `skill`".to_string(),
        ));
    };
    let before = list.len();
    list.retain(|s| s.id != id_norm);
    let removed = list.len() != before;
    if removed {
        save_asset_sources(paths, &file)?;
    }
    Ok(removed)
}

pub fn list_external_sources(paths: &AssetPaths) -> Result<Vec<ExternalSourceInfo>> {
    let mut out = Vec::new();
    for (id, label, path) in paths.builtin_external_mcp_probes() {
        if path.is_file() {
            out.push(ExternalSourceInfo {
                id: id.to_string(),
                label: label.to_string(),
                kind: "mcp".to_string(),
                path: path.display().to_string(),
                custom: false,
                exists: true,
            });
        }
    }
    for (id, label, path) in paths.builtin_external_skill_probes() {
        if path.is_dir() {
            out.push(ExternalSourceInfo {
                id: id.to_string(),
                label: label.to_string(),
                kind: "skill".to_string(),
                path: path.display().to_string(),
                custom: false,
                exists: true,
            });
        }
    }
    // Include auto-inferred linked libraries
    for target in paths.skill_scan_targets() {
        if target.harness == "external:linked-lib" {
            out.push(ExternalSourceInfo {
                id: "external:linked-lib".to_string(),
                label: "Linked Skill Library".to_string(),
                kind: "skill".to_string(),
                path: target.skills_dir.display().to_string(),
                custom: false,
                exists: target.skills_dir.is_dir(),
            });
        }
    }

    let custom = load_asset_sources(paths)?;
    for src in custom.mcp_sources {
        out.push(ExternalSourceInfo {
            id: src.id,
            label: src.label,
            kind: "mcp".to_string(),
            exists: Path::new(&src.path).is_file(),
            path: src.path,
            custom: true,
        });
    }
    for src in custom.skill_sources {
        out.push(ExternalSourceInfo {
            id: src.id,
            label: src.label,
            kind: "skill".to_string(),
            exists: Path::new(&src.path).is_dir(),
            path: src.path,
            custom: true,
        });
    }

    Ok(out)
}
